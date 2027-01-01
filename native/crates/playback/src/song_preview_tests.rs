use super::*;
use crate::plan::RATE;
use borncut_core::model::{GameId, GameSource, MediaFile, MusicRef, Project, Shot, ShotKind};
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn paused_seek_does_not_start_following_clip_until_play() {
    let present = create_present_gpu().unwrap();
    let gpu = Gpu {
        present: Some(present.device.clone()),
        ..create_gpu(true).unwrap()
    };
    let (commands, inbox) = mpsc::channel();
    let mut presenter = Presenter::new(
        gpu,
        Surface::new(present).unwrap(),
        Arc::new(Shared::default()),
        inbox,
        commands,
        Options {
            silent: true,
            software: true,
        },
    );
    presenter.load(
        Arc::new(Plan {
            limit_game: false,
            clips: [0, 120]
                .into_iter()
                .map(|start| Clip {
                    audio: Default::default(),
                    path: format!("seek-test-{start}.mp4").into(),
                    start,
                    frames: 120,
                    source_in: 0,
                    has_audio: false,
                })
                .collect(),
            total: 240,
            song: None,
            levels: Levels {
                game: 0.0,
                music: 0.0,
            },
        }),
        0,
    );

    presenter.seek(60);
    assert!(presenter.assign().is_some());
    assert_eq!(
        presenter
            .decoders
            .iter()
            .filter(|d| d.job.is_some())
            .count(),
        1
    );

    presenter.play();
    assert!(presenter.assign().is_some());
    assert_eq!(
        presenter
            .decoders
            .iter()
            .filter(|d| d.job.is_some())
            .count(),
        2
    );

    // Reordering can promote a prefetched clip to current and consume its opening frames.
    // Once demoted again, it must be restarted before the cut needs frame zero.
    let second = presenter.plan.clips[1].clone();
    let slot = presenter
        .decoders
        .iter()
        .position(|decoder| {
            decoder
                .job
                .as_ref()
                .is_some_and(|(clip, _)| clip == &second)
        })
        .unwrap();
    presenter.decoders[slot].at = 1;
    assert!(!presenter.serves(slot, false, &second, 0));
}

