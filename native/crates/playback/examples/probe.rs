//! Measures the playback engine on a real project. Levels are zeroed unless `PROBE_LEVELS` is set,
//! so nothing is audible by default.
//! Usage: probe <project.json> [steady-seconds] [capture-frame out.bgra]
//!
//! Drop metric: over the steady run, a drop is a 60 fps slot of wall-clock time (counted from the
//! first moving picture) for which no new frame was on screen. Stalls therefore count. Timeline
//! skips (frames the playhead passed without showing) are reported separately.

use std::collections::BTreeSet;
use std::thread;
use std::time::{Duration, Instant};

use borncut_core::Project;
use borncut_playback::{Engine, Levels, Options, Plan, Presented, Status};

fn wait(engine: &Engine, limit: u64, done: impl Fn(&Status) -> bool) -> Status {
    let started = Instant::now();
    loop {
        let status = engine.status();
        if done(&status) || started.elapsed() > Duration::from_secs(limit) {
            return status;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn ms(value: Option<Duration>) -> String {
    value.map_or("none".into(), |d| format!("{}", d.as_millis()))
}

fn at(values: &[f64], q: f64) -> f64 {
    values
        .get(((values.len() as f64 * q) as usize).min(values.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let project = Project::load(std::path::Path::new(&args[1])).expect("project");
    let mut plan = Plan::from_project(&project);
    if std::env::var_os("PROBE_LEVELS").is_none() {
        plan.levels = Levels {
            game: 0.0,
            music: 0.0,
        };
    }
    let steady: f64 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(60.0);
    println!("clips {} frames {}", plan.clips.len(), plan.total);
    let options = Options {
        software: std::env::var_os("BORNCUT_SOFTWARE_DECODE").is_some(),
        silent: std::env::var_os("PROBE_SILENT").is_some(),
    };

    if std::env::var_os("PROBE_IDLE").is_some() {
        idle(&plan, options);
        return;
    }

    let cold = Instant::now();
    let engine = Engine::new(options).expect("engine");
    engine.resize(854.0, 480.0, 1.0, 1.0);
    engine.load(plan.clone(), 0);
    engine.play();
    let status = wait(&engine, 10, |s| s.start_latency.is_some());
    println!(
        "cold_start_ms {} (incl engine {}) error {:?}",
        ms(status.start_latency),
        cold.elapsed().as_millis(),
        status.error
    );
    engine.pause();

    if std::env::var_os("PROBE_SKIP_SEEKS").is_none() {
        for (name, frame) in [
            ("start", 0),
            ("middle", plan.total / 2),
            ("end", plan.total - 120),
        ] {
            engine.seek(frame);
            thread::sleep(Duration::from_millis(700));
            engine.play();
            let status = wait(&engine, 10, |s| s.start_latency.is_some());
            println!("settled_play_{name}_ms {}", ms(status.start_latency));
            engine.pause();
            // Play straight after a jump, without settling.
            engine.seek((frame + 37).min(plan.total - 90));
            engine.play();
            let status = wait(&engine, 10, |s| s.start_latency.is_some());
            println!("jump_play_{name}_ms {}", ms(status.start_latency));
            engine.pause();
        }

        let mut seeks = Vec::new();
        for i in 0..40i64 {
            let frame = (i * 7919 + 13) % plan.total;
            let before = engine.status().presented;
            let started = Instant::now();
            engine.seek(frame);
            let status = wait(&engine, 5, |s| {
                s.presented > before && s.frame == frame && s.shown && s.seek_latency.is_some()
            });
            assert!(
                status.presented > before
                    && status.frame == frame
                    && status.shown
                    && status.seek_latency.is_some(),
                "seek to frame {frame} timed out: {status:?}"
            );
            seeks.push(started.elapsed().as_millis());
            thread::sleep(Duration::from_millis(30));
        }
        seeks.sort();
        println!(
            "exact_seek_wall_ms median {:.1} p95 {} max {} n={}",
            (seeks[19] + seeks[20]) as f64 / 2.0,
            seeks[37],
            seeks[39],
            seeks.len(),
        );
        // Edge drag: one frame at a time, both directions.
        let mut steps = Vec::new();
        engine.seek(plan.total / 3);
        thread::sleep(Duration::from_millis(300));
        for i in 0..60i64 {
            let frame = plan.total / 3 + if i < 30 { i * 2 } else { 60 - (i - 30) * 3 };
            let started = Instant::now();
            engine.seek(frame);
            wait(&engine, 5, |s| s.shown);
            steps.push(started.elapsed().as_millis());
        }
        steps.sort();
        println!(
            "scrub_step_ms median {} p95 {} max {}",
            steps[30], steps[57], steps[59]
        );

        // Edit (trim the first clip by 15 frames), then Play.
        let mut edited = plan.clone();
        if edited.clips[0].frames > 30 {
            edited.clips[0].source_in += 15;
            edited.clips[0].frames -= 15;
            for clip in &mut edited.clips[1..] {
                clip.start -= 15;
            }
            edited.total -= 15;
        }
        engine.seek(0);
        thread::sleep(Duration::from_millis(500));
        let started = Instant::now();
        engine.load(edited.clone(), 0);
        engine.play();
        let status = wait(&engine, 10, |s| s.start_latency.is_some());
        println!(
            "trim_then_play_ms {} (wall {})",
            ms(status.start_latency),
            started.elapsed().as_millis()
        );
        engine.pause();
        edited.clips.rotate_left(1);
        let mut at_frame = 0;
        for clip in &mut edited.clips {
            clip.start = at_frame;
            at_frame += clip.frames;
        }
        engine.load(edited, 0);
        engine.play();
        let status = wait(&engine, 10, |s| s.start_latency.is_some());
        println!("reorder_then_play_ms {}", ms(status.start_latency));
        engine.pause();
    }

    // Steady playback.
    engine.load(plan.clone(), 0);
    thread::sleep(Duration::from_millis(700));
    engine.take_stats();
    let underruns = engine.status().underruns;
    engine.play();
    let started = Instant::now();
    while started.elapsed().as_secs_f64() < steady && !engine.status().ended {
        thread::sleep(Duration::from_millis(100));
    }
    let end = Instant::now();
    let status = engine.status();
    engine.pause();
    let stats = engine.take_stats();
    report_steady(&plan, &stats, end, steady, &status, underruns);

    if let (Some(frame), Some(out)) = (args.get(3), args.get(4)) {
        let frame: i64 = frame.parse().expect("frame");
        engine.load(plan.clone(), frame);
        engine.seek(frame);
        wait(&engine, 5, |s| s.shown);
        let picture = engine.capture().expect("capture");
        std::fs::write(out, &picture.bgra).expect("write");
        let index = plan.clip_at(frame).expect("clip");
        let clip = &plan.clips[index];
        println!(
            "capture {}x{} source_frame {} of {}",
            picture.width,
            picture.height,
            clip.source_in + frame - clip.start,
            clip.path.display()
        );
    }
}

/// Idle behaviour: memory while playing and paused, the first Play and the first scrub after a
/// pause, and repeated play/pause cycles. `PROBE_IDLE` is the pause in seconds. Prints `mark`
/// lines, after which an outside sampler reads the process.
fn idle(plan: &Plan, options: Options) {
    let pause = Duration::from_secs(
        std::env::var("PROBE_IDLE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(12),
    );
    let mark = |name: &str| {
        println!("mark {name}");
        thread::sleep(Duration::from_millis(1500));
    };
    let play = |engine: &Engine| {
        let started = Instant::now();
        engine.play();
        wait(engine, 10, |s| s.start_latency.is_some());
        started.elapsed().as_secs_f64() * 1000.0
    };
    let seek = |engine: &Engine, frame: i64| {
        let started = Instant::now();
        engine.seek(frame);
        wait(engine, 5, |s| s.frame == frame && s.shown);
        started.elapsed().as_secs_f64() * 1000.0
    };
    let report = |name: &str, mut values: Vec<f64>| {
        let all: Vec<String> = values.iter().map(|v| format!("{v:.0}")).collect();
        println!("{name}_all {}", all.join(" "));
        values.sort_by(f64::total_cmp);
        println!(
            "{name} median {:.0} p95 {:.0} max {:.0} n {}",
            at(&values, 0.5),
            at(&values, 0.95),
            at(&values, 1.0),
            values.len()
        );
    };

    // Longest time between two pictures in the first two seconds of the Play just started.
    let gap = |engine: &Engine| {
        thread::sleep(Duration::from_millis(2000));
        let stats = engine.take_stats();
        let moving: Vec<_> = stats
            .iter()
            .skip_while(|p| p.frame == stats[0].frame)
            .collect();
        moving
            .windows(2)
            .map(|pair| (pair[1].at - pair[0].at).as_secs_f64() * 1000.0)
            .fold(0.0, f64::max)
    };
    let engine = Engine::new(options).expect("engine");
    engine.resize(854.0, 480.0, 1.0, 1.0);
    engine.load(plan.clone(), 0);
    play(&engine);
    // Long enough to cross several cuts, so every decoder has two sources open.
    thread::sleep(Duration::from_secs(20));
    mark("playing");
    engine.pause();
    thread::sleep(Duration::from_secs(1));
    mark("paused1s");
    thread::sleep(Duration::from_secs(29));
    mark("paused30s");

    let (mut warm, mut cold, mut scrub, mut after_warm) = (vec![], vec![], vec![], vec![]);
    let (mut warm_gap, mut cold_gap) = (vec![], vec![]);
    for i in 0..20i64 {
        // Warm: Play again shortly after a pause.
        thread::sleep(Duration::from_millis(600));
        engine.pause();
        thread::sleep(Duration::from_millis(600));
        engine.take_stats();
        warm.push(play(&engine));
        warm_gap.push(gap(&engine));
        engine.pause();
        // Cold: Play after the idle pause.
        thread::sleep(pause);
        engine.take_stats();
        cold.push(play(&engine));
        cold_gap.push(gap(&engine));
        engine.pause();
        if i < 10 {
            thread::sleep(pause);
            scrub.push(seek(&engine, (i * 7919 + 13) % (plan.total - 600)));
            after_warm.push(seek(&engine, (i * 7919 + 43) % (plan.total - 600)));
        }
    }
    report("play_warm_ms", warm);
    report("play_after_idle_ms", cold);
    report("gap_after_warm_play_ms", warm_gap);
    report("gap_after_idle_play_ms", cold_gap);
    report("first_scrub_after_idle_ms", scrub);
    report("next_scrub_ms", after_warm);

    seek(&engine, 0);
    mark("cycles_start");
    let underruns = engine.status().underruns;
    for round in 1..=3 {
        for _ in 0..50 {
            play(&engine);
            thread::sleep(Duration::from_millis(300));
            engine.pause();
            thread::sleep(Duration::from_millis(100));
        }
        thread::sleep(Duration::from_secs(2));
        mark(&format!("cycles{round}_end"));
        thread::sleep(pause);
        mark(&format!("cycles{round}_end_idle"));
        seek(&engine, 0);
    }
    let status = engine.status();
    println!(
        "cycles underruns {} error {:?}",
        status.underruns - underruns,
        status.error
    );
}

fn report_steady(
    plan: &Plan,
    stats: &[Presented],
    end: Instant,
    steady: f64,
    status: &Status,
    underruns: u64,
) {
    let first = stats.iter().position(|p| p.frame > 0).unwrap_or(0);
    let moving = &stats[first..];
    let Some(head) = moving.first() else {
        println!("steady: no moving frames");
        return;
    };
    let last = moving.last().map_or(0, |p| p.frame);
    let shown: BTreeSet<i64> = moving.iter().filter(|p| !p.late).map(|p| p.frame).collect();
    // Expected: one 60 fps slot per 1/60 s of wall time since the first moving picture.
    let expected = ((end - head.at).as_secs_f64() * 60.0).floor() as i64 + 1;
    let distinct = shown.len() as i64;
    let drops = (expected - distinct).max(0);
    let timeline_skips = (last - head.frame + 1 - distinct).max(0);
    let late = moving.iter().filter(|p| p.late).count();
    println!(
        "steady seconds {:.1} expected_slots {expected} distinct_frames {distinct} drops {drops} ({:.3}%) timeline_skips {timeline_skips} late {late} last_frame {last} presents {} underruns {} error {:?}",
        steady,
        drops as f64 * 100.0 / expected.max(1) as f64,
        moving.len(),
        status.underruns - underruns,
        status.error,
    );

    let cuts: Vec<i64> = plan.clips.iter().map(|c| c.start).collect();
    let mut intervals = Vec::new();
    let mut cut_intervals = Vec::new();
    let mut offsets = Vec::new();
    let mut gaps: Vec<(f64, i64, i64)> = Vec::new();
    for pair in moving.windows(2) {
        let gap = (pair[1].at - pair[0].at).as_secs_f64() * 1000.0;
        intervals.push(gap);
        if gap > 50.0 {
            gaps.push((gap, pair[0].frame, pair[1].frame));
        }
        if cuts
            .iter()
            .any(|&c| c > pair[0].frame && c <= pair[1].frame + 1)
        {
            cut_intervals.push(gap);
        }
        if !pair[1].late {
            offsets.push((pair[1].frame as f64 / 60.0 - pair[1].audio) * 1000.0);
        }
    }
    intervals.sort_by(f64::total_cmp);
    cut_intervals.sort_by(f64::total_cmp);
    offsets.sort_by(f64::total_cmp);
    gaps.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (gap, from, to) in gaps.iter().take(6) {
        let clip = plan.clip_at(*to).map_or(-1, |i| i as i64);
        println!("stall_ms {gap:.0} frame {from} -> {to} clip {clip}");
    }
    let frozen: f64 = gaps.iter().map(|g| g.0).sum();
    println!("gaps_over_50ms {} total_ms {frozen:.0}", gaps.len());
    println!(
        "interval_ms median {:.1} p99 {:.1} max {:.1} over34 {}",
        at(&intervals, 0.5),
        at(&intervals, 0.99),
        at(&intervals, 1.0),
        intervals.iter().filter(|v| **v > 34.0).count()
    );
    println!(
        "cuts {} cut_interval_ms median {:.1} max {:.1} over34 {}",
        cut_intervals.len(),
        at(&cut_intervals, 0.5),
        at(&cut_intervals, 1.0),
        cut_intervals.iter().filter(|v| **v > 34.0).count()
    );
    println!(
        "video_minus_audio_ms min {:.1} median {:.1} max {:.1}",
        at(&offsets, 0.0),
        at(&offsets, 0.5),
        at(&offsets, 1.0)
    );
}
