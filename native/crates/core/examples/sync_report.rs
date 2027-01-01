//! Sync to beat on a copy of a project with several songs, without writing anything:
//! `sync_report <project.json> <song>...`
use std::path::Path;

use borncut_core::apex::refine::knock_times;
use borncut_core::beat_sync::{KnockTimes, merge_beats, sync_to_beats};
use borncut_core::beats::song_beats;
use borncut_core::timeline_edit::TimelineLayout;
use borncut_core::{CancelFlag, EventKind, MediaCache, MusicRef};

fn main() {
    let mut args = std::env::args().skip(1);
    let text = std::fs::read_to_string(args.next().unwrap()).unwrap();
    let project: borncut_core::Project = serde_json::from_str(&text).unwrap();
    let ffmpeg = Path::new("ffmpeg");
    let cancel = CancelFlag::new();
    let cache = MediaCache::from_env();
    let started = std::time::Instant::now();
    let times = knock_times(ffmpeg, &cache, &project, &cancel);
    let first = started.elapsed();
    let started = std::time::Instant::now();
    assert_eq!(knock_times(ffmpeg, &cache, &project, &cancel), times);
    let late: Vec<i64> = project
        .events
        .iter()
        .filter_map(|e| Some(((e.start - times.get(&e.id)?) * 60.0).round() as i64))
        .collect();
    let mut sorted = late.clone();
    sorted.sort_unstable();
    println!(
        "refined {} knocks in {:.1} s, again {:.2} s; stored time late by median {} frames, max {}, over 2 frames {}",
        times.len(),
        first.as_secs_f64(),
        started.elapsed().as_secs_f64(),
        sorted[sorted.len() / 2],
        sorted.last().unwrap(),
        late.iter().filter(|f| f.abs() > 2).count()
    );
    let knockless = TimelineLayout::from_project(&project)
        .clips
        .iter()
        .filter(|clip| {
            let shot = &project.shots[clip.shot_index];
            !project.events.iter().any(|e| {
                e.source == shot.source
                    && e.kind == EventKind::KnockedDown
                    && (shot.start..=shot.end).contains(&e.start)
            })
        })
        .count();
    println!("clips without an own knock: {knockless}");
    for song in args {
        let path = Path::new(&song);
        let map = song_beats(ffmpeg, path, &cancel).unwrap();
        let mut synced = project.clone();
        synced.music = Some(MusicRef {
            path: path.to_path_buf(),
            title: String::new(),
            duration: borncut_core::probe_audio_duration(ffmpeg, path).unwrap(),
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let report = sync_to_beats(&mut synced, &merge_beats(&map.beats, &[]), &times);
        println!(
            "{}: bpm {:.1} knocks on beat {}/{} -> {}/{}, cuts {}/{} -> {}/{}, changed {}, unfitted {}, frames {} -> {}",
            path.file_stem().unwrap().to_string_lossy(),
            map.bpm,
            report.knocks_on_before,
            report.knocks,
            report.knocks_on_after,
            report.knocks,
            report.on_beat_before,
            report.cuts,
            report.on_beat_after,
            report.cuts,
            report.changed,
            report.unfitted,
            report.frames_before,
            report.frames_after
        );
        let again = sync_to_beats(&mut synced, &merge_beats(&map.beats, &[]), &times);
        println!("  second run changes {}", again.changed);
        let beats = merge_beats(&map.beats, &[]);
        for clip in &TimelineLayout::from_project(&synced).clips {
            let shot = &synced.shots[clip.shot_index];
            let Some(knock) = synced
                .events
                .iter()
                .filter(|e| e.source == shot.source && e.kind == EventKind::KnockedDown)
                .filter(|e| (shot.start..=shot.end).contains(&e.start))
                .map(|e| times.get(&e.id).copied().unwrap_or(e.start))
                .max_by(f64::total_cmp)
            else {
                continue;
            };
            let at = clip.start_frame as f64 / 60.0 + knock - shot.start;
            let near = beats.iter().map(|b| (b - at).abs()).fold(f64::MAX, f64::min);
            if near > 1.5 / 60.0 && at <= beats.last().copied().unwrap_or(0.0) {
                let length = synced.file(&shot.source).unwrap().duration;
                println!(
                    "  knock off: {:.2} s before it, {:.2} s after, file {:.2}..{:.2} of {:.2}",
                    knock - shot.start,
                    shot.end - knock,
                    shot.start,
                    shot.end,
                    length
                );
            }
        }
    }
    let _ = KnockTimes::new();
}
