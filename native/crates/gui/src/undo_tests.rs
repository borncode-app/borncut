//! Every change a user can make to a project, undone and redone: the whole project must come back.

use std::collections::HashMap;
use std::path::PathBuf;

use borncut_core::arrival::Arrival;
use borncut_core::model::{
    EventKind, GameId, GameSource, History, MediaEvent, MusicRef, Platform, Project, QualityLevel,
    Shot, ShotKind, TimelineApp,
};
use borncut_core::padding::{ShotTiming, Timing, retime};
use borncut_core::timeline_edit::{self, EditKind, TrimEdge};
use borncut_core::{MediaInfo, beat_sync, pick};

use crate::import::arrive;
use crate::timeline::{EditSnapshot, apply_snapshot, edit_snapshot_of, first_changed_shot};

const INFO: MediaInfo = MediaInfo {
    duration: 120.0,
    size: 1,
    width: 1920,
    height: 1080,
    fps: 60.0,
    has_audio: true,
};

fn shot(id: &str, source: &str, start: f64) -> Shot {
    Shot {
        id: id.into(),
        source: source.into(),
        start,
        end: start + 4.0,
        detected_in: start,
        detected_out: start + 4.0,
        kind: ShotKind::KnockedDown,
        reason: String::new(),
        score: 1.0,
        enabled: true,
        detected_enabled: Some(true),
        manual: false,
        profile: Some("apex@round3".into()),
        timing: None,
        starred: false,
        pick_unticked: false,
        bar_sync_range: None,
        audio: Default::default(),
    }
}

fn project() -> Project {
    let mut project = Project {
        name: "before".into(),
        ..Project::default()
    };
    for name in ["Apex Legends a.mp4", "Apex Legends b.mp4"] {
        let (file, _) = project.add_file(
            std::path::Path::new(name),
            &INFO,
            GameId::Apex,
            GameSource::Filename,
        );
        project.files.last_mut().unwrap().analyzed_by = Some("apex@round3".into());
        for i in 0..3 {
            let id = project.alloc_id("s");
            let start = 10.0 + 30.0 * f64::from(i);
            project.shots.push(Shot {
                timing: Some(ShotTiming {
                    first: start + 2.0,
                    last: start + 2.0,
                    base_start: start,
                    base_end: start + 4.0,
                }),
                ..shot(&id, &file, start)
            });
            project.events.push(MediaEvent {
                id: project.next_id.to_string(),
                source: file.clone(),
                kind: EventKind::KnockedDown,
                start: start + 2.0,
                end: start + 3.0,
                label: String::new(),
                score: 1.0,
            });
        }
    }
    project.music = Some(MusicRef {
        path: PathBuf::from("song.mp3"),
        title: "song".into(),
        duration: 200.0,
        offset: 1.0,
        end: Some(150.0),
        beat_markers: vec![5.0],
        source_url: None,
    });
    project
}

