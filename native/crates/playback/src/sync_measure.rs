//! Measurement-only harness for preview A/V sync. Dumps the game samples the audio mixer
//! produces for the project under `BORNCUT_SYNC_PROJECT` into `BORNCUT_SYNC_OUT/dumps` with a
//! manifest; scripts/measure_preview_sync.py builds the PTS-faithful reference and compares.
//! Not part of the app: compiled under cfg(test) and skipped unless the env vars are set.

use super::*;
use borncut_core::Project;
use crate::audio::Audio;
use crate::plan::SPF;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct Dumper {
    dir: PathBuf,
    manifest: BufWriter<File>,
    seq: usize,
}

impl Dumper {
    fn new(dir: &Path) -> Self {
        let dumps = dir.join("dumps");
        let _ = fs::remove_dir_all(&dumps);
        fs::create_dir_all(&dumps).unwrap();
        let manifest = BufWriter::new(File::create(dir.join("manifest.tsv")).unwrap());
        Self {
            dir: dumps,
            manifest,
            seq: 0,
        }
    }

    fn dump(&mut self, audio: &Audio, case: &str, clip: &Clip, frame_abs: i64, count: usize) {
        let samples = audio.mixed_samples(frame_abs, count);
        assert_eq!(samples.len(), count);
        self.seq += 1;
        let name = format!("{}-{:05}.f32", case, self.seq);
        let mut bytes = Vec::with_capacity(count * 8);
        for sample in &samples {
            bytes.extend_from_slice(&sample[0].to_le_bytes());
            bytes.extend_from_slice(&sample[1].to_le_bytes());
        }
        fs::write(self.dir.join(&name), bytes).unwrap();
        let rel = (frame_abs - clip.start) * SPF;
        writeln!(
            self.manifest,
            "{case}\t{}\t{}\t{}\t{rel}\t{count}\t{name}",
            clip.path.display(),
            clip.source_in,
            clip.frames,
        )
        .unwrap();
    }

    fn finish(&mut self) {
        let _ = self.manifest.flush();
    }
}

fn window_frames(clip: &Clip) -> i64 {
    clip.frames.min(21)
}

fn start_mid_end(clip: &Clip) -> Vec<i64> {
    let w = window_frames(clip);
    let mut offsets = vec![0];
    if clip.frames > w {
        offsets.push((clip.frames - w) / 2);
        offsets.push(clip.frames - w);
    }
    offsets.sort_unstable();
    offsets.dedup();
    offsets
}

/// Samples the start, middle and end windows of `clip`, advancing the ring in order.
fn measure_clip(audio: &Audio, d: &mut Dumper, case: &str, clip: &Clip) {
    let count = (window_frames(clip) * SPF) as usize;
    for offset in start_mid_end(clip) {
        let frame = clip.start + offset;
        audio.advance_to(frame);
        d.dump(audio, case, clip, frame, count);
    }
}

