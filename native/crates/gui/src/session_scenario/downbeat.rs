use super::*;
use borncut_core::beat_sync::{sync_and_store, synced_grid};
use borncut_core::beats::BeatMap;
use borncut_core::timeline_edit::TimelineLayout;

thread_local! { static STAGE: Cell<u8> = const { Cell::new(0) }; }

pub(super) fn step(app: &mut App, context: &ComponentContext<App>) -> bool {
    if std::env::var("BORNCUT_SCENARIO_DOWNBEAT").as_deref() == Ok("montage") {
        return montage_step(app, context);
    }
    if std::env::var("BORNCUT_SCENARIO_DOWNBEAT").as_deref() == Ok("audio") {
        return audio_step(app, context);
    }
    match STAGE.get() {
        0 => {
            if std::env::var_os("BORNCUT_BANNER_NARROW").is_some() {
                loading::narrow_window();
            }
            app.update(Message::CreateProject, context);
            let path = PathBuf::from(std::env::var_os("BORNCUT_DOWNBEAT_CLIP").unwrap());
            let info = borncut_core::probe_media(app.ffmpeg.as_ref().unwrap(), &path).unwrap();
            let (id, _) = app.project.add_file(
                &path,
                &info,
                GameId::Unknown,
                borncut_core::GameSource::Filename,
            );
            app.project.add_manual_shot(&id).unwrap();
            app.project.shots[0].end = info.duration;
            app.project.music = Some(MusicRef {
                path,
                title: "Test song".into(),
                duration: info.duration,
                offset: 0.25,
                end: None,
                beat_markers: vec![5.5],
                source_url: None,
            });
            let beats: Vec<_> = (0..16).map(|i| i as f64 * 0.5).collect();
            let map = BeatMap {
                bpm: 120.0,
                clarity: 1.0,
                accents: (0..beats.len()).map(|i| f64::from(i % 4 == 0)).collect(),
                beats,
            };
            sync_and_store(&mut app.project, map, Default::default(), Vec::new());
            app.timeline
                .fit_all(TimelineLayout::from_project(&app.project).duration());
            STAGE.set(1);
        }
        1 => {
            let before = app.edit_snapshot();
            let total = TimelineLayout::from_project(&app.project).duration();
            let view = app.timeline.view_for(total);
            let grid = synced_grid(&app.project).unwrap();
            let initial = grid.strong[0] as f64 / 60.0;
            let x = timeline::HEADER_W + view.x(initial);
            let y = rows::song_top() + 8.0;
            let target = timeline::HEADER_W + view.x(initial + 0.5);
            app.on_timeline_canvas_press(x, y, context);
            app.on_timeline_pointer_moved(target, y, context);
            assert!(matches!(
                app.timeline.drag,
                Some(timeline::TimelineDrag::Downbeat {
                    preview: Some(_),
                    ..
                })
            ));
            assert!(before == app.edit_snapshot());
            app.cancel_timeline_gesture(context);
            assert!(before == app.edit_snapshot());
            app.on_timeline_canvas_press(x, y, context);
            app.on_timeline_pointer_moved(target, y, context);
            app.on_timeline_release(context);
            let after = app.edit_snapshot();
            assert!(before != after);
            assert_eq!(app.project.music.as_ref().unwrap().offset, 0.25);
            app.update(Message::Undo, context);
            assert!(before == app.edit_snapshot());
            app.update(Message::Redo, context);
            assert!(after == app.edit_snapshot());
            assert!(app.save_project(context));
            let id = app.project.project_id.clone();
            app.go_home(context);
            app.update(Message::HomeOpen(id), context);
            assert_eq!(app.project.beat_grid, after.beat_grid);
            eprintln!("Downbeat drag preview, Escape, release, Undo/Redo, and reopen passed");
            STAGE.set(2);
        }
        2 if loading::capture("downbeat-fit") => {
            let total = TimelineLayout::from_project(&app.project).duration();
            app.timeline.zoom_by(3.0, 0.0, total);
            app.schedule_media_refresh(context);
            STAGE.set(3);
        }
        3 if app.media.refresh_timer.is_none() => return loading::capture("downbeat-zoom"),
        _ => {}
    }
    false
}

