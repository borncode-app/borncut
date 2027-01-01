use super::*;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};

thread_local! {
    static STEP: Cell<u8> = const { Cell::new(0) };
    static CAPTURE: RefCell<Option<Child>> = const { RefCell::new(None) };
}

pub(super) fn step(app: &mut App, context: &ComponentContext<App>, mode: &str) -> bool {
    let dir = fixture("BORNCUT_DATA_DIR");
    if mode == "banner" {
        let stage = STEP.get() / 2;
        if stage == 3 {
            return true;
        }
        let name = ["start", "open", "prepare"][usize::from(stage)];
        if STEP.get().is_multiple_of(2) {
            match stage {
                0 => {
                    app.home_generation += 1;
                    app.home_loaded = false;
                    if std::env::var_os("BORNCUT_BANNER_NARROW").is_some() {
                        narrow_window();
                    }
                }
                1 => {
                    let source = fixture("BORNCUT_LOADING_CLIP");
                    app.update(Message::CreateProject, context);
                    app.project.add_file(
                        &source,
                        &media_info(),
                        GameId::Valorant,
                        borncut_core::GameSource::Filename,
                    );
                    assert!(app.save_project(context));
                    let id = app.project.project_id.clone();
                    app.go_home(context);
                    app.ffmpeg = Some(fixture("BORNCUT_LOADING_FFMPEG"));
                    app.update(Message::HomeOpen(id), context);
                    assert!(matches!(app.screen, Screen::Preparing { .. }));
                }
                _ => {
                    app.import.job = None;
                    app.screen = Screen::Preparing {
                        percent: Some(42.0),
                    };
                }
            }
            STEP.set(STEP.get() + 1);
        } else if capture(name) {
            STEP.set(STEP.get() + 1);
        }
        return false;
    }
    if STEP.get() == 0 {
        let source = fixture("BORNCUT_LOADING_CLIP");
        app.ffmpeg = Some(fixture("BORNCUT_LOADING_FFMPEG"));
        match mode {
            "beat" => {
                app.project.music = Some(MusicRef {
                    path: fixture("BORNCUT_LOADING_SONG"),
                    title: String::new(),
                    duration: 8.0,
                    offset: 0.0,
                    end: None,
                    beat_markers: Vec::new(),
                    source_url: None,
                });
                app.start_beat_sync(context);
                assert!(app.beat_worker.is_some());
            }
            "thumbnail" => app.request_preview_frame(&source, 0.0, context),
            "cover" => {
                app.update(Message::CreateProject, context);
                add_shot(app, &source);
                assert!(app.save_project(context));
                app.go_home(context);
                assert!(app.home_worker.is_some());
            }
            "prepare" => {
                app.screen = Screen::Main;
                add_shot(app, &source);
                app.fill_prep_in_background(context);
                assert!(app.prep.is_some());
            }
            _ => panic!("unknown close scenario {mode}"),
        }
        STEP.set(1);
    }
    // The launcher retains the original FFmpeg process handle before allowing close.
    dir.join("close-now").is_file()
}

fn add_shot(app: &mut App, source: &Path) {
    let (id, _) = app.project.add_file(
        source,
        &media_info(),
        GameId::Unknown,
        borncut_core::GameSource::Filename,
    );
    app.project.add_manual_shot(&id).unwrap();
}

pub(super) fn narrow_window() {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
    };
    let window = close_guard::test_handle() as HWND;
    let mut outer = RECT::default();
    let mut client = RECT::default();
    unsafe {
        assert_ne!(GetWindowRect(window, &mut outer), 0);
        assert_ne!(GetClientRect(window, &mut client), 0);
        let frame_width = (outer.right - outer.left) - client.right;
        assert_ne!(
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                0,
                0,
                (920.0 * scale::display_scale()).round() as i32 + frame_width,
                outer.bottom - outer.top,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
            ),
            0
        );
    }
}

pub(super) fn capture(stage: &str) -> bool {
    CAPTURE.with_borrow_mut(|capture| {
        if let Some(child) = capture {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "hidden window capture failed: {status}");
                *capture = None;
                return true;
            }
        } else {
            let script =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/capture-window.ps1");
            let theme = std::env::var("BORNCUT_THEME").unwrap();
            let width = if std::env::var_os("BORNCUT_BANNER_NARROW").is_some() {
                "-920"
            } else {
                ""
            };
            let path = fixture("BORNCUT_BANNER_OUT").join(format!("{stage}-{theme}{width}.png"));
            let child = Command::new("pwsh")
                .creation_flags(0x0800_0000)
                .args(["-NoProfile", "-File"])
                .arg(script)
                .args(["-Mode", "print", "-WindowHandle"])
                .arg(close_guard::test_handle().to_string())
                .arg("-Out")
                .arg(path)
                .spawn()
                .unwrap();
            *capture = Some(child);
        }
        false
    })
}

fn fixture(name: &str) -> PathBuf {
    std::env::var_os(name).unwrap().into()
}

fn media_info() -> borncut_core::MediaInfo {
    borncut_core::MediaInfo {
        duration: 8.0,
        size: 1,
        width: 320,
        height: 180,
        fps: 60.0,
        has_audio: true,
    }
}