type Action = (&'static str, fn(&mut Project));

fn id(project: &Project, at: usize) -> String {
    project.shots[at].id.clone()
}

fn frame_of(project: &Project, at: usize) -> i64 {
    timeline_edit::TimelineLayout::from_project(project).clips[at].start_frame
}

/// Each calls what its button or gesture calls.
const ACTIONS: &[Action] = &[
    ("trim start", |p| {
        let id = id(p, 1);
        assert_ne!(timeline_edit::apply_edit(p, &id, EditKind::Start, 30), 0);
    }),
    ("trim end (nudge)", |p| {
        let id = id(p, 1);
        assert_ne!(timeline_edit::apply_edit(p, &id, EditKind::End, -6), 0);
    }),
    ("roll", |p| {
        let id = id(p, 1);
        assert_ne!(timeline_edit::apply_edit(p, &id, EditKind::Roll, 12), 0);
    }),
    ("start here", |p| {
        let id = id(p, 1);
        let at = frame_of(p, 1) + 60;
        assert!(timeline_edit::trim_edge_at_frame(
            p,
            &id,
            TrimEdge::Start,
            at
        ));
    }),
    ("split", |p| {
        let id = id(p, 1);
        let at = frame_of(p, 1) + 90;
        assert!(timeline_edit::split_shot(p, &id, at).is_some());
    }),
    ("duplicate", |p| {
        let id = id(p, 0);
        assert!(timeline_edit::duplicate_included_shot(p, &id).is_some());
    }),
    ("remove from timeline", |p| {
        let id = id(p, 2);
        assert!(timeline_edit::remove_from_timeline(p, &id));
    }),
    ("remove range", |p| {
        assert!(timeline_edit::remove_timeline_range(p, 100, 500));
    }),
    ("reorder by drag", |p| {
        let id = id(p, 0);
        assert!(timeline_edit::reorder_included_shot(p, &id, 3));
    }),
    ("move down", |p| assert!(p.move_shot(1, 2))),
    ("shot checkbox", |p| {
        let id = id(p, 3);
        assert!(p.set_shots_enabled(&[id], false));
    }),
    ("select all off", |p| {
        let ids: Vec<String> = p.shots.iter().map(|s| s.id.clone()).collect();
        assert!(p.set_shots_enabled(&ids, false));
    }),
    ("clip checkbox", |p| {
        let file = p.files[0].id.clone();
        p.set_clips_checked(&[file], false);
    }),
    ("add shot", |p| {
        let file = p.files[0].id.clone();
        assert!(p.add_manual_shot(&file).is_some());
    }),
    ("remove clip", |p| {
        let file = p.files[0].id.clone();
        assert!(p.remove_file(&file));
    }),
    ("game of a clip", |p| {
        let file = p.files[1].id.clone();
        assert!(p.set_file_game(&file, GameId::Valorant));
    }),
    ("add or replace song", |p| {
        p.music = Some(MusicRef {
            path: PathBuf::from("other.mp3"),
            title: "other".into(),
            duration: 90.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
    }),
    ("remove song", |p| p.music = None),
    ("move song", |p| {
        timeline_edit::set_song_offset(p, 7.0);
    }),
    ("trim song head", |p| {
        timeline_edit::set_song_start(p, 3.0);
    }),
    ("trim song tail", |p| {
        timeline_edit::set_song_end(p, 60.0);
    }),
    ("add beat marker", |p| {
        assert!(timeline_edit::add_song_marker(p, 9.0).is_some());
    }),
    ("remove beat marker", |p| {
        assert!(timeline_edit::remove_song_marker(p, 0));
    }),
    ("move beat marker", |p| {
        timeline_edit::slip_song_marker_to(p, 0, 12.0);
    }),
    ("sync to beat", |p| {
        let beats: Vec<f64> = (0..300).map(|i| f64::from(i) * 0.47).collect();
        let map = borncut_core::beats::BeatMap {
            bpm: 60.0 / 0.47,
            beats,
            ..Default::default()
        };
        assert!(beat_sync::sync_to_bars(p, &map, &Default::default()).changed > 0);
    }),
    ("game level", |p| p.export.game_level = 40),
    ("music level", |p| p.export.music_level = 40),
    ("game mute", |p| p.export.game_muted = true),
    ("song mute", |p| p.export.music_muted = true),
    ("export name", |p| p.export.export_name = "Montage".into()),
    ("YouTube", |p| {
        p.export.set_platform_enabled(Platform::YouTube, false)
    }),
    ("TikTok", |p| {
        p.export.set_platform_enabled(Platform::TikTok, false)
    }),
    ("Instagram", |p| {
        p.export.set_platform_enabled(Platform::Instagram, true)
    }),
    ("Facebook", |p| {
        p.export.set_platform_enabled(Platform::Facebook, true)
    }),
    ("YouTube quality", |p| {
        p.export
            .set_platform_quality(Platform::YouTube, QualityLevel::High)
    }),
    ("TikTok quality", |p| {
        p.export
            .set_platform_quality(Platform::TikTok, QualityLevel::Highest)
    }),
    ("Instagram quality", |p| {
        p.export
            .set_platform_quality(Platform::Instagram, QualityLevel::High)
    }),
    ("Facebook quality", |p| {
        p.export
            .set_platform_quality(Platform::Facebook, QualityLevel::Highest)
    }),
    ("Discord", |p| p.export.discord = !p.export.discord),
    ("Discord size", |p| p.export.discord_mb = 40.0),
    ("editor timeline", |p| {
        p.export.timeline = !p.export.timeline
    }),
    ("timeline app", |p| {
        p.export.timeline_app = TimelineApp::Resolve
    }),
    ("copy media", |p| p.export.copy_media = !p.export.copy_media),
    ("output folder", |p| {
        p.export.out_dir = Some(PathBuf::from("out"))
    }),
    ("shot timing apply", |p| {
        assert!(retime(p, Timing::new(3.0, 1.0), None).changed > 0);
    }),
    ("star", |p| p.shots[1].starred = true),
    ("pick best", |p| assert!(pick::pick_best(p, 10.0))),
    ("pick for the song", |p| {
        let map = borncut_core::beats::BeatMap::default();
        let music = p.music.as_mut().unwrap();
        music.end = Some(music.offset + 10.0);
        let plan = pick::plan_song(p, &map).unwrap();
        assert!(pick::apply_plan(p, &plan));
    }),
    ("rename", |p| p.name = "after".into()),
];

/// The project as the file would hold it, without the counter that only grows.
fn whole(project: &Project) -> Project {
    let mut project = project.clone();
    project.next_id = 0;
    project
}

#[test]
fn every_action_undoes_and_redoes_the_whole_project() {
    for &(name, action) in ACTIONS {
        let original = project();
        let mut current = original.clone();
        let mut history: History<EditSnapshot> = History::new(100);
        history.record(edit_snapshot_of(&current));
        action(&mut current);
        assert_ne!(whole(&current), whole(&original), "{name} changes nothing");
        let changed = current.clone();
        let previous = history.undo(edit_snapshot_of(&current)).unwrap();
        apply_snapshot(&mut current, &previous);
        assert_eq!(whole(&current), whole(&original), "undo {name}");
        let next = history.redo(edit_snapshot_of(&current)).unwrap();
        apply_snapshot(&mut current, &next);
        assert_eq!(whole(&current), whole(&changed), "redo {name}");
    }
}

#[test]
fn an_import_is_undone_and_redone_without_analysing_again() {
    let original = project();
    let mut current = original.clone();
    let mut history: History<EditSnapshot> = History::new(100);
    // The files are added; an edit is made while they are read and analysed.
    let mark = history.mark();
    history.record(edit_snapshot_of(&current));
    current.shots[0].starred = true;

    let mut scanned = current.clone();
    scanned.add_file(
        std::path::Path::new("Apex Legends c.mp4"),
        &INFO,
        GameId::Apex,
        GameSource::Filename,
    );
    let without = edit_snapshot_of(&current);
    let files = Arrival::from_scan(&scanned, &mut current);
    history.insert_step(mark, &without, |state| arrive(&files, state));
    let file = current.files.last().unwrap().id.clone();

    let before = current.clone();
    let mut done = before.clone();
    done.files.last_mut().unwrap().analyzed_by = Some("apex@round3".into());
    done.analyzed_sources
        .insert(file.clone(), ("c".into(), 1, 1));
    done.shots.push(shot("new", &file, 10.0));
    let analysis = Arrival::from_analysis(&before, &done, &mut current);
    history.for_each_mut(|state| arrive(&analysis, state));
    let imported = current.clone();
    assert_eq!(imported.shots.len(), original.shots.len() + 1);

    // Undoing the edit keeps the import.
    let previous = history.undo(edit_snapshot_of(&current)).unwrap();
    apply_snapshot(&mut current, &previous);
    assert_eq!(current.files.len(), 3);
    assert_eq!(current.shots.len(), imported.shots.len());
    assert!(!current.shots[0].starred);
    // Undoing the import takes its clips and shots away.
    let previous = history.undo(edit_snapshot_of(&current)).unwrap();
    apply_snapshot(&mut current, &previous);
    assert_eq!(whole(&current), whole(&original));
    for _ in 0..2 {
        let next = history.redo(edit_snapshot_of(&current)).unwrap();
        apply_snapshot(&mut current, &next);
    }
    assert_eq!(whole(&current), whole(&imported));
    assert_eq!(current.files[2].analyzed_by.as_deref(), Some("apex@round3"));
}

#[test]
fn analysis_that_lands_while_the_import_is_undone_is_there_after_redo() {
    let original = project();
    let mut current = original.clone();
    let mut history: History<EditSnapshot> = History::new(100);
    let mut scanned = current.clone();
    scanned.add_file(
        std::path::Path::new("Apex Legends c.mp4"),
        &INFO,
        GameId::Apex,
        GameSource::Filename,
    );
    let without = edit_snapshot_of(&current);
    let files = Arrival::from_scan(&scanned, &mut current);
    history.insert_step(history.mark(), &without, |state| arrive(&files, state));
    let before = current.clone();
    let file = before.files.last().unwrap().id.clone();
    let mut done = before.clone();
    done.files.last_mut().unwrap().analyzed_by = Some("apex@round3".into());
    done.shots.push(shot("new", &file, 10.0));

    let previous = history.undo(edit_snapshot_of(&current)).unwrap();
    apply_snapshot(&mut current, &previous);
    let analysis = Arrival::from_analysis(&before, &done, &mut current);
    history.for_each_mut(|state| arrive(&analysis, state));
    assert_eq!(whole(&current), whole(&original));

    let next = history.redo(edit_snapshot_of(&current)).unwrap();
    apply_snapshot(&mut current, &next);
    assert_eq!(current.files.len(), 3);
    assert_eq!(current.shots.len(), original.shots.len() + 1);
}

#[test]
fn undo_shows_the_shot_that_changed() {
    let old = project().shots;
    let ids: HashMap<usize, &str> = old
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.id.as_str()))
        .collect();
    let mut trimmed = old.clone();
    trimmed[3].start += 0.5;
    assert_eq!(first_changed_shot(&old, &trimmed).as_deref(), Some(ids[&3]));
    let mut moved = old.clone();
    moved.swap(1, 2);
    assert_eq!(first_changed_shot(&old, &moved).as_deref(), Some(ids[&2]));
    let mut removed = old.clone();
    removed.remove(2);
    assert_eq!(first_changed_shot(&old, &removed).as_deref(), Some(ids[&3]));
    assert_eq!(first_changed_shot(&old, &old), None);
}

/// Memory of one snapshot of a 194 shot, 54 clip project, and of a full history.
#[test]
fn a_full_history_stays_small() {
    let mut project = project();
    let file = project.files[0].clone();
    let event = project.events[0].clone();
    project.shots = (0..194)
        .map(|i| shot(&format!("s{i}"), &file.id, f64::from(i)))
        .collect();
    project.files = vec![file; 54];
    project.events = vec![event; 226];
    let snapshot = edit_snapshot_of(&project);
    let text: usize = snapshot
        .shots
        .iter()
        .map(|s| s.id.len() + s.source.len() + s.profile.as_deref().map_or(0, str::len))
        .chain(
            snapshot
                .files
                .iter()
                .map(|f| f.id.len() + f.name.len() + f.path.as_os_str().len() + 150),
        )
        .chain(snapshot.events.iter().map(|e| e.id.len() + e.source.len()))
        .sum();
    let bytes = snapshot.shots.len() * size_of::<Shot>()
        + snapshot.files.len() * size_of::<borncut_core::model::MediaFile>()
        + snapshot.events.len() * size_of::<MediaEvent>()
        + text;
    println!(
        "snapshot {} KB, 100 steps {} MB",
        bytes / 1024,
        bytes * 100 / 1_000_000
    );
    assert!(bytes * 100 < 32_000_000);
}
