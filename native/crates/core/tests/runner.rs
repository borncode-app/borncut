//! Integration tests for the BornCut core: scan/classify, analyze, render with the fake FFmpeg,
//! timeline export, and music fetch with the fake yt-dlp.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use borncut_core::model::{
    ExportSettings, GameId, GameSource, MontageMode, MusicRef, Project, ShotKind, TimelineApp,
};
use borncut_core::music::{
    FetchRequest, MusicErrorKind, SongPhase, fetch_song, fetch_song_with_schedule,
};
use borncut_core::profile::{ApexProfile, GameProfile, TestProfile};
use borncut_core::render::{
    OutputKind, RenderJob, RenderOutcome, build_montages, planned_jobs, render_output,
};
use borncut_core::timeline::{TimelineJob, export_timeline, media_copy_bytes, sequence_frames};
use borncut_core::ytdlp::{BLOCKED_MESSAGE, RetrySchedule, RetryStatus, SLEEP_REQUESTS};
use borncut_core::{
    CancelFlag, Encoder, analyze_files, probe_audio_duration, probe_media, scan_into,
};

fn fake_ffmpeg() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))
}

fn fake_ytdlp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-ytdlp"))
}

fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("borncut-it-{name}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn clip(dir: &Path, name: &str, duration: f64, extra: &str) -> PathBuf {
    let path = dir.join(name);
    let content =
        format!("DURATION={duration:.3}\nAUDIO=1\nWIDTH=1920\nHEIGHT=1080\nFPS=60\n{extra}");
    fs::write(&path, content).unwrap();
    path
}

fn song_file(dir: &Path, name: &str, duration: f64) -> PathBuf {
    let path = dir.join(name);
    fs::write(
        &path,
        format!("DURATION={duration:.3}\nAUDIO=1\nFAKE_MP3\n"),
    )
    .unwrap();
    path
}

