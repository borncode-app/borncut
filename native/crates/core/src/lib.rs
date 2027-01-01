//! BornCut core — scanning, shot detection, montage render, timeline export and music fetch.
//! No UI dependencies: the WinUI app and the CLI both call these rules.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::proc::{JobOutput, hidden_command_below_normal};

pub mod analyze;
pub mod apex;
pub mod arrival;
pub mod beat_sync;
pub mod beats;
pub mod cache;
pub mod classify;
pub mod export_time;
pub mod guard;
pub mod library;
pub mod media_cache;
pub mod media_prep;
pub mod model;
pub mod music;
pub mod padding;
pub mod pick;
pub(crate) mod proc;
pub use proc::ProcScope;
pub mod profile;
pub mod render;
pub mod scan;
pub mod stream;
pub mod timeline;
pub mod timeline_edit;
pub mod timeline_media;
pub mod tools;
pub mod valorant;
pub mod ytdlp;

pub use analyze::{
    AnalyzeProgress, AnalyzeSummary, analyze_files, analyze_project, default_analyze_jobs,
};
pub use cache::DetectCache;
pub use media_cache::{DEFAULT_MEDIA_CACHE_BYTES, MediaCache};
pub use model::*;
pub use profile::{DetectError, DetectOutput, GameProfile, NewEvent, NewShot, detector_for};
pub use scan::{
    ExpandedInputs, ScanProgress, ScanSummary, expand_inputs, is_video_path, scan_into,
};

/// Video bitrate range and default for platform outputs (Instagram caps at 25 in render.rs).
pub const DEFAULT_BITRATE_MBPS: f64 = 12.0;
pub const MIN_BITRATE_MBPS: f64 = 5.0;
pub const MAX_BITRATE_MBPS: f64 = 50.0;
/// YouTube / TikTok / Instagram / Facebook audio, matching BornExport-poc.
pub const AUDIO_BITRATE_KBPS: u32 = 192;
/// Discord audio, matching BornCompress.
pub const DISCORD_AUDIO_BITRATE_KBPS: u32 = 128;
/// Default Discord target in decimal MB: 19,000,000 bytes, under Discord's 20 MB free limit
/// (BornCompress `MAX_OUTPUT_BYTES`).
pub const DISCORD_DEFAULT_TARGET_MB: f64 = 19.0;
pub const DISCORD_MIN_TARGET_MB: f64 = 2.0;
pub const DISCORD_MAX_TARGET_MB: f64 = 2000.0;
/// Discord targets aim 1.5 MB under the cap at 19 MB (BornCompress `TARGET_FILESIZE_MB = 17.5`),
/// scaled down for smaller targets.
pub const DISCORD_HEADROOM_MB: f64 = 1.5;
pub const DISCORD_HEADROOM_FRACTION: f64 = 0.08;
/// Below this the video is not worth encoding (BornCompress `MIN_VIDEO_BITRATE_KBPS`).
pub const MIN_VIDEO_BITRATE_KBPS: f64 = 64.0;
pub const MAX_DISCORD_ATTEMPTS: u32 = 4;
pub const RETRY_MARGIN: f64 = 0.95;

/// Output frame rate for every montage and timeline: 60/1, `ntsc FALSE`.
pub const FPS_NUM: u32 = 60;
pub const FPS_DEN: u32 = 1;

/// Output frame index for a time in seconds at the 60 fps output rate (rounded to nearest).
/// The single time mapping shared by render cutting and timeline export.
pub fn seconds_to_frames(seconds: f64) -> i64 {
    if !seconds.is_finite() {
        return 0;
    }
    (seconds.max(0.0) * f64::from(FPS_NUM)).round() as i64
}
pub const OUTPUT_WIDTH: u32 = 1920;
pub const OUTPUT_HEIGHT: u32 = 1080;
pub const VERTICAL_WIDTH: u32 = 1080;
pub const VERTICAL_HEIGHT: u32 = 1920;

