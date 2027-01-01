//! Run on a separate Windows desktop with an empty, isolated BORNCUT_DATA_DIR.
use super::*;
use std::cell::{Cell, RefCell};

mod valorant;
mod loading;
mod youtube;
mod downbeat;
mod lists;
mod select;
mod timing;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static RESULT: RefCell<Option<thread::Result<()>>> = const { RefCell::new(None) };
}

pub(super) fn active() -> bool {
    ACTIVE.get()
}

#[test]
#[ignore = "requires the WinUI runtime and an isolated Windows desktop"]
fn editor_session_messages() {
    let data = std::env::var_os("BORNCUT_DATA_DIR")
        .map(PathBuf::from)
        .unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test-output");
    assert!(
        data.canonicalize()
            .unwrap()
            .starts_with(root.canonicalize().unwrap())
    );
    if std::env::var_os("BORNCUT_SCENARIO_TAKEOVER").is_none() {
        assert!(fs::read_dir(&data).unwrap().next().is_none());
    }
    if std::env::var_os("BORNCUT_SCENARIO_VALORANT").is_none() {
        // Hidden desktop: model a main window that was already active before startup.
        hwwheel::test_foreground(true);
    }
    ACTIVE.set(true);
    let outcome = windows_reactor::App::run_component::<App>(Startup {
        project: None,
        inputs: Vec::new(),
    });
    ACTIVE.set(false);
    keys::uninstall_window_keys();
    assert!(!hwwheel::test_installed());
    outcome.unwrap();
    if let Err(error) = RESULT
        .with_borrow_mut(Option::take)
        .expect("scenario never started")
    {
        std::panic::resume_unwind(error);
    }
}

pub(super) fn run(app: &mut App, context: &ComponentContext<App>) {
    if std::env::var_os("BORNCUT_SCENARIO_TIMING").is_some() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            timing::step(app, context)
        }));
        match result {
            Ok(false) => {
                app.startup_timer =
                    Some(context.set_timeout(Duration::from_millis(50), Message::SessionScenario));
            }
            other => {
                RESULT.set(Some(other.map(|_| ())));
                app.close_window_now(context);
            }
        }
        return;
    }
    if std::env::var_os("BORNCUT_SCENARIO_SELECT").is_some() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            select::step(app, context)
        }));
        match result {
            Ok(false) => {
                app.startup_timer =
                    Some(context.set_timeout(Duration::from_millis(50), Message::SessionScenario));
            }
            Ok(true) => {
                RESULT.set(Some(Ok(())));
                app.close_window_now(context);
            }
            Err(error) => {
                if let Some(path) = std::env::var_os("BORNCUT_SELECT_LOG") {
                    let text = error
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_string())
                        .or_else(|| error.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    let _ = std::fs::write(format!("{}.err", Path::new(&path).display()), format!("FAILED: {text}\n"));
                }
                RESULT.set(Some(Err(error)));
                app.close_window_now(context);
            }
        }
        return;
    }
    if std::env::var_os("BORNCUT_SCENARIO_LISTS").is_some() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lists::step(app, context)
        }));
        match result {
            Ok(false) => {
                app.startup_timer =
                    Some(context.set_timeout(Duration::from_millis(50), Message::SessionScenario));
            }
            Ok(true) => {
                RESULT.set(Some(Ok(())));
                app.close_window_now(context);
            }
            Err(error) => {
                if let Some(path) = std::env::var_os("BORNCUT_LISTS_LOG") {
                    let text = error
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_string())
                        .or_else(|| error.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    let _ = std::fs::write(path, format!("FAILED: {text}\n"));
                }
                RESULT.set(Some(Err(error)));
                app.close_window_now(context);
            }
        }
        return;
    }
    if std::env::var_os("BORNCUT_SCENARIO_DOWNBEAT").is_some() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            downbeat::step(app, context)
        }));
        if matches!(result, Ok(false)) {
            app.startup_timer = Some(context.set_timeout(Duration::from_millis(50), Message::SessionScenario));
        } else {
            RESULT.set(Some(result.map(|_| ())));
            app.close_window_now(context);
        }
        return;
    }
    if let Ok(mode) = std::env::var("BORNCUT_SCENARIO_YOUTUBE") {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            youtube::step(app, context, &mode)
        }));
        if matches!(result, Ok(false)) {
            app.startup_timer =
                Some(context.set_timeout(Duration::from_millis(50), Message::SessionScenario));
        } else {
            RESULT.set(Some(result.map(|_| ())));
            app.close_window_now(context);
        }
        return;
    }
    if let Ok(mode) = std::env::var("BORNCUT_SCENARIO_LOADING") {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loading::step(app, context, &mode)
        }));
        if matches!(result, Ok(false)) {
            app.startup_timer =
                Some(context.set_timeout(Duration::from_millis(50), Message::SessionScenario));
        } else {
            RESULT.set(Some(result.map(|_| ())));
            app.close_window_now(context);
        }
        return;
    }
    if let Some(clips) = std::env::var_os("BORNCUT_SCENARIO_VALORANT") {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            valorant::step(app, context, Path::new(&clips))
        }));
        match result {
            Ok(false) => {
                app.startup_timer =
                    Some(context.set_timeout(Duration::from_millis(100), Message::SessionScenario));
            }
            Ok(true) => {
                RESULT.set(Some(Ok(())));
                app.close_window_now(context);
            }
            Err(error) => {
                RESULT.set(Some(Err(error)));
                app.close_window_now(context);
            }
        }
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exercise(app, context)));
    RESULT.set(Some(result));
    app.close_window_now(context);
}