fn montage_step(app: &mut App, context: &ComponentContext<App>) -> bool {
    let stage = STAGE.get();
    if stage == 0 {
        if std::env::var_os("BORNCUT_BANNER_NARROW").is_some() {
            loading::narrow_window();
        }
        let fixture = PathBuf::from(std::env::var_os("BORNCUT_MONTAGE_FIXTURE").unwrap());
        let mut project = Project::load(&fixture).unwrap();
        let song = project.music.as_mut().unwrap();
        song.path = PathBuf::from(std::env::var_os("BORNCUT_AUDIO_SONG").unwrap());
        let beat_list = fs::read_to_string(fixture.with_file_name("beats.json")).unwrap();
        let beats: Vec<f64> = beat_list
            .trim().trim_start_matches('[').trim_end_matches(']')
            .split(',').map(|beat| beat.trim().parse().unwrap()).collect();
        let bpm = (beats.len() - 1) as f64 * 60.0 / (beats.last().unwrap() - beats[0]);
        let accents = vec![0.0; beats.len()];
        sync_and_store(
            &mut project,
            BeatMap { bpm, clarity: 1.0, beats, accents },
            Default::default(),
            Vec::new(),
        );
        project.export.music_level = 9;
        for (index, level) in [(1, 150), (2, 40), (4, 200), (6, 0)] {
            project.shots[index].audio.level = level;
        }
        project.shots[3].audio.muted = true;
        project.music.as_mut().unwrap().beat_markers.push(7.3);
        let copy = borncut_core::local_data_dir().join("montage.borncut.json");
        project.save(&copy).unwrap();
        app.open_file(copy, context);
        let layout = TimelineLayout::from_project(&app.project);
        assert_eq!(layout.clips.len(), 124);
        app.timeline.fit_all(layout.duration());
        app.schedule_media_refresh(context);
        STAGE.set(1);
        return false;
    }
        // Every source and the song are prepared before a picture is taken.
    if app.prepared.len() <= app.project.files.len() {
        return false;
    }
if app.media.refresh_timer.is_some() || !app.media.in_flight.is_empty() {
        return false;
    }
    let name = ["final-fit-9", "final-fit-80", "final-zoom-9", "final-zoom-80"];
    if loading::capture(name[usize::from(stage - 1)]) {
        match stage {
            1 => app.update(Message::MusicLevelChanged(80.0), context),
            2 => {
                let layout = TimelineLayout::from_project(&app.project);
                let total = layout.duration();
                app.timeline.zoom_by(total / layout.clips[9].end_time(), 0.0, total);
                app.update(Message::MusicLevelChanged(9.0), context);
                app.schedule_media_refresh(context);
            }
            3 => app.update(Message::MusicLevelChanged(80.0), context),
            _ => return true,
        }
        STAGE.set(stage + 1);
    }
    false
}

fn audio_step(app: &mut App, context: &ComponentContext<App>) -> bool {
    let stage = STAGE.get();
    if stage == 0 {
        loading::narrow_window();
        app.update(Message::CreateProject, context);
        let clip = PathBuf::from(std::env::var_os("BORNCUT_DOWNBEAT_CLIP").unwrap());
        let song = PathBuf::from(std::env::var_os("BORNCUT_AUDIO_SONG").unwrap());
        let info = borncut_core::probe_media(app.ffmpeg.as_ref().unwrap(), &clip).unwrap();
        let (id, _) = app.project.add_file(
            &clip,
            &info,
            GameId::Unknown,
            borncut_core::GameSource::Filename,
        );
        for (i, level) in [100, 50, 150, 100].into_iter().enumerate() {
            app.project.add_manual_shot(&id).unwrap();
            let shot = app.project.shots.last_mut().unwrap();
            shot.start = i as f64 * 2.0;
            shot.end = shot.start + 2.0;
            shot.audio.level = level;
            shot.audio.muted = i == 3;
        }
        app.project.music = Some(MusicRef {
            path: song,
            title: "Test song".into(),
            duration: 8.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        app.timeline.fit_all(8.0);
        app.fill_prep_in_background(context);
        STAGE.set(1);
        return false;
    }
    if stage == 1 {
        if app.prep.is_some() {
            return false;
        }
        assert!(app.prepared.len() >= 2);
        let view = app.timeline.view_for(8.0);
        let x = timeline::HEADER_W + view.x(1.0);
        let y = timeline::shot_level_y(100);
        app.update(
            Message::TimelineCanvasPress {
                x,
                y,
                ctrl: false,
                shift: false,
            },
            context,
        );
        app.update(Message::TimelinePointerMoved { x, y: y - 4.0 }, context);
        app.update(Message::TimelineCanvasRelease, context);
        let level = app.project.shots[0].audio.level;
        assert!(level > 100);
        app.update(Message::Undo, context);
        assert_eq!(app.project.shots[0].audio.level, 100);
        app.update(Message::Redo, context);
        assert_eq!(app.project.shots[0].audio.level, level);
        app.update(Message::Undo, context);
        let mut export = app.project.clone();
        export.music = None;
        export
            .save(&borncut_core::local_data_dir().join("audio-rms.json"))
            .unwrap();
        app.update(Message::MusicLevelChanged(9.0), context);
        STAGE.set(2);
        return false;
    }
    let index = usize::from(stage - 2);
    let levels = [9, 50, 100, 100];
    if index == 8 {
        return true;
    }
    if app.media.refresh_timer.is_some() {
        return false;
    }
    let level = index % 4;
    let zoom = if index < 4 { "fit" } else { "zoom" };
    let name = ["9", "50", "100", "muted"][level];
    if loading::capture(&format!("audio-{zoom}-{name}")) {
        STAGE.set(stage + 1);
        if index == 3 {
            app.timeline.zoom_by(2.0, 0.0, 8.0);
            app.schedule_media_refresh(context);
        }
        let next = (index + 1) % 4;
        app.update(Message::MusicMutedChanged(next == 3), context);
        app.update(Message::MusicLevelChanged(f64::from(levels[next])), context);
    }
    false
}
