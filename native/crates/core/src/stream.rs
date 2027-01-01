//! Fetches a finished YouTube video or stream (or a time range of it) as a clip.
//!
//! yt-dlp resolves the video. When YouTube offers an HLS playlist, only the segments that cover
//! the range are downloaded (several at once) and joined by FFmpeg without re-encoding; otherwise
//! yt-dlp downloads the file. Every remote value is data: the only part of a link that reaches a
//! command line is the validated video id, always after `--`, and no shell is involved.
//!
//! Partial data lives in a `.partial-*` folder beside the target and the finished file appears
//! only by rename. A network failure keeps the folder so the next attempt continues; cancel and
//! every other failure remove it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::music::{YOUTUBE_HOSTS, parse_progress_percent, safe_media_stem};
use crate::proc::{CancelWatcher, JobGuard, hidden_command, hidden_command_below_normal};
use crate::ytdlp::{
    AttemptError, BLOCKED_MESSAGE, Failure, RetryError, RetrySchedule, RetryStatus, SLEEP_REQUESTS,
    with_sign_in_retry,
};
use crate::{CancelFlag, tail_of};

/// Segments downloaded at the same time.
const WORKERS: usize = 8;
/// Segments fetched ahead of the one being written; bounds memory.
const AHEAD: usize = 16;
const ATTEMPTS: usize = 6;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(120);
const PROG_PREFIX: &str = "__BORNCUT_PROG__";
const MAX_METADATA: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Cancelled,
    /// Retry continues where it stopped.
    Network,
    NeedsUpdate,
    MissingTools,
    /// Live, private, members only, removed or age restricted.
    Unavailable,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamError {
    pub kind: ErrorKind,
    pub message: String,
    pub details: String,
}

impl StreamError {
    fn new(kind: ErrorKind, message: &str, details: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.to_string(),
            details: details.into(),
        }
    }

    fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "Cancelled", "")
    }

    fn failed(details: impl Into<String>) -> Self {
        Self::new(ErrorKind::Failed, "Couldn't download the video.", details)
    }

    fn network(details: impl Into<String>) -> Self {
        Self::new(ErrorKind::Network, "Network error.", details)
    }
}

/// Progress of a video download for the Clips panel card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Progress {
    /// Download percent, or `None` while joining.
    Percent(Option<f64>),
    /// YouTube's sign-in check is being retried: `Trying again (2 of 5)`.
    Retrying(RetryStatus),
}

// ---------------------------------------------------------------------------
// Links and times
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub id: String,
    /// Seconds from a `t=` in the link.
    pub start: Option<f64>,
}

/// The canonical address of a video; built only from a validated id.
pub fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