fn run_case(case: &str, project: &Project, plan0: Arc<Plan>, d: &mut Dumper) {
    let clips = &plan0.clips;
    match case {
        "in_order" => {
            let audio = Audio::new(true);
            audio.prepare(Arc::clone(&plan0), 0);
            for clip in clips {
                measure_clip(&audio, d, case, clip);
            }
        }
        "seek_each" => {
            let audio = Audio::new(true);
            for clip in clips {
                audio.prepare(Arc::clone(&plan0), clip.start);
                measure_clip(&audio, d, case, clip);
            }
        }
        "seek_mid" => {
            let audio = Audio::new(true);
            for clip in clips {
                let w = window_frames(clip);
                let offset = (clip.frames - w) / 2;
                let frame = clip.start + offset;
                audio.prepare(Arc::clone(&plan0), frame);
                d.dump(&audio, case, clip, frame, (w * SPF) as usize);
            }
        }
        "backward" => {
            let audio = Audio::new(true);
            for clip in clips.iter().rev() {
                audio.prepare(Arc::clone(&plan0), clip.start);
                measure_clip(&audio, d, case, clip);
            }
        }
        "same_forward" | "same_backward" => {
            let audio = Audio::new(true);
            let pairs: Vec<(usize, usize)> = clips
                .windows(2)
                .enumerate()
                .filter(|(_, pair)| pair[0].path == pair[1].path)
                .map(|(index, _)| (index, index + 1))
                .collect();
            for (a, b) in pairs {
                if case == "same_forward" {
                    audio.prepare(Arc::clone(&plan0), clips[a].start);
                    measure_clip(&audio, d, case, &clips[a]);
                    measure_clip(&audio, d, case, &clips[b]);
                } else {
                    let mut first = clips[b].clone();
                    first.start = 0;
                    let mut second = clips[a].clone();
                    second.start = clips[b].frames;
                    let plan = Arc::new(Plan {
                        clips: vec![first, second],
                        total: clips[b].frames + clips[a].frames,
                        song: None,
                        levels: plan0.levels,
                        limit_game: plan0.limit_game,
                    });
                    audio.prepare(Arc::clone(&plan), 0);
                    measure_clip(&audio, d, case, &plan.clips[0]);
                    measure_clip(&audio, d, case, &plan.clips[1]);
                }
            }
        }
        "eviction" => {
            let audio = Audio::new(true);
            let mut firsts: Vec<usize> = Vec::new();
            let mut seen: Vec<PathBuf> = Vec::new();
            for (index, clip) in clips.iter().enumerate() {
                if !seen.contains(&clip.path) {
                    seen.push(clip.path.clone());
                    firsts.push(index);
                }
                if firsts.len() == 6 {
                    break;
                }
            }
            let order = [0, 1, 2, 3, 4, 5, 0, 5, 2, 4, 1, 3, 0, 1, 2, 3, 4, 5];
            for slot in order {
                let clip = &clips[firsts[slot]];
                let count = (window_frames(clip) * SPF) as usize;
                audio.prepare(Arc::clone(&plan0), clip.start);
                d.dump(&audio, case, clip, clip.start, count);
            }
        }
        "pause_play" => {
            let audio = Audio::new(true);
            let clip = &clips[clips.len() / 2];
            audio.prepare(Arc::clone(&plan0), clip.start);
            let count = (window_frames(clip) * SPF) as usize;
            d.dump(&audio, case, clip, clip.start, count);
            // Pause: the presenter calls Audio::run(false); mixing and the ring stay untouched.
            audio.run(false);
            audio.advance_to(clip.start + (clip.frames - window_frames(clip)) / 2);
            d.dump(&audio, case, clip, clip.start + (clip.frames - window_frames(clip)) / 2, count);
            // Resume: Audio::run(true) changes only the clock's run flag.
            audio.run(false);
            let frame = clip.start + clip.frames - window_frames(clip);
            audio.advance_to(frame);
            d.dump(&audio, case, clip, frame, count);
        }
        "volume_live" => {
            let audio = Audio::new(true);
            let clip = &clips[clips.len() / 2];
            let w = window_frames(clip);
            let count = (w * SPF) as usize;
            let frame = clip.start;
            audio.prepare(Arc::clone(&plan0), frame);
            d.dump(&audio, case, clip, frame, count);
            let mid = clip.start + (clip.frames - w) / 2;
            audio.advance_to(mid);
            // Live level change: Engine::set_levels while playing -> Audio::set_levels, no restart.
            audio.set_levels(Levels {
                game: 0.5,
                music: 0.0,
            });
            d.dump(&audio, case, clip, mid, count);
            let end = clip.start + clip.frames - w;
            audio.advance_to(end);
            d.dump(&audio, case, clip, end, count);
        }
        "edit_trim" | "edit_reorder" | "edit_undo" | "edit_sync" => {
            let audio = Audio::new(true);
            let warm_start = clips[27].start;
            let frame = clips[30].start;
            let mut edited = project.clone();
            match case {
                "edit_trim" => {
                    let shot_id = edited.shots[31].id.clone();
                    let target = edited.shots[31].start + 0.3;
                    assert!(borncut_core::timeline_edit::trim_shot(
                        &mut edited,
                        &shot_id,
                        borncut_core::timeline_edit::TrimEdge::Start,
                        target,
                    ));
                    let plan = Arc::new(Plan::from_project(&edited));
                    // Played the original up to the edit, then reloaded at the playhead.
                    audio.prepare(Arc::clone(&plan0), warm_start);
                    audio.advance_to(frame);
                    audio.prepare(Arc::clone(&plan), frame);
                    measure_from(&audio, d, case, &plan, frame);
                }
                "edit_reorder" => {
                    let shot_id = edited.shots[35].id.clone();
                    assert!(borncut_core::timeline_edit::reorder_included_shot(
                        &mut edited, &shot_id, 30
                    ));
                    let plan = Arc::new(Plan::from_project(&edited));
                    audio.prepare(Arc::clone(&plan0), warm_start);
                    audio.advance_to(frame);
                    audio.prepare(Arc::clone(&plan), frame);
                    measure_from(&audio, d, case, &plan, frame);
                }
                "edit_undo" => {
                    // The edited project was played, then Undo restored the original and the
                    // engine reloaded it at the playhead.
                    let mut before = project.clone();
                    let shot_id = before.shots[31].id.clone();
                    let target = before.shots[31].start + 0.3;
                    assert!(borncut_core::timeline_edit::trim_shot(
                        &mut before,
                        &shot_id,
                        borncut_core::timeline_edit::TrimEdge::Start,
                        target,
                    ));
                    let edited_plan = Arc::new(Plan::from_project(&before));
                    audio.prepare(Arc::clone(&edited_plan), warm_start);
                    audio.advance_to(frame);
                    audio.prepare(Arc::clone(&plan0), frame);
                    measure_from(&audio, d, case, &plan0, frame);
                }
                "edit_sync" => {
                    let mut synced = project.clone();
                    let mut music = borncut_core::model::MusicRef {
                        path: PathBuf::from("sync-measure-song.wav"),
                        title: "song".into(),
                        duration: 240.0,
                        offset: 0.0,
                        end: None,
                        beat_markers: Vec::new(),
                        source_url: None,
                    };
                    // Any song makes sync_and_store run; the mix itself is measured without it.
                    music.beat_markers.clear();
                    synced.music = Some(music);
                    let beat_map = borncut_core::beats::BeatMap {
                        bpm: 120.0,
                        clarity: 1.0,
                        beats: (0..480).map(|i| i as f64 * 0.5).collect(),
                        accents: vec![1.0; 480],
                    };
                    let report = borncut_core::beat_sync::sync_and_store(
                        &mut synced,
                        beat_map,
                        Default::default(),
                        Vec::new(),
                    );
                    synced.music = None;
                    eprintln!("sync changed={} frames {} -> {}", report.changed, report.frames_before, report.frames_after);
                    let plan = Arc::new(Plan::from_project(&synced));
                    audio.prepare(Arc::clone(&plan0), warm_start);
                    audio.advance_to(frame);
                    audio.prepare(Arc::clone(&plan), frame);
                    measure_from(&audio, d, case, &plan, frame);
                }
                _ => unreachable!(),
            }
        }
        other => panic!("unknown sync measure case {other}"),
    }
}

