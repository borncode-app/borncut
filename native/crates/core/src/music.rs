//! YouTube song fetch through the official yt-dlp.exe and a QuickJS-NG runtime.
//!
//! Safety rules: only https links on YouTube hosts are accepted, the URL is passed as a separate
//! argument after `--` (never through a shell), user config is ignored, no cookies or browser
//! access are used, playlists are disabled, live streams are rejected, and the result is MP3 in
//! the app's local music folder. Nothing here runs until the user asks for a song, and the
//! downloaded binaries are never bundled or installed system-wide.

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::proc::{CancelWatcher, JobGuard, hidden_command};
use crate::tools::{LOCAL_QUICKJS_NAME, LOCAL_YTDLP_NAME};
use crate::ytdlp::{
    AttemptError, BLOCKED_MESSAGE, RetryError, RetrySchedule, RetryStatus, SLEEP_REQUESTS,
    with_sign_in_retry,
};
use crate::{CancelFlag, local_data_dir, probe_audio_duration, remove_partial_output, tail_of};

/// Longest video accepted as a montage song (20 minutes).
pub const MAX_SONG_SECONDS: f64 = 1200.0;
/// Largest source file yt-dlp may download before converting to MP3.
pub const MAX_SONG_BYTES: u64 = 300 * 1024 * 1024;
/// Accepted YouTube hosts (exact, lower-case).
pub const YOUTUBE_HOSTS: [&str; 5] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
];

const META_PREFIX: &str = "__BORNCUT_META__";
const PROG_PREFIX: &str = "__BORNCUT_PROG__";
const TITLE_LIMIT: usize = 16 * 1024;
const TITLE_OUTPUT_LIMIT: usize = 6 * TITLE_LIMIT + 128;
const TITLE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicErrorKind {
    InvalidUrl,
    MissingTools,
    NeedsUpdate,
    LiveOrTooLong,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MusicError {
    pub kind: MusicErrorKind,
    /// Short user-facing sentence for the InfoBar.
    pub message: String,
    /// Raw yt-dlp output (or other details) for the Details expander.
    pub details: String,
}

impl MusicError {
    fn new(kind: MusicErrorKind, message: impl Into<String>, details: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            details: details.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SongPhase {
    Starting,
    Downloading,
    Converting,
    Saving,
}

impl SongPhase {
    /// Short label for the busy panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "Finding song",
            Self::Downloading => "Downloading",
            Self::Converting => "Converting",
            Self::Saving => "Saving",
        }
    }
}

/// One progress report. `percent` is `None` when the phase has no measured percent (lookup,
/// conversion, saving): the UI then shows a moving bar without a number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FetchProgress {
    pub phase: SongPhase,
    pub percent: Option<f64>,
    /// Set while YouTube's sign-in check is being retried: `Trying again (2 of 5)`.
    pub retry: Option<RetryStatus>,
}

impl FetchProgress {
    /// The text shown on the song panel. A retry notice replaces the phase label and percent.
    pub fn text(&self) -> String {
        match self.retry {
            Some(status) => status.text(),
            None => match self.percent {
                Some(percent) => format!(
                    "{} {}%",
                    self.phase.label(),
                    percent.round().clamp(0.0, 100.0) as i64
                ),
                None => self.phase.label().to_string(),
            },
        }
    }
}

/// Reads the percent from a yt-dlp progress template value such as ` 45.2%`. Returns `None` for
/// anything that is not a finite number (`N/A`, empty, junk), so the caller keeps its last value.
pub fn parse_progress_percent(text: &str) -> Option<f64> {
    let value: f64 = text.trim().trim_end_matches('%').trim().parse().ok()?;
    value.is_finite().then(|| value.clamp(0.0, 100.0))
}

#[derive(Clone, Debug, PartialEq)]
pub struct FetchRequest {
    pub ytdlp: PathBuf,
    pub qjs: PathBuf,
    pub ffmpeg: PathBuf,
    pub music_dir: PathBuf,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FetchedSong {
    pub path: PathBuf,
    pub title: String,
    pub duration: f64,
    pub video_id: String,
    pub source_url: String,
    /// True when the same video was already in the music folder and nothing was downloaded.
    pub reused: bool,
}

/// Validates a YouTube link and returns it trimmed. Only `https://` links on the five YouTube
/// hosts with a single video id are accepted; playlists, live paths and other hosts are refused.
pub fn validate_youtube_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Paste a YouTube link.".to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The link must not contain spaces or control characters.".to_string());
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err("Only https YouTube links are accepted.".to_string());
    };
    let (authority, path_query) = match rest.find(['/', '?', '#']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.contains(':')
    {
        return Err("Only https YouTube links are accepted.".to_string());
    }
    let host = authority.to_ascii_lowercase();
    if !YOUTUBE_HOSTS.contains(&host.as_str()) {
        return Err("Only YouTube links are accepted.".to_string());
    }
    let path_only = path_query.split(['?', '#']).next().unwrap_or("");
    let query = path_query
        .split_once('?')
        .map(|(_, tail)| tail.split('#').next().unwrap_or(""))
        .unwrap_or("");
    if host == "youtu.be" {
        let id = path_only.trim_start_matches('/');
        if !valid_video_id(id) {
            return Err("The link has no video id.".to_string());
        }
        return Ok(trimmed.to_string());
    }
    if path_only == "/watch" {
        let id = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("v="))
            .unwrap_or("");
        if !valid_video_id(id) {
            return Err("The link has no video id.".to_string());
        }
        return Ok(trimmed.to_string());
    }
    if let Some(id) = path_only.strip_prefix("/shorts/") {
        let id = id.trim_end_matches('/');
        if valid_video_id(id) {
            return Ok(trimmed.to_string());
        }
    }
    if path_only.starts_with("/live/") {
        return Err("Live streams are not supported.".to_string());
    }
    if path_only.starts_with("/playlist") {
        return Err("Playlists are not supported. Use a single video link.".to_string());
    }
    Err("The link is not a YouTube video.".to_string())
}