fn tone(dir: &Path, hz: u32) -> MusicRef {
    let path = dir.join(format!("{hz}.wav"));
    let bytes = (RATE as u32) * 4;
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend((RATE as u32).to_le_bytes());
    wav.extend((RATE as u32 * 4).to_le_bytes());
    wav.extend(4u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(bytes.to_le_bytes());
    for i in 0..RATE {
        let phase = std::f64::consts::TAU * f64::from(hz) * i as f64 / RATE as f64;
        let value = (phase.sin() * 8192.0) as i16;
        wav.extend(value.to_le_bytes());
        wav.extend(value.to_le_bytes());
    }
    fs::write(&path, wav).unwrap();
    MusicRef {
        path,
        title: hz.to_string(),
        duration: 1.0,
        offset: 0.0,
        source_url: None,
        end: None,
        beat_markers: Vec::new(),
    }
}

fn assert_tone(samples: &[[f32; 2]], hz: u32, level: f32) {
    let cycles = samples
        .windows(2)
        .filter(|pair| pair[0][0] <= 0.0 && pair[1][0] > 0.0)
        .count();
    let expected = samples.len() as f64 * f64::from(hz) / RATE as f64;
    assert!(
        (cycles as f64 - expected).abs() <= 1.0,
        "expected {hz} Hz, saw {cycles} cycles"
    );
    let peak = samples
        .iter()
        .map(|sample| sample[0].abs())
        .fold(0.0, f32::max);
    let expected_peak = 0.25 * level;
    assert!(
        (peak - expected_peak).abs() < 0.01,
        "expected a {expected_peak} peak, saw {peak}"
    );
}

fn assert_silence(samples: &[[f32; 2]]) {
    assert!(samples.iter().all(|sample| *sample == [0.0; 2]));
}

#[test]
fn song_preview_mixes_project_edits_without_an_audio_device() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../test-output/song-preview")
        .join(std::process::id().to_string());
    fs::create_dir_all(&dir).unwrap();
    let first = tone(&dir, 440);
    let second = tone(&dir, 880);
    let mut project = Project::default();
    project.files.push(MediaFile {
        id: "game".into(),
        path: first.path.clone(), // A real, audible game reader; the mix must mute it.
        name: "game.wav".into(),
        duration: 2.0,
        size: 0,
        width: 1920,
        height: 1080,
        fps: 60.0,
        has_audio: true,
        game: GameId::Apex,
        game_source: GameSource::Filename,
        analyzed_by: None,
    });
    project.shots.push(Shot {
        id: "shot".into(),
        source: "game".into(),
        start: 0.0,
        end: 2.0,
        detected_in: 0.0,
        detected_out: 2.0,
        kind: ShotKind::KnockedDown,
        reason: String::new(),
        score: 1.0,
        enabled: true,
        detected_enabled: Some(true),
        manual: false,
        profile: None,
        timing: None,
        starred: false,
        pick_unticked: false,
        bar_sync_range: None,
        audio: Default::default(),
    });
    project.export.game_muted = true;
    project.export.music_level = 80;
    let present = create_present_gpu().unwrap();
    let gpu = Gpu {
        present: Some(present.device.clone()),
        ..create_gpu(true).unwrap()
    };
    let (commands, inbox) = mpsc::channel();
    let mut presenter = Presenter::new(
        gpu,
        Surface::new(present).unwrap(),
        Arc::new(Shared::default()),
        inbox,
        commands,
        Options {
            silent: true,
            software: true,
        },
    );

    let load = |presenter: &mut Presenter, project: &Project, frame| {
        presenter.load(Arc::new(Plan::from_project(project)), frame);
    };
    let samples = |presenter: &Presenter, frame| presenter.audio.mixed_samples(frame, 4800);
    project.music = Some(first.clone());
    load(&mut presenter, &project, 0);
    presenter.play();
    assert!(presenter.playing);
    assert_tone(&samples(&presenter, 0), 440, 0.8);
    let first_epoch = presenter.audio.clock().epoch;
    load(&mut presenter, &project, 0);
    assert_eq!(
        presenter.audio.clock().epoch,
        first_epoch,
        "an identical load reset audio"
    );
    // Exercise the running presenter state with a stationary, device-free audio buffer.
    presenter.running = true;
    presenter.drawn = Some(0);
    for percent in [70, 60, 50] {
        project.export.music_level = percent;
        presenter.set_levels(Levels::from_project(&project), false);
        assert_eq!(presenter.audio.clock().epoch, first_epoch);
        assert_eq!(presenter.frame, 0);
        assert_eq!(presenter.drawn, Some(0));
        assert!(presenter.playing && presenter.running);
        assert_tone(&samples(&presenter, 0), 440, f32::from(percent) / 100.0);
    }
    presenter.pause();
    let paused_epoch = presenter.audio.clock().epoch;
    assert_ne!(
        paused_epoch, first_epoch,
        "pause must discard old-gain samples"
    );
    assert_tone(&samples(&presenter, 0), 440, 0.5);
    presenter.play();
    assert!(presenter.playing);
    assert_eq!(presenter.audio.clock().epoch, paused_epoch);
    presenter.pause();

    project.export.music_level = 80;
    presenter.set_levels(Levels::from_project(&project), false);
    assert_ne!(presenter.audio.clock().epoch, paused_epoch);
    assert_tone(&samples(&presenter, 0), 440, 0.8);

    project.music = None;
    load(&mut presenter, &project, 0);
    assert_silence(&samples(&presenter, 0));
    project.music = Some(first);
    load(&mut presenter, &project, 0);
    assert_tone(&samples(&presenter, 0), 440, 0.8);
    project.music = Some(second.clone());
    load(&mut presenter, &project, 0);
    assert_tone(&samples(&presenter, 0), 880, 0.8);
    project.music = None;
    load(&mut presenter, &project, 0);
    assert_silence(&samples(&presenter, 0));
    project.music = Some(second);
    load(&mut presenter, &project, 0);
    assert_tone(&samples(&presenter, 0), 880, 0.8);

    presenter.seek(500);
    assert_silence(&presenter.audio.mixed_samples(119, 800));
    presenter.seek(0);
    assert_tone(&samples(&presenter, 0), 880, 0.8);

    presenter.play();
    let before_mute = presenter.audio.clock().epoch;
    project.export.music_muted = true;
    presenter.set_levels(Levels::from_project(&project), true);
    assert!(presenter.playing);
    assert_ne!(presenter.audio.clock().epoch, before_mute);
    assert_silence(&samples(&presenter, 0));
    let muted_epoch = presenter.audio.clock().epoch;
    project.export.music_muted = false;
    presenter.set_levels(Levels::from_project(&project), true);
    assert_ne!(
        presenter.audio.clock().epoch,
        muted_epoch,
        "unmuting must discard samples already mixed into the output buffer"
    );
    assert!(presenter.playing);
    assert_tone(&samples(&presenter, 0), 880, 0.8);

    presenter.pause();
    project.export.music_level = 50;
    presenter.set_levels(Levels::from_project(&project), false);
    assert_tone(&samples(&presenter, 0), 880, 0.5);
    project.export.music_level = 80;

    let path = dir.join("preview.json");
    project.save(&path).unwrap();
    let reopened = Project::load(&path).unwrap();
    assert_eq!(reopened.export.music_level, 80);
    load(&mut presenter, &reopened, 0);
    assert_tone(&samples(&presenter, 0), 880, 0.8);

    project.music = None;
    project.export.game_muted = false;
    project.export.game_level = 80;
    let template = project.shots[0].clone();
    project.shots = [100, 50, 150, 100].into_iter().enumerate().map(|(index, level)| {
        let mut shot = template.clone();
        shot.id = format!("gain-{index}");
        shot.end = 0.2;
        shot.audio.level = level;
        shot.audio.muted = index == 3;
        shot
    }).collect();
    let mut measured = Vec::new();
    for i in 0..4 {
        let frame = i * 12 + 3;
        let audio = crate::audio::Audio::new(true);
        audio.prepare(Arc::new(Plan::from_project(&project)), frame);
        let samples = audio.mixed_samples(frame, 4800);
        let rms = (samples.iter().map(|value| value[0] * value[0]).sum::<f32>()
            / samples.len() as f32).sqrt();
        measured.push(rms);
    }
    assert!(measured[0] > 0.02, "{measured:?}");
    for (&value, ratio) in measured.iter().zip([1.0, 0.5, 1.5, 0.0]) {
        assert!((value / measured[0] - ratio).abs() < 0.01, "{measured:?}");
    }
}