fn exercise(app: &mut App, context: &ComponentContext<App>) {
    if let Ok(id) = std::env::var("BORNCUT_SCENARIO_TAKEOVER") {
        app.update(Message::HomeOpen(id.clone()), context);
        assert!(
            app.draft_lock.is_none(),
            "a live owner must block a second app"
        );
        fs::write(app.library.dir().join("takeover-ready"), "").unwrap();
        wait_for(&app.library.dir().join("takeover-start"));
        app.update(Message::HomeOpen(id.clone()), context);
        assert!(app.draft_lock.is_some());
        assert_eq!(app.project.project_id, id);
        app.project.name = "Second window".into();
        assert!(app.save_project(context));
        fs::write(app.library.dir().join("takeover-held"), "").unwrap();
        wait_for(&app.library.dir().join("takeover-done"));
        return;
    }
    let send = |app: &mut App, message| app.update(message, context);
    send(app, Message::CreateProject);
    let id = app.project.project_id.clone();
    send(app, Message::SaveCurrent);
    app.project.export.game_muted = true;
    assert!(app.is_dirty());

    let begin_open = |app: &mut App| {
        send(app, Message::OpenProject);
        assert_eq!(app.prompt, Some(Leave::OpenFile));
        send(app, Message::PromptAnswer(Choice::DontSave));
        assert!(app.open_drops_changes);
    };
    begin_open(app);
    send(app, Message::ProjectPicked(Ok(None)));
    assert!(!app.open_drops_changes);
    assert!(app.is_dirty());
    assert_eq!(app.project.project_id, id);

    let mut target = Project::default();
    let path = app.library.dir().join("external.json");
    target.ensure_identity();
    target.export.out_dir = Some(default_output_dir());
    target.save(&path).unwrap();
    let mut other_library = Library::open(app.library.dir());
    let target_id = other_library.import_file(&path, target).unwrap();
    let other = other_library.lock(&target_id, "other window").unwrap();
    assert!(app.library.entry(&target_id).is_none());
    begin_open(app);
    send(app, Message::ProjectPicked(Ok(Some(path.clone()))));
    assert!(app.is_dirty());
    assert_eq!(app.project.project_id, id);
    assert!(app.library.lock(&id, "other window").is_err());
    drop(other);

    fs::write(app.library.draft_path(&target_id), "broken").unwrap();
    assert!(
        app.library.open_draft(&target_id).is_ok(),
        "saved version must recover a broken draft"
    );
    fs::write(app.library.draft_path(&target_id), "broken again").unwrap();
    fs::write(
        app.library.dir().join(format!("{target_id}.saved.json")),
        "broken",
    )
    .unwrap();
    begin_open(app);
    send(app, Message::ProjectPicked(Ok(Some(path.clone()))));
    assert!(app.is_dirty());
    assert_eq!(app.project.project_id, id);
    assert!(app.library.lock(&target_id, "other window").is_ok());

    use std::os::windows::fs::OpenOptionsExt;
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(app.library.draft_path(&id))
        .unwrap();
    send(app, Message::CreateProject);
    send(app, Message::PromptAnswer(Choice::DontSave));
    assert_eq!(app.project.project_id, id);
    assert!(app.is_dirty());
    drop(held);
    send(app, Message::Autosave);
    assert!(app.library.read_draft(&id).unwrap().export.game_muted);
    app.request_leave(Leave::Close, context);
    assert_eq!(app.prompt, Some(Leave::Close));
    send(app, Message::PromptAnswer(Choice::Cancel));
    send(app, Message::SaveCurrent);
    assert!(app.library.read_saved(&id).unwrap().export.game_muted);
    assert!(!app.is_dirty());
    app.library
        .write_saved(&Project::load(&path).unwrap())
        .unwrap();
    send(app, Message::ProjectPicked(Ok(Some(path))));
    assert_eq!(app.project.project_id, target_id);
    assert!(app.draft_lock.is_some());
    send(app, Message::HomeOpen(id.clone()));
    assert_eq!(app.project.project_id, id);
    eprintln!(
        "Open cancellation, locked and unreadable destinations, Create failure, autosave and Save passed"
    );

    send(app, Message::CreateProject);
    let old_epoch = app.epoch;
    let old_revision = app.song_revision;
    assert_ne!(app.project.project_id, id);
    let id = app.project.project_id.clone();
    send(app, Message::SaveCurrent);
    app.project.export.game_muted = !app.project.export.game_muted;
    app.import.gate = true;
    app.screen = Screen::Preparing { percent: None };
    send(app, Message::RenameOpen);
    send(app, Message::RenameText("First import".into()));
    send(app, Message::RenameConfirm);
    assert_eq!(app.project.name, "First import");
    send(app, Message::Autosave);
    assert_eq!(app.library.read_draft(&id).unwrap().name, "First import");

    let (release, hold) = std::sync::mpsc::channel::<()>();
    app.scan_worker = Some(spawn_worker(move || {
        let _ = hold.recv();
    }));
    let cancel = CancelFlag::new();
    app.scan_cancel = Some(cancel.clone());
    app.scan = Some(BusyProgress {
        label: "Reading files".into(),
        percent: None,
    });
    app.request_leave(Leave::Close, context);
    assert!(app.busy_prompt);
    send(app, Message::BusyStop);
    assert_eq!(app.prompt, Some(Leave::Close));
    send(app, Message::PromptAnswer(Choice::Cancel));
    assert!(!cancel.is_cancelled());
    assert!(app.busy_now());
    assert!(app.import.gate);
    drop(release);
    let worker = app.scan_worker.take().unwrap();
    worker.handle.join().unwrap();
    send(
        app,
        Message::ScanDone {
            run: app.scan_run,
            project: Project::default(),
            summary: Default::default(),
        },
    );
    assert!(app.scan.is_none());
    assert!(!app.import.gate);
    send(app, Message::Autosave);
    app.go_home(context);
    assert!(app.enter_draft(&id, false, context));
    assert_eq!(app.project.name, "First import");
    eprintln!(
        "Cancelled close kept first import alive; rename survived its completion and reopening"
    );

    let song = PathBuf::from("late.wav");
    send(
        app,
        Message::Routed(
            old_epoch,
            add_media::Routed {
                song: Some(song.clone()),
                ..Default::default()
            },
        ),
    );
    send(
        app,
        Message::SongProbed {
            revision: old_revision,
            path: song,
            duration: Some(10.0),
        },
    );
    assert!(app.project.music.is_none());
    let revision = app.song_revision;
    let song = PathBuf::from("current.wav");
    send(
        app,
        Message::SongProbed {
            revision,
            path: song,
            duration: Some(10.0),
        },
    );
    assert!(app.project.music.is_some());
    eprintln!("Stale route and probe ignored after switching projects");

    app.project.files.push(borncut_core::model::MediaFile {
        id: "source".into(),
        path: app.library.dir().join("missing.mp4"),
        name: "missing.mp4".into(),
        duration: 10.0,
        size: 0,
        width: 1920,
        height: 1080,
        fps: 60.0,
        has_audio: false,
        game: Default::default(),
        game_source: Default::default(),
        analyzed_by: None,
    });
    let shot_id = app.project.add_manual_shot("source").unwrap();
    let before = app.edit_snapshot();
    let start = app.project.shot(&shot_id).unwrap().start;
    app.timeline.begin_gesture(before.clone());
    app.timeline.drag = Some(timeline::TimelineDrag::Trim(timeline::TrimDrag {
        shot_id: shot_id.clone(),
        kind: borncut_core::timeline_edit::EditKind::Start,
        press_x: 0.0,
        last_x: 60.0,
        travel: 60.0,
        active: true,
        applied: 60,
        at_limit: false,
        under: None,
        originals: Vec::new(),
        boundary: 0.0,
        snap_targets: Vec::new(),
        scrolled_at: None,
        before,
        changed: true,
        refit_on_release: false,
        pending_select: None,
        pending_shot: None,
    }));
    app.project.shot_mut(&shot_id).unwrap().start += 1.0;
    send(app, Message::Undo);
    send(app, Message::Redo);
    assert_eq!(app.project.shot(&shot_id).unwrap().start, start);
    assert!(app.timeline.drag.is_none());

    for marker in [false, true] {
        let before = app.edit_snapshot();
        app.timeline.begin_gesture(before.clone());
        app.timeline.drag = Some(if marker {
            timeline::TimelineDrag::SongMarker {
                index: 0,
                before,
                start_offset: 0.0,
                changed: true,
                snap_target: None,
            }
        } else {
            timeline::TimelineDrag::Song {
                press_x: 0.0,
                start_offset: 0.0,
                before,
                changed: true,
            }
        });
        app.project.music.as_mut().unwrap().offset = 2.0;
        send(app, Message::Redo);
        assert_eq!(app.project.music.as_ref().unwrap().offset, 2.0);
        send(app, Message::Undo);
        assert!(app.timeline.drag.is_none());
        send(app, Message::Redo);
        assert_eq!(app.project.music.as_ref().unwrap().offset, 0.0);
    }
    eprintln!("Undo cancelled held trim, song and marker gestures without changing redo history");

    let audio = app.library.dir().join("quiet.wav");
    let silence = vec![0u8; 48_000 * 2 * 4];
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + silence.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(48_000u32.to_le_bytes());
    wav.extend(96_000u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend((silence.len() as u32).to_le_bytes());
    wav.extend(silence);
    fs::write(&audio, wav).unwrap();
    app.project.music.as_mut().unwrap().path = audio.clone();
    send(app, Message::SongPlayPause);
    let request = app.song_trimmer.request;
    let player = thread::spawn(move || player::Player::open_audio(&audio, 0.0).map(Arc::new))
        .join()
        .unwrap()
        .unwrap();
    let old_player = Arc::downgrade(&player);
    send(
        app,
        Message::SongPlayerReady {
            request,
            player: Some(player),
        },
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while old_player.upgrade().unwrap().position() < 0.05 {
        assert!(Instant::now() < deadline, "the test song never played");
        thread::sleep(Duration::from_millis(15));
    }
    send(
        app,
        Message::SongProbed {
            revision: app.song_revision,
            path: PathBuf::from("replacement.wav"),
            duration: Some(10.0),
        },
    );
    assert!(old_player.upgrade().is_none());
    assert_ne!(app.song_trimmer.request, request);
    eprintln!("Replacing an actively playing song closed its native media player");

    assert!(app.ffmpeg.is_some(), "the scenario requires FFmpeg on PATH");
    app.project.export.youtube = true;
    send(app, Message::ExportStart);
    assert!(app.pending_export.is_some());
    let check = app.export_check;
    send(app, Message::ExportStart);
    assert_eq!(
        app.export_check, check,
        "a second click must not spawn a check"
    );
    app.create_project(false, context);
    assert!(app.pending_export.is_none());
    send(
        app,
        Message::ExportChecked {
            check,
            song_missing: true,
            missing: vec!["foreign.mp4".into()],
        },
    );
    assert!(app.notice.is_none());
    assert!(!app.export.running());
    eprintln!(
        "Duplicate export checks coalesced and late completion ignored after switching projects"
    );

    let run = app
        .export
        .start(export_job::Snapshot {
            name: app.display_name(),
            project: app.project.clone(),
            out_dir: app.library.dir().to_path_buf(),
            ffmpeg: app.ffmpeg.clone().unwrap(),
        })
        .unwrap();
    send(
        app,
        Message::ExportEvent(
            run.run,
            ExportEvent::Done {
                label: "last video".into(),
                vfr: Vec::new(),
            },
        ),
    );
    send(app, Message::ExportCancel);
    send(app, Message::ExportEvent(run.run, ExportEvent::Finished));
    assert_eq!(app.export.state(), Some(&export_job::State::Cancelled));
    eprintln!("Late export cancellation remained Cancelled after the queued finish");

    let id = app.project.project_id.clone();
    let mut other = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "session_scenario::editor_session_messages",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("BORNCUT_SCENARIO_TAKEOVER", &id)
        .spawn()
        .unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for(&app.library.dir().join("takeover-ready"));
        fs::write(
            app.library.dir().join(format!("{id}.lock")),
            format!(r#"{{"token":"{}","beat":0}}"#, app.token),
        )
        .unwrap();
        fs::write(app.library.dir().join("takeover-start"), "").unwrap();
        wait_for(&app.library.dir().join("takeover-held"));
        app.project.name = "Stale first window".into();
        send(app, Message::Autosave);
        assert!(app.draft_lock.is_none() && app.autosave_timer.is_none());
        assert!(app.error.is_some());
        assert!(!app.save_project(context));
        assert_eq!(app.library.read_draft(&id).unwrap().name, "Second window");
        assert_eq!(app.library.read_saved(&id).unwrap().name, "Second window");
        fs::write(app.library.dir().join("takeover-done"), "").unwrap();
    }));
    if let Err(error) = result {
        let _ = other.kill();
        let _ = other.wait();
        std::panic::resume_unwind(error);
    }
    assert!(other.wait().unwrap().success());
    eprintln!("Second app held the same draft; the former owner stopped autosave and Save");
    app.preview.check_montage_recovery();
    eprintln!("Injected graphics recovery: failed creation stayed suppressed until explicit retry");
    wait_for_hook(true);
    hwwheel::test_foreground(false);
    wait_for_hook(false);
    hwwheel::test_foreground(true);
    wait_for_hook(true);
    eprintln!("Wheel hook installed at startup, removed on simulated deactivation, and restored");
}

fn wait_for_hook(installed: bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while hwwheel::test_installed() != installed {
        assert!(Instant::now() < deadline, "wheel hook did not change state");
        thread::sleep(Duration::from_millis(15));
    }
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while !path.is_file() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(25));
    }
}