fn valid_video_id(id: &str) -> bool {
    (6..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The video id from a validated link, used to reuse already-fetched songs without the network.
pub fn extract_video_id(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed.strip_prefix("https://")?;
    let (authority, path_query) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.to_ascii_lowercase();
    let path_only = path_query.split(['?', '#']).next().unwrap_or("");
    let query = path_query
        .split_once('?')
        .map(|(_, tail)| tail.split('#').next().unwrap_or(""))
        .unwrap_or("");
    let candidate = if host == "youtu.be" {
        path_only.trim_start_matches('/').to_string()
    } else if host.ends_with("youtube.com") && path_only == "watch" {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("v="))
            .unwrap_or("")
            .to_string()
    } else if let Some(id) = path_only.strip_prefix("shorts/") {
        id.trim_end_matches('/').to_string()
    } else {
        String::new()
    };
    valid_video_id(&candidate).then_some(candidate)
}

/// Turns a video title into a safe file stem: no path separators or reserved characters, no
/// control characters, no trailing dots or spaces, not a reserved Windows device name, and at
/// most 80 characters. Unicode (Thai, emoji, ...) is kept.
pub fn safe_media_stem(title: &str) -> String {
    let mut cleaned = String::with_capacity(title.len());
    let mut last_space = false;
    for ch in title.chars() {
        let c = ch as u32;
        let bad = c < 0x20
            || c == 0x7f
            || ch.is_whitespace()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        if bad {
            if !last_space {
                cleaned.push(' ');
                last_space = true;
            }
        } else {
            cleaned.push(ch);
            last_space = false;
        }
    }
    let mut stem: String = cleaned
        .trim()
        .trim_matches(['.', ' '])
        .chars()
        .take(80)
        .collect();
    stem = stem.trim().trim_matches(['.', ' ']).to_string();
    if stem.is_empty() {
        return "song".to_string();
    }
    let upper = stem.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or("");
    let reserved = matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit());
    if reserved {
        stem.insert(0, '_');
    }
    stem
}

