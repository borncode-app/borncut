//! Video downloads through the fake yt-dlp: lookup, refusal, download, retry and cancel.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use borncut_core::CancelFlag;
use borncut_core::stream::{ErrorKind, Fetcher, Request, Tools, fetch, lookup};

const ID: &str = "abcdefghijk";

const INFO: &str = r#"{"id":"abcdefghijk","title":"Clip","duration":600,"formats":[
{"format_id":"299","protocol":"https","height":1080,"fps":60,"vcodec":"avc1","acodec":"none"},
{"format_id":"140","protocol":"https","ext":"m4a","vcodec":"none","acodec":"mp4a"}]}"#;

fn setup(name: &str, info: Option<&str>, config: &str) -> (PathBuf, Tools) {
    let dir = std::env::temp_dir().join(format!("borncut-fetch-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let tools = Tools {
        ytdlp: dir.join("yt-dlp.exe"),
        qjs: dir.join("qjs.exe"),
        ffmpeg: dir.join("ffmpeg.exe"),
    };
    fs::copy(env!("CARGO_BIN_EXE_fake-ytdlp"), &tools.ytdlp).unwrap();
    fs::write(&tools.qjs, b"").unwrap();
    fs::write(dir.join("fake-ytdlp.cfg"), config).unwrap();
    if let Some(info) = info {
        fs::write(dir.join("info.json"), info).unwrap();
    }
    (dir, tools)
}

fn no_network() -> Fetcher {
    Arc::new(|_| panic!("tests must not use the network"))
}

fn request(dir: &std::path::Path, tools: &Tools) -> Request {
    Request {
        tools: tools.clone(),
        info: lookup(tools, ID, &CancelFlag::new()).unwrap(),
        start: 0.0,
        end: 600.0,
        dir: dir.join("YouTube"),
    }
}

#[test]
fn a_whole_video_is_saved_once_and_then_reused() {
    let (dir, tools) = setup("whole", Some(INFO), "mode=ok");
    let request = request(&dir, &tools);
    assert_eq!(request.info.video.id, "299");
    let mut percents = Vec::new();
    let first = fetch(&request, &no_network(), &CancelFlag::new(), |p| {
        percents.push(p)
    })
    .unwrap();
    assert!(percents.contains(&Some(40.0)));
    assert!(!first.reused && first.path.is_file());
    assert_eq!(
        first.link.url,
        "https://www.youtube.com/watch?v=abcdefghijk"
    );
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 1);
    let again = fetch(&request, &no_network(), &CancelFlag::new(), |_| {}).unwrap();
    assert!(again.reused);
    assert_eq!(again.path, first.path);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_private_video_gets_a_short_message() {
    let (dir, tools) = setup("private", None, "error=ERROR: [youtube] x: Private video");
    let error = lookup(&tools, ID, &CancelFlag::new()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable);
    assert_eq!(error.message, "This video is private.");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn two_ranges_within_the_same_seconds_are_distinct() {
    let (dir, tools) = setup("ranges", Some(INFO), "mode=ok");
    let mut request = request(&dir, &tools);
    request.start = 1.25;
    request.end = 7.25;
    let first = fetch(&request, &no_network(), &CancelFlag::new(), |_| {}).unwrap();
    request.start = 1.5;
    request.end = 7.5;
    let second = fetch(&request, &no_network(), &CancelFlag::new(), |_| {}).unwrap();
    assert_ne!(first.path, second.path);
    assert!(!second.reused);
    assert!(
        fetch(&request, &no_network(), &CancelFlag::new(), |_| {})
            .unwrap()
            .reused
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn offline_keeps_the_partial_file_for_retry() {
    let (dir, tools) = setup("offline", Some(INFO), "mode=offline");
    let request = request(&dir, &tools);
    let error = fetch(&request, &no_network(), &CancelFlag::new(), |_| {}).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Network);
    assert!(request.existing().is_none());
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 1);
    fs::write(dir.join("fake-ytdlp.cfg"), "mode=ok").unwrap();
    assert!(fetch(&request, &no_network(), &CancelFlag::new(), |_| {}).is_ok());
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 1);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cancel_stops_yt_dlp_and_leaves_nothing() {
    let (dir, tools) = setup("cancel", Some(INFO), "mode=hang");
    let request = request(&dir, &tools);
    let cancel = CancelFlag::new();
    let flag = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        flag.cancel();
    });
    let started = Instant::now();
    let error = fetch(&request, &no_network(), &cancel, |_| {}).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 0);
    let _ = fs::remove_dir_all(dir);
}
