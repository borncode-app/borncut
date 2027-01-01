//! Optional real-media scenario. Source paths are passed by the isolated launcher.
use super::*;

#[derive(Clone, Copy)]
enum Phase {
    Start,
    WaitToCancel,
    Reopen,
    Analysed,
    Song,
    Pick,
    Sync,
    Export,
    Mixed,
}

thread_local! {
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Start) };
    static MANUAL: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(super) fn step(app: &mut App, context: &ComponentContext<App>, clips: &Path) -> bool {
    let send = |app: &mut App, message| app.update(message, context);
    let busy_import = |app: &App| app.scan.is_some() || app.import.job.is_some() || app.import.gate;
    let failure = |app: &App| {
        assert!(app.error.is_none(), "editor reported an error");
        assert!(app.import.failed.is_empty(), "clip analysis failed");
    };
    match PHASE.get() {
        Phase::Start => {
            assert!(app.ffmpeg.is_some());
            send(app, Message::CreateProject);
            let mut paths: Vec<_> = fs::read_dir(clips)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
                })
                .collect();
            paths.sort();
            assert_eq!(paths.len(), 2);
            send(app, Message::Dropped(paths));
            PHASE.set(Phase::WaitToCancel);
        }
        Phase::WaitToCancel => {
            if app.import.progress.values().any(|&percent| percent > 0) {
                send(app, Message::CancelAnalyze);
                assert!(app.analyze_cancel.as_ref().unwrap().is_cancelled());
                PHASE.set(Phase::Reopen);
            }
        }
        Phase::Reopen => {
            if busy_import(app) {
                return false;
            }
            assert_eq!(app.project.files.len(), 2);
            assert!(
                app.project
                    .files
                    .iter()
                    .all(|file| file.game == GameId::Valorant)
            );
            assert!(
                app.project
                    .files
                    .iter()
                    .any(|file| file.analyzed_by.is_none())
            );
            let source = app.project.files[0].id.clone();
            MANUAL.set(app.project.add_manual_shot(&source).unwrap());
            let id = app.project.project_id.clone();
            assert!(app.save_project(context));
            app.go_home(context);
            send(app, Message::HomeOpen(id));
            assert!(
                app.import.job.is_some(),
                "old unanalysed clips should be queued on open"
            );
            eprintln!("Real Valorant import cancelled; reopening queued unfinished clips");
            PHASE.set(Phase::Analysed);
        }
        Phase::Analysed => {
            if busy_import(app) {
                return false;
            }
            failure(app);
            let val = borncut_core::analyze::analyzed_tag(
                borncut_core::detector_for(GameId::Valorant).unwrap(),
            );
            assert!(
                app.project
                    .files
                    .iter()
                    .all(|file| file.analyzed_by.as_deref() == Some(val.as_str()))
            );
            assert_eq!(app.project.events.len(), 11);
            assert!(MANUAL.with_borrow(|id| app.project.shot(id).unwrap().manual));
            app.shot_event_filter = shots::EventFilter::Knock;
            assert!(
                app.visible_shots()
                    .any(|shot| shot.kind == borncut_core::model::ShotKind::Fight)
            );
            assert!(borncut_core::apex::refine::wanted_knocks(&app.project).is_empty());
            let song = app.library.dir().join("test-clicks.wav");
            write_clicks(&song);
            app.set_song_file(song, context);
            eprintln!(
                "11 kills; manual shot preserved; fights appear in Knock; no Apex refinements"
            );
            PHASE.set(Phase::Song);
        }
        Phase::Song => {
            if app.song_probe.is_some() {
                return false;
            }
            assert!(app.project.music.is_some());
            send(app, Message::PickOpen);
            PHASE.set(Phase::Pick);
        }
        Phase::Pick => {
            if app.pick.running() {
                return false;
            }
            failure(app);
            assert!(app.pick.open());
            send(app, Message::PickClosed(true));
            assert!(!app.project.included_shots().is_empty());
            send(app, Message::SyncToBeat);
            assert!(app.beat_sync.running());
            PHASE.set(Phase::Sync);
        }
        Phase::Sync => {
            if app.beat_sync.running() {
                return false;
            }
            failure(app);
            assert!(
                app.project
                    .shots
                    .iter()
                    .any(|shot| shot.bar_sync_range.is_some())
            );
            eprintln!("Pick best and Sync to beat completed with the metronome fixture");
            // Keep an isolated kill in the export even if the pick left only fights selected.
            if let Some(kill) = app
                .project
                .shots
                .iter_mut()
                .find(|shot| shot.kind == borncut_core::model::ShotKind::KnockedDown)
            {
                kill.enabled = true;
            }
            export(app, context, "valorant-export", true);
            PHASE.set(Phase::Export);
        }
        Phase::Export => {
            if !check_export(app) {
                return false;
            }
            let out = app.library.dir().join("valorant-export");
            let xml = fs::read_to_string(out.join("borncut_timeline.xml")).unwrap();
            assert!(xml.contains("Kind: Kill"));
            assert!(!xml.contains("Kind: Knocked down"));
            assert!(
                fs::read_dir(out)
                    .unwrap()
                    .flatten()
                    .any(|entry| { entry.path().extension().is_some_and(|ext| ext == "mp4") })
            );
            eprintln!("Valorant video and editor XML exported; single kills labelled Kill");
            add_apex(app);
            export(app, context, "mixed-export", false);
            PHASE.set(Phase::Mixed);
        }
        Phase::Mixed => {
            if !check_export(app) {
                return false;
            }
            let xml =
                fs::read_to_string(app.library.dir().join("mixed-export/borncut_timeline.xml"))
                    .unwrap();
            assert!(xml.contains("Game: Apex Legends") && xml.contains("Game: Valorant"));
            eprintln!("Mixed Apex + Valorant editor XML exported");
            return true;
        }
    }
    false
}

