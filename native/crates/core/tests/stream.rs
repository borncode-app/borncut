//! Video downloads through the fake yt-dlp: lookup, refusal, download, retry and cancel.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use borncut_core::CancelFlag;
use borncut_core::stream::{
    ErrorKind, Fetcher, Progress, Request, Tools, fetch, fetch_with_schedule, lookup,
    lookup_with_schedule,
};
use borncut_core::ytdlp::{BLOCKED_MESSAGE, RetrySchedule, RetryStatus};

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

const PLAYLIST_INFO: &str = r#"{"id":"abcdefghijk","title":"Clip","duration":600,"formats":[
{"format_id":"299","protocol":"m3u8","url":"https://rr1.googlevideo.com/videoplayback?id=1","height":1080,"fps":60,"vcodec":"avc1","acodec":"none"},
{"format_id":"140","protocol":"m3u8","url":"https://rr1.googlevideo.com/videoplayback?id=2","ext":"m4a","vcodec":"none","acodec":"mp4a"}]}"#;

fn fast_retry() -> RetrySchedule {
    RetrySchedule::new(5, [Duration::from_millis(10); 4])
}

fn reset_calls(dir: &std::path::Path) {
    let _ = fs::remove_file(dir.join("run_count.txt"));
    let _ = fs::remove_file(dir.join("calls.log"));
}