fn valid_id(id: &str) -> bool {
    (6..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Accepts watch, live, shorts and youtu.be links on the YouTube hosts.
pub fn parse_link(input: &str) -> Option<Link> {
    let text = input.trim();
    if text.len() > 2048 || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let rest = text.strip_prefix("https://")?;
    let (host, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, tail) = match host.split_once('?') {
        Some(_) => return None,
        None => (host.to_ascii_lowercase(), tail),
    };
    if !YOUTUBE_HOSTS.contains(&host.as_str()) {
        return None;
    }
    let (tail, fragment) = tail.split_once('#').unwrap_or((tail, ""));
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let value = |name: &str| {
        query
            .split('&')
            .chain(fragment.split('&'))
            .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
    };
    let path = path.trim_end_matches('/');
    let id = if host == "youtu.be" {
        path
    } else if path == "watch" {
        value("v")?
    } else {
        path.strip_prefix("live/")
            .or_else(|| path.strip_prefix("shorts/"))?
    };
    valid_id(id).then(|| Link {
        id: id.to_string(),
        start: value("t").or_else(|| value("start")).and_then(parse_time),
    })
}

/// `1:20:00`, `80:00`, `4800`, or the `1h20m0s` form of `t=`.
pub fn parse_time(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.len() > 32 {
        return None;
    }
    let number = |part: &str| -> Option<f64> {
        (!part.is_empty()
            && part.len() <= 9
            && part.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        .then(|| part.parse::<f64>().ok())
        .flatten()
    };
    if text.contains(':') {
        let parts: Vec<&str> = text.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        let mut total = 0.0;
        for (index, part) in parts.iter().enumerate() {
            let value = number(part)?;
            if index > 0 && value >= 60.0 {
                return None;
            }
            total = total * 60.0 + value;
        }
        return Some(total);
    }
    if text.ends_with(['h', 'm', 's']) {
        let mut total = 0.0;
        let mut digits = String::new();
        for c in text.chars() {
            let scale = match c {
                'h' => 3600.0,
                'm' => 60.0,
                's' => 1.0,
                _ => {
                    digits.push(c);
                    continue;
                }
            };
            total += number(&digits)? * scale;
            digits.clear();
        }
        return digits.is_empty().then_some(total);
    }
    number(text)
}

/// `1:20:00` or `3:05`.
pub fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ---------------------------------------------------------------------------
// Lookup
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Tools {
    pub ytdlp: PathBuf,
    pub qjs: PathBuf,
    pub ffmpeg: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub id: String,
    /// The playlist address when the format is HLS.
    pub playlist: Option<String>,
    has_audio: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    pub id: String,
    pub title: String,
    pub duration: f64,
    pub video: Format,
    pub audio: Option<Format>,
    pub bytes_per_second: f64,
}

impl VideoInfo {
    pub fn estimate_bytes(&self, start: f64, end: f64) -> u64 {
        ((end - start).max(0.0) * self.bytes_per_second) as u64
    }
}

fn base_args(qjs: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--ignore-config",
        "--no-playlist",
        "--encoding",
        "utf-8",
        "--no-js-runtimes",
        "--js-runtimes",
    ]
    .map(OsString::from)
    .to_vec();
    args.push(format!("quickjs:{}", qjs.display()).into());
    args
}

/// The lookup arguments. `quick` skips the player script, which takes about 20 s to solve and is
/// not needed for the HLS formats.
pub fn lookup_args(qjs: &Path, id: &str, quick: bool) -> Vec<OsString> {
    lookup_args_slow(qjs, id, quick, false)
}

fn lookup_args_slow(qjs: &Path, id: &str, quick: bool, retry: bool) -> Vec<OsString> {
    let mut args = base_args(qjs);
    if quick {
        args.extend(["--extractor-args", "youtube:player_skip=js"].map(OsString::from));
    }
    if retry {
        args.extend(SLEEP_REQUESTS.map(OsString::from));
    }
    args.extend(["--dump-single-json", "--"].map(OsString::from));
    args.push(watch_url(id).into());
    args
}

/// A short message for yt-dlp's error output.
pub fn classify_failure(output: &str) -> StreamError {
    use crate::ytdlp::{self, Failure};
    let details = tail_of(output, 2000);
    let unavailable =
        |message: &str| StreamError::new(ErrorKind::Unavailable, message, details.clone());
    match ytdlp::classify(output) {
        Failure::DiskFull => StreamError::new(ErrorKind::Failed, "Not enough disk space.", details),
        Failure::Private => unavailable("This video is private."),
        Failure::MembersOnly => unavailable("This video is for members only."),
        Failure::AgeRestricted => unavailable("Age-restricted videos aren't supported."),
        Failure::NotStarted => unavailable("This stream hasn't started."),
        Failure::Live => unavailable("This stream is still live."),
        Failure::TooLong | Failure::TooLarge | Failure::Other => StreamError::failed(details),
        Failure::Unavailable => unavailable("This video is not available."),
        Failure::SignIn => unavailable(BLOCKED_MESSAGE),
        Failure::Network => StreamError::network(details),
        Failure::NeedsUpdate => StreamError::new(
            ErrorKind::NeedsUpdate,
            "Update yt-dlp and try again.",
            details,
        ),
    }
}

/// Reads yt-dlp's JSON. Refuses what cannot be fetched without an account or is not finished.
pub fn parse_info(json: &str, id: &str) -> Result<VideoInfo, StreamError> {
    let value: Value = serde_json::from_str(json.trim())
        .map_err(|error| StreamError::failed(error.to_string()))?;
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let num = |v: &Value, key: &str| v.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let refuse = |message: &str| Err(StreamError::new(ErrorKind::Unavailable, message, ""));
    if text(&value, "id") != id {
        return Err(StreamError::failed("yt-dlp reported another video"));
    }
    if value.get("is_live").and_then(Value::as_bool) == Some(true) {
        return refuse("This stream is still live.");
    }
    match text(&value, "live_status").as_str() {
        "is_live" => return refuse("This stream is still live."),
        "is_upcoming" => return refuse("This stream hasn't started."),
        "post_live" => return refuse("YouTube is still processing this stream."),
        _ => {}
    }
    match text(&value, "availability").as_str() {
        "private" => return refuse("This video is private."),
        "subscriber_only" | "premium_only" => return refuse("This video is for members only."),
        "needs_auth" => return refuse("This video needs a sign-in."),
        _ => {}
    }
    if num(&value, "age_limit") >= 18.0 {
        return refuse("Age-restricted videos aren't supported.");
    }
    let duration = num(&value, "duration");
    if !duration.is_finite() || duration <= 0.0 {
        return refuse("This video has no length.");
    }
    let formats: &[Value] = value
        .get("formats")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let hls = |f: &Value| text(f, "protocol").starts_with("m3u8");
    let direct = |f: &Value| matches!(text(f, "protocol").as_str(), "https" | "http");
    let format = |f: &Value| Format {
        id: text(f, "format_id"),
        playlist: hls(f)
            .then(|| text(f, "url"))
            .filter(|url| youtube_media_host(url)),
        has_audio: !matches!(text(f, "acodec").as_str(), "" | "none"),
    };
    let usable = |f: &Value| valid_format_id(&text(f, "format_id")) && (hls(f) || direct(f));
    let height = |f: &Value| num(f, "height") as u32;
    // 60 fps first, then H.264, then size; HLS of the same kind wins because it fetches ranges.
    let rank = |f: &Value| {
        (
            height(f) <= 1080,
            num(f, "fps") >= 50.0,
            text(f, "vcodec").starts_with("avc1"),
            if height(f) <= 1080 {
                i64::from(height(f))
            } else {
                -i64::from(height(f))
            },
            hls(f),
            num(f, "tbr") as i64,
        )
    };
    let video = formats
        .iter()
        .filter(|f| usable(f) && !matches!(text(f, "vcodec").as_str(), "" | "none"))
        .max_by_key(|f| rank(f))
        .ok_or_else(|| StreamError::failed("No video format"))?;
    let language = |f: &Value| {
        f.get("language_preference")
            .and_then(Value::as_i64)
            .unwrap_or(-1)
    };
    let audio_only = |f: &&Value| usable(f) && text(f, "vcodec") == "none";
    let chosen = format(video);
    // The list is ordered worst to best, so the last of equal keys is the best one.
    let audio = if hls(video) && !chosen.has_audio {
        formats
            .iter()
            .filter(audio_only)
            .filter(|f| hls(f))
            .max_by_key(|f| language(f))
    } else if !chosen.has_audio {
        formats
            .iter()
            .filter(audio_only)
            .filter(|f| direct(f))
            .max_by_key(|f| (language(f), text(f, "ext") == "m4a", num(f, "abr") as i64))
    } else {
        None
    };
    // HLS bit rates are peaks; the single file of the same size and rate states its length.
    let sibling = formats
        .iter()
        .filter(|f| {
            direct(f)
                && height(f) == height(video)
                && num(f, "fps") == num(video, "fps")
                && text(f, "vcodec") == text(video, "vcodec")
        })
        .map(|f| num(f, "filesize").max(num(f, "filesize_approx")))
        .fold(0.0, f64::max);
    let video_rate = if sibling > 0.0 {
        sibling / duration
    } else if num(video, "tbr") > 0.0 {
        num(video, "tbr") * 125.0
    } else {
        750_000.0
    };
    Ok(VideoInfo {
        id: id.to_string(),
        title: text(&value, "title")
            .chars()
            .filter(|c| {
                !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .take(140)
            .collect(),
        duration,
        video: chosen,
        audio: audio.map(format),
        // A margin for the estimate, plus 160 kbps of audio.
        bytes_per_second: video_rate * 1.1 + 20_000.0,
    })
}

fn valid_format_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Runs a hidden child in its own job, feeding stdout lines to `line`. Returns whether it
/// succeeded and the end of stderr.
fn run(
    mut command: Command,
    cancel: &CancelFlag,
    timeout: Option<Duration>,
    mut line: impl FnMut(&str),
) -> Result<(bool, String), StreamError> {
    if cancel.is_cancelled() {
        return Err(StreamError::cancelled());
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, job) = JobGuard::spawn(&mut command, true).map_err(|error| {
        if cancel.is_cancelled() {
            StreamError::cancelled()
        } else {
            StreamError::new(
                ErrorKind::MissingTools,
                "A download tool could not start.",
                error.to_string(),
            )
        }
    })?;
    let job = Arc::new(job);
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, Some(job.clone()), cancel.clone());
    let done = Arc::new(AtomicBool::new(false));
    let timer = timeout.map(|limit| {
        let (done, job) = (Arc::clone(&done), job.clone());
        std::thread::spawn(move || {
            let started = Instant::now();
            while !done.load(Ordering::SeqCst) {
                if started.elapsed() > limit {
                    job.terminate();
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        })
    });
    let errors = std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = stderr.read(&mut buffer) {
            tail.extend_from_slice(&buffer[..read]);
            if tail.len() > 32 * 1024 {
                tail.drain(..tail.len() - 32 * 1024);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    let mut reader = BufReader::new(stdout);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader
            .by_ref()
            .take(MAX_METADATA as u64 + 1)
            .read_until(b'\n', &mut raw)
        {
            Ok(0) | Err(_) => break,
            Ok(size) if size > MAX_METADATA => {
                job.terminate();
                break;
            }
            Ok(_) => line(String::from_utf8_lossy(&raw).trim_end_matches(['\r', '\n'])),
        }
    }
    let status = child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .wait();
    watcher.finish();
    done.store(true, Ordering::SeqCst);
    let timed_out = timer.is_some_and(|timer| timer.join().unwrap_or(false));
    let errors = errors.join().unwrap_or_default();
    if cancel.is_cancelled() {
        return Err(StreamError::cancelled());
    }
    if timed_out {
        return Err(StreamError::network("Timed out"));
    }
    Ok((status.is_ok_and(|status| status.success()), errors))
}

/// Title, length and formats of a video.
pub fn lookup(tools: &Tools, id: &str, cancel: &CancelFlag) -> Result<VideoInfo, StreamError> {
    lookup_with_schedule(tools, id, cancel, &RetrySchedule::standard(), |_| {})
}

/// Like [`lookup`], retrying YouTube's sign-in block with `schedule` and reporting each retry.
pub fn lookup_with_schedule(
    tools: &Tools,
    id: &str,
    cancel: &CancelFlag,
    schedule: &RetrySchedule,
    mut on_retry: impl FnMut(RetryStatus),
) -> Result<VideoInfo, StreamError> {
    if !valid_id(id) {
        return Err(StreamError::failed("Invalid video id"));
    }
    if !tools.ytdlp.is_file() || !tools.qjs.is_file() {
        return Err(StreamError::new(
            ErrorKind::MissingTools,
            "yt-dlp or QuickJS is missing.",
            "",
        ));
    }
    let ask = |quick: bool, retry: bool| -> Result<VideoInfo, AttemptError<StreamError>> {
        let mut command = hidden_command(&tools.ytdlp);
        command.args(lookup_args_slow(&tools.qjs, id, quick, retry));
        let mut json = String::new();
        let (ok, errors) = match run(command, cancel, Some(LOOKUP_TIMEOUT), |line| {
            if line.starts_with('{') && json.is_empty() {
                json = line.to_string();
            }
        }) {
            Ok(result) => result,
            Err(error) if error.kind == ErrorKind::Cancelled => {
                return Err(AttemptError::Cancelled);
            }
            Err(error) => return Err(AttemptError::Other(error)),
        };
        if !ok || json.is_empty() {
            let error = classify_failure(&errors);
            return Err(if crate::ytdlp::classify(&errors) == Failure::SignIn {
                AttemptError::SignIn(error)
            } else {
                AttemptError::Other(error)
            });
        }
        parse_info(&json, id).map_err(AttemptError::Other)
    };
    let attempt = |number: u32, _total: u32| -> Result<VideoInfo, AttemptError<StreamError>> {
        let retry = number > 1;
        match ask(true, retry) {
            Ok(info) if info.video.playlist.is_some() => Ok(info),
            Err(AttemptError::Cancelled) => Err(AttemptError::Cancelled),
            Err(AttemptError::SignIn(error)) => Err(AttemptError::SignIn(error)),
            Err(AttemptError::Other(error))
                if matches!(error.kind, ErrorKind::Cancelled | ErrorKind::Unavailable) =>
            {
                Err(AttemptError::Other(error))
            }
            _ => ask(false, retry),
        }
    };
    match with_sign_in_retry(cancel, schedule, &mut on_retry, attempt) {
        Ok(info) => Ok(info),
        Err(RetryError::Cancelled) => Err(StreamError::cancelled()),
        Err(RetryError::Other(error)) | Err(RetryError::SignIn(error)) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// Download
// ---------------------------------------------------------------------------

/// Downloads one address; replaced in tests.
pub type Fetcher = Arc<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

pub fn http_fetcher() -> Fetcher {
    Arc::new(|url| crate::tools::http_get_bytes(url, 16 * 1024 * 1024, youtube_media_host))
}

fn youtube_media_host(url: &str) -> bool {
    let Some((host, _)) = url
        .strip_prefix("https://")
        .and_then(|url| url.split_once('/'))
    else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    (host == "googlevideo.com" || host.ends_with(".googlevideo.com"))
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub tools: Tools,
    pub info: VideoInfo,
    pub start: f64,
    pub end: f64,
    /// The YouTube output folder.
    pub dir: PathBuf,
}

/// Where a clip came from, kept in the project.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SourceLink {
    pub url: String,
    pub start: f64,
    pub end: f64,
}

pub type SourceLinks = BTreeMap<String, SourceLink>;

#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    pub path: PathBuf,
    pub link: SourceLink,
    pub reused: bool,
}

impl Request {
    pub fn whole(&self) -> bool {
        self.start == 0.0 && self.end == self.info.duration
    }

    fn stamp(&self) -> String {
        let clock = |s: f64| {
            let millis = (s * 1000.0).round() as u64;
            let t = millis / 1000;
            let clock = format!("{}.{:02}.{:02}", t / 3600, t / 60 % 60, t % 60);
            if millis.is_multiple_of(1000) {
                clock
            } else {
                format!("{clock}.{:03}", millis % 1000)
            }
        };
        format!("{}-{}", clock(self.start), clock(self.end))
    }

    /// `Title [id h.mm.ss-h.mm.ss].mp4`.
    pub fn target(&self) -> PathBuf {
        self.dir.join(format!(
            "{} [{} {}].mp4",
            safe_media_stem(&self.info.title),
            self.info.id,
            self.stamp()
        ))
    }

    /// The same video and range already saved, under whatever title it had then.
    pub fn existing(&self) -> Option<PathBuf> {
        let suffix = format!(" [{} {}].mp4", self.info.id, self.stamp());
        fs::read_dir(&self.dir)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().ends_with(&suffix))
            })
    }

    fn work_dir(&self) -> PathBuf {
        self.dir
            .join(format!(".partial-{} {}", self.info.id, self.stamp()))
    }

    /// Bytes of free space the download needs: the parts and the joined file exist together.
    pub fn space_needed(&self) -> u64 {
        let end = if !self.info.uses_playlists()
            && !self.whole()
            && self.end - self.start >= self.info.duration * 0.2
        {
            self.info.duration
        } else {
            self.end - self.start
        };
        self.info
            .estimate_bytes(0.0, end)
            .saturating_mul(21)
            .saturating_div(10)
            .saturating_add(200_000_000)
    }
}

impl VideoInfo {
    fn uses_playlists(&self) -> bool {
        self.video.playlist.is_some()
            && (self.video.has_audio
                || self.audio.is_none()
                || self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.playlist.is_some()))
    }
}

/// Free bytes on the volume that holds `dir` or its nearest existing parent.
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let existing = dir.ancestors().find(|path| path.is_dir())?;
    let wide: Vec<u16> = existing.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: a NUL-terminated path and one output value.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// Downloads the range into `request.dir`. Reports percent, then `None` while joining.
pub fn fetch(
    request: &Request,
    get: &Fetcher,
    cancel: &CancelFlag,
    mut progress: impl FnMut(Option<f64>),
) -> Result<Fetched, StreamError> {
    fetch_with_schedule(request, get, cancel, &RetrySchedule::standard(), |event| {
        if let Progress::Percent(percent) = event {
            progress(percent);
        }
    })
}

/// Like [`fetch`], retrying YouTube's sign-in block with `schedule` and reporting each retry.
pub fn fetch_with_schedule(
    request: &Request,
    get: &Fetcher,
    cancel: &CancelFlag,
    schedule: &RetrySchedule,
    mut progress: impl FnMut(Progress),
) -> Result<Fetched, StreamError> {
    let link = SourceLink {
        url: watch_url(&request.info.id),
        start: request.start,
        end: request.end,
    };
    if !valid_id(&request.info.id)
        || !valid_format_id(&request.info.video.id)
        || request
            .info
            .audio
            .as_ref()
            .is_some_and(|audio| !valid_format_id(&audio.id))
        || !(request.start.is_finite()
            && request.end.is_finite()
            && request.start >= 0.0
            && request.end > request.start)
        || request.end > request.info.duration
    {
        return Err(StreamError::failed("Invalid range"));
    }
    if cancel.is_cancelled() {
        return Err(StreamError::cancelled());
    }
    fs::create_dir_all(&request.dir).map_err(save_error)?;
    // A second window must never resume, publish, or remove the same work directory.
    let lock_dir = request
        .dir
        .parent()
        .unwrap_or(&request.dir)
        .join(".borncut-download-locks");
    fs::create_dir_all(&lock_dir).map_err(save_error)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_dir.join(format!("{} {}", request.info.id, request.stamp())))
        .map_err(save_error)?;
    lock.try_lock().map_err(|error| {
        StreamError::new(
            ErrorKind::Failed,
            "This range is already being downloaded.",
            error.to_string(),
        )
    })?;
    if let Some(path) = request.existing() {
        return Ok(Fetched {
            path,
            link,
            reused: true,
        });
    }
    if free_space(&request.dir).is_some_and(|free| free < request.space_needed()) {
        return Err(StreamError::new(
            ErrorKind::Failed,
            "Not enough disk space.",
            "",
        ));
    }
    let work = request.work_dir();
    fs::create_dir_all(&work).map_err(|error| {
        StreamError::new(
            ErrorKind::Failed,
            "Couldn't save the video.",
            error.to_string(),
        )
    })?;
    let result = build(request, get, cancel, &work, schedule, &mut progress).and_then(|made| {
        if cancel.is_cancelled() {
            return Err(StreamError::cancelled());
        }
        let target = crate::free_output_path(&request.target());
        let wide = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                wide(&made).as_ptr(),
                wide(&target).as_ptr(),
                0,
            )
        } == 0
        {
            return Err(save_error(std::io::Error::last_os_error()));
        }
        Ok(target)
    });
    if !matches!(&result, Err(error) if error.kind == ErrorKind::Network) {
        remove_work(&work);
    }
    result.map(|path| Fetched {
        path,
        link,
        reused: false,
    })
}

