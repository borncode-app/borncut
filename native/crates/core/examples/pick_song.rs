//! Measures "Pick best" with a song: `pick_song <ffmpeg> <song> <project.json> [offset]`.
//! The project's beat markers are kept, as the app keeps them.

use std::path::Path;
use std::time::Instant;

use borncut_core::beat_sync::{bar_grid, sync_to_bars};
use borncut_core::pick::{apply_plan, plan_song};
use borncut_core::{CancelFlag, MediaCache, MusicRef, Project, beats};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (ffmpeg, song) = (Path::new(&args[0]), Path::new(&args[1]));
    let text = std::fs::read_to_string(&args[2]).expect("project");
    let mut project: Project = serde_json::from_str(&text).expect("project json");
    let markers = project.music.take().map(|m| m.beat_markers).unwrap_or_default();
    project.music = Some(MusicRef {
        path: song.to_path_buf(),
        title: "song".into(),
        duration: borncut_core::probe_audio_duration(ffmpeg, song).expect("duration"),
        offset: args.get(3).map_or(0.0, |o| o.parse().expect("offset")),
        end: None,
        beat_markers: markers,
        source_url: None,
    });
    let map = beats::song_beats(ffmpeg, song, &CancelFlag::new()).expect("beats");
    let started = Instant::now();
    let plan = plan_song(&project, &map).expect("plan");
    let planning = started.elapsed();
    apply_plan(&mut project, &plan);
    let grid = bar_grid(&project, &map);
    let last = grid.strong.last().copied().unwrap_or(grid.song_end);
    let seconds = |frames: i64| frames as f64 / 60.0;
    println!(
        "keep {}/{} now {:.2}s shown {:.2}s song_end {:.2}s last_strong {:.2}s short_of_end {:.2}s bar {:.2}s plan_ms {}",
        plan.keep.len(),
        plan.of,
        seconds(plan.frames_now),
        seconds(plan.frames_after),
        seconds(grid.song_end),
        seconds(last),
        seconds(grid.song_end - plan.frames_after),
        60.0 / map.bpm * grid.meter as f64,
        planning.as_millis(),
    );
    let refined = borncut_core::apex::refine::knock_times(
        ffmpeg,
        &MediaCache::from_env(),
        &project,
        &CancelFlag::new(),
    );
    for (name, times) in [("stored", Default::default()), ("refined", refined)] {
        let mut synced = project.clone();
        let report = sync_to_bars(&mut synced, &map, &times);
        println!(
            "sync {name}: {:.2}s difference {:+.2}s strong {}/{} after_song {:+.2}s",
            seconds(report.frames_after),
            seconds(report.frames_after - plan.frames_after),
            report.strong_cuts,
            report.cuts,
            seconds(report.frames_after - grid.song_end),
        );
        let again = plan_song(&synced, &map).expect("plan");
        println!(
            "  pick again after sync: same set {} shown {:.2}s",
            again.keep == plan.keep,
            seconds(again.frames_after)
        );
    }
}