/// Fade applied to the end of the song (and to its trimmed end when it is cut by the montage).
pub const SONG_FADE_SECONDS: f64 = 2.0;
/// Video files BornCut reads (same 15 extensions as BornCompress).
pub const VIDEO_EXTENSIONS: [&str; 15] = [
    "mp4", "mkv", "avi", "mov", "webm", "m4v", "wmv", "flv", "ts", "mts", "m2ts", "mpg", "mpeg",
    "3gp", "ogv",
];
/// Audio files accepted as a local song.
pub const AUDIO_EXTENSIONS: [&str; 10] = [
    "mp3", "m4a", "aac", "wav", "flac", "ogg", "opus", "wma", "m4b", "aiff",
];

pub(crate) const MAX_TAIL_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum CoreError {
    FfmpegMissing,
    InputMissing(PathBuf),
    ProbeFailed(String),
    FfmpegFailed { code: Option<i32>, details: String },
    Io(String),
    Invalid(String),
    Cancelled,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FfmpegMissing => write!(f, "FFmpeg is missing"),
            Self::InputMissing(path) => write!(f, "File not found: {}", path.display()),
            Self::ProbeFailed(details) => write!(f, "Could not read media: {details}"),
            Self::FfmpegFailed { code, details } => match code {
                Some(code) => write!(f, "FFmpeg exited with code {code}: {details}"),
                None => write!(f, "FFmpeg failed: {details}"),
            },
            Self::Io(message) => write!(f, "{message}"),
            Self::Invalid(message) => write!(f, "{message}"),
            Self::Cancelled => write!(f, "Cancelled"),
        }
    }
}

impl std::error::Error for CoreError {}

impl From<std::io::Error> for CoreError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoder {
    Nvenc,
    X264,
}

impl Encoder {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVENC",
            Self::X264 => "x264",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Metadata read from `ffmpeg -i` (no ffprobe).
#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub duration: f64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
}

/// Finds `ffmpeg.exe` beside the executable, else on `PATH`.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    if let Some(ffmpeg) = find_ffmpeg_beside(&exe_dir) {
        return Some(ffmpeg);
    }
    probe_binary("ffmpeg").then(|| PathBuf::from("ffmpeg"))
}

/// Checks a specific directory for `ffmpeg.exe`.
pub fn find_ffmpeg_beside(dir: &Path) -> Option<PathBuf> {
    let ffmpeg = dir.join("ffmpeg.exe");
    ffmpeg.is_file().then_some(ffmpeg)
}

fn probe_binary(name: &str) -> bool {
    hidden_command(OsStr::new(name))
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .is_some_and(|status| status.success())
}

pub(crate) fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    proc::hidden_command(program)
}