fn save_error(error: std::io::Error) -> StreamError {
    StreamError::new(
        ErrorKind::Failed,
        "Couldn't save the video.",
        error.to_string(),
    )
}

fn remove_work(work: &Path) {
    for _ in 0..20 {
        if fs::remove_dir_all(work).is_ok() || !work.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn build(
    request: &Request,
    get: &Fetcher,
    cancel: &CancelFlag,
    work: &Path,
    schedule: &RetrySchedule,
    progress: &mut dyn FnMut(Progress),
) -> Result<PathBuf, StreamError> {
    let info = &request.info;
    let out = work.join("joined.mp4");
    let playlists = info
        .video
        .playlist
        .as_ref()
        .filter(|_| info.uses_playlists());
    let Some(video_url) = playlists else {
        return with_ytdlp(request, cancel, work, schedule, progress);
    };
    let video = segments(get, video_url, request.start, request.end)?;
    let audio = info
        .audio
        .as_ref()
        .and_then(|a| a.playlist.as_ref())
        .map(|url| segments(get, url, request.start, request.end))
        .transpose()?;
    // Video is almost all of the bytes.
    let share = if audio.is_some() { 0.95 } else { 1.0 };
    let audio_file = work.join("audio.part");
    let mut audio_start = None;
    if let Some(list) = &audio {
        download(get, list, &audio_file, cancel, &mut |done| {
            progress(Progress::Percent(Some(done * (1.0 - share) * 100.0)));
        })?;
        audio_start = packed_audio_start(&audio_file);
    }
    let video_file = work.join("video.part");
    download(get, &video, &video_file, cancel, &mut |done| {
        progress(Progress::Percent(Some(
            (1.0 - share + done * share) * 100.0,
        )));
    })?;
    progress(Progress::Percent(None));

    let mut args: Vec<OsString> = vec!["-i".into(), video_file.clone().into()];
    if audio.is_some() {
        // Each input is shifted to start at zero; the offset puts the audio back where it was.
        let video_start = media_start(&request.tools.ffmpeg, &video_file, cancel)?;
        let offset = match audio_start {
            Some(at) => at - video_start,
            None => media_start(&request.tools.ffmpeg, &audio_file, cancel)? - video_start,
        };
        let offset = if offset.abs() < 5.0 { offset } else { 0.0 };
        args.extend(["-itsoffset".into(), format!("{offset:.6}").into()]);
        args.extend(["-i".into(), audio_file.into()]);
        args.extend(["-map", "0:v:0", "-map", "1:a:0"].map(OsString::from));
    }
    args.extend([
        "-t".into(),
        format!("{:.3}", request.end - video.from).into(),
    ]);
    mux(&request.tools.ffmpeg, args, &out, cancel)?;
    Ok(out)
}

fn mux(
    ffmpeg: &Path,
    inputs: Vec<OsString>,
    out: &Path,
    cancel: &CancelFlag,
) -> Result<(), StreamError> {
    let mut command = hidden_command_below_normal(ffmpeg);
    command
        .args(["-hide_banner", "-nostdin", "-y", "-loglevel", "error"])
        .args(inputs)
        .args([
            "-c",
            "copy",
            "-avoid_negative_ts",
            "make_zero",
            "-movflags",
            "+faststart",
        ])
        .arg(out);
    let (ok, errors) = run(command, cancel, None, |_| {})?;
    if ok && out.is_file() {
        Ok(())
    } else {
        Err(StreamError::failed(tail_of(&errors, 2000)))
    }
}

fn media_start(ffmpeg: &Path, file: &Path, cancel: &CancelFlag) -> Result<f64, StreamError> {
    let mut command = hidden_command_below_normal(ffmpeg);
    command.args(["-hide_banner", "-i"]).arg(file);
    let (_, errors) = run(command, cancel, None, |_| {})?;
    Ok(errors
        .split_once("start: ")
        .and_then(|(_, rest)| rest.split([',', '\n']).next())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0.0))
}

/// The yt-dlp arguments for a video without usable playlists.
pub fn download_args(request: &Request, work: &Path, section: bool) -> Vec<OsString> {
    download_args_slow(request, work, section, false)
}

fn download_args_slow(request: &Request, work: &Path, section: bool, retry: bool) -> Vec<OsString> {
    let info = &request.info;
    let mut args = base_args(&request.tools.qjs);
    let format = match &info.audio {
        Some(audio) => format!("{}+{}", info.video.id, audio.id),
        None => info.video.id.clone(),
    };
    args.extend(
        [
            "--newline",
            "--progress",
            "--no-mtime",
            "--socket-timeout",
            "30",
            "--merge-output-format",
            "mp4",
            "--progress-template",
        ]
        .map(OsString::from),
    );
    if retry {
        args.extend(SLEEP_REQUESTS.map(OsString::from));
    }
    args.push(format!("download:{PROG_PREFIX}%(progress._percent_str)s").into());
    args.extend(["--format".into(), format.into()]);
    if let Some(dir) = request.tools.ffmpeg.parent() {
        args.extend(["--ffmpeg-location".into(), dir.into()]);
    }
    if section {
        args.push("--download-sections".into());
        args.push(format!("*{:.3}-{:.3}", request.start, request.end).into());
    }
    args.extend(["--paths".into(), work.into()]);
    args.extend(["--output", "source.%(ext)s", "--"].map(OsString::from));
    args.push(watch_url(&info.id).into());
    args
}

/// yt-dlp's section download reads at about playback speed, so a large part of a video is taken
/// by downloading all of it and cutting here.
fn with_ytdlp(
    request: &Request,
    cancel: &CancelFlag,
    work: &Path,
    schedule: &RetrySchedule,
    progress: &mut dyn FnMut(Progress),
) -> Result<PathBuf, StreamError> {
    let section = !request.whole() && (request.end - request.start) < request.info.duration * 0.2;
    let shared = std::cell::RefCell::new(&mut *progress);
    let result = with_sign_in_retry(
        cancel,
        schedule,
        |status| shared.borrow_mut()(Progress::Retrying(status)),
        |attempt, total| {
            let mut command = hidden_command(&request.tools.ytdlp);
            command.args(download_args_slow(request, work, section, attempt > 1));
            if attempt > 1 {
                shared.borrow_mut()(Progress::Retrying(RetryStatus { attempt, total }));
                let _ = fs::remove_file(work.join("source.mp4"));
                let _ = fs::remove_file(work.join("source.mp4.part"));
            }
            let (ok, errors) = match run(command, cancel, None, |line| {
                if let Some(percent) = line
                    .strip_prefix(PROG_PREFIX)
                    .and_then(parse_progress_percent)
                {
                    shared.borrow_mut()(Progress::Percent(Some(percent)));
                }
            }) {
                Ok(result) => result,
                Err(error) if error.kind == ErrorKind::Cancelled => {
                    return Err(AttemptError::Cancelled);
                }
                Err(error) => return Err(AttemptError::Other(error)),
            };
            if !ok {
                let error = classify_failure(&errors);
                return Err(if crate::ytdlp::classify(&errors) == Failure::SignIn {
                    AttemptError::SignIn(error)
                } else {
                    AttemptError::Other(error)
                });
            }
            let source = work.join("source.mp4");
            if !source.is_file() {
                return Err(AttemptError::Other(StreamError::failed(
                    "yt-dlp finished without a file",
                )));
            }
            Ok(())
        },
    );
    match result {
        Ok(()) => {}
        Err(RetryError::Cancelled) => return Err(StreamError::cancelled()),
        Err(RetryError::Other(error)) | Err(RetryError::SignIn(error)) => return Err(error),
    }
    let source = work.join("source.mp4");
    if section || request.whole() {
        return Ok(source);
    }
    progress(Progress::Percent(None));
    let out = work.join("joined.mp4");
    let args = vec![
        "-ss".into(),
        format!("{:.3}", request.start).into(),
        "-i".into(),
        source.into(),
        "-t".into(),
        format!("{:.3}", request.end - request.start).into(),
    ];
    mux(&request.tools.ffmpeg, args, &out, cancel)?;
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
struct Segments {
    /// The init segment of fragmented MP4 playlists first, then the parts in order.
    urls: Vec<String>,
    /// Video time where the first part starts.
    from: f64,
}

fn segments(get: &Fetcher, url: &str, start: f64, end: f64) -> Result<Segments, StreamError> {
    let body = fetch_retry(get, url, &AtomicBool::new(false)).map_err(StreamError::network)?;
    parse_playlist(&String::from_utf8_lossy(&body), start, end)
}

fn parse_playlist(text: &str, start: f64, end: f64) -> Result<Segments, StreamError> {
    let bad = |why: &str| Err(StreamError::failed(format!("Unsupported playlist: {why}")));
    let (mut urls, mut from) = (Vec::new(), None);
    let (mut at, mut length, mut init) = (0.0f64, None, None);
    for line in text.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("#EXTINF:") {
            length = value.split(',').next().and_then(|v| v.parse::<f64>().ok());
        } else if line.starts_with("#EXT-X-KEY") && !line.contains("METHOD=NONE") {
            return bad("encrypted");
        } else if let Some(value) = line.strip_prefix("#EXT-X-MAP:URI=\"") {
            init = value.split('"').next().map(str::to_owned);
        } else if !line.is_empty() && !line.starts_with('#') {
            let Some(seconds) = length.take() else {
                return bad("a part without a length");
            };
            let next = at + seconds;
            if next > start + 0.05 && at < end - 0.05 {
                from.get_or_insert(at);
                urls.push(line.to_string());
            }
            at = next;
        }
    }
    let Some(from) = from else {
        return bad("no parts in the range");
    };
    if let Some(init) = init {
        urls.insert(0, init);
    }
    if !urls.iter().all(|url| url.starts_with("https://")) {
        return bad("address");
    }
    Ok(Segments { urls, from })
}

fn fetch_retry(get: &Fetcher, url: &str, stop: &AtomicBool) -> Result<Vec<u8>, String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match get(url) {
            Ok(bytes) => return Ok(bytes),
            Err(error) if attempt >= ATTEMPTS || stop.load(Ordering::SeqCst) => return Err(error),
            // 0.5, 1, 2, 4 and 8 s: rides out a short loss of the connection.
            Err(_) => std::thread::sleep(Duration::from_millis(250 << attempt)),
        }
    }
}