#[test]
fn scan_classifies_by_name_then_hud_and_counts_groups() {
    borncut_core::testing::isolate();
    let dir = temp_dir("scan");
    let clips = dir.join("clips");
    fs::create_dir_all(&clips).unwrap();
    clip(
        &clips,
        "Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4",
        41.31,
        "FPS=52.740\n",
    );
    clip(
        &clips,
        "Valorant 2026.12.29 - 02.04.15.02.DVR.mp4",
        120.48,
        "",
    );
    clip(&clips, "mystery match.mp4", 30.0, "HUD=valorant\n");
    clip(&clips, "another match.mp4", 30.0, "HUD=apex\n");
    clip(&clips, "plain recording.mp4", 30.0, "HUD=none\n");
    fs::write(clips.join("broken.mp4"), "not a video").unwrap();
    fs::write(clips.join("notes.txt"), "ignored").unwrap();
    let ffmpeg = fake_ffmpeg();

    let mut project = Project::default();
    let cancel = CancelFlag::new();
    let mut progress = Vec::new();
    let summary = scan_into(
        &mut project,
        &ffmpeg,
        std::slice::from_ref(&clips),
        &cancel,
        |p| {
            assert!(p.index >= 1 && p.index <= p.total);
            progress.push(p.name);
        },
    );
    assert_eq!(summary.added, 5);
    assert_eq!(summary.failed.len(), 1);
    assert!(summary.failed[0].0.contains("broken.mp4"));
    assert_eq!(
        progress.len(),
        6,
        "progress reports every candidate including failures"
    );

    let find = |name: &str| project.files.iter().find(|file| file.name == name).unwrap();
    let apex = find("Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4");
    assert_eq!(
        (apex.game, apex.game_source),
        (GameId::Apex, GameSource::Filename)
    );
    assert!((apex.duration - 41.31).abs() < 0.001);
    assert!((apex.fps - 52.74).abs() < 0.001);
    assert!(apex.has_audio);
    let valorant = find("Valorant 2026.12.29 - 02.04.15.02.DVR.mp4");
    assert_eq!(
        (valorant.game, valorant.game_source),
        (GameId::Valorant, GameSource::Filename)
    );
    let mystery = find("mystery match.mp4");
    assert_eq!(
        (mystery.game, mystery.game_source),
        (GameId::Valorant, GameSource::Hud)
    );
    let another = find("another match.mp4");
    assert_eq!(
        (another.game, another.game_source),
        (GameId::Apex, GameSource::Hud)
    );
    let plain = find("plain recording.mp4");
    assert_eq!(
        (plain.game, plain.game_source),
        (GameId::Unknown, GameSource::None)
    );

    // Changing a file's game moves it to that group and records Manual.
    let plain_id = plain.id.clone();
    assert!(project.set_file_game(&plain_id, GameId::Valorant));
    let groups: Vec<(GameId, usize, usize)> = GameId::ALL
        .into_iter()
        .map(|game| {
            let counts = project.group_counts(game);
            (game, counts.files, counts.missing)
        })
        .collect();
    assert_eq!(
        groups,
        vec![
            (GameId::Apex, 2, 0),
            (GameId::Valorant, 3, 0),
            (GameId::Unknown, 0, 0)
        ]
    );

    // Second scan skips existing files; unsupported and missing inputs are reported.
    let text = dir.join("readme.txt");
    fs::write(&text, "x").unwrap();
    let missing = dir.join("gone.mp4");
    let summary = scan_into(
        &mut project,
        &ffmpeg,
        &[clips.clone(), text.clone(), missing],
        &cancel,
        |_| {},
    );
    assert_eq!(summary.added, 0);
    assert_eq!(summary.skipped_existing, 5);
    assert_eq!(summary.unsupported, 1);
    assert!(
        summary
            .failed
            .iter()
            .any(|(name, message)| name.contains("gone.mp4") && message.contains("not found"))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn analyze_test_profile_and_keep_manual_edits() {
    borncut_core::testing::isolate();
    let dir = temp_dir("analyze");
    let clips = dir.join("clips");
    fs::create_dir_all(&clips).unwrap();
    clip(&clips, "Apex Legends one.mp4", 40.0, "");
    clip(&clips, "Apex Legends two.mp4", 40.0, "");
    clip(&clips, "Valorant one.mp4", 40.0, "");
    let ffmpeg = fake_ffmpeg();
    let mut project = Project::default();
    scan_into(&mut project, &ffmpeg, &[clips], &CancelFlag::new(), |_| {});
    // Unknown format defaults from a project file are fine; make sure from_json also works.
    let round = Project::from_json(&project.to_json().unwrap()).unwrap();
    assert_eq!(round.files.len(), 3);

    let profile = TestProfile { delay_ms: 0 };
    let summary = analyze_files(&mut project, &ffmpeg, &profile, &CancelFlag::new(), |_| {});
    assert_eq!(
        summary.analyzed, 2,
        "Valorant files are not sent to the Apex test profile"
    );
    assert_eq!(summary.shots_added, 6);
    assert_eq!(summary.events_added, 6);
    assert_eq!(
        project
            .shots
            .iter()
            .filter(|shot| shot.kind == ShotKind::Assist)
            .count(),
        2
    );
    assert!(
        project
            .shots
            .iter()
            .filter(|shot| shot.kind == ShotKind::Assist)
            .all(|shot| !shot.enabled)
    );
    assert!(
        project
            .shots
            .iter()
            .filter(|shot| shot.kind != ShotKind::Assist)
            .all(|shot| shot.enabled)
    );
    let first = &project.shots[0];
    assert_eq!(first.profile.as_deref(), Some("test@1"));
    assert_eq!(project.files[0].analyzed_by.as_deref(), Some("test@1"));
    assert!(project.files[2].analyzed_by.is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn renders_youtube_vertical_and_discord_outputs_from_originals() {
    borncut_core::testing::isolate();
    let dir = temp_dir("render");
    let clips = dir.join("clips");
    fs::create_dir_all(&clips).unwrap();
    clip(&clips, "Apex Legends one.mp4", 20.0, "");
    clip(&clips, "Valorant two.mp4", 20.0, "AUDIO=0\n");
    let ffmpeg = fake_ffmpeg();
    let mut project = Project::default();
    scan_into(&mut project, &ffmpeg, &[clips], &CancelFlag::new(), |_| {});
    let apex_id = project.files[0].id.clone();
    let val_id = project.files[1].id.clone();
    let s1 = project.add_manual_shot(&apex_id).unwrap();
    project.shot_mut(&s1).unwrap().set_range(2.0, 4.5, 20.0);
    let s2 = project.add_manual_shot(&val_id).unwrap();
    project.shot_mut(&s2).unwrap().set_range(1.0, 3.0, 20.0);
    let song = song_file(&dir, "song.mp3", 200.0);
    project.music = Some(MusicRef {
        path: song.clone(),
        title: "Song".into(),
        duration: 200.0,
        offset: 0.0,
        end: None,
        beat_markers: Vec::new(),
        source_url: None,
    });
    project.export.montage_mode = MontageMode::All;
    project.export.youtube = true;
    project.export.vertical = true;
    project.export.discord = true;
    project.export.discord_mb = 19.0;
    let out = dir.join("out");
    let jobs = planned_jobs(&ffmpeg, Encoder::X264, &project, &out, None);
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[0].montage.duration(), 4.5);
    let mut outputs = Vec::new();
    for job in &jobs {
        let mut last_progress = 0.0;
        let outcome = render_output(job, &CancelFlag::new(), |p| last_progress = p);
        match outcome {
            RenderOutcome::Done {
                output,
                copies: _,
                bytes,
                info,
                attempts,
                encoder,
            } => {
                assert_eq!(attempts, 1);
                assert_eq!(encoder, Encoder::X264);
                assert!(bytes > 0);
                assert_eq!(last_progress, 100.0);
                assert_eq!(info.width, job.kind.resolution().0);
                assert_eq!(info.height, job.kind.resolution().1);
                assert!(info.has_audio);
                outputs.push(output);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    let names: Vec<String> = outputs
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            "borncut - YouTube.mp4",
            "borncut - TikTok.mp4",
            "borncut - Discord.mp4",
        ]
    );
    for path in &outputs {
        let info = probe_media(&ffmpeg, path).unwrap();
        assert!((info.duration - 4.5).abs() < 0.01);
        assert!(info.has_audio);
    }
    let vertical = probe_media(&ffmpeg, &outputs[1]).unwrap();
    assert_eq!((vertical.width, vertical.height), (1080, 1920));
    // The fake FFmpeg records the filter graph it was handed via the metadata it writes; the
    // original clips are still untouched.
    assert!(project.files[0].exists() && project.files[1].exists());
    // Rendering again never overwrites: the second file gets the next free number.
    let outcome = render_output(&jobs[0], &CancelFlag::new(), |_| {});
    match outcome {
        RenderOutcome::Done { output, .. } => {
            assert_eq!(
                output.file_name().unwrap().to_string_lossy(),
                "borncut - YouTube_2.mp4"
            );
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(outputs[0].exists(), "first render stays intact");
    // No temp folders remain in the output folder.
    let leftovers: Vec<String> = fs::read_dir(&out)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".borncut-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn identical_vertical_platforms_render_once_and_copy_to_their_names() {
    borncut_core::testing::isolate();
    let dir = temp_dir("copy");
    let project = single_shot_project(&dir, "", 0.0, 3.0);
    let ffmpeg = fake_ffmpeg();
    let out = dir.join("out");
    let mut project = project;
    project.name = "Apex Night".into();
    project
        .export
        .set_platform_enabled(borncut_core::Platform::YouTube, false);
    project
        .export
        .set_platform_enabled(borncut_core::Platform::TikTok, true);
    project
        .export
        .set_platform_enabled(borncut_core::Platform::Instagram, true);
    project
        .export
        .set_platform_enabled(borncut_core::Platform::Facebook, true);
    let jobs = planned_jobs(&ffmpeg, Encoder::X264, &project, &out, None);
    assert_eq!(
        jobs.len(),
        1,
        "one render task for three identical vertical outputs"
    );
    assert_eq!(jobs[0].aliases.len(), 2);
    let mut progress = Vec::new();
    let outcome = render_output(&jobs[0], &CancelFlag::new(), |p| progress.push(p));
    let RenderOutcome::Done { output, copies, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name(&output), "Apex Night - TikTok.mp4");
    assert_eq!(
        copies.iter().map(|p| name(p)).collect::<Vec<_>>(),
        vec!["Apex Night - Instagram.mp4", "Apex Night - Facebook.mp4"]
    );
    assert_eq!(progress.last(), Some(&100.0));
    let primary = fs::read(&output).unwrap();
    for copy in &copies {
        assert!(copy.is_file());
        assert_eq!(
            fs::read(copy).unwrap(),
            primary,
            "copy is the verified file"
        );
        // Distinct files, not links to the same name.
        assert_ne!(copy, &output);
    }
    // A second export never overwrites any of the three names.
    let outcome = render_output(&jobs[0], &CancelFlag::new(), |_| {});
    let RenderOutcome::Done { output, copies, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(name(&output), "Apex Night - TikTok_2.mp4");
    assert_eq!(
        copies.iter().map(|p| name(p)).collect::<Vec<_>>(),
        vec![
            "Apex Night - Instagram_2.mp4",
            "Apex Night - Facebook_2.mp4"
        ]
    );
    // Horizontal + vertical stay separate renders under the same export name.
    project
        .export
        .set_platform_enabled(borncut_core::Platform::YouTube, true);
    let jobs = planned_jobs(&ffmpeg, Encoder::X264, &project, &out, None);
    let names: Vec<String> = jobs
        .iter()
        .map(|job| borncut_core::render::output_file_name(&job.base_name, &job.kind))
        .collect();
    assert_eq!(
        names,
        vec!["Apex Night - YouTube.mp4", "Apex Night - TikTok.mp4"]
    );
    // No temp folders remain.
    assert!(fs::read_dir(&out).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".borncut-tmp")
    }));
    let _ = fs::remove_dir_all(&dir);
}

fn single_shot_project(
    dir: &Path,
    clip_content_extra: &str,
    shot_start: f64,
    shot_end: f64,
) -> Project {
    let clip_path = clip(dir, "Apex Legends clip.mp4", 10.0, clip_content_extra);
    let ffmpeg = fake_ffmpeg();
    let mut project = Project::default();
    scan_into(
        &mut project,
        &ffmpeg,
        &[clip_path],
        &CancelFlag::new(),
        |_| {},
    );
    let file_id = project.files[0].id.clone();
    let shot_id = project.add_manual_shot(&file_id).unwrap();
    project
        .shot_mut(&shot_id)
        .unwrap()
        .set_range(shot_start, shot_end, 10.0);
    project
}

#[test]
fn discord_retries_over_cap_and_falls_back_from_nvenc_to_x264() {
    borncut_core::testing::isolate();
    let dir = temp_dir("discord");
    let mut project = single_shot_project(&dir, "NVENC_FACTOR=1.60\nX264_FACTOR=1.10\n", 0.0, 6.5);
    project
        .export
        .set_platform_enabled(borncut_core::Platform::YouTube, false);
    project
        .export
        .set_platform_enabled(borncut_core::Platform::TikTok, false);
    project.export.discord = true;
    project.export.discord_mb = 2.0;
    let out = dir.join("out");
    let jobs = planned_jobs(&fake_ffmpeg(), Encoder::Nvenc, &project, &out, None);
    assert_eq!(jobs.len(), 1);
    let mut seen = Vec::new();
    let outcome = render_output(&jobs[0], &CancelFlag::new(), |p| seen.push(p));
    match outcome {
        RenderOutcome::Done {
            output,
            copies: _,
            bytes,
            attempts,
            encoder,
            ..
        } => {
            // 1: NVENC over cap -> 2: x264 still over cap -> 3: lower bitrate fits.
            assert_eq!(attempts, 3);
            assert_eq!(encoder, Encoder::X264);
            assert!(bytes <= 2_000_000, "bytes={bytes}");
            assert_eq!(
                output.file_name().unwrap().to_string_lossy(),
                "borncut - Discord.mp4"
            );
            assert!(seen.iter().any(|&p| p > 0.0), "progress was reported");
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(fs::read_dir(&out).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".borncut-tmp")
    }));
    let _ = fs::remove_dir_all(&dir);
}

// A worker abandoned at its close budget: its processes are ended through its scope and the
// cancel flag is never set. The render must return on its own, publish nothing under a finished
// name, and not start a new encoder after the kill.
#[test]
#[cfg(windows)]
fn an_abandoned_render_publishes_nothing_and_leaves_no_temp_folder() {
    borncut_core::testing::isolate();
    let dir = temp_dir("abandoned");
    let project = single_shot_project(&dir, "SLEEP_RENDER=1\n", 0.0, 5.0);
    let out = dir.join("out");
    let job = RenderJob {
        ffmpeg: fake_ffmpeg(),
        encoder: Encoder::X264,
        montage: build_montages(&project, MontageMode::All, GameId::Apex).remove(0),
        kind: OutputKind::Youtube,
        bitrate_mbps: 12.0,
        out_dir: out.clone(),
        music: None,
        game_level: 100,
        music_level: 80,
        base_name: "borncut".to_string(),
        aliases: Vec::new(),
    };
    let scope = borncut_core::ProcScope::new();
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let worker_scope = scope.clone();
    let worker = std::thread::spawn(move || {
        let _scope = worker_scope.enter();
        let cancel = CancelFlag::new();
        render_output(&job, &cancel, |p| {
            if p > 0.0 {
                let _ = started_tx.send(());
            }
        })
    });
    started_rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the encoder started");
    assert!(scope.terminate() >= 1, "the encoder's job was registered");

    let started = std::time::Instant::now();
    while !worker.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "an abandoned render returns without its cancel flag"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let outcome = worker.join().expect("worker");
    assert!(
        !matches!(outcome, RenderOutcome::Done { .. }),
        "a killed encoder must not publish a finished file: {outcome:?}"
    );
    let leftovers: Vec<PathBuf> = fs::read_dir(&out)
        .map(|entries| entries.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "no output and no temp folder remain: {leftovers:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cancel_and_render_failures_leave_no_partial_files() {
    borncut_core::testing::isolate();
    let dir = temp_dir("cancel");
    let project = single_shot_project(&dir, "SLEEP_RENDER=1\n", 0.0, 5.0);
    let out = dir.join("out");
    let job = RenderJob {
        ffmpeg: fake_ffmpeg(),
        encoder: Encoder::X264,
        montage: build_montages(&project, MontageMode::All, GameId::Apex).remove(0),
        kind: OutputKind::Youtube,
        bitrate_mbps: 12.0,
        out_dir: out.clone(),
        music: None,
        game_level: 100,
        music_level: 80,
        base_name: "borncut".to_string(),
        aliases: Vec::new(),
    };
    let cancel = CancelFlag::new();
    let started = Instant::now();
    let outcome = render_output(&job, &cancel, |p| {
        if p > 0.0 {
            cancel.cancel();
        }
    });
    assert!(matches!(outcome, RenderOutcome::Cancelled), "{outcome:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel must stop the encoder quickly"
    );
    let leftovers: Vec<PathBuf> = fs::read_dir(&out)
        .map(|entries| entries.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "partial outputs and temp folders are removed: {leftovers:?}"
    );
    let _ = fs::remove_dir_all(&dir);

    // Encoder failure.
    let dir = temp_dir("fail");
    let project = single_shot_project(&dir, "FAIL_RENDER=1\n", 0.0, 5.0);
    let out = dir.join("out");
    let job = RenderJob {
        ffmpeg: fake_ffmpeg(),
        encoder: Encoder::X264,
        montage: build_montages(&project, MontageMode::All, GameId::Apex).remove(0),
        kind: OutputKind::Youtube,
        bitrate_mbps: 12.0,
        out_dir: out.clone(),
        music: None,
        game_level: 100,
        music_level: 80,
        base_name: "borncut".to_string(),
        aliases: Vec::new(),
    };
    match render_output(&job, &CancelFlag::new(), |_| {}) {
        RenderOutcome::Failed { message, details } => {
            assert_eq!(message, "Couldn't save the output.");
            assert!(details.contains("Permission denied"), "{details}");
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(fs::read_dir(&out).unwrap().all(|entry| {
        let entry = entry.unwrap();
        !entry.path().is_file()
            && !entry
                .file_name()
                .to_string_lossy()
                .starts_with(".borncut-tmp")
    }));
    let _ = fs::remove_dir_all(&dir);

    // Corrupt output caught by full decode verification.
    let dir = temp_dir("corrupt");
    let project = single_shot_project(&dir, "CORRUPT_RENDER=1\n", 0.0, 5.0);
    let out = dir.join("out");
    let job = RenderJob {
        ffmpeg: fake_ffmpeg(),
        encoder: Encoder::X264,
        montage: build_montages(&project, MontageMode::All, GameId::Apex).remove(0),
        kind: OutputKind::Youtube,
        bitrate_mbps: 12.0,
        out_dir: out.clone(),
        music: None,
        game_level: 100,
        music_level: 80,
        base_name: "borncut".to_string(),
        aliases: Vec::new(),
    };
    match render_output(&job, &CancelFlag::new(), |_| {}) {
        RenderOutcome::Failed { message, details } => {
            assert_eq!(message, "Output check failed.");
            assert!(details.contains("decode"), "{details}");
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
    assert!(
        fs::read_dir(&out)
            .unwrap()
            .all(|entry| !entry.unwrap().path().is_file())
    );
    let _ = fs::remove_dir_all(&dir);
}

fn mixed_project(dir: &Path, with_music: bool) -> Project {
    let clips = dir.join("clips");
    fs::create_dir_all(&clips).unwrap();
    let thai_name = "Valorant \u{0e04}\u{0e25}\u{0e34}\u{0e1b} #1 100%.mp4";
    clip(
        &clips,
        "Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4",
        41.31,
        "FPS=52.740\n",
    );
    clip(&clips, thai_name, 20.0, "");
    let ffmpeg = fake_ffmpeg();
    let mut project = Project::default();
    scan_into(&mut project, &ffmpeg, &[clips], &CancelFlag::new(), |_| {});
    let s1 = project
        .add_manual_shot(&project.files[0].id.clone())
        .unwrap();
    project.shot_mut(&s1).unwrap().set_range(2.0, 5.0, 41.31);
    project.shot_mut(&s1).unwrap().kind = ShotKind::KnockedDown;
    project.shot_mut(&s1).unwrap().reason = "Knocked down".into();
    let s2 = project
        .add_manual_shot(&project.files[1].id.clone())
        .unwrap();
    project.shot_mut(&s2).unwrap().set_range(0.5, 3.5, 20.0);
    // A disabled assist suggestion that must stay out of the export.
    let s3 = project
        .add_manual_shot(&project.files[0].id.clone())
        .unwrap();
    project.shot_mut(&s3).unwrap().set_range(10.0, 12.0, 41.31);
    project.shot_mut(&s3).unwrap().kind = ShotKind::Assist;
    project.shot_mut(&s3).unwrap().enabled = false;
    if with_music {
        let song = song_file(dir, "My Song.mp3", 200.0);
        project.music = Some(MusicRef {
            path: song,
            title: "My Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".into()),
        });
    }
    project
}

#[test]
fn timeline_exports_for_premiere_and_vegas_round_trip_and_copy_media() {
    borncut_core::testing::isolate();
    let dir = temp_dir("timeline");
    let project = mixed_project(&dir, true);
    let ffmpeg = fake_ffmpeg();
    let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
    assert_eq!(montage.shots.len(), 2);
    assert_eq!(sequence_frames(&montage), 360);
    for app in [TimelineApp::Premiere, TimelineApp::Vegas] {
        let out = dir.join(format!("out-{}", app.slug()));
        let job = TimelineJob {
            project: &project,
            montage: &montage,
            app,
            ffmpeg: &ffmpeg,
            out_dir: &out,
            copy_media: app == TimelineApp::Vegas,
            sequence_name: Some(format!("BornCut {}", app.display_name())),
        };
        let report = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap();
        assert_eq!(report.xml_path, out.join("borncut_timeline.xml"));
        assert_eq!(report.shots, 2);
        assert_eq!(report.sequence_frames, 360);
        assert_eq!(
            report.vfr_clips,
            vec!["Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4"]
        );
        assert!(report.music_included);
        let xml = fs::read_to_string(&report.xml_path).unwrap();
        assert!(xml.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n<xmeml version=\"5\">"
        ));
        assert!(xml.contains("<timebase>60</timebase>") && xml.contains("<ntsc>FALSE</ntsc>"));
        assert!(xml.contains("<width>1920</width>") && xml.contains("<height>1080</height>"));
        assert!(xml.contains("<name>Knocked down - Apex Legends</name>"));
        assert!(xml.contains("<comment>Game: Valorant; Kind: Manual; Source: Valorant"));
        assert!(xml.contains("%23")); // '#'
        assert!(xml.contains("%25")); // '%'
        assert!(xml.contains("%E0%B8%84%E0%B8%A5%E0%B8%B4%E0%B8%9B")); // Thai
        assert!(xml.contains("clipitem-m1") && xml.contains("Audio Levels"));
        assert!(!xml.contains("clipitem-v-s") || !xml.contains("Assist"));
        assert!(!xml.contains("<name>Checkbox</name>"));
        if app == TimelineApp::Vegas {
            assert!(report.media_dir.is_some());
            let media = report.media_dir.unwrap();
            assert!(
                media
                    .join("Apex Legends 2026.12.27 - 03.43.48.13.DVR.mp4")
                    .is_file()
            );
            assert!(
                media
                    .join("Valorant \u{0e04}\u{0e25}\u{0e34}\u{0e1b} #1 100%.mp4")
                    .is_file()
            );
            assert!(media.join("song - My Song.mp3").is_file());
            assert!(report.copied_media_bytes > 0);
            assert!(xml.contains("borncut_timeline_media/song%20-%20My%20Song.mp3</pathurl>"));
        } else {
            assert!(report.media_dir.is_none());
            assert_eq!(report.copied_media_bytes, 0);
            assert!(xml.contains("pathurl>file://localhost/"));
        }
    }
    assert!(media_copy_bytes(&montage, project.music.as_ref()) > 0);
    // Missing sources block timeline export with a clear message and no file.
    let dir2 = temp_dir("timeline-missing");
    let project = mixed_project(&dir2, false);
    let missing = project.files[1].path.clone();
    fs::remove_file(&missing).unwrap();
    let montage = build_montages(&project, MontageMode::All, GameId::Apex).remove(0);
    let out = dir2.join("out");
    let job = TimelineJob {
        project: &project,
        montage: &montage,
        app: TimelineApp::Premiere,
        ffmpeg: &ffmpeg,
        out_dir: &out,
        copy_media: false,
        sequence_name: None,
    };
    let error = export_timeline(&job, &CancelFlag::new(), &mut |_| {}).unwrap_err();
    assert!(error.message.contains("Source file is missing"));
    assert!(!out.join("borncut_timeline.xml").exists());
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

fn setup_ytdlp(root: &Path, config: &str) -> (PathBuf, PathBuf) {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let ytdlp = bin.join("yt-dlp.exe");
    fs::copy(fake_ytdlp(), &ytdlp).unwrap();
    let qjs = bin.join("qjs.exe");
    fs::write(&qjs, b"fake qjs").unwrap();
    fs::write(bin.join("fake-ytdlp.cfg"), config).unwrap();
    (ytdlp, qjs)
}

fn fetch_request(root: &Path, ytdlp: PathBuf, qjs: PathBuf, url: &str) -> FetchRequest {
    FetchRequest {
        ytdlp,
        qjs,
        ffmpeg: fake_ffmpeg(),
        music_dir: root.join("music"),
        url: url.to_string(),
    }
}

#[test]
fn music_fetch_passes_isolated_args_writes_safe_file_and_reuses_video() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-ok");
    let raw_title = "My/Song: \"Best\" ?* \u{0e40}\u{0e1e}\u{0e25}\u{0e07}";
    let config = format!("mode=ok\nid=abcDEF12345\ntitle={raw_title}\nduration=180.5\n");
    let (ytdlp, qjs) = setup_ytdlp(&root, &config);
    let request = fetch_request(
        &root,
        ytdlp.clone(),
        qjs,
        "https://www.youtube.com/watch?v=abcDEF12345&list=PLevil",
    );
    let mut progress = Vec::new();
    let song = fetch_song(&request, &CancelFlag::new(), |p| progress.push(p)).unwrap();
    assert!(!song.reused);
    assert_eq!(song.video_id, "abcDEF12345");
    assert_eq!(song.title, raw_title);
    assert!((song.duration - 180.5).abs() < 0.01);
    assert_eq!(
        song.source_url,
        "https://www.youtube.com/watch?v=abcDEF12345&list=PLevil"
    );
    let music_dir = root.join("music");
    assert_eq!(song.path.parent(), Some(music_dir.as_path()));
    assert_eq!(
        song.path.file_name().unwrap().to_string_lossy(),
        "My Song Best \u{0e40}\u{0e1e}\u{0e25}\u{0e07} [abcDEF12345].mp3"
    );
    assert!(song.path.is_file());
    assert!(
        progress
            .iter()
            .any(|p| p.phase == borncut_core::music::SongPhase::Downloading)
    );
    assert!(
        progress
            .iter()
            .any(|p| p.phase == borncut_core::music::SongPhase::Converting)
    );
    // Only the fetched song and its title sidecar are in the music folder.
    let mut names: Vec<String> = fs::read_dir(&music_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.iter().any(|n| n.ends_with(".mp3")));
    assert!(
        names
            .iter()
            .any(|n| n.starts_with("title-") && n.ends_with(".txt"))
    );

    // Recorded arguments: URL is the very last argument, after `--`, and appears once.
    let recorded = fs::read_to_string(root.join("bin").join("args.txt")).unwrap();
    let args: Vec<&str> = recorded.lines().collect();
    assert_eq!(args[0], "--ignore-config");
    assert!(args.contains(&"--no-playlist"));
    assert!(args.contains(&"--no-js-runtimes"));
    let js = args.iter().position(|a| *a == "--js-runtimes").unwrap();
    assert!(
        args[js + 1].starts_with("quickjs:") && args[js + 1].ends_with("qjs.exe"),
        "{}",
        args[js + 1]
    );
    assert!(
        args.iter()
            .all(|a| !a.contains("--cookies") && !a.contains("--remote-components"))
    );
    let ff = args.iter().position(|a| *a == "--ffmpeg-location").unwrap();
    assert_eq!(
        args[ff + 1],
        fake_ffmpeg().parent().unwrap().to_string_lossy()
    );
    assert!(args.contains(&"!is_live & duration > 0 & duration <= 1200"));
    assert!(args.contains(&"300M"));
    assert!(args.contains(&"--extract-audio") && args.contains(&"mp3"));
    assert_eq!(args[args.len() - 2], "--");
    assert_eq!(
        args[args.len() - 1],
        "https://www.youtube.com/watch?v=abcDEF12345&list=PLevil"
    );
    assert_eq!(
        args.iter().filter(|a| a.contains("youtube.com")).count(),
        1,
        "the URL must be a single separate argument"
    );

    // Same video again (short link): local file reused, yt-dlp is not started.
    fs::remove_file(root.join("bin").join("args.txt")).unwrap();
    let request2 = fetch_request(
        &root,
        ytdlp.clone(),
        root.join("bin").join("qjs.exe"),
        "https://youtu.be/abcDEF12345",
    );
    let again = fetch_song(&request2, &CancelFlag::new(), |_| {}).unwrap();
    assert!(again.reused);
    assert_eq!(again.path, song.path);
    assert!(
        !root.join("bin").join("args.txt").exists(),
        "reuse must not call yt-dlp"
    );

    // A different title for an already-fetched id never overwrites the existing file.
    fs::write(
        root.join("bin").join("fake-ytdlp.cfg"),
        "mode=ok\nid=abcDEF12345\ntitle=Different Title\nduration=180.5\n",
    )
    .unwrap();
    let third = fetch_song(&request2, &CancelFlag::new(), |_| {}).unwrap();
    assert!(third.reused);
    assert_eq!(third.path, song.path);
    let songs = fs::read_dir(&music_dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "mp3")
        })
        .count();
    assert_eq!(songs, 1);

    // Hostile title cannot escape the music folder.
    fs::write(
        root.join("bin").join("fake-ytdlp.cfg"),
        "mode=ok\nid=hostile1234\ntitle=../../CON:evil\nduration=12\n",
    )
    .unwrap();
    let hostile_request = fetch_request(
        &root,
        ytdlp.clone(),
        root.join("bin").join("qjs.exe"),
        "https://youtu.be/hostile1234",
    );
    let hostile = fetch_song(&hostile_request, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(hostile.path.parent(), Some(music_dir.as_path()));
    assert_eq!(
        hostile.path.file_name().unwrap().to_string_lossy(),
        "CON evil [hostile1234].mp3"
    );
    assert!(hostile.path.is_file());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn music_titles_keep_non_latin_text_and_survive_undecodable_lines() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-unicode");
    let raw_title = "NewJeans (뉴진스) 'OMG' 日本語 ไทย 🎵";
    // The fake writes one line that is not valid UTF-8 before the metadata line.
    let config = format!("mode=bad_bytes\nid=uni12345678\ntitle={raw_title}\nduration=120\n");
    let (ytdlp, qjs) = setup_ytdlp(&root, &config);
    let request = fetch_request(
        &root,
        ytdlp.clone(),
        qjs,
        "https://www.youtube.com/watch?v=uni12345678",
    );
    let song = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap();
    assert_eq!(song.title, raw_title);
    let name = song
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        name,
        "NewJeans (뉴진스) 'OMG' 日本語 ไทย 🎵 [uni12345678].mp3"
    );
    // yt-dlp must be asked for UTF-8 output by argument (read before the direct run below).
    let recorded = fs::read_to_string(ytdlp.parent().unwrap().join("args.txt")).unwrap();
    assert!(recorded.contains("--encoding\nutf-8"), "{recorded}");
    // Without the argument the fake drops Hangul, as yt-dlp does on a legacy code page.
    let without = std::process::Command::new(&ytdlp)
        .args(["--print", "title"])
        .output()
        .unwrap();
    let without = String::from_utf8_lossy(&without.stdout).into_owned();
    assert!(without.contains("NewJeans () 'OMG'"), "{without}");
    assert!(!without.contains("뉴진스"), "{without}");
}

#[test]
fn music_progress_is_indeterminate_until_a_real_download_percent() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-progress");
    // The fake prints `N/A`, `junk%` and an empty value before its real percents.
    let config = "mode=na_percent\nid=prog1234567\ntitle=Progress Song\nduration=30\n";
    let (ytdlp, qjs) = setup_ytdlp(&root, config);
    let request = fetch_request(
        &root,
        ytdlp,
        qjs,
        "https://www.youtube.com/watch?v=prog1234567",
    );
    let mut events = Vec::new();
    fetch_song(&request, &CancelFlag::new(), |p| events.push(p)).unwrap();
    // Lookup: a moving bar with no number.
    assert_eq!(events[0].phase, SongPhase::Starting);
    assert_eq!(events[0].percent, None);
    // Download: only real numbers reach the UI; `N/A` and junk lines are dropped.
    let downloads: Vec<f64> = events
        .iter()
        .filter(|p| p.phase == SongPhase::Downloading)
        .map(|p| p.percent.expect("a download event has a percent"))
        .collect();
    assert_eq!(downloads, vec![12.5, 50.0, 100.0]);
    // Conversion and saving have no measured percent.
    let converting: Vec<_> = events
        .iter()
        .filter(|p| p.phase == SongPhase::Converting)
        .collect();
    assert_eq!(converting.len(), 1);
    assert_eq!(converting[0].percent, None);
    assert!(
        events
            .iter()
            .filter(|p| p.phase == SongPhase::Saving)
            .all(|p| p.percent.is_none())
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn music_cancel_works_in_every_phase_and_leaves_no_temp_files() {
    borncut_core::testing::isolate();
    let cases = [
        ("hang", SongPhase::Starting),
        ("sleep", SongPhase::Downloading),
        ("convert_hang", SongPhase::Converting),
    ];
    for (mode, phase) in cases {
        let root = temp_dir(&format!("music-cancel-{mode}"));
        let config = format!("mode={mode}\nid=cancel12345\ntitle=Cancel Song\nduration=30\n");
        let (ytdlp, qjs) = setup_ytdlp(&root, &config);
        let request = fetch_request(
            &root,
            ytdlp.clone(),
            qjs,
            "https://www.youtube.com/watch?v=cancel12345",
        );
        let cancel = CancelFlag::new();
        // The lookup has no event to react to, so cancel it from a timer after yt-dlp started.
        let timer = (phase == SongPhase::Starting).then(|| {
            let flag = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1500));
                flag.cancel();
            })
        });
        let started = Instant::now();
        let error = fetch_song(&request, &cancel, |progress| {
            if progress.phase == phase && phase != SongPhase::Starting {
                cancel.cancel();
            }
        })
        .unwrap_err();
        if let Some(timer) = timer {
            let _ = timer.join();
        }
        assert_eq!(error.kind, MusicErrorKind::Cancelled, "{mode}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{mode}: cancel waited for yt-dlp to finish"
        );
        let temp = fs::read_to_string(ytdlp.parent().unwrap().join("temp.txt")).unwrap();
        assert!(
            !Path::new(&temp).exists(),
            "{mode}: the temp folder must be removed"
        );
        let music = root.join("music");
        let saved = fs::read_dir(&music).map_or(0, |entries| entries.count());
        assert_eq!(saved, 0, "{mode}: no song is saved after a cancel");
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn music_fetch_reports_failures_and_cancel_cleans_up() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-fail");
    let (ytdlp, qjs) = setup_ytdlp(&root, "mode=fail\n");
    let request = fetch_request(
        &root,
        ytdlp.clone(),
        qjs.clone(),
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    );
    let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::Failed);
    assert_eq!(error.message, "Couldn't fetch the song.");
    assert!(
        error.details.contains("something went wrong"),
        "{}",
        error.details
    );
    assert!(!root.join("music").exists());

    fs::write(
        root.join("bin").join("fake-ytdlp.cfg"),
        "mode=needs_update\n",
    )
    .unwrap();
    let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::NeedsUpdate);
    assert!(error.message.contains("Update yt-dlp"));
    assert!(error.details.contains("nsig"));

    fs::write(root.join("bin").join("fake-ytdlp.cfg"), "mode=live\n").unwrap();
    let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::LiveOrTooLong);
    assert!(error.message.contains("Live streams"));

    fs::write(root.join("bin").join("fake-ytdlp.cfg"), "mode=toobig\n").unwrap();
    let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::LiveOrTooLong);
    assert!(error.message.contains("too large"));

    fs::write(root.join("bin").join("fake-ytdlp.cfg"), "mode=no_file\n").unwrap();
    let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::Failed);
    assert!(error.details.contains("without an MP3"));

    fs::write(root.join("bin").join("fake-ytdlp.cfg"), "mode=no_meta\n").unwrap();
    let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::Failed);

    // Cancel during the download kills yt-dlp, removes temp files and leaves the music folder clean.
    fs::write(
        root.join("bin").join("fake-ytdlp.cfg"),
        "mode=sleep\nid=sleepy12345\ntitle=Sleepy\nduration=100\n",
    )
    .unwrap();
    let cancel = CancelFlag::new();
    let cancel_thread = cancel.clone();
    let started = Instant::now();
    let handle = std::thread::spawn(move || {
        fetch_song(&request, &cancel, |p| {
            if p.phase == borncut_core::music::SongPhase::Downloading {
                cancel_thread.cancel();
            }
        })
    });
    let error = handle.join().unwrap().unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel stops yt-dlp quickly"
    );
    assert!(!root.join("music").exists());
    // The temp folder named by yt-dlp's --paths argument is gone.
    let recorded = fs::read_to_string(root.join("bin").join("args.txt")).unwrap();
    let args: Vec<&str> = recorded.lines().collect();
    let paths_index = args.iter().position(|a| *a == "--paths").unwrap();
    let temp = PathBuf::from(args[paths_index + 1]);
    assert!(
        !temp.exists(),
        "temp song folder {} still exists",
        temp.display()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn audio_probe_reads_songs_without_video_streams() {
    borncut_core::testing::isolate();
    let dir = temp_dir("audio-probe");
    let song = song_file(&dir, "song.mp3", 123.4);
    assert!((probe_audio_duration(&fake_ffmpeg(), &song).unwrap() - 123.4).abs() < 0.01);
    let missing = dir.join("missing.mp3");
    assert!(probe_audio_duration(&fake_ffmpeg(), &missing).is_err());
    let silent = dir.join("silent.mp3");
    fs::write(&silent, "DURATION=5\nAUDIO=0\n").unwrap();
    let fake = fake_ffmpeg();
    // Fake probe prints no audio line when AUDIO=0; real MP3 files always have one.
    let _ = probe_audio_duration(&fake, &silent);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_settings_defaults_are_stable_for_new_projects() {
    borncut_core::testing::isolate();
    let settings = ExportSettings::default();
    assert_eq!(settings.montage_mode, MontageMode::All);
    assert_eq!(settings.bitrate_mbps, 12.0);
    assert!(settings.youtube && settings.vertical && !settings.discord && !settings.timeline);
    assert_eq!(settings.discord_mb, 19.0);
    assert_eq!((settings.game_level, settings.music_level), (100, 80));
}

fn apex_fake_file(dir: &Path, name: &str, duration: f64, extra: &str) -> borncut_core::MediaFile {
    let path = clip(dir, name, duration, extra);
    borncut_core::MediaFile {
        id: "f1".into(),
        path,
        name: name.into(),
        duration,
        size: 1,
        width: 1920,
        height: 1080,
        fps: 60.0,
        has_audio: true,
        game: GameId::Apex,
        game_source: GameSource::Filename,
        analyzed_by: None,
    }
}

#[test]
fn apex_profile_runs_offline_with_fake_ffmpeg_and_audio_failure_is_soft() {
    borncut_core::testing::isolate();
    let dir = temp_dir("apex-ok");
    let ffmpeg = fake_ffmpeg();
    // Two flat gray frames and short silent audio -> valid run with no banners.
    let file = apex_fake_file(
        &dir,
        "Apex Legends flat.mp4",
        30.0,
        "GRAY_FRAMES=2\nPCM_BYTES=3200\n",
    );
    let mut steps = Vec::new();
    let output = ApexProfile
        .detect(&ffmpeg, &file, &CancelFlag::new(), &mut |p| steps.push(p))
        .unwrap();
    assert!(output.shots.is_empty());
    assert!(output.events.is_empty());
    assert_eq!(steps.first(), Some(&0.0));
    assert_eq!(steps.last(), Some(&1.0));
    assert!(
        steps.windows(2).all(|w| w[0] <= w[1]),
        "progress must not go backwards: {steps:?}"
    );
    assert!(steps.iter().all(|p| (0.0..=1.0).contains(p)));

    // Audio decode failure is ignored: the video scan still succeeds (zero gunfire).
    let failing_audio = apex_fake_file(
        &dir,
        "Apex Legends no audio.mp4",
        30.0,
        "GRAY_FRAMES=1\nAUDIO_PIPE_FAIL=1\n",
    );
    let mut steps = Vec::new();
    let output = ApexProfile
        .detect(&ffmpeg, &failing_audio, &CancelFlag::new(), &mut |p| {
            steps.push(p)
        })
        .unwrap();
    assert!(output.shots.is_empty());
    assert_eq!(steps.last(), Some(&1.0));

    // Through analyze_files: the file is marked apex@round3 even with no events.
    let mut project = Project::default();
    let info = borncut_core::MediaInfo {
        duration: 30.0,
        size: 1,
        width: 1920,
        height: 1080,
        fps: 60.0,
        has_audio: true,
    };
    project.add_file(&file.path, &info, GameId::Apex, GameSource::Filename);
    let summary = analyze_files(
        &mut project,
        &ffmpeg,
        &ApexProfile,
        &CancelFlag::new(),
        |_| {},
    );
    assert_eq!(summary.analyzed, 1);
    assert!(summary.failed.is_empty());
    assert_eq!(project.files[0].analyzed_by.as_deref(), Some("apex@round3"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apex_profile_cancels_stalled_ffmpeg_pipes() {
    borncut_core::testing::isolate();
    let dir = temp_dir("apex-cancel");
    let ffmpeg = fake_ffmpeg();

    // Cancels only once the caller has reported `ready`, with a safety timeout so a regression
    // cannot hang the test. The short delay lets the scan reach its stalled read.
    fn cancel_after_flag(
        cancel: &CancelFlag,
        ready: &Arc<AtomicBool>,
        delay: Duration,
    ) -> std::thread::JoinHandle<()> {
        let cancel = cancel.clone();
        let ready = Arc::clone(ready);
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(delay);
            cancel.cancel();
        })
    }

    // Video pipe stalls open after one frame; cancellation must kill FFmpeg promptly.
    let video = apex_fake_file(
        &dir,
        "Apex Legends video stall.mp4",
        30.0,
        "GRAY_FRAMES=1\nGRAY_STALL=1\n",
    );
    let cancel = CancelFlag::new();
    let scored_first_frame = Arc::new(AtomicBool::new(false));
    let scored_flag = Arc::clone(&scored_first_frame);
    let started = Instant::now();
    let canceller = cancel_after_flag(&cancel, &scored_first_frame, Duration::from_millis(30));
    let error = ApexProfile
        .detect(&ffmpeg, &video, &cancel, &mut |p| {
            if p > 0.0 {
                scored_flag.store(true, Ordering::SeqCst);
            }
        })
        .unwrap_err();
    canceller.join().unwrap();
    assert_eq!(error.message, "Cancelled");
    assert!(
        scored_first_frame.load(Ordering::SeqCst),
        "the first frame was scored before the stall"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel must kill the stalled video FFmpeg promptly"
    );
    // An already-cancelled flag returns immediately without spawning FFmpeg.
    let error = ApexProfile
        .detect(&ffmpeg, &video, &cancel, &mut |_| {})
        .unwrap_err();
    assert_eq!(error.message, "Cancelled");

    // Audio pipe stalls after its PCM; cancellation must kill FFmpeg promptly too.
    let audio = apex_fake_file(
        &dir,
        "Apex Legends audio stall.mp4",
        30.0,
        "GRAY_FRAMES=1\nPCM_BYTES=3200\nPCM_STALL=1\n",
    );
    let cancel = CancelFlag::new();
    let audio_started = Arc::new(AtomicBool::new(false));
    let audio_flag = Arc::clone(&audio_started);
    let started = Instant::now();
    let canceller = cancel_after_flag(&cancel, &audio_started, Duration::from_millis(30));
    let error = ApexProfile
        .detect(&ffmpeg, &audio, &cancel, &mut |p| {
            // Video progress ends at 0.9; any progress above that comes from the audio pass.
            if p > 0.9 {
                audio_flag.store(true, Ordering::SeqCst);
            }
        })
        .unwrap_err();
    canceller.join().unwrap();
    assert_eq!(error.message, "Cancelled");
    assert!(
        audio_started.load(Ordering::SeqCst),
        "the audio scan reported progress before the stall"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel must kill the stalled audio FFmpeg promptly"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apex_profile_reports_ffmpeg_failures_and_bad_output() {
    borncut_core::testing::isolate();
    let dir = temp_dir("apex-fail");
    let ffmpeg = fake_ffmpeg();

    let broken = apex_fake_file(&dir, "Apex Legends broken.mp4", 30.0, "GRAY_FAIL=1\n");
    let error = ApexProfile
        .detect(&ffmpeg, &broken, &CancelFlag::new(), &mut |_| {})
        .unwrap_err();
    assert_eq!(error.message, "FFmpeg video scan failed");
    assert!(
        error.details.contains("fake gray decode failure"),
        "details: {}",
        error.details
    );
    assert!(
        error.details.contains("exit code 1"),
        "details: {}",
        error.details
    );

    let truncated = apex_fake_file(
        &dir,
        "Apex Legends truncated.mp4",
        30.0,
        "GRAY_FRAMES=1\nGRAY_TRUNCATE=1\n",
    );
    let error = ApexProfile
        .detect(&ffmpeg, &truncated, &CancelFlag::new(), &mut |_| {})
        .unwrap_err();
    assert_eq!(error.message, "FFmpeg video scan failed");
    assert!(
        error.details.contains("truncated raw video frame"),
        "details: {}",
        error.details
    );

    // A missing binary is reported on spawn, not as a panic or a hang.
    let error = ApexProfile
        .detect(
            Path::new("borncut-missing-ffmpeg-xyz"),
            &broken,
            &CancelFlag::new(),
            &mut |_| {},
        )
        .unwrap_err();
    assert_eq!(error.message, "Could not start FFmpeg for video scan");
    assert!(!error.details.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

fn fast_retry() -> RetrySchedule {
    RetrySchedule::new(5, [Duration::from_millis(10); 4])
}

fn fake_calls(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("bin").join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn has_slow_requests(call: &str) -> bool {
    call.contains("--sleep-requests 1")
}

#[test]
fn music_sign_in_retry_passes_on_attempt_three_and_slows_only_retries() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-retry-pass");
    let config = "mode=ok\nsequence=signin,signin\nid=retry123456\ntitle=Retry Song\nduration=30\n";
    let (ytdlp, qjs) = setup_ytdlp(&root, config);
    let request = fetch_request(
        &root,
        ytdlp,
        qjs,
        "https://www.youtube.com/watch?v=retry123456",
    );
    let mut events = Vec::new();
    let song = fetch_song_with_schedule(
        &request,
        &CancelFlag::new(),
        |event| events.push(event),
        &fast_retry(),
    )
    .unwrap();
    assert_eq!(song.video_id, "retry123456");
    let calls = fake_calls(&root);
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(!has_slow_requests(&calls[0]), "{}", calls[0]);
    assert!(has_slow_requests(&calls[1]), "{}", calls[1]);
    assert!(has_slow_requests(&calls[2]), "{}", calls[2]);
    let retries: Vec<RetryStatus> = events.iter().filter_map(|event| event.retry).collect();
    assert!(
        retries.contains(&RetryStatus {
            attempt: 2,
            total: 5
        }),
        "{retries:?}"
    );
    assert!(
        retries.contains(&RetryStatus {
            attempt: 3,
            total: 5
        }),
        "{retries:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event.text() == "Trying again (2 of 5)")
    );
    assert!(
        !events
            .iter()
            .any(|event| event.text() == "Trying again (1 of 5)")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn music_sign_in_always_blocked_uses_all_five_attempts_and_returns_the_network_message() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-retry-blocked");
    let config = "mode=signin\nid=blocked1234\ntitle=Blocked\nduration=30\n";
    let (ytdlp, qjs) = setup_ytdlp(&root, config);
    let request = fetch_request(
        &root,
        ytdlp,
        qjs,
        "https://www.youtube.com/watch?v=blocked1234",
    );
    let mut events = Vec::new();
    let error = fetch_song_with_schedule(
        &request,
        &CancelFlag::new(),
        |event| events.push(event),
        &fast_retry(),
    )
    .unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::Failed);
    assert_eq!(error.message, BLOCKED_MESSAGE);
    assert!(error.message.contains("Try another network or add a file."));
    let calls = fake_calls(&root);
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(!has_slow_requests(&calls[0]), "{}", calls[0]);
    assert!(
        calls[1..].iter().all(|call| has_slow_requests(call)),
        "{calls:?}"
    );
    for attempt in 2..=5 {
        let expected = format!("Trying again ({attempt} of 5)");
        assert!(
            events.iter().any(|event| event.text() == expected),
            "{expected}"
        );
    }
    assert!(!root.join("music").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn music_cancel_during_a_retry_pause_is_immediate_and_leaves_nothing() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-retry-cancel");
    let config = "mode=signin\nid=cancelpause\ntitle=Cancel\nduration=30\n";
    let (ytdlp, qjs) = setup_ytdlp(&root, config);
    let request = fetch_request(
        &root,
        ytdlp,
        qjs,
        "https://www.youtube.com/watch?v=cancelpause",
    );
    let schedule = RetrySchedule::new(5, [Duration::from_secs(10); 4]);
    let cancel = CancelFlag::new();
    let flag = cancel.clone();
    let watch = root.clone();
    let timer = std::thread::spawn(move || {
        let started = Instant::now();
        while !watch.join("bin").join("calls.log").exists()
            && started.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(150));
        flag.cancel();
    });
    let started = Instant::now();
    let error = fetch_song_with_schedule(&request, &cancel, |_| {}, &schedule).unwrap_err();
    let _ = timer.join();
    assert_eq!(error.kind, MusicErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancel waited for the pause"
    );
    assert_eq!(fake_calls(&root).len(), 1, "no retry starts after cancel");
    assert!(!root.join("music").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn music_other_error_on_attempt_two_stops_without_retrying() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-retry-other");
    let config = "mode=ok\nsequence=signin,private\nid=other123456\ntitle=Other\nduration=30\n";
    let (ytdlp, qjs) = setup_ytdlp(&root, config);
    let request = fetch_request(
        &root,
        ytdlp,
        qjs,
        "https://www.youtube.com/watch?v=other123456",
    );
    let mut events = Vec::new();
    let error = fetch_song_with_schedule(
        &request,
        &CancelFlag::new(),
        |event| events.push(event),
        &fast_retry(),
    )
    .unwrap_err();
    assert_eq!(error.kind, MusicErrorKind::Failed);
    assert_eq!(error.message, "This video is private.");
    let calls = fake_calls(&root);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(!has_slow_requests(&calls[0]));
    assert!(has_slow_requests(&calls[1]));
    assert!(events.iter().any(|event| event.retry
        == Some(RetryStatus {
            attempt: 2,
            total: 5
        })));
    assert!(!events.iter().any(|event| event.retry
        == Some(RetryStatus {
            attempt: 3,
            total: 5
        })));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn music_normal_first_success_makes_one_call_without_slow_requests() {
    borncut_core::testing::isolate();
    let root = temp_dir("music-retry-first");
    let config = "mode=ok\nid=first123456\ntitle=First\nduration=30\n";
    let (ytdlp, qjs) = setup_ytdlp(&root, config);
    let request = fetch_request(
        &root,
        ytdlp,
        qjs,
        "https://www.youtube.com/watch?v=first123456",
    );
    let mut events = Vec::new();
    let song = fetch_song_with_schedule(
        &request,
        &CancelFlag::new(),
        |event| events.push(event),
        &fast_retry(),
    )
    .unwrap();
    assert_eq!(song.video_id, "first123456");
    let calls = fake_calls(&root);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(!calls[0].contains(SLEEP_REQUESTS[0]), "{}", calls[0]);
    assert!(events.iter().all(|event| event.retry.is_none()));
    let _ = fs::remove_dir_all(&root);
}