/// Samples from `frame` (the playhead after a reload) through the next two clips.
fn measure_from(audio: &Audio, d: &mut Dumper, case: &str, plan: &Plan, frame: i64) {
    let Some(index) = plan.clip_at(frame) else {
        return;
    };
    let clip = &plan.clips[index];
    let remaining = clip.start + clip.frames - frame;
    let w = remaining.min(21);
    d.dump(audio, case, clip, frame, (w * SPF) as usize);
    for next in plan.clips.iter().skip(index + 1).take(2) {
        audio.advance_to(next.start);
        measure_clip(audio, d, case, next);
    }
}

#[test]
fn sync_measure_dump() {
    let Ok(project_path) = std::env::var("BORNCUT_SYNC_PROJECT") else {
        return;
    };
    let out = PathBuf::from(std::env::var("BORNCUT_SYNC_OUT").expect("BORNCUT_SYNC_OUT"));
    fs::create_dir_all(&out).unwrap();
    let project = Project::load(Path::new(&project_path)).expect("project");
    let plan = Arc::new(Plan::from_project(&project));
    eprintln!(
        "plan clips={} total={} frames ({:.3}s) levels={:?} song={}",
        plan.clips.len(),
        plan.total,
        plan.total as f64 / FPS as f64,
        plan.levels,
        plan.song.is_some()
    );
    let cases: Vec<String> = std::env::var("BORNCUT_SYNC_CASES")
        .unwrap_or_else(|_| {
            "in_order,seek_each,seek_mid,backward,same_forward,same_backward,eviction,pause_play,volume_live,edit_trim,edit_reorder,edit_undo,edit_sync"
                .into()
        })
        .split(',')
        .map(|case| case.trim().to_string())
        .filter(|case| !case.is_empty())
        .collect();
    let mut dumper = Dumper::new(&out);
    for case in &cases {
        let started = Instant::now();
        run_case(case, &project, Arc::clone(&plan), &mut dumper);
        eprintln!("case {case}: {:.2}s", started.elapsed().as_secs_f64());
    }
    dumper.finish();
}