/// Removes the ID3 tag that starts each packed audio part.
fn strip_id3(bytes: &[u8]) -> &[u8] {
    if bytes.len() < 10 || &bytes[..3] != b"ID3" {
        return bytes;
    }
    let size = bytes[6..10]
        .iter()
        .fold(0usize, |size, b| (size << 7) | usize::from(b & 0x7f));
    bytes.get(10 + size..).unwrap_or(&[])
}

/// The time of the first packed audio part, from its ID3 tag.
fn id3_time(bytes: &[u8]) -> Option<f64> {
    const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
    let head = &bytes[..bytes.len().min(512)];
    let at = head.windows(OWNER.len()).position(|w| w == OWNER)? + OWNER.len();
    let value = u64::from_be_bytes(head.get(at..at + 8)?.try_into().ok()?);
    Some(value as f64 / 90_000.0)
}

fn packed_audio_start(file: &Path) -> Option<f64> {
    let text = fs::read_to_string(file.with_extension("start")).ok()?;
    text.trim().parse().ok()
}

/// Appends the parts to `file` in order. `file.state` records how far it got, so a second run
/// continues after the last whole part.
fn download(
    get: &Fetcher,
    list: &Segments,
    file: &Path,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
) -> Result<(), StreamError> {
    let io = |error: std::io::Error| {
        StreamError::new(
            ErrorKind::Failed,
            "Couldn't save the video.",
            error.to_string(),
        )
    };
    let state = file.with_extension("state");
    let total = list.urls.len();
    let (mut done, length) = fs::read_to_string(&state)
        .ok()
        .and_then(|text| {
            let mut words = text.split_whitespace();
            let done: usize = words.next()?.parse().ok()?;
            let length: u64 = words.next()?.parse().ok()?;
            let count: usize = words.next()?.parse().ok()?;
            let have = fs::metadata(file).ok()?.len();
            (count == total && done <= total && have >= length).then_some((done, length))
        })
        .unwrap_or((0, 0));
    let mut out = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file)
        .map_err(io)?;
    out.set_len(length).map_err(io)?;
    out.seek(SeekFrom::Start(length)).map_err(io)?;
    let mut length = length;

    // Detached threads: cancelling returns at once even while a read is still waiting.
    let urls = Arc::new(list.urls.clone());
    let next = Arc::new(AtomicUsize::new(done));
    let written = Arc::new(AtomicUsize::new(done));
    let stop = Arc::new(AtomicBool::new(false));
    let (send, receive) = channel();
    for _ in 0..WORKERS.min(total.saturating_sub(done)) {
        let (urls, next, written, stop) = (
            Arc::clone(&urls),
            Arc::clone(&next),
            Arc::clone(&written),
            Arc::clone(&stop),
        );
        let (send, get) = (send.clone(), Arc::clone(get));
        std::thread::spawn(move || {
            loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                if index >= urls.len() {
                    return;
                }
                while index >= written.load(Ordering::SeqCst) + AHEAD {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let part = fetch_retry(&get, &urls[index], &stop);
                if send.send((index, part)).is_err() {
                    return;
                }
            }
        });
    }
    drop(send);
    let mut waiting: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut result = Ok(());
    progress(done as f64 / total.max(1) as f64);
    while done < total {
        if cancel.is_cancelled() {
            result = Err(StreamError::cancelled());
            break;
        }
        match receive.recv_timeout(Duration::from_millis(50)) {
            Ok((index, Ok(part))) => {
                waiting.insert(index, part);
            }
            Ok((_, Err(error))) => {
                result = Err(StreamError::network(error));
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                result = Err(StreamError::failed("The download stopped early"));
                break;
            }
        }
        while let Some(part) = waiting.remove(&done) {
            if done == 0
                && let Some(at) = id3_time(&part)
            {
                fs::write(file.with_extension("start"), format!("{at:.6}")).map_err(io)?;
            }
            let bytes = strip_id3(&part);
            out.write_all(bytes).map_err(io)?;
            length += bytes.len() as u64;
            done += 1;
            written.store(done, Ordering::SeqCst);
            fs::write(&state, format!("{done} {length} {total}")).map_err(io)?;
            progress(done as f64 / total as f64);
        }
    }
    stop.store(true, Ordering::SeqCst);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_media_addresses_include_manifests_and_segment_hosts() {
        for host in [
            "manifest.googlevideo.com",
            "rr1---sn-example.googlevideo.com",
        ] {
            assert!(youtube_media_host(&format!("https://{host}/part")));
        }
        for url in [
            "http://manifest.googlevideo.com/part",
            "https://googlevideo.com.example/part",
            "https://evil@manifest.googlevideo.com/part",
            "https://127.0.0.1/part",
        ] {
            assert!(!youtube_media_host(url));
        }
    }

    #[test]
    fn links_of_every_kind_give_the_id_and_start() {
        for link in [
            "https://www.youtube.com/watch?v=abcdefghijk",
            "https://youtube.com/watch?list=x&v=abcdefghijk",
            "https://m.youtube.com/live/abcdefghijk?si=zz",
            "https://music.youtube.com/watch?v=abcdefghijk",
            "https://www.youtube.com/shorts/abcdefghijk/",
            " https://youtu.be/abcdefghijk \n",
        ] {
            assert_eq!(parse_link(link).unwrap().id, "abcdefghijk", "{link}");
        }
        let start = |link: &str| parse_link(link).unwrap().start;
        assert_eq!(start("https://youtu.be/abcdefghijk?t=90"), Some(90.0));
        assert_eq!(
            start("https://www.youtube.com/watch?v=abcdefghijk&t=1h2m3s"),
            Some(3723.0)
        );
        for bad in [
            "http://youtu.be/abcdefghijk",
            "https://example.com/watch?v=abcdefghijk",
            "https://youtube.com.evil.test/watch?v=abcdefghijk",
            "https://user@youtube.com/watch?v=abcdefghijk",
            "https://www.youtube.com/playlist?list=abcdefghijk",
            "https://www.youtube.com/watch?v=../../x",
            "https://youtu.be/abc def",
            "--exec=calc",
        ] {
            assert_eq!(parse_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn times_are_read_in_three_forms() {
        assert_eq!(parse_time("1:20:00"), Some(4800.0));
        assert_eq!(parse_time("80:00"), Some(4800.0));
        assert_eq!(parse_time("4800"), Some(4800.0));
        for bad in ["", "1:99", "a", "-3", "1:2:3:4", "1h2", "inf", "nan"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(format_time(4800.0), "1:20:00");
        assert_eq!(format_time(65.4), "1:05");
    }

    fn json(extra: &str, formats: &str) -> String {
        format!(r#"{{"id":"abcdefghijk","title":"T","duration":600,{extra}"formats":[{formats}]}}"#)
    }

    fn video(id: &str, protocol: &str, height: u32, fps: u32, codec: &str) -> String {
        format!(
            r#"{{"format_id":"{id}","protocol":"{protocol}","height":{height},"fps":{fps},"vcodec":"{codec}","acodec":"none","url":"https://manifest.googlevideo.com/{id}"}}"#
        )
    }

    fn audio(id: &str, protocol: &str, preference: i32) -> String {
        format!(
            r#"{{"format_id":"{id}","protocol":"{protocol}","vcodec":"none","language_preference":{preference},"ext":"m4a","url":"https://manifest.googlevideo.com/{id}"}}"#
        )
    }

    #[test]
    fn sixty_frames_and_h264_are_preferred_up_to_1080p() {
        let formats = [
            video("1440", "m3u8_native", 1440, 60, "avc1.1"),
            video("1080p30", "m3u8_native", 1080, 30, "avc1.1"),
            video("720p60", "m3u8_native", 720, 60, "avc1.1"),
            video("vp9", "m3u8_native", 1080, 60, "vp09"),
            video("299", "https", 1080, 60, "avc1.2"),
            video("312", "m3u8_native", 1080, 60, "avc1.2"),
            audio("dub", "m3u8_native", -1),
            audio("orig", "m3u8_native", 10),
        ]
        .join(",");
        let info = parse_info(&json("", &formats), "abcdefghijk").unwrap();
        assert_eq!(info.video.id, "312");
        assert_eq!(info.audio.unwrap().id, "orig");
        let only_slow_1080 = [
            video("1080p30", "https", 1080, 30, "avc1.1"),
            video("720p60", "https", 720, 60, "avc1.1"),
            audio("140", "https", -1),
        ]
        .join(",");
        let info = parse_info(&json("", &only_slow_1080), "abcdefghijk").unwrap();
        assert_eq!(info.video.id, "720p60");
        assert_eq!(info.video.playlist, None);
    }

    #[test]
    fn unfinished_and_restricted_videos_are_refused() {
        for extra in [
            r#""live_status":"is_live","#,
            r#""live_status":"is_upcoming","#,
            r#""availability":"private","#,
            r#""availability":"subscriber_only","#,
            r#""age_limit":18,"#,
        ] {
            let error = parse_info(&json(extra, ""), "abcdefghijk").unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unavailable, "{extra}");
        }
        for (text, kind) in [
            ("ERROR: Private video", ErrorKind::Unavailable),
            (
                "ERROR: Join this channel to get access",
                ErrorKind::Unavailable,
            ),
            ("ERROR: Sign in to confirm your age", ErrorKind::Unavailable),
            ("ERROR: Video unavailable", ErrorKind::Unavailable),
            (
                "ERROR: [Errno 11001] getaddrinfo failed",
                ErrorKind::Network,
            ),
            ("ERROR: Unable to extract nsig", ErrorKind::NeedsUpdate),
        ] {
            assert_eq!(classify_failure(text).kind, kind, "{text}");
        }
    }

    #[test]
    fn a_range_takes_only_the_parts_that_cover_it() {
        let list = "#EXTM3U\n#EXTINF:6.0,\nhttps://x/0\n#EXTINF:6.0,\nhttps://x/1\n#EXTINF:6.0,\nhttps://x/2\n#EXTINF:6.0,\nhttps://x/3\n";
        let parts = parse_playlist(list, 7.0, 18.0).unwrap();
        assert_eq!(parts.urls, ["https://x/1", "https://x/2"]);
        assert_eq!(parts.from, 6.0);
        assert!(parse_playlist("#EXTINF:6,\nfile:///c:/x\n", 0.0, 5.0).is_err());
    }

    #[test]
    fn packed_audio_tags_give_the_time_and_are_removed() {
        let owner = b"com.apple.streaming.transportStreamTimestamp\0";
        let mut frame = b"PRIV\0\0\0\x35\0\0".to_vec();
        frame.extend_from_slice(owner);
        frame.extend_from_slice(&900_000u64.to_be_bytes());
        let mut bytes = b"ID3\x04\0\0\0\0\0".to_vec();
        bytes.push(frame.len() as u8);
        bytes.extend(frame);
        bytes.extend_from_slice(b"AAC");
        assert_eq!(id3_time(&bytes), Some(10.0));
        assert_eq!(strip_id3(&bytes), b"AAC");
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("borncut-stream-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn list(count: usize) -> Segments {
        Segments {
            urls: (0..count).map(|i| format!("https://x/{i}")).collect(),
            from: 0.0,
        }
    }

    fn part(url: &str) -> Vec<u8> {
        format!("[{}]", url.rsplit('/').next().unwrap()).into_bytes()
    }

    #[test]
    fn a_network_failure_keeps_the_parts_and_the_next_run_continues() {
        let dir = temp("resume");
        let file = dir.join("video.part");
        let broken: Fetcher = Arc::new(|url| {
            if url.ends_with("/20") {
                Err("HTTP 500".into())
            } else {
                Ok(part(url))
            }
        });
        let cancel = CancelFlag::new();
        let error = download(&broken, &list(30), &file, &cancel, &mut |_| {}).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Network);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let working: Fetcher = Arc::new(move |url| {
            seen.lock().unwrap().push(url.to_string());
            Ok(part(url))
        });
        download(&working, &list(30), &file, &cancel, &mut |_| {}).unwrap();
        let expected: String = (0..30).map(|i| format!("[{i}]")).collect();
        assert_eq!(fs::read_to_string(&file).unwrap(), expected);
        assert!(!asked.lock().unwrap().contains(&"https://x/0".to_string()));
        let _ = fs::remove_dir_all(dir);
    }

    fn request(dir: &Path, playlist: bool) -> Request {
        Request {
            tools: Tools {
                ytdlp: dir.join("yt-dlp.exe"),
                qjs: dir.join("qjs.exe"),
                ffmpeg: dir.join("ffmpeg.exe"),
            },
            info: VideoInfo {
                id: "abcdefghijk".into(),
                title: "ไทย 日本語 🎮 ../a:b*?".into(),
                duration: 600.0,
                video: Format {
                    id: "312".into(),
                    playlist: playlist.then(|| "https://x/list".into()),
                    has_audio: true,
                },
                audio: None,
                bytes_per_second: 1000.0,
            },
            start: 60.0,
            end: 120.0,
            dir: dir.join("out"),
        }
    }

    #[test]
    fn names_are_safe_and_a_saved_range_is_reused() {
        let dir = temp("names");
        let request = request(&dir, true);
        let name = request.target();
        assert_eq!(name.parent(), Some(request.dir.as_path()));
        let name = name.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("ไทย 日本語 🎮"), "{name}");
        assert!(
            name.ends_with("[abcdefghijk 0.01.00-0.02.00].mp4"),
            "{name}"
        );
        fs::create_dir_all(&request.dir).unwrap();
        let old = request
            .dir
            .join("Old title [abcdefghijk 0.01.00-0.02.00].mp4");
        fs::write(&old, b"x").unwrap();
        let never: Fetcher = Arc::new(|_| panic!("no network for a saved range"));
        let got = fetch(&request, &never, &CancelFlag::new(), |_| {}).unwrap();
        assert!(got.reused);
        assert_eq!(got.path, old);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancel_removes_the_partial_folder_and_publishes_nothing() {
        let dir = temp("cancel");
        let request = request(&dir, true);
        let cancel = CancelFlag::new();
        let flag = cancel.clone();
        let get: Fetcher = Arc::new(move |url| {
            if url.ends_with("list") {
                let parts: String = (0..100)
                    .map(|i| format!("#EXTINF:6,\nhttps://x/{i}\n"))
                    .collect();
                return Ok(parts.into_bytes());
            }
            flag.cancel();
            std::thread::sleep(Duration::from_secs(5));
            Ok(vec![0])
        });
        let started = Instant::now();
        let error = fetch(&request, &get, &cancel, |_| {}).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_link_is_the_last_argument_after_the_separator() {
        let dir = PathBuf::from("C:/x");
        let request = request(&dir, false);
        for args in [
            lookup_args(&request.tools.qjs, "abcdefghijk", true),
            download_args(&request, &dir, true),
        ] {
            assert_eq!(args[0], "--ignore-config");
            assert_eq!(args[args.len() - 2], "--");
            assert_eq!(
                args[args.len() - 1],
                "https://www.youtube.com/watch?v=abcdefghijk"
            );
        }
    }
}