/// Finds `yt-dlp.exe`: beside the app, then the app's local data folder, then PATH.
pub fn find_ytdlp(app_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = app_dir {
        let candidate = dir.join(LOCAL_YTDLP_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let local = local_data_dir().join(LOCAL_YTDLP_NAME);
    if local.is_file() {
        return Some(local);
    }
    search_path(LOCAL_YTDLP_NAME)
}

/// Finds `qjs.exe`: beside yt-dlp, beside the app, in the app's local data folder, then PATH.
pub fn find_qjs(app_dir: Option<&Path>, ytdlp: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = ytdlp.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        candidates.push(dir.join(LOCAL_QUICKJS_NAME));
    }
    if let Some(dir) = app_dir {
        candidates.push(dir.join(LOCAL_QUICKJS_NAME));
    }
    candidates.push(local_data_dir().join(LOCAL_QUICKJS_NAME));
    for candidate in candidates {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    search_path(LOCAL_QUICKJS_NAME)
}

fn search_path(exe_name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// The exact yt-dlp arguments used for a song fetch (everything except the program itself).
pub fn ytdlp_song_args(
    url: &str,
    qjs: &Path,
    ffmpeg_dir: Option<&Path>,
    temp_dir: &Path,
) -> Vec<OsString> {
    ytdlp_song_args_slow(url, qjs, ffmpeg_dir, temp_dir, false)
}

/// Song arguments; `retry` adds `--sleep-requests 1` on sign-in retries only.
fn ytdlp_song_args_slow(
    url: &str,
    qjs: &Path,
    ffmpeg_dir: Option<&Path>,
    temp_dir: &Path,
    retry: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    args.extend(
        [
            "--ignore-config",
            "--no-playlist",
            "--newline",
            "--progress",
            // Without this yt-dlp writes titles in the console code page, which drops Hangul, Kana
            // and most emoji. It must be an argument: environment variables did not change the output.
            "--encoding",
            "utf-8",
            "--no-js-runtimes",
            "--js-runtimes",
        ]
        .map(OsString::from),
    );
    args.push(OsString::from(format!("quickjs:{}", qjs.display())));
    if let Some(dir) = ffmpeg_dir {
        args.push(OsString::from("--ffmpeg-location"));
        args.push(dir.as_os_str().to_owned());
    }
    if retry {
        args.extend(SLEEP_REQUESTS.map(OsString::from));
    }
    args.extend(
        [
            "--match-filter".to_string(),
            format!(
                "!is_live & duration > 0 & duration <= {}",
                MAX_SONG_SECONDS as u64
            ),
            "--max-filesize".to_string(),
            "300M".to_string(),
            "--no-simulate".to_string(),
            "--print".to_string(),
            format!("before_dl:{}%(id)s\t%(title)s\t%(duration)s", META_PREFIX),
            "--progress-template".to_string(),
            format!("download:{PROG_PREFIX}%(progress._percent_str)s"),
            "--extract-audio".to_string(),
            "--audio-format".to_string(),
            "mp3".to_string(),
            "--audio-quality".to_string(),
            "0".to_string(),
            "--paths".to_string(),
        ]
        .map(OsString::from),
    );
    args.push(temp_dir.as_os_str().to_owned());
    args.extend(["--output", "%(id)s.%(ext)s", "--", url].map(OsString::from));
    args
}

/// Looks for an already fetched MP3 for `video_id` in `music_dir`.
pub fn existing_song(music_dir: &Path, video_id: &str) -> Option<PathBuf> {
    let suffix = format!(" [{video_id}].mp3");
    let entries = fs::read_dir(music_dir).ok()?;
    let mut matches: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .map(|name| {
                        let name = name.to_string_lossy();
                        name.len() > suffix.len() && name.ends_with(&suffix)
                    })
                    .unwrap_or(false)
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// Parses one `before_dl` metadata line: `META_PREFIX`, id, title, duration, tab separated. The id
/// is the text before the first tab and the duration the text after the last one, so a title may
/// hold any Unicode text, including tabs. Returns `None` for other lines and for lines without a
/// video id. A duration that is not a number (for example `N/A`) becomes 0.
pub fn parse_meta_line(text: &str) -> Option<(String, String, f64)> {
    let rest = text.strip_prefix(META_PREFIX)?;
    let (id, after_id) = rest.split_once('\t').unwrap_or((rest, ""));
    let (title, duration_text) = after_id.rsplit_once('\t').unwrap_or((after_id, ""));
    let duration = duration_text.trim().parse::<f64>().unwrap_or(0.0);
    let id = id.trim();
    (!id.is_empty()).then(|| (id.to_string(), title.trim().to_string(), duration))
}

fn title_from_song_path(path: &Path, video_id: &str) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    name.strip_suffix(&format!(" [{video_id}].mp3"))
        .unwrap_or("Song")
        .to_string()
}

fn title_sidecar(dir: &Path, video_id: &str) -> Option<PathBuf> {
    if !valid_video_id(video_id) {
        return None;
    }
    // YouTube IDs are case-sensitive; Windows filenames ordinarily are not.
    let mut name = String::from("title-");
    for ch in video_id.chars() {
        if ch.is_ascii_uppercase() {
            name.push('~');
        }
        name.push(ch.to_ascii_lowercase());
    }
    name.push_str(".txt");
    Some(dir.join(name))
}

fn valid_title(title: &str) -> Option<&str> {
    let title = title.trim();
    (!title.is_empty()
        && title != "NA"
        && title != "N/A"
        && title.len() <= TITLE_LIMIT
        && !title
            .chars()
            .any(|ch| (ch.is_control() && ch != '\t') || ch == '\u{fffd}'))
    .then_some(title)
}

fn read_cached_title(dir: &Path, video_id: &str) -> Option<String> {
    let path = title_sidecar(dir, video_id)?;
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let mut title = String::new();
    fs::File::open(path)
        .ok()?
        .take(TITLE_LIMIT as u64 + 1)
        .read_to_string(&mut title)
        .ok()?;
    if title.len() > TITLE_LIMIT {
        return None;
    }
    valid_title(&title).map(str::to_owned)
}

fn save_cached_title(dir: &Path, video_id: &str, title: &str) {
    use std::io::Write;

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let (Some(path), Some(title)) = (title_sidecar(dir, video_id), valid_title(title)) else {
        return;
    };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".song-title-{}-{sequence}.tmp", std::process::id()));
    let Ok(mut file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
    else {
        return;
    };
    let written = file.write_all(title.as_bytes()).is_ok();
    drop(file);
    // Publish by replacing the directory entry, never by opening a pre-existing sidecar for writing.
    if !written || fs::rename(&temp, path).is_err() {
        let _ = fs::remove_file(temp);
    }
}

fn title_lookup_command(req: &FetchRequest, video_id: &str) -> Command {
    let mut command = hidden_command(&req.ytdlp);
    command.args([
        "--ignore-config",
        "--no-playlist",
        "--simulate",
        "--skip-download",
        "--no-cache-dir",
        "--ignore-no-formats-error",
        "--encoding",
        "utf-8",
        "--socket-timeout",
        "3",
        "--retries",
        "0",
        "--extractor-retries",
        "0",
        "--no-js-runtimes",
        "--js-runtimes",
    ]);
    command.arg(format!("quickjs:{}", req.qjs.display()));
    command.args(["--print", "%(id)s\t%(title)j", "--"]);
    command.arg(format!("https://www.youtube.com/watch?v={video_id}"));
    command
}

fn lookup_title(
    mut command: Command,
    video_id: &str,
    cancel: &CancelFlag,
    timeout: Duration,
) -> Option<String> {
    if cancel.is_cancelled() {
        return None;
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let job = JobGuard::attach(&child);
    let stdout = child.stdout.take().expect("piped stdout");
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let result = stdout
            .take(TITLE_OUTPUT_LIMIT as u64 + 1)
            .read_to_end(&mut output);
        let _ = send.send(result.ok().map(|_| output));
    });
    let started = Instant::now();
    let mut output = None;
    while !cancel.is_cancelled() && started.elapsed() < timeout {
        if output.is_none() {
            match receive.try_recv() {
                Ok(Some(bytes)) => output = Some(bytes),
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => return None,
            Ok(Some(_)) if output.is_some() => {
                let bytes = output?;
                if bytes.len() > TITLE_OUTPUT_LIMIT {
                    return None;
                }
                let text = std::str::from_utf8(&bytes).ok()?;
                let (id, json) = text.trim_end_matches(['\r', '\n']).split_once('\t')?;
                if id != video_id {
                    return None;
                }
                let title: String = serde_json::from_str(json).ok()?;
                return valid_title(&title).map(str::to_owned);
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn check_song_cancelled(cancel: &CancelFlag) -> Result<(), MusicError> {
    if cancel.is_cancelled() {
        return Err(MusicError::new(MusicErrorKind::Cancelled, "Cancelled", ""));
    }
    Ok(())
}

fn resolve_cached_title(
    dir: &Path,
    path: &Path,
    video_id: &str,
    cancel: &CancelFlag,
    refresh: impl FnOnce() -> Option<String>,
) -> Result<String, MusicError> {
    if let Some(title) = read_cached_title(dir, video_id) {
        return Ok(title);
    }
    let refreshed = refresh();
    check_song_cancelled(cancel)?;
    if let Some(title) = refreshed {
        save_cached_title(dir, video_id, &title);
        return Ok(title);
    }
    // A concurrent fetch may have populated the title while this attempt was offline.
    Ok(read_cached_title(dir, video_id).unwrap_or_else(|| title_from_song_path(path, video_id)))
}

/// Classifies yt-dlp output into a short user message and whether updating may fix it.
pub fn classify_ytdlp_failure(output: &str) -> (&'static str, MusicErrorKind) {
    use crate::ytdlp::{self, Failure};
    match ytdlp::classify(output) {
        Failure::DiskFull => ("Not enough disk space.", MusicErrorKind::Failed),
        Failure::Private => ("This video is private.", MusicErrorKind::Failed),
        Failure::MembersOnly => ("This video is for members only.", MusicErrorKind::Failed),
        Failure::AgeRestricted => (
            "Age-restricted videos aren't supported.",
            MusicErrorKind::Failed,
        ),
        Failure::NotStarted | Failure::Live => (
            "Live streams are not supported.",
            MusicErrorKind::LiveOrTooLong,
        ),
        Failure::TooLong => (
            "The song is too long. Choose a video up to 20 minutes.",
            MusicErrorKind::LiveOrTooLong,
        ),
        Failure::TooLarge => ("The song file is too large.", MusicErrorKind::LiveOrTooLong),
        Failure::Unavailable => ("This video is not available.", MusicErrorKind::Failed),
        Failure::SignIn => (BLOCKED_MESSAGE, MusicErrorKind::Failed),
        Failure::Network => ("Network error.", MusicErrorKind::Failed),
        Failure::NeedsUpdate => (
            "yt-dlp could not read this video. Update yt-dlp and try again.",
            MusicErrorKind::NeedsUpdate,
        ),
        Failure::Other => {
            if output.to_ascii_lowercase().contains("unsupported url") {
                (
                    "This link is not a supported video.",
                    MusicErrorKind::Failed,
                )
            } else {
                ("Couldn't fetch the song.", MusicErrorKind::Failed)
            }
        }
    }
}

struct TempSongDir {
    path: PathBuf,
}

impl TempSongDir {
    fn create() -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("borncut-song-{}-{n}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Ok(Self { path })
    }
}

impl Drop for TempSongDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Downloads a song as MP3 into `req.music_dir`. The returned path is never an existing file
/// unless the same video was already fetched (`reused = true`). Title sidecars are kept beside
/// the songs they describe, so this never touches BornCut's profile folders.
pub fn fetch_song(
    req: &FetchRequest,
    cancel: &CancelFlag,
    on_progress: impl FnMut(FetchProgress),
) -> Result<FetchedSong, MusicError> {
    fetch_song_with_schedule(req, cancel, on_progress, &RetrySchedule::standard())
}

/// Like [`fetch_song`] with an explicit retry schedule (tests inject short pauses).
pub fn fetch_song_with_schedule(
    req: &FetchRequest,
    cancel: &CancelFlag,
    on_progress: impl FnMut(FetchProgress),
    schedule: &RetrySchedule,
) -> Result<FetchedSong, MusicError> {
    let title_dir = req.music_dir.clone();
    fetch_song_with_title_dir(req, cancel, on_progress, &title_dir, schedule)
}

fn fetch_song_with_title_dir(
    req: &FetchRequest,
    cancel: &CancelFlag,
    mut on_progress: impl FnMut(FetchProgress),
    title_dir: &Path,
    schedule: &RetrySchedule,
) -> Result<FetchedSong, MusicError> {
    let url = validate_youtube_url(&req.url)
        .map_err(|message| MusicError::new(MusicErrorKind::InvalidUrl, message, ""))?;
    check_song_cancelled(cancel)?;
    let requested_id = extract_video_id(&url).ok_or_else(|| {
        MusicError::new(MusicErrorKind::InvalidUrl, "The link has no video id.", "")
    })?;
    if let Some(existing) = existing_song(&req.music_dir, &requested_id) {
        let title = resolve_cached_title(title_dir, &existing, &requested_id, cancel, || {
            if req.ytdlp.is_file() && req.qjs.is_file() {
                on_progress(FetchProgress {
                    phase: SongPhase::Starting,
                    percent: None,
                    retry: None,
                });
                lookup_title(
                    title_lookup_command(req, &requested_id),
                    &requested_id,
                    cancel,
                    TITLE_LOOKUP_TIMEOUT,
                )
            } else {
                None
            }
        })?;
        let duration = probe_audio_duration(&req.ffmpeg, &existing).unwrap_or(0.0);
        check_song_cancelled(cancel)?;
        on_progress(FetchProgress {
            phase: SongPhase::Saving,
            percent: None,
            retry: None,
        });
        return Ok(FetchedSong {
            path: existing,
            title,
            duration,
            video_id: requested_id,
            source_url: url,
            reused: true,
        });
    }
    if !req.ytdlp.is_file() || !req.qjs.is_file() {
        let missing = if !req.ytdlp.is_file() {
            "yt-dlp is missing."
        } else {
            "QuickJS is missing."
        };
        return Err(MusicError::new(
            MusicErrorKind::MissingTools,
            missing,
            format!(
                "yt-dlp: {}\nQuickJS: {}\nUse Get yt-dlp to download both.",
                req.ytdlp.display(),
                req.qjs.display()
            ),
        ));
    }
    let progress = std::cell::RefCell::new(&mut on_progress);
    let result = with_sign_in_retry(
        cancel,
        schedule,
        |status| {
            progress.borrow_mut()(FetchProgress {
                phase: SongPhase::Starting,
                percent: None,
                retry: Some(status),
            });
        },
        |attempt, total| {
            let retry = (attempt > 1).then_some(RetryStatus { attempt, total });
            fetch_song_attempt(
                req,
                &url,
                &requested_id,
                cancel,
                &mut **progress.borrow_mut(),
                title_dir,
                retry,
            )
        },
    );
    match result {
        Ok(song) => Ok(song),
        Err(RetryError::Cancelled) => {
            Err(MusicError::new(MusicErrorKind::Cancelled, "Cancelled", ""))
        }
        Err(RetryError::Other(error)) | Err(RetryError::SignIn(error)) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_song_attempt(
    req: &FetchRequest,
    url: &str,
    requested_id: &str,
    cancel: &CancelFlag,
    on_progress: &mut dyn FnMut(FetchProgress),
    title_dir: &Path,
    retry: Option<RetryStatus>,
) -> Result<FetchedSong, AttemptError<MusicError>> {
    let temp = TempSongDir::create().map_err(|error| {
        AttemptError::Other(MusicError::new(
            MusicErrorKind::Failed,
            "Couldn't fetch the song.",
            error,
        ))
    })?;
    let ffmpeg_dir = req
        .ffmpeg
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty());
    let args = ytdlp_song_args_slow(url, &req.qjs, ffmpeg_dir, &temp.path, retry.is_some());
    on_progress(FetchProgress {
        phase: SongPhase::Starting,
        percent: None,
        retry,
    });
    let mut command = hidden_command(&req.ytdlp);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        AttemptError::Other(MusicError::new(
            MusicErrorKind::MissingTools,
            "yt-dlp could not start.",
            error.to_string(),
        ))
    })?;
    let job = JobGuard::attach(&child).map(Arc::new);
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(AttemptError::Other(MusicError::new(
            MusicErrorKind::Failed,
            "Couldn't fetch the song.",
            "yt-dlp output pipes unavailable",
        )));
    };
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, job, cancel.clone());

    let stderr_text = Arc::new(Mutex::new(String::new()));
    let stderr_clone = Arc::clone(&stderr_text);
    let stderr_reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut collected = String::new();
        let mut buffer = [0u8; 4096];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    collected.push_str(&String::from_utf8_lossy(&buffer[..read]));
                    if collected.len() > 32 * 1024 {
                        let keep_from = collected.len() - 32 * 1024;
                        let boundary = (keep_from..collected.len())
                            .find(|&index| collected.is_char_boundary(index))
                            .unwrap_or(collected.len());
                        collected.drain(..boundary);
                    }
                }
            }
        }
        if let Ok(mut guard) = stderr_clone.lock() {
            *guard = collected;
        }
    });

    let mut meta: Option<(String, String, f64)> = None;
    let mut stdout_tail = String::new();
    let mut converting = false;
    let mut last_percent = -1i32;
    {
        // Read bytes and decode each line lossily: one stray byte must not end the loop and lose
        // the title that follows it.
        let mut reader = BufReader::new(stdout);
        let mut raw_line: Vec<u8> = Vec::new();
        loop {
            raw_line.clear();
            match reader.read_until(b'\n', &mut raw_line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&raw_line);
                    let text = line.trim_end_matches(['\r', '\n']);
                    if let Some(parsed) = parse_meta_line(text) {
                        meta = Some(parsed);
                    } else if let Some(rest) = text.strip_prefix(PROG_PREFIX) {
                        // Malformed or `N/A` values are ignored: the bar keeps its last state.
                        if let Some(percent) = parse_progress_percent(rest) {
                            let stepped = percent as i32;
                            if stepped != last_percent {
                                last_percent = stepped;
                                on_progress(FetchProgress {
                                    phase: SongPhase::Downloading,
                                    percent: Some(percent),
                                    retry: None,
                                });
                            }
                            if percent >= 99.9 && !converting {
                                converting = true;
                                on_progress(FetchProgress {
                                    phase: SongPhase::Converting,
                                    percent: None,
                                    retry: None,
                                });
                            }
                        }
                    } else {
                        if text.contains("[ExtractAudio]") && !converting {
                            converting = true;
                            on_progress(FetchProgress {
                                phase: SongPhase::Converting,
                                percent: None,
                                retry: None,
                            });
                        }
                        stdout_tail.push_str(text);
                        stdout_tail.push('\n');
                        if stdout_tail.len() > 16 * 1024 {
                            let keep_from = stdout_tail.len() - 16 * 1024;
                            let boundary = (keep_from..stdout_tail.len())
                                .find(|&index| stdout_tail.is_char_boundary(index))
                                .unwrap_or(stdout_tail.len());
                            stdout_tail.drain(..boundary);
                        }
                    }
                }
            }
        }
    }
    watcher.finish();
    let status = {
        let mut guard = child.lock().unwrap_or_else(|error| error.into_inner());
        guard.wait()
    };
    let _ = stderr_reader.join();
    let stderr_out = stderr_text
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let combined = format!("{stderr_out}\n{stdout_tail}");
    if cancel.is_cancelled() {
        return Err(AttemptError::Cancelled);
    }
    let sign_in = crate::ytdlp::classify(&combined) == crate::ytdlp::Failure::SignIn;
    match status {
        Ok(status) if status.success() => {}
        Ok(_) => {
            let (message, kind) = classify_ytdlp_failure(&combined);
            let error = MusicError::new(kind, message, tail_of(&combined, 4000));
            return Err(if sign_in {
                AttemptError::SignIn(error)
            } else {
                AttemptError::Other(error)
            });
        }
        Err(error) => {
            return Err(AttemptError::Other(MusicError::new(
                MusicErrorKind::Failed,
                "Couldn't fetch the song.",
                error.to_string(),
            )));
        }
    }

    on_progress(FetchProgress {
        phase: SongPhase::Saving,
        percent: None,
        retry: None,
    });
    let missing_meta = || {
        let (message, kind) = classify_ytdlp_failure(&combined);
        let error = MusicError::new(
            kind,
            if kind == MusicErrorKind::Failed {
                "Couldn't fetch the song."
            } else {
                message
            },
            tail_of(&combined, 4000),
        );
        if sign_in {
            AttemptError::SignIn(error)
        } else {
            AttemptError::Other(error)
        }
    };
    let (raw_id, raw_title, meta_duration) = meta.ok_or_else(missing_meta)?;
    if raw_id != requested_id {
        return Err(AttemptError::Other(MusicError::new(
            MusicErrorKind::Failed,
            "Couldn't fetch the song.",
            format!("yt-dlp reported an unexpected video id: {raw_id}"),
        )));
    }
    let video_id = requested_id.to_string();
    let full_title = valid_title(&raw_title);
    let produced = temp.path.join(format!("{video_id}.mp3"));
    let produced = if produced.is_file() {
        produced
    } else {
        fs::read_dir(&temp.path)
            .ok()
            .and_then(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .find(|path| {
                        path.is_file()
                            && path
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
                    })
            })
            .ok_or_else(|| {
                AttemptError::Other(MusicError::new(
                    MusicErrorKind::Failed,
                    "Couldn't fetch the song.",
                    format!(
                        "yt-dlp finished without an MP3 file.\n{}",
                        tail_of(&combined, 4000)
                    ),
                ))
            })?
    };
    fs::create_dir_all(&req.music_dir).map_err(|error| {
        AttemptError::Other(MusicError::new(
            MusicErrorKind::Failed,
            "Couldn't save the song.",
            format!("{}: {error}", req.music_dir.display()),
        ))
    })?;
    // Reuse an existing song for the same video if one appeared meanwhile.
    if let Some(existing) = existing_song(&req.music_dir, &video_id) {
        if let Some(title) = full_title {
            save_cached_title(title_dir, &video_id, title);
        }
        let title = full_title
            .map(str::to_owned)
            .or_else(|| read_cached_title(title_dir, &video_id))
            .unwrap_or_else(|| title_from_song_path(&existing, &video_id));
        let duration = probe_audio_duration(&req.ffmpeg, &existing).unwrap_or(meta_duration);
        return Ok(FetchedSong {
            path: existing,
            title,
            duration,
            video_id,
            source_url: url.to_string(),
            reused: true,
        });
    }
    let title = full_title.unwrap_or("Song").to_string();
    let stem = safe_media_stem(&title);
    let base = req.music_dir.join(format!("{stem} [{video_id}].mp3"));
    let target = crate::free_output_path(&base);
    if let Err(error) = fs::rename(&produced, &target) {
        // Different volume: copy then remove the temp file, never overwriting.
        if target.exists() {
            return Err(AttemptError::Other(MusicError::new(
                MusicErrorKind::Failed,
                "Couldn't save the song.",
                format!("{} already exists.", target.display()),
            )));
        }
        if let Err(copy_error) = fs::copy(&produced, &target) {
            remove_partial_output(&target);
            return Err(AttemptError::Other(MusicError::new(
                MusicErrorKind::Failed,
                "Couldn't save the song.",
                format!("rename failed: {error}; copy failed: {copy_error}"),
            )));
        }
        let _ = fs::remove_file(&produced);
    }
    if let Some(title) = full_title {
        save_cached_title(title_dir, &video_id, title);
    }
    let duration = probe_audio_duration(&req.ffmpeg, &target).unwrap_or(meta_duration);
    Ok(FetchedSong {
        path: target,
        title,
        duration,
        video_id,
        source_url: url.to_string(),
        reused: false,
    })
}