fn gray_160x90(capture: &Capture) -> Vec<u8> {
    let (w, h) = (capture.width as usize, capture.height as usize);
    let (ow, oh) = (160usize, 90usize);
    let mut out = vec![0u8; ow * oh];
    for oy in 0..oh {
        let y0 = oy * h / oh;
        let y1 = ((oy + 1) * h / oh).max(y0 + 1).min(h);
        for ox in 0..ow {
            let x0 = ox * w / ow;
            let x1 = ((ox + 1) * w / ow).max(x0 + 1).min(w);
            let (mut sum, mut count) = (0.0f64, 0u32);
            for y in y0..y1 {
                for x in x0..x1 {
                    let at = (y * w + x) * 4;
                    let b = capture.bgra[at] as f64;
                    let g = capture.bgra[at + 1] as f64;
                    let r = capture.bgra[at + 2] as f64;
                    sum += 0.114 * b + 0.587 * g + 0.299 * r;
                    count += 1;
                }
            }
            out[oy * ow + ox] = (sum / count as f64).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Measurement only: captures the engine picture (silent, no window shown) for sampled timeline
/// frames and dumps 160x90 luma frames; scripts/measure_preview_picture.py compares them with
/// the source frame the export shows at the same source slot.
#[test]
fn picture_measure_dump() {
    let Ok(project_path) = std::env::var("BORNCUT_PICTURE_PROJECT") else {
        return;
    };
    let out = PathBuf::from(std::env::var("BORNCUT_PICTURE_OUT").expect("BORNCUT_PICTURE_OUT"));
    fs::create_dir_all(&out).unwrap();
    let project = Project::load(Path::new(&project_path)).expect("project");
    let plan = Arc::new(Plan::from_project(&project));
    let mut frames: Vec<(i64, usize, i64)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (index, clip) in plan.clips.iter().enumerate() {
        let name = clip.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let all = name.contains("03.43.48.13");
        let mut offsets = vec![0, clip.frames / 2, clip.frames - 1];
        if all {
            offsets = (0..clip.frames).collect();
        }
        for k in offsets {
            let frame = clip.start + k;
            if seen.insert(frame) {
                frames.push((frame, index, k));
            }
        }
    }
    frames.sort_by_key(|(frame, _, _)| *frame);
    eprintln!("picture frames to capture: {}", frames.len());
    let engine = Engine::new(Options {
        software: false,
        silent: true,
    })
    .unwrap();
    engine.load((*plan).clone(), frames[0].0);
    let mut manifest = BufWriter::new(File::create(out.join("picture.tsv")).unwrap());
    let mut written = 0usize;
    let mut size = (0u32, 0u32);
    for (frame, index, k) in frames {
        engine.seek(frame);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = engine.status();
            if status.frame == frame && status.shown {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "frame {frame} not shown: {status:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
        let Some(capture) = engine.capture() else {
            panic!("no capture for frame {frame}");
        };
        size = (capture.width, capture.height);
        let scan = gray_160x90(&capture);
        let name = format!("f{frame:06}.gray");
        fs::write(out.join(&name), &scan).unwrap();
        let clip = &plan.clips[index];
        let source_slot = clip.source_in + k;
        writeln!(
            manifest,
            "{frame}\t{k}\t{}\t{source_slot}\t{}\t{}\t{}\t{name}",
            clip.path.display(),
            clip.frames,
            capture.width,
            capture.height
        )
        .unwrap();
        written += 1;
        if written % 100 == 0 {
            eprintln!("captured {written}");
        }
    }
    manifest.flush().unwrap();
    eprintln!("captured {written} frames at {}x{}", size.0, size.1);
}

/// Measurement only: plays the project on the real output device at volume 0 and records the
/// presented frames and every `GetPosition` result for the clock analysis.
#[test]
fn clock_measure_run() {
    let Ok(scenario) = std::env::var("BORNCUT_CLOCK_SCENARIO") else {
        return;
    };
    let out = PathBuf::from(std::env::var("BORNCUT_CLOCK_OUT").expect("BORNCUT_CLOCK_OUT"));
    fs::create_dir_all(&out).unwrap();
    let project_path = std::env::var("BORNCUT_CLOCK_PROJECT").expect("BORNCUT_CLOCK_PROJECT");
    let project = Project::load(Path::new(&project_path)).expect("project");
    let plan = Arc::new(Plan::from_project(&project));
    let start_frame = 0i64;
    let seconds = match scenario.as_str() {
        "underrun" => 10.0,
        "device_change" => 12.0,
        _ => 12.0,
    };
    unsafe {
        match scenario.as_str() {
            "slow_read" => {
                std::env::set_var("BORNCUT_CLOCK_SLOW_MS", "25");
            }
            "underrun" => {
                std::env::set_var("BORNCUT_CLOCK_STALL_FRAME", "180");
                std::env::set_var("BORNCUT_CLOCK_STALL_MS", "800");
            }
            "device_change" => {
                std::env::set_var("BORNCUT_CLOCK_DEVICE_CHANGE_SECS", "4");
            }
            _ => {}
        }
    }
    let engine = Engine::new(Options {
        software: false,
        silent: false,
    })
    .unwrap();
    engine.set_volume(0.0);
    engine.load((*plan).clone(), start_frame);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(engine.status().shown && engine.status().frame == start_frame) {
        assert!(Instant::now() < deadline, "first frame not shown: {:?}", engine.status());
        thread::sleep(Duration::from_millis(5));
    }
    let _ = engine.take_stats();
    let _ = crate::audio::take_clock_samples();
    let stop = Arc::new(AtomicBool::new(false));
    let mut loaders = Vec::new();
    if scenario == "cpu_load" {
        let count = thread::available_parallelism().map_or(8, |n| n.get());
        for _ in 0..count {
            let stop = Arc::clone(&stop);
            loaders.push(thread::spawn(move || {
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    std::hint::black_box(x);
                }
            }));
        }
        thread::sleep(Duration::from_millis(200));
    }
    let t0 = Instant::now();
    engine.play();
    thread::sleep(Duration::from_secs_f64(seconds));
    let status = engine.status();
    let stats = engine.take_stats();
    let clocks = crate::audio::take_clock_samples();
    let micros = |at: Instant| at.saturating_duration_since(t0).as_micros() as i64;
    let mut clock_file = BufWriter::new(File::create(out.join("clocks.tsv")).unwrap());
    writeln!(clock_file, "at_us\tsample\tposition\tqpc_age_us\tquery_us\trunning").unwrap();
    for c in &clocks {
        writeln!(
            clock_file,
            "{}\t{}\t{}\t{:.1}\t{}\t{}",
            micros(c.at),
            c.sample,
            c.position,
            c.qpc_age_us,
            c.at.saturating_duration_since(c.query_started).as_micros(),
            c.running as u8
        )
        .unwrap();
    }
    let mut present_file = BufWriter::new(File::create(out.join("presents.tsv")).unwrap());
    writeln!(present_file, "at_us\tframe\taudio_seconds\tlate").unwrap();
    for p in &stats {
        writeln!(
            present_file,
            "{}\t{}\t{:.6}\t{}",
            micros(p.at),
            p.frame,
            p.audio,
            p.late as u8
        )
        .unwrap();
    }
    drop(clock_file);
    drop(present_file);
    fs::write(
        out.join("info.txt"),
        format!(
            "scenario={scenario}\nseconds={seconds}\nfinal_status={status:?}\nclocks={}\npresents={}\ndevice={}\n",
            clocks.len(),
            stats.len(),
            crate::audio::device_latency_report(),
        ),
    )
    .unwrap();
    stop.store(true, Ordering::Relaxed);
    for loader in loaders {
        let _ = loader.join();
    }
    engine.pause();
    drop(engine);
    eprintln!(
        "clock scenario {scenario}: clocks={} presents={} underruns={} ended={} error={:?}",
        clocks.len(),
        stats.len(),
        status.underruns,
        status.ended,
        status.error
    );
}
