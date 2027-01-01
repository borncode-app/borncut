//! Measures "Sync to beat": `beat_sync <ffmpeg> <song> [project.json] [out.json] [offset] [plan.csv] [refine]`.

use std::path::Path;
use std::time::Instant;

use borncut_core::beat_sync::{bar_grid, sync_to_bars};
use borncut_core::{CancelFlag, MusicRef, Project, beats};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (ffmpeg, song) = (Path::new(&args[0]), Path::new(&args[1]));
    let started = Instant::now();
    let map = beats::song_beats(ffmpeg, song, &CancelFlag::new()).expect("beats");
    let analysis = started.elapsed();
    let started = Instant::now();
    beats::song_beats(ffmpeg, song, &CancelFlag::new()).expect("cached beats");
    let mut intervals: Vec<f64> = map.beats.windows(2).map(|p| p[1] - p[0]).collect();
    intervals.sort_by(f64::total_cmp);
    let at = |q: f64| {
        intervals
            .get(((intervals.len().max(1) - 1) as f64 * q) as usize)
            .copied()
            .unwrap_or(0.0)
    };
    println!(
        "bpm {:.1} clarity {:.2} beats {} interval p5 {:.3} p50 {:.3} p95 {:.3} first {:.2} analysis_ms {} cached_ms {}",
        map.bpm,
        map.clarity,
        map.beats.len(),
        at(0.05),
        at(0.5),
        at(0.95),
        map.beats.first().copied().unwrap_or(0.0),
        analysis.as_millis(),
        started.elapsed().as_millis()
    );
    let Some(project_path) = args.get(2) else {
        return;
    };
    let text = std::fs::read_to_string(project_path).expect("project");
    let mut project: Project = serde_json::from_str(&text).expect("project json");
    let duration = borncut_core::probe_audio_duration(ffmpeg, song).expect("duration");
    project.music = Some(MusicRef {
        path: song.to_path_buf(),
        title: "song".into(),
        duration,
        offset: args
            .get(4)
            .map_or(0.0, |offset| offset.parse().expect("offset")),
        end: None,
        beat_markers: project
            .music
            .as_ref()
            .map_or_else(Vec::new, |song| song.beat_markers.clone()),
        source_url: None,
    });
    let grid = bar_grid(&project, &map);
    println!(
        "meter {} phases {:?} strong cuts available {}",
        grid.meter,
        grid.phases,
        grid.strong.len()
    );
    if let Some(csv) = args.get(5) {
        let analysis = serde_json::json!({
            "meter": grid.meter,
            "beats": map.beats,
            "strong_frames": grid.strong,
            "phases": grid.phases.iter().map(|phase| (phase.first_beat, phase.phase, phase.confidence))
                .collect::<Vec<_>>(),
        });
        std::fs::write(
            Path::new(csv).with_extension("grid.json"),
            analysis.to_string(),
        )
        .unwrap();
    }
    let started = Instant::now();
    let times = if args.get(6).is_some_and(|arg| arg == "refine") {
        borncut_core::apex::refine::knock_times(
            ffmpeg,
            &borncut_core::MediaCache::from_env(),
            &project,
            &CancelFlag::new(),
        )
    } else {
        Default::default()
    };
    println!(
        "refined {} lookup_ms {}",
        times.len(),
        started.elapsed().as_millis()
    );
    let started = Instant::now();
    let report = sync_to_bars(&mut project, &map, &times);
    println!(
        "sync_us {} song_s {duration:.1} strong {}/{} last {} earlier {} off {} half {} other {} frames {} -> {}",
        started.elapsed().as_micros(),
        report.strong_cuts,
        report.cuts,
        report.last_beat_knocks,
        report.earlier_beat_knocks,
        report.off_beat_knocks,
        report.short_fallbacks,
        report.other_fallbacks,
        report.frames_before,
        report.frames_after,
    );
    if let Some(out) = args.get(3) {
        std::fs::write(out, serde_json::to_string_pretty(&project).expect("json")).expect("write");
    }
    if let Some(csv) = args.get(5) {
        use std::io::Write;
        let mut file = std::io::BufWriter::new(std::fs::File::create(csv).expect("CSV"));
        writeln!(file, "shot,bars,length_frames,cut_frame,in_song,strong,knock_beats_before_cut,knock_source_frame,knock_output_frame,knock_unmoved,rule,reason").unwrap();
        let mut cursor = 0;
        for row in report.plan {
            writeln!(
                file,
                "{},{},{},{},{},{},{},{},{},{},{},{}",
                project.shots[row.shot_index].id,
                row.bars,
                row.cut - cursor,
                row.cut,
                row.in_song,
                row.strong,
                row.knock_from_cut
                    .map_or_else(String::new, |beat| beat.to_string()),
                row.knock_frames
                    .map_or_else(String::new, |(source, _)| source.to_string()),
                row.knock_frames
                    .map_or_else(String::new, |(_, output)| output.to_string()),
                row.knock_unmoved,
                row.rule,
                row.reason
            )
            .unwrap();
            cursor = row.cut;
        }
    }
    project = serde_json::from_slice(&serde_json::to_vec(&project).unwrap()).unwrap();
    println!(
        "second application changed {}",
        sync_to_bars(&mut project, &map, &times).changed
    );
}