/// Reads duration, size and stream names from `ffmpeg -hide_banner -i <path>`.
pub fn probe_media(ffmpeg: &Path, path: &Path) -> Result<MediaInfo, CoreError> {
    if !path.is_file() {
        return Err(CoreError::InputMissing(path.to_path_buf()));
    }
    let output = hidden_command_below_normal(ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .job_output()?;
    let text = String::from_utf8_lossy(&output.stderr);
    let mut info =
        parse_media_info(&text).ok_or_else(|| CoreError::ProbeFailed(tail_of(&text, 600)))?;
    info.size = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    Ok(info)
}

/// Reads duration from FFmpeg metadata for an audio file (a song). Requires an audio stream;
/// songs have no video stream, so `probe_media` is not used for them.
pub fn probe_audio_duration(ffmpeg: &Path, path: &Path) -> Result<f64, CoreError> {
    if !path.is_file() {
        return Err(CoreError::InputMissing(path.to_path_buf()));
    }
    let output = hidden_command_below_normal(ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .job_output()?;
    let text = String::from_utf8_lossy(&output.stderr);
    let duration = parse_duration_line(&text)
        .filter(|duration| duration.is_finite() && *duration > 0.0)
        .ok_or_else(|| CoreError::ProbeFailed(tail_of(&text, 600)))?;
    if !text.contains("Audio: ") {
        return Err(CoreError::ProbeFailed("No audio stream found.".to_string()));
    }
    Ok(duration)
}

/// Clockwise or counter-clockwise quarter turns both swap the picture's sides. Reads the first
/// video stream's display matrix (or the older `rotate` tag) and returns 0, 90, 180 or 270.
pub fn parse_rotation(text: &str) -> u32 {
    let mut video = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("Stream #") {
            if video {
                break;
            }
            video = line.contains("Video: ");
        } else if video {
            let lower = line.to_ascii_lowercase();
            let degrees = lower
                .strip_prefix("displaymatrix: rotation of ")
                .or_else(|| lower.strip_prefix("display matrix: rotation of "))
                .and_then(|rest| rest.split_whitespace().next())
                .or_else(|| {
                    lower
                        .strip_prefix("rotate")
                        .and_then(|rest| rest.trim_start().strip_prefix(':'))
                        .map(str::trim)
                })
                .and_then(|value| value.parse::<f64>().ok());
            if let Some(degrees) = degrees.filter(|degrees| degrees.is_finite()) {
                return ((degrees / 90.0).round() as i64).rem_euclid(4) as u32 * 90;
            }
        }
    }
    0
}

/// The rotation a player applies to `path`; 0 when it cannot be read.
pub fn probe_rotation(ffmpeg: &Path, path: &Path) -> u32 {
    hidden_command_below_normal(ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .job_output()
        .map_or(0, |output| {
            parse_rotation(&String::from_utf8_lossy(&output.stderr))
        })
}

/// Parses FFmpeg's `-i` metadata output. `None` when no duration, video stream or size is found.
pub fn parse_media_info(text: &str) -> Option<MediaInfo> {
    let duration = parse_duration_line(text)?;
    if !(duration.is_finite() && duration > 0.0) {
        return None;
    }
    let mut width = 0;
    let mut height = 0;
    let mut fps = 0.0;
    let mut has_audio = false;
    for line in text.lines() {
        if line.contains("Audio: ") {
            has_audio = true;
        }
        let Some(index) = line.find("Video: ") else {
            continue;
        };
        let rest = &line[index + "Video: ".len()..];
        let tokens: Vec<&str> = rest
            .split([',', ' '])
            .filter(|token| !token.is_empty())
            .collect();
        for (position, token) in tokens.iter().enumerate() {
            if *token == "fps"
                && position > 0
                && let Ok(value) = tokens[position - 1].parse::<f64>()
                && fps == 0.0
            {
                fps = value;
            }
            if width == 0
                && let Some((w, h)) = parse_dimensions(token)
            {
                width = w;
                height = h;
            }
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    // The size as it is shown, which is how FFmpeg decodes it.
    if parse_rotation(text) % 180 == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    Some(MediaInfo {
        duration,
        size: 0,
        width,
        height,
        fps,
        has_audio,
    })
}

fn parse_dimensions(token: &str) -> Option<(u32, u32)> {
    let (w, h) = token.split_once('x')?;
    if !w.bytes().all(|b| b.is_ascii_digit()) || !h.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let width: u32 = w.parse().ok()?;
    let height: u32 = h.parse().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// Parses the first `Duration: HH:MM:SS.ss` line from FFmpeg metadata output.
pub fn parse_duration_line(text: &str) -> Option<f64> {
    for line in text.lines() {
        let Some(index) = line.find("Duration:") else {
            continue;
        };
        let rest = line[index + "Duration:".len()..].trim_start();
        let token = rest.split(',').next()?.trim();
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() == 3 {
            let hours = parts[0].parse::<f64>().ok()?;
            let minutes = parts[1].parse::<f64>().ok()?;
            let seconds = parts[2].parse::<f64>().ok()?;
            return Some(hours * 3600.0 + minutes * 60.0 + seconds);
        }
    }
    None
}

pub(crate) fn tail_of(text: &str, bytes: usize) -> String {
    let trimmed = text.trim();
    let mut tail: String = trimmed
        .chars()
        .rev()
        .take(bytes)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if tail.len() < trimmed.len() {
        tail.insert(0, '…');
    }
    tail
}

/// Turns an FFmpeg progress line (`time=HH:MM:SS.ms`) into seconds.
pub fn parse_ffmpeg_time(line: &str) -> Option<f64> {
    let bytes = line.as_bytes();
    let mut search_from = 0;
    while let Some(relative) = find_subslice(&bytes[search_from..], b"time=") {
        let start = search_from + relative + 5;
        let mut end = start;
        while end < bytes.len() && is_time_char(bytes[end]) {
            end += 1;
        }
        if end > start {
            return line.get(start..end).and_then(parse_captured_time);
        }
        search_from += relative + 1;
    }
    None
}

fn parse_captured_time(captured: &str) -> Option<f64> {
    let parts: Vec<&str> = captured.split(':').collect();
    match parts.as_slice() {
        [h, m, s] => Some(
            h.parse::<f64>().ok()? * 3600.0
                + m.parse::<f64>().ok()? * 60.0
                + s.parse::<f64>().ok()?,
        ),
        [m, s] => Some(m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?),
        [s] => s.parse().ok(),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_time_char(byte: u8) -> bool {
    byte.is_ascii_digit() || byte == b':' || byte == b'.'
}

/// `m:ss.t` (tenths) for durations, e.g. `0:39.5` or `12:03.0`.
pub fn format_clock(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0).round() as u64;
    let hours = tenths / 36_000;
    let minutes = (tenths % 36_000) / 600;
    let secs = (tenths % 600) as f64 / 10.0;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:04.1}")
    } else {
        format!("{minutes}:{secs:04.1}")
    }
}

/// `m:ss.cc` (hundredths) for shot trims, e.g. `0:39.52`.
pub fn format_clock_precise(seconds: f64) -> String {
    let hundredths = (seconds.max(0.0) * 100.0).round() as u64;
    let hours = hundredths / 360_000;
    let minutes = (hundredths % 360_000) / 6000;
    let secs = (hundredths % 6000) as f64 / 100.0;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:05.2}")
    } else {
        format!("{minutes}:{secs:05.2}")
    }
}

/// `1.2 GB`, `153 MB`, `820 KB`, `12 bytes` (decimal units, as Explorer shows sizes).
pub fn format_bytes(bytes: u64) -> String {
    let value = bytes as f64;
    if value >= 1_000_000_000.0 {
        format!("{:.2} GB", value / 1_000_000_000.0)
    } else if value >= 1_000_000.0 {
        format!("{:.1} MB", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("{:.0} KB", value / 1_000.0)
    } else {
        format!("{bytes} bytes")
    }
}

/// Longest base name used for exports, leaving room for ` - Instagram.mp4` and collision numbers.
pub const MAX_EXPORT_NAME_CHARS: usize = 120;

fn clean_name_piece(input: &str) -> String {
    input
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches(['.', ' '])
        .to_string()
}

pub(crate) fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = stem.as_bytes();
    bytes.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && (b'1'..=b'9').contains(&bytes[3])
}

/// Makes a safe Windows file name stem: invalid characters become `_`, reserved device names are
/// prefixed with `_`, trailing dots/spaces are dropped and long names are shortened. Unicode
/// (Thai, Japanese, emoji) is kept as is.
pub fn safe_file_component(raw: &str, fallback: &str) -> String {
    let mut name = clean_name_piece(raw);
    if name.is_empty() {
        name = clean_name_piece(fallback);
    }
    if name.is_empty() {
        name = "borncut".to_string();
    }
    if name.chars().count() > MAX_EXPORT_NAME_CHARS {
        name = name.chars().take(MAX_EXPORT_NAME_CHARS).collect();
        name = name.trim_end_matches(['.', ' ']).to_string();
    }
    if name.is_empty() {
        name = "borncut".to_string();
    }
    if is_reserved_windows_name(&name) {
        name.insert(0, '_');
    }
    name
}

/// The base name every output of `project` starts with: Export's name when set, else the project
/// name, made safe for Windows.
pub fn export_base_name(project: &Project) -> String {
    let fallback = {
        let project_name = project.name.trim();
        if project_name.is_empty() {
            "borncut"
        } else {
            project_name
        }
    };
    let chosen = project.export.export_name.trim();
    if chosen.is_empty() {
        safe_file_component(fallback, "borncut")
    } else {
        safe_file_component(chosen, fallback)
    }
}

/// `path` when no file has that name yet, otherwise the first free `{stem}_2`, `{stem}_3`, ...
pub fn free_output_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    (2u32..)
        .map(|number| path.with_file_name(format!("{stem}_{number}.{extension}")))
        .find(|candidate| !candidate.exists())
        .unwrap_or_else(|| path.to_path_buf())
}

/// Removes an unfinished output; retries briefly because FFmpeg may still hold the handle.
pub fn remove_partial_output(path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    for _ in 0..20 {
        match fs::remove_file(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

// ---------------------------------------------------------------------------
// Encoder detection (same probe and cache as BornCompress)
// ---------------------------------------------------------------------------

pub fn detect_h264_encoder(ffmpeg: &Path) -> Encoder {
    let forced = std::env::var("BORNCUT_ENCODER").unwrap_or_else(|_| "auto".to_string());
    detect_h264_encoder_with(ffmpeg, &forced)
}

pub fn detect_h264_encoder_with(ffmpeg: &Path, forced: &str) -> Encoder {
    match forced.to_ascii_lowercase().as_str() {
        "nvenc" | "h264_nvenc" => return Encoder::Nvenc,
        "x264" | "libx264" => return Encoder::X264,
        _ => {}
    }
    if let Some(cached) = encoder_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(ffmpeg)
    {
        return *cached;
    }
    let encoder = if nvenc_probe_succeeds(ffmpeg) {
        Encoder::Nvenc
    } else {
        Encoder::X264
    };
    encoder_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(ffmpeg.to_path_buf(), encoder);
    encoder
}

fn encoder_cache() -> &'static Mutex<HashMap<PathBuf, Encoder>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Encoder>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One 256x144 frame through `h264_nvenc`; success within 15 s is a real hardware encode.
fn nvenc_probe_succeeds(ffmpeg: &Path) -> bool {
    let mut command = hidden_command(ffmpeg);
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=black:s=256x144:r=1",
            "-frames:v",
            "1",
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p1",
            "-rc",
            "vbr",
            "-tune",
            "hq",
            "-multipass",
            "fullres",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ffmpeg stdout probing: one raw RGB frame at a timestamp
// ---------------------------------------------------------------------------

/// Decodes one RGB24 frame at `time` scaled to `width x height` (HUD classification).
pub fn extract_rgb_frame(
    ffmpeg: &Path,
    input: &Path,
    time: f64,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, CoreError> {
    let seek = format!("{:.3}", time.max(0.0));
    let filter = format!("scale={width}:{height}");
    let output = hidden_command(ffmpeg)
        .args(["-v", "error", "-ss"])
        .arg(&seek)
        .arg("-i")
        .arg(input)
        .args(["-frames:v", "1", "-vf"])
        .arg(&filter)
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .job_output()?;
    let expected = width as usize * height as usize * 3;
    if output.status.success() && output.stdout.len() == expected {
        Ok(output.stdout)
    } else {
        Err(CoreError::FfmpegFailed {
            code: output.status.code(),
            details: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        })
    }
}

/// Extracts one JPEG frame at `time_secs` (thumbnails and fallback preview stills).
pub fn extract_frame(
    ffmpeg: &Path,
    input: &Path,
    time_secs: f64,
    output: &Path,
    filter: &str,
) -> Result<(), CoreError> {
    let seek = format!("{:.3}", time_secs.max(0.0));
    let result = hidden_command(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-ss"])
        .arg(&seek)
        .arg("-i")
        .arg(input)
        .args(["-frames:v", "1", "-vf", filter, "-q:v", "4"])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .job_output()?;
    if result.status.success() && output.is_file() {
        Ok(())
    } else {
        Err(CoreError::FfmpegFailed {
            code: result.status.code(),
            details: String::from_utf8_lossy(&result.stderr).trim().to_string(),
        })
    }
}

// ---------------------------------------------------------------------------
// Paths and settings
// ---------------------------------------------------------------------------

/// `%APPDATA%\BornCut` — settings and last-used folders.
pub fn appdata_dir() -> PathBuf {
    if let Some(dir) = data_dir_override() {
        return dir;
    }
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("BornCut")
}

/// `%LOCALAPPDATA%\BornCut` — autosave, music cache, downloaded yt-dlp/qjs.
pub fn local_data_dir() -> PathBuf {
    if let Some(dir) = data_dir_override() {
        return dir;
    }
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("BornCut")
}

/// Overrides BornCut's own storage for isolated runs without changing Windows known folders.
///
/// In test mode (unit tests, or a test that called [`testing::isolate`]) a missing override gets
/// a per-process temp folder, and an override that names the real profile panics: a test must
/// never write to the user's BornCut folders.
fn data_dir_override() -> Option<PathBuf> {
    let explicit = std::env::var_os("BORNCUT_DATA_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    if !testing::test_mode() {
        return explicit;
    }
    match explicit {
        Some(dir) => {
            if testing::is_real_profile(&dir) {
                panic!("test resolved the real BornCut profile: {}", dir.display());
            }
            Some(dir)
        }
        None => Some(testing::isolate()),
    }
}

/// Test isolation: every BornCut folder under test resolves to a temp folder of this process.
pub mod testing {
    use std::path::{Path, PathBuf};

    /// Whether storage resolution is in test mode: unit tests, or a process that called
    /// [`isolate`] (integration tests link the library without `cfg(test)`).
    pub fn test_mode() -> bool {
        cfg!(test) || std::env::var_os("BORNCUT_TEST_GUARD").is_some()
    }

    /// Returns the isolated data folder of this test run. A test binary under `target` refuses
    /// to run without `BORNCUT_DATA_DIR` (see [`crate::guard`]); outside `target` a per-process
    /// temp folder is used. Never the real profile.
    pub fn isolate() -> PathBuf {
        if let Err(message) = crate::guard::check_current() {
            panic!("{message}");
        }
        match std::env::var_os(crate::guard::DATA_DIR_ENV).filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => std::env::temp_dir().join(format!("borncut-test-data-{}", std::process::id())),
        }
    }

    /// The user's real `%APPDATA%\BornCut` and `%LOCALAPPDATA%\BornCut`.
    pub fn is_real_profile(path: &Path) -> bool {
        ["APPDATA", "LOCALAPPDATA"].iter().any(|var| {
            std::env::var_os(var)
                .filter(|value| !value.is_empty())
                .map(|value| PathBuf::from(value).join("BornCut"))
                .is_some_and(|real| same_path(&real, path))
        })
    }

    fn same_path(a: &Path, b: &Path) -> bool {
        let norm = |p: &Path| {
            p.to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_ascii_lowercase()
        };
        norm(a) == norm(b)
    }
}

/// The app's local data folder for songs fetched from YouTube or copied there.
pub fn music_dir() -> PathBuf {
    local_data_dir().join("music")
}

pub fn settings_file() -> PathBuf {
    appdata_dir().join("settings.json")
}

pub fn autosave_file() -> PathBuf {
    local_data_dir().join("autosave.borncut.json")
}

/// Default export folder: `%USERPROFILE%\Videos\BornCut`.
pub fn default_output_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Videos")
        .join("BornCut")
}

type Settings = serde_json::Map<String, serde_json::Value>;

/// Missing or damaged settings read as empty.
pub fn read_settings_at(path: &Path) -> Settings {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Changes some settings and keeps the others (best effort for GUI callers).
pub fn update_settings_at(path: &Path, edit: impl FnOnce(&mut Settings)) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut values = read_settings_at(path);
    edit(&mut values);
    fs::write(path, serde_json::Value::Object(values).to_string())?;
    Ok(())
}

/// A number kept in the settings file.
pub fn read_setting_number(key: &str) -> Option<f64> {
    read_settings_at(&settings_file())
        .get(key)
        .and_then(serde_json::Value::as_f64)
}

/// Stores numbers in the settings file and keeps the others.
pub fn write_setting_numbers(numbers: &[(&str, f64)]) -> Result<(), CoreError> {
    update_settings_at(&settings_file(), |values| {
        for (key, value) in numbers {
            values.insert((*key).to_string(), (*value).into());
        }
    })
}

/// Remembers the last export folder and the export options for the next project.
pub fn remember_export_preferences(
    out_dir: &Path,
    export: &ExportSettings,
) -> Result<(), CoreError> {
    update_settings_at(&settings_file(), |values| {
        values.insert(
            "output_dir".to_string(),
            out_dir.to_string_lossy().into_owned().into(),
        );
        if let Ok(export) = serde_json::to_value(export) {
            values.insert("export".to_string(), export);
        }
    })
}

/// Last export folder and export options, when valid.
pub fn load_export_preferences() -> (Option<PathBuf>, Option<ExportSettings>) {
    let values = read_settings_at(&settings_file());
    let dir = values
        .get("output_dir")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .filter(|dir| !dir.as_os_str().is_empty());
    let mut export = values
        .get("export")
        .and_then(|value| serde_json::from_value::<ExportSettings>(value.clone()).ok());
    if let Some(export) = &mut export {
        // The output name belongs to the project, not to the app's shared export preferences.
        export.export_name.clear();
        export.bitrate_override = None;
    }
    (dir, export)
}

/// Remembers the folder of the last opened or saved project.
pub fn remember_last_dir(dir: &Path) -> Result<(), CoreError> {
    update_settings_at(&settings_file(), |values| {
        values.insert(
            "last_dir".to_string(),
            dir.to_string_lossy().into_owned().into(),
        );
    })
}

pub fn load_last_dir() -> Option<PathBuf> {
    read_settings_at(&settings_file())
        .get("last_dir")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
}

/// Free bytes available to the current user on the drive that holds `path` (nearest existing
/// ancestor when `path` does not exist yet).
pub fn free_space_at(path: &Path) -> Option<u64> {
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut available: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(available)
    }
    #[cfg(not(windows))]
    {
        let _ = probe;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected} ± {tolerance}, got {actual}"
        );
    }

    #[test]
    fn parses_progress_times() {
        approx(
            parse_ffmpeg_time("frame=  100 fps= 25 time=00:01:05.04 bitrate= 900kbits/s").unwrap(),
            65.04,
            0.001,
        );
        approx(
            parse_ffmpeg_time("time=01:30.5 bitrate= 500kbits/s").unwrap(),
            90.5,
            0.001,
        );
        approx(
            parse_ffmpeg_time("time=45.2 bitrate= 500kbits/s").unwrap(),
            45.2,
            0.001,
        );
        approx(
            parse_ffmpeg_time("time=01:02:03.5 speed=1.2x").unwrap(),
            3723.5,
            0.001,
        );
        assert_eq!(parse_ffmpeg_time("Stream #0:0: Video: h264, yuv420p"), None);
        assert_eq!(parse_ffmpeg_time("time=abc time=1.5"), Some(1.5));
    }

    #[test]
    fn parses_ffmpeg_duration_and_media_lines() {
        let text = "\
Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'a.mp4':
  Duration: 00:00:41.31, start: 0.000000, bitrate: 51115 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 50926 kb/s, 52.74 fps, 240 tbr, 90k tbn (default)
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 191 kb/s (default)";
        let info = parse_media_info(text).unwrap();
        assert_eq!((info.width, info.height), (1920, 1080));
        approx(info.fps, 52.74, 1e-9);
        approx(info.duration, 41.31, 1e-9);
        assert!(info.has_audio);
        let silent = "Duration: 00:00:10.00, start: 0.0\nStream #0:0: Video: h264, yuv420p, 1080x1920 [SAR 1:1], 60 fps, 60 tbr";
        let info = parse_media_info(silent).unwrap();
        assert_eq!((info.width, info.height), (1080, 1920));
        assert!(!info.has_audio);
        assert!(parse_media_info("  Duration: 00:00:10.00, start: 0.0").is_none());
        assert!(parse_media_info("Duration: N/A, start: 0.0\nVideo: h264, 1920x1080").is_none());
        assert_eq!(
            parse_duration_line("  Duration: 01:02:03.50, start: 0.0"),
            Some(3723.5)
        );
        assert_eq!(parse_duration_line("  Duration: N/A, start: 0.0"), None);
    }

    #[test]
    fn formats_times_and_sizes() {
        assert_eq!(format_clock(45.04), "0:45.0");
        assert_eq!(format_clock(125.96), "2:06.0");
        assert_eq!(format_clock_precise(12.345), "0:12.35");
        assert_eq!(format_clock_precise(3723.456), "1:02:03.46");
        assert_eq!(format_bytes(12), "12 bytes");
        assert_eq!(format_bytes(1_500), "2 KB");
        assert_eq!(format_bytes(153_400_000), "153.4 MB");
        assert_eq!(format_bytes(1_234_000_000), "1.23 GB");
    }

    #[test]
    fn finds_ffmpeg_beside_directory() {
        let dir = std::env::temp_dir().join(format!("borncut-ff-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(find_ffmpeg_beside(&dir), None);
        let ffmpeg = dir.join("ffmpeg.exe");
        fs::write(&ffmpeg, b"fake").unwrap();
        assert_eq!(find_ffmpeg_beside(&dir), Some(ffmpeg));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoder_override_skips_detection() {
        assert_eq!(
            detect_h264_encoder_with(Path::new("missing-ffmpeg"), "x264"),
            Encoder::X264
        );
        assert_eq!(
            detect_h264_encoder_with(Path::new("missing-ffmpeg"), "nvenc"),
            Encoder::Nvenc
        );
        assert_eq!(
            detect_h264_encoder_with(Path::new("missing-ffmpeg"), "auto"),
            Encoder::X264
        );
    }

    #[test]
    fn existing_outputs_get_the_next_free_number() {
        let dir = std::env::temp_dir().join(format!("borncut-free-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let first = dir.join("clip.mp4");
        assert_eq!(free_output_path(&first), first);
        fs::write(&first, b"1").unwrap();
        let second = dir.join("clip_2.mp4");
        assert_eq!(free_output_path(&first), second);
        fs::write(&second, b"2").unwrap();
        assert_eq!(free_output_path(&first), dir.join("clip_3.mp4"));
        let dotted = dir.join("clip. mp4");
        fs::write(&dotted, b"1").unwrap();
        assert_eq!(free_output_path(&dotted), dir.join("clip_2. mp4"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_merge_and_survive_bad_json() {
        let dir = std::env::temp_dir().join(format!("borncut-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        update_settings_at(&path, |values| {
            values.insert("a".into(), 1.into());
        })
        .unwrap();
        update_settings_at(&path, |values| {
            values.insert("b".into(), "x".into());
        })
        .unwrap();
        let values = read_settings_at(&path);
        assert_eq!(values["a"], 1);
        assert_eq!(values["b"], "x");
        fs::write(&path, b"not json").unwrap();
        assert!(read_settings_at(&path).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod isolation_tests {
    use super::testing;

    #[test]
    fn test_storage_never_resolves_the_real_profile() {
        let local = crate::local_data_dir();
        let app = crate::appdata_dir();
        assert!(!testing::is_real_profile(&local), "{}", local.display());
        assert!(!testing::is_real_profile(&app), "{}", app.display());
        assert!(testing::test_mode());
    }

    #[test]
    fn real_profile_paths_are_recognised() {
        let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
        if let Some(local) = local {
            assert!(testing::is_real_profile(&local.join("BornCut")));
            assert!(testing::is_real_profile(&local.join("borncut")));
        }
        assert!(!testing::is_real_profile(
            &std::env::temp_dir().join("BornCut-x")
        ));
    }
}
