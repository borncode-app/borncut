use super::*;
use crate::stream_add::Msg;

thread_local! {
    static STAGE: Cell<u8> = const { Cell::new(0) };
}

pub(super) fn step(app: &mut App, context: &ComponentContext<App>, mode: &str) -> bool {
    let root = borncut_core::local_data_dir();
    let output = root.join("YouTube");
    let started = || {
        fs::read_dir(&output)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| entry.path().join("source.mp4.part").is_file())
    };
    let stream = |app: &mut App, msg| app.update(Message::Stream(msg), context);
    match STAGE.get() {
        0 => {
            if mode == "dialog" {
                super::loading::narrow_window();
            }
            fs::copy(
                std::env::current_exe()
                    .unwrap()
                    .with_file_name("fake-ytdlp.exe"),
                root.join("yt-dlp.exe"),
            )
            .unwrap();
            fs::write(root.join("qjs.exe"), []).unwrap();
            fs::write(root.join("info.json"), r#"{"id":"abcdefghijk","title":"Test clip","duration":8,"formats":[{"format_id":"22","protocol":"https","height":720,"vcodec":"avc1","acodec":"mp4a"}]}"#).unwrap();
            fs::write(
                root.join("fake-ytdlp.cfg"),
                if mode == "add" {
                    "mode=ok"
                } else {
                    "mode=hang"
                },
            )
            .unwrap();
            app.update(Message::CreateProject, context);
            app.project.export.out_dir = Some(root.clone());
            stream(app, Msg::Open);
            stream(app, Msg::Link("https://youtu.be/abcdefghijk".into()));
            STAGE.set(1);
        }
        1 if mode == "dialog" && app.stream.lookup_ready() => {
            return super::loading::capture("youtube");
        }
        1 if app.stream.lookup_ready() => {
            stream(app, Msg::Closed(true));
            stream(app, Msg::Closed(true));
            assert!(app.stream.running().is_some());
            STAGE.set(2);
        }
        2 if mode == "add" && !app.project.files.is_empty() => {
            assert_eq!(app.project.files.len(), 1);
            let path = app.project.files[0].path.clone();
            assert!(path.is_file());
            assert!(!app.project.links.is_empty());
            app.update(Message::Undo, context);
            assert!(app.project.files.is_empty());
            assert!(path.is_file());
            return true;
        }
        2 if mode != "add" && started() && root.join("download.pids").is_file() => {
            match mode {
                "cancel" => stream(app, Msg::Cancel),
                "switch" => {
                    assert!(app.save_project(context));
                    app.go_home(context);
                    app.update(Message::CreateProject, context);
                }
                "close" => return true,
                _ => panic!("unknown scenario {mode}"),
            }
            STAGE.set(3);
        }
        3 if app.stream.running().is_none()
            && fs::read_dir(&output).is_ok_and(|mut entries| entries.next().is_none()) =>
        {
            assert!(app.project.files.is_empty());
            assert!(fs::read_dir(&output).unwrap().next().is_none());
            return true;
        }
        _ => {}
    }
    false
}