fn export(app: &mut App, context: &ComponentContext<App>, folder: &str, video: bool) {
    let settings = &mut app.project.export;
    settings.out_dir = Some(app.library.dir().join(folder));
    settings.youtube = video;
    settings.vertical = false;
    settings.discord = false;
    settings.timeline = true;
    settings.copy_media = false;
    app.update(Message::ExportStart, context);
    assert!(app.pending_export.is_some());
}

fn check_export(app: &App) -> bool {
    if app.pending_export.is_some() || app.export.running() {
        return false;
    }
    assert!(matches!(
        app.export.state(),
        Some(export_job::State::Exported { .. })
    ));
    true
}

fn add_apex(app: &mut App) {
    let project = Project::load(Path::new(
        &std::env::var_os("BORNCUT_SCENARIO_APEX").unwrap(),
    ))
    .unwrap();
    let mut shot = project
        .included_shots()
        .into_iter()
        .find(|shot| {
            project
                .file(&shot.source)
                .is_some_and(|file| file.game == GameId::Apex && file.exists())
        })
        .unwrap()
        .clone();
    let mut file = project.file(&shot.source).unwrap().clone();
    file.id = "mixed-apex-source".into();
    shot.source = file.id.clone();
    shot.id = "mixed-apex-shot".into();
    app.project.files.push(file);
    app.project.shots.push(shot);
}

fn write_clicks(path: &Path) {
    let hz = 48_000u32;
    let frames = hz * 22;
    let bytes = frames * 2;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(hz.to_le_bytes());
    wav.extend((2 * hz).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(bytes.to_le_bytes());
    for sample in 0..frames {
        let phase = sample % (hz / 2);
        let value = if phase < 960 {
            let decay = (960 - phase) as f64 / 960.0;
            (decay
                * 20_000.0
                * (std::f64::consts::TAU * 160.0 * f64::from(phase) / f64::from(hz)).sin())
                as i16
        } else {
            0
        };
        wav.extend(value.to_le_bytes());
    }
    fs::write(path, wav).unwrap();
}