/// Reads duration from FFmpeg output for a local song file (used by the GUI when a local file is
/// chosen). Returns `None` when FFmpeg cannot read it.
pub fn song_duration(ffmpeg: &Path, path: &Path) -> Option<f64> {
    probe_audio_duration(ffmpeg, path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_lines_keep_every_script_and_reject_bad_shapes() {
        let title = "NewJeans (뉴진스) 'OMG' 日本語 ไทย 🎵\tcut";
        let line = format!("{META_PREFIX}abcDEF12345\t{title}\t220.03");
        let (id, parsed_title, duration) = parse_meta_line(&line).unwrap();
        assert_eq!(id, "abcDEF12345");
        assert_eq!(parsed_title, title.trim());
        assert!((duration - 220.03).abs() < 1e-9);
        assert!(parse_meta_line("plain output").is_none());
        assert!(parse_meta_line(&format!("{META_PREFIX}\tsong\t1")).is_none());
        let (_, _, missing) = parse_meta_line(&format!("{META_PREFIX}abc\tsong\tN/A")).unwrap();
        assert_eq!(missing, 0.0);
    }

    #[test]
    fn progress_percents_parse_only_real_numbers() {
        assert_eq!(parse_progress_percent(" 45.2%"), Some(45.2));
        assert_eq!(parse_progress_percent("100.0%"), Some(100.0));
        assert_eq!(parse_progress_percent("150%"), Some(100.0));
        assert_eq!(parse_progress_percent("-3%"), Some(0.0));
        assert_eq!(parse_progress_percent(" N/A"), None);
        assert_eq!(parse_progress_percent("junk%"), None);
        assert_eq!(parse_progress_percent(""), None);
        assert_eq!(parse_progress_percent("nan%"), None);
        assert_eq!(parse_progress_percent("inf"), None);
    }

    #[test]
    fn file_stems_keep_non_latin_brackets() {
        assert_eq!(
            safe_media_stem("NewJeans (뉴진스) 'OMG' Official MV"),
            "NewJeans (뉴진스) 'OMG' Official MV"
        );
        assert_eq!(safe_media_stem("日本語: test?"), "日本語 test");
    }

    #[test]
    fn accepts_only_https_youtube_single_video_links() {
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?v=dQw4w9WgXcQ&t=42s",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://www.youtube.com/shorts/abcDEF12345",
            "  https://WWW.YouTube.com/watch?v=dQw4w9WgXcQ  ",
        ] {
            assert!(validate_youtube_url(url).is_ok(), "{url}");
        }
        for url in [
            "",
            "http://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com.evil.test/watch?v=dQw4w9WgXcQ",
            "https://evil.test/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com@evil.test/watch?v=dQw4w9WgXcQ",
            "https://user@www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com:8443/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/playlist?list=PL123",
            "https://www.youtube.com/watch?list=PL123",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ extra",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
            "https://youtu.be/",
            "https://youtu.be/short",
            "https://youtu.be/live",
            "https://youtu.be/dQw4w9WgXcQ/extra",
            "https://www.youtube.com/channel/UC123",
            "https://vimeo.com/123456789",
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "https://www.youtube.com/watch?v=abc/../def",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ\n--exec",
        ] {
            assert!(validate_youtube_url(url).is_err(), "{url}");
        }
        assert_eq!(
            validate_youtube_url(" https://youtu.be/dQw4w9WgXcQ ").unwrap(),
            "https://youtu.be/dQw4w9WgXcQ"
        );
        assert!(
            validate_youtube_url("https://www.youtube.com/live/abc123")
                .unwrap_err()
                .contains("Live")
        );
    }

    #[test]
    fn extracts_video_id_for_reuse() {
        assert_eq!(
            extract_video_id("https://youtu.be/dQw4w9WgXcQ?t=1").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=PL1").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/shorts/abcDEF12345").as_deref(),
            Some("abcDEF12345")
        );
        assert_eq!(
            extract_video_id("https://www.youtube.com/playlist?list=PL1"),
            None
        );
    }

    #[test]
    fn safe_titles_strip_paths_reserved_names_and_controls() {
        assert_eq!(safe_media_stem("../../evil"), "evil");
        assert_eq!(
            safe_media_stem("A/B\\C:D*E?F\"G<H>I|J"),
            "A B C D E F G H I J"
        );
        assert_eq!(safe_media_stem("CON"), "_CON");
        assert_eq!(safe_media_stem("nul.txt"), "_nul.txt");
        assert_eq!(safe_media_stem("com1"), "_com1");
        assert_eq!(safe_media_stem("COM10"), "COM10");
        assert_eq!(safe_media_stem("   ...   "), "song");
        assert_eq!(safe_media_stem("a\u{0}b\nc\td"), "a b c d");
        assert_eq!(safe_media_stem("เพลงโปรด 🎵"), "เพลงโปรด 🎵");
        let long = "x".repeat(200);
        assert_eq!(safe_media_stem(&long).chars().count(), 80);
        // Trailing dots and spaces are removed after truncation.
        let spaced = format!("{}...", "y".repeat(80));
        assert_eq!(safe_media_stem(&spaced), "y".repeat(80));
    }

    #[test]
    fn ytdlp_args_isolate_config_playlist_runtime_and_url() {
        let args = ytdlp_song_args(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL1",
            Path::new(r"C:\Users\Test User\AppData\Local\BornCut\qjs.exe"),
            Some(Path::new(r"C:\Tools\ffmpeg\bin")),
            Path::new(r"C:\Temp\borncut-song-1"),
        );
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(text[0], "--ignore-config");
        assert!(text.contains(&"--no-playlist".to_string()));
        let js_flag = text.iter().position(|a| a == "--js-runtimes").unwrap();
        assert_eq!(text[js_flag - 1], "--no-js-runtimes");
        assert_eq!(
            text[js_flag + 1],
            r"quickjs:C:\Users\Test User\AppData\Local\BornCut\qjs.exe"
        );
        let ff = text.iter().position(|a| a == "--ffmpeg-location").unwrap();
        assert_eq!(text[ff + 1], r"C:\Tools\ffmpeg\bin");
        let filter = text.iter().position(|a| a == "--match-filter").unwrap();
        assert_eq!(
            text[filter + 1],
            "!is_live & duration > 0 & duration <= 1200"
        );
        assert!(text.contains(&"--max-filesize".to_string()));
        assert!(text.contains(&"--no-simulate".to_string()));
        assert!(text.contains(&"--extract-audio".to_string()));
        assert!(text.contains(&"mp3".to_string()));
        assert!(text.contains(&"--ignore-config".to_string()));
        assert!(
            !text
                .iter()
                .any(|a| a.contains("--cookies") || a.contains("--remote-components"))
        );
        assert_eq!(text[text.len() - 2], "--");
        assert_eq!(
            text[text.len() - 1],
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL1"
        );
        // The URL is one argument, never joined with the rest.
        assert_eq!(text.iter().filter(|a| a.contains("youtube.com")).count(), 1);
        // Without an ffmpeg directory the flag is omitted (yt-dlp uses PATH).
        let plain = ytdlp_song_args(
            "https://youtu.be/dQw4w9WgXcQ",
            Path::new("qjs.exe"),
            None,
            Path::new("tmp"),
        );
        assert!(!plain.iter().any(|a| a == "--ffmpeg-location"));
    }

    #[test]
    fn failure_text_maps_to_actionable_messages() {
        let bot_check = "[youtube] [jsc:quickjs] Solving JS challenges using quickjs: x\n\
            WARNING: [youtube] [jsc:quickjs] Failed to load JS runtime warning: x\n\
            ERROR: [youtube] x: Sign in to confirm you're not a bot. Use --cookies-from-browser or --cookies for the authentication.\n";
        let (message, kind) = classify_ytdlp_failure(bot_check);
        assert_eq!(kind, MusicErrorKind::Failed);
        assert_eq!(message, BLOCKED_MESSAGE);

        let forbidden = "[youtube] Extracting URL: https://www.youtube.com/watch?v=x\n\
            ERROR: [youtube] x: Unable to download webpage: HTTP Error 403: Forbidden\n";
        let (message, kind) = classify_ytdlp_failure(forbidden);
        assert_eq!(kind, MusicErrorKind::NeedsUpdate);
        assert!(message.contains("Update yt-dlp"), "{message}");

        let offline = "[youtube] Extracting URL: https://www.youtube.com/watch?v=x\n\
            ERROR: [youtube] x: Unable to download webpage: <urlopen error [Errno 11001] getaddrinfo failed>\n";
        let (message, kind) = classify_ytdlp_failure(offline);
        assert_eq!(kind, MusicErrorKind::Failed);
        assert_eq!(message, "Network error.");

        let too_long = "[youtube] Extracting URL: https://www.youtube.com/watch?v=x\n\
            [download] Skipping x. It didn't pass filter: !is_live & duration > 0 & duration <= 1200\n";
        let (message, kind) = classify_ytdlp_failure(too_long);
        assert_eq!(kind, MusicErrorKind::LiveOrTooLong);
        assert!(message.contains("too long"), "{message}");

        let nsig = "ERROR: [youtube] x: Unable to extract nsig function code from JS player; \
            please report this issue on https://github.com/yt-dlp/yt-dlp/issues?q= at https://github.com/yt-dlp/yt-dlp/issues\n";
        let (message, kind) = classify_ytdlp_failure(nsig);
        assert_eq!(kind, MusicErrorKind::NeedsUpdate);
        assert!(message.contains("Update yt-dlp"), "{message}");

        let (message, kind) =
            classify_ytdlp_failure("ERROR: [youtube] x: This live event will begin in 2 hours");
        assert_eq!(kind, MusicErrorKind::LiveOrTooLong);
        assert!(message.contains("Live"));
        let (message, kind) = classify_ytdlp_failure("ERROR: File is larger than max-filesize");
        assert_eq!(kind, MusicErrorKind::LiveOrTooLong);
        assert!(message.contains("too large"));
        let (message, kind) = classify_ytdlp_failure("ERROR: Video unavailable");
        assert_eq!(kind, MusicErrorKind::Failed);
        assert!(message.contains("not available"));
        let (message, kind) = classify_ytdlp_failure("ERROR: boom");
        assert_eq!(kind, MusicErrorKind::Failed);
        assert_eq!(message, "Couldn't fetch the song.");
    }

    #[test]
    fn missing_tools_and_bad_urls_fail_before_spawning() {
        let dir = std::env::temp_dir().join(format!("borncut-music-unit-{}", std::process::id()));
        let request = FetchRequest {
            ytdlp: dir.join("missing-yt-dlp.exe"),
            qjs: dir.join("missing-qjs.exe"),
            ffmpeg: PathBuf::from("ffmpeg"),
            music_dir: dir.join("music"),
            url: "https://example.test/watch?v=dQw4w9WgXcQ".to_string(),
        };
        let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
        assert_eq!(error.kind, MusicErrorKind::InvalidUrl);
        let request = FetchRequest {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            ..request
        };
        let error = fetch_song(&request, &CancelFlag::new(), |_| {}).unwrap_err();
        assert_eq!(error.kind, MusicErrorKind::MissingTools);
        assert!(error.message.contains("yt-dlp is missing"));

        let command = title_lookup_command(&request, "dQw4w9WgXcQ");
        let args: Vec<_> = command.get_args().collect();
        for flag in [
            "--ignore-config",
            "--no-playlist",
            "--simulate",
            "--skip-download",
            "--no-cache-dir",
        ] {
            assert!(args.iter().any(|arg| *arg == flag));
        }
        assert!(args.windows(2).any(|pair| pair == ["--encoding", "utf-8"]));
        assert_eq!(
            &args[args.len() - 2..],
            ["--", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"]
        );
        assert!(!args.iter().any(|arg| {
            ["--no-simulate", "--extract-audio", "--output"]
                .iter()
                .any(|flag| *arg == *flag)
        }));
    }

    #[test]
    fn existing_song_finds_same_video_and_derives_title() {
        let dir = std::env::var_os("BORNCUT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(format!("borncut-music-existing-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(existing_song(&dir, "dQw4w9WgXcQ").is_none());
        let song = dir.join("My Song [dQw4w9WgXcQ].mp3");
        fs::write(&song, b"x").unwrap();
        fs::write(dir.join("Other [abc].mp3"), b"x").unwrap();
        assert_eq!(existing_song(&dir, "dQw4w9WgXcQ"), Some(song.clone()));
        assert_eq!(title_from_song_path(&song, "dQw4w9WgXcQ"), "My Song");
        // Invalid executable fixtures exercise offline fallback without the network.
        let fake_ytdlp = dir.join("yt-dlp.exe");
        let fake_qjs = dir.join("qjs.exe");
        fs::write(&fake_ytdlp, b"x").unwrap();
        fs::write(&fake_qjs, b"x").unwrap();
        let request = FetchRequest {
            ytdlp: fake_ytdlp,
            qjs: fake_qjs,
            ffmpeg: PathBuf::from("missing-ffmpeg"),
            music_dir: dir.clone(),
            url: "https://youtu.be/dQw4w9WgXcQ".to_string(),
        };
        let fetch = || {
            fetch_song_with_title_dir(
                &request,
                &CancelFlag::new(),
                |_| {},
                &dir,
                &RetrySchedule::standard(),
            )
        };
        let mut progress = Vec::new();
        let song = fetch_song_with_title_dir(
            &request,
            &CancelFlag::new(),
            |event| progress.push(event),
            &dir,
            &RetrySchedule::standard(),
        )
        .unwrap();
        assert!(song.reused);
        assert_eq!(song.path, dir.join("My Song [dQw4w9WgXcQ].mp3"));
        assert_eq!(song.title, "My Song");
        assert_eq!(song.video_id, "dQw4w9WgXcQ");
        assert_eq!(
            progress.first(),
            Some(&FetchProgress {
                phase: SongPhase::Starting,
                percent: None,
                retry: None,
            })
        );
        assert!(read_cached_title(&dir, &song.video_id).is_none());
        let sidecar = title_sidecar(&dir, "dQw4w9WgXcQ").unwrap();
        assert_ne!(Some(sidecar.clone()), title_sidecar(&dir, "dqw4w9wgxcq"));
        fs::write(sidecar, b"\xffbroken").unwrap();
        assert_eq!(fetch().unwrap().title, "My Song");
        let full_title = "NewJeans (뉴진스) 日本語 ไทย café 🎵: Official?";
        let cancel = CancelFlag::new();
        let result = resolve_cached_title(&dir, &song.path, &song.video_id, &cancel, || {
            cancel.cancel();
            Some(full_title.to_owned())
        });
        assert_eq!(result.unwrap_err().kind, MusicErrorKind::Cancelled);
        assert!(read_cached_title(&dir, &song.video_id).is_none());
        let restored =
            resolve_cached_title(&dir, &song.path, &song.video_id, &CancelFlag::new(), || {
                Some(full_title.to_owned())
            })
            .unwrap();
        assert_eq!(restored, full_title);
        assert_eq!(
            resolve_cached_title(&dir, &song.path, &song.video_id, &CancelFlag::new(), || {
                panic!("valid sidecar should bypass refresh")
            })
            .unwrap(),
            full_title
        );
        assert_eq!(
            safe_media_stem(&format!("{full_title}... ")),
            "NewJeans (뉴진스) 日本語 ไทย café 🎵 Official"
        );
        assert!(title_sidecar(&dir, "../outside").is_none());
        fs::remove_file(&request.ytdlp).unwrap();
        let song = fetch().unwrap();
        assert_eq!(song.title, full_title);
        assert_eq!(fs::read(&song.path).unwrap(), b"x");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn metadata_process_accepts_only_matching_utf8_and_honors_deadlines() {
        assert_eq!(TITLE_LOOKUP_TIMEOUT, Duration::from_secs(30));

        fn powershell(script: &str) -> Command {
            let mut command = hidden_command(Path::new("powershell.exe"));
            command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
            command
        }

        let id = "abcDEF12345";
        let title = "뉴진스 日本語 ไทย café 🎵";
        let line = format!("{id}\t{}", serde_json::to_string(title).unwrap());
        let bytes = line
            .as_bytes()
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let script = format!(
            "$b = [byte[]]({bytes}); [Console]::OpenStandardOutput().Write($b, 0, $b.Length)"
        );
        let cancel = CancelFlag::new();
        let timeout = Duration::from_secs(5);
        assert_eq!(
            lookup_title(powershell(&script), id, &cancel, timeout).as_deref(),
            Some(title)
        );
        assert_eq!(
            lookup_title(powershell(&script), "different", &cancel, timeout),
            None
        );
        assert_eq!(
            lookup_title(
                powershell("[Console]::OpenStandardOutput().WriteByte(255)"),
                id,
                &cancel,
                timeout
            ),
            None
        );
        let slow = "Start-Sleep -Seconds 30";
        let start = Instant::now();
        assert_eq!(
            lookup_title(powershell(slow), id, &cancel, Duration::from_millis(100)),
            None
        );
        assert!(start.elapsed() < timeout);
        let cancel_worker = cancel.clone();
        let signal = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel_worker.cancel();
        });
        let start = Instant::now();
        assert_eq!(lookup_title(powershell(slow), id, &cancel, timeout), None);
        assert!(start.elapsed() < timeout);
        signal.join().unwrap();
    }
}