fn calls(dir: &std::path::Path) -> Vec<String> {
    fs::read_to_string(dir.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn has_slow_requests(call: &str) -> bool {
    call.contains("--sleep-requests 1")
}

#[test]
fn lookup_sign_in_retry_passes_on_attempt_three_and_slows_only_retries() {
    let (dir, tools) = setup(
        "lookup-retry-pass",
        Some(INFO),
        "mode=ok\nsequence=signin,signin",
    );
    let mut retries = Vec::new();
    let info = lookup_with_schedule(&tools, ID, &CancelFlag::new(), &fast_retry(), |status| {
        retries.push(status)
    })
    .unwrap();
    assert_eq!(info.id, ID);
    let log = calls(&dir);
    assert_eq!(
        log.len(),
        4,
        "two sign-in attempts, then quick and full lookup: {log:?}"
    );
    assert!(!has_slow_requests(&log[0]), "{}", log[0]);
    assert!(
        log[1..].iter().all(|call| has_slow_requests(call)),
        "{log:?}"
    );
    assert_eq!(
        retries,
        vec![
            RetryStatus {
                attempt: 2,
                total: 5
            },
            RetryStatus {
                attempt: 3,
                total: 5
            }
        ]
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lookup_always_blocked_uses_exactly_five_attempts_and_the_network_message() {
    let (dir, tools) = setup("lookup-retry-blocked", Some(INFO), "mode=signin");
    let mut retries = Vec::new();
    let error = lookup_with_schedule(&tools, ID, &CancelFlag::new(), &fast_retry(), |status| {
        retries.push(status)
    })
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable);
    assert_eq!(error.message, BLOCKED_MESSAGE);
    let log = calls(&dir);
    assert_eq!(log.len(), 5, "{log:?}");
    assert!(!has_slow_requests(&log[0]), "{}", log[0]);
    assert!(
        log[1..].iter().all(|call| has_slow_requests(call)),
        "{log:?}"
    );
    assert_eq!(retries.len(), 4);
    assert_eq!(
        retries[0],
        RetryStatus {
            attempt: 2,
            total: 5
        }
    );
    assert_eq!(
        retries[3],
        RetryStatus {
            attempt: 5,
            total: 5
        }
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lookup_other_error_on_attempt_two_stops() {
    let (dir, tools) = setup(
        "lookup-retry-other",
        Some(INFO),
        "mode=ok\nsequence=signin,private",
    );
    let error =
        lookup_with_schedule(&tools, ID, &CancelFlag::new(), &fast_retry(), |_| {}).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable);
    assert_eq!(error.message, "This video is private.");
    let log = calls(&dir);
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(!has_slow_requests(&log[0]));
    assert!(has_slow_requests(&log[1]));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lookup_normal_first_success_makes_one_call_without_slow_requests() {
    let (dir, tools) = setup("lookup-retry-first", Some(PLAYLIST_INFO), "mode=ok");
    let info = lookup_with_schedule(&tools, ID, &CancelFlag::new(), &fast_retry(), |_| {
        panic!("no retry on first success")
    })
    .unwrap();
    assert!(info.video.playlist.is_some());
    let log = calls(&dir);
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(!has_slow_requests(&log[0]));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lookup_cancel_during_a_retry_pause_is_immediate() {
    let (dir, tools) = setup("lookup-retry-cancel", Some(INFO), "mode=signin");
    let cancel = CancelFlag::new();
    let flag = cancel.clone();
    let watch = dir.clone();
    let timer = std::thread::spawn(move || {
        let started = Instant::now();
        while !watch.join("calls.log").exists() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(150));
        flag.cancel();
    });
    let started = Instant::now();
    let error = lookup_with_schedule(
        &tools,
        ID,
        &cancel,
        &RetrySchedule::new(5, [Duration::from_secs(10); 4]),
        |_| {},
    )
    .unwrap_err();
    let _ = timer.join();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancel waited for the pause"
    );
    assert_eq!(calls(&dir).len(), 1);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn download_sign_in_retry_passes_on_attempt_three_and_reports_retries() {
    let (dir, tools) = setup("download-retry-pass", Some(INFO), "mode=ok");
    let request = request(&dir, &tools);
    reset_calls(&dir);
    fs::write(
        dir.join("fake-ytdlp.cfg"),
        "mode=ok\nsequence=signin,signin",
    )
    .unwrap();
    let mut events = Vec::new();
    let fetched = fetch_with_schedule(
        &request,
        &no_network(),
        &CancelFlag::new(),
        &fast_retry(),
        |event| events.push(event),
    )
    .unwrap();
    assert!(fetched.path.is_file());
    let log = calls(&dir);
    assert_eq!(log.len(), 3, "{log:?}");
    assert!(!has_slow_requests(&log[0]), "{}", log[0]);
    assert!(
        log[1..].iter().all(|call| has_slow_requests(call)),
        "{log:?}"
    );
    assert!(events.contains(&Progress::Retrying(RetryStatus {
        attempt: 2,
        total: 5
    })));
    assert!(events.contains(&Progress::Retrying(RetryStatus {
        attempt: 3,
        total: 5
    })));
    assert!(events.contains(&Progress::Percent(Some(40.0))));
    assert!(events.contains(&Progress::Percent(Some(100.0))));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn download_always_blocked_uses_all_five_attempts_cleans_up_and_returns_the_network_message() {
    let (dir, tools) = setup("download-retry-blocked", Some(INFO), "mode=ok");
    let request = request(&dir, &tools);
    reset_calls(&dir);
    fs::write(dir.join("fake-ytdlp.cfg"), "mode=signin").unwrap();
    let mut events = Vec::new();
    let error = fetch_with_schedule(
        &request,
        &no_network(),
        &CancelFlag::new(),
        &fast_retry(),
        |event| events.push(event),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable);
    assert_eq!(error.message, BLOCKED_MESSAGE);
    let log = calls(&dir);
    assert_eq!(log.len(), 5, "{log:?}");
    assert!(!has_slow_requests(&log[0]), "{}", log[0]);
    assert!(
        log[1..].iter().all(|call| has_slow_requests(call)),
        "{log:?}"
    );
    for attempt in 2..=5 {
        assert!(events.contains(&Progress::Retrying(RetryStatus { attempt, total: 5 })));
    }
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 0);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn download_other_error_on_attempt_two_stops_without_retrying() {
    let (dir, tools) = setup("download-retry-other", Some(INFO), "mode=ok");
    let request = request(&dir, &tools);
    reset_calls(&dir);
    fs::write(
        dir.join("fake-ytdlp.cfg"),
        "mode=ok\nsequence=signin,private",
    )
    .unwrap();
    let error = fetch_with_schedule(
        &request,
        &no_network(),
        &CancelFlag::new(),
        &fast_retry(),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable);
    assert_eq!(error.message, "This video is private.");
    let log = calls(&dir);
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(!has_slow_requests(&log[0]));
    assert!(has_slow_requests(&log[1]));
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 0);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn download_cancel_during_a_retry_pause_is_immediate_and_leaves_nothing() {
    let (dir, tools) = setup("download-retry-cancel", Some(INFO), "mode=ok");
    let request = request(&dir, &tools);
    reset_calls(&dir);
    fs::write(dir.join("fake-ytdlp.cfg"), "mode=signin").unwrap();
    let cancel = CancelFlag::new();
    let flag = cancel.clone();
    let watch = dir.clone();
    let timer = std::thread::spawn(move || {
        let started = Instant::now();
        while !watch.join("calls.log").exists() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(150));
        flag.cancel();
    });
    let started = Instant::now();
    let error = fetch_with_schedule(
        &request,
        &no_network(),
        &cancel,
        &RetrySchedule::new(5, [Duration::from_secs(10); 4]),
        |_| {},
    )
    .unwrap_err();
    let _ = timer.join();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "cancel waited for the pause"
    );
    assert_eq!(calls(&dir).len(), 1, "no retry starts after cancel");
    assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 0);
    let _ = fs::remove_dir_all(dir);
}
