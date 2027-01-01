//! Editor media preparation for the Shots page.
//!
//! The editor never decodes. It draws prepared data: a filmstrip of 128x72 JPEG tiles and an
//! envelope of 200 peaks per second of audio. Preparation covers only the ranges a project
//! needs (each shot plus a margin), so most of the footage is never read.
//!
//! Each source has one directory named by its cache key (namespace, path, size and mtime).
//! Tiles are named by absolute grid index (half-second steps from the start of the source), so
//! ranges prepared at different times never clash. `manifest.json` lists the covered spans. It
//! is written last and atomically: a cancelled job leaves tiles that nothing refers to, never a
//! manifest that claims data which is not there. Adding a range extends the entry.
//!
//! Tile `g` shows the first decoded frame at or after `g / 2` seconds, so a shot's last tile is
//! never an earlier picture. Normal passes decode keyframes only. When keyframes are more than
//! `MAX_KEYFRAME_GAP_SECONDS` apart, or a pass does not reach the end of a range, that range is
//! decoded with every frame instead.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::CancelFlag;
use crate::media_cache::{cache_key, default_root, media_identity};
use crate::proc::{CancelWatcher, JobGuard, JobOutput, hidden_command_below_normal};
use crate::timeline_media::{drain_stderr, join_stderr, stderr_details, stop_child};

/// Filmstrip tiles per source second (a tile every 0.5 s).
pub const TILES_PER_SECOND: u32 = 2;
/// Filmstrip tile size in pixels (16:9).
pub const TILE_W: u32 = 128;
pub const TILE_H: u32 = 72;
/// Thumbnail size in percent of [`TILE_W`] x [`TILE_H`].
static TILE_PERCENT: AtomicU32 = AtomicU32::new(100);

/// Sharp thumbnails on a scaled display: tiles prepared from now on have `scale` times the
/// pixels each way, up to twice. They are cached apart from the 100 % ones.
pub fn set_tile_scale(scale: f64) {
    let percent = (scale * 100.0).round().clamp(100.0, 200.0);
    TILE_PERCENT.store(percent as u32, Ordering::Relaxed);
}

/// Width and height of the tiles being prepared, both even.
fn tile_size(percent: u32) -> (u32, u32) {
    let scaled = |side: u32| (side * percent + 100) / 200 * 2;
    (scaled(TILE_W), scaled(TILE_H))
}
/// Peaks per source second.
pub const PEAKS_PER_SECOND: u32 = 200;
/// Peaks per tile step.
pub const PEAKS_PER_TILE: u32 = PEAKS_PER_SECOND / TILES_PER_SECOND;
/// Seconds of footage prepared on each side of a shot.
pub const RANGE_MARGIN_SECONDS: f64 = 3.0;
/// Largest keyframe gap a keyframe-only pass accepts. Wider gaps mean exact decoding.
pub const MAX_KEYFRAME_GAP_SECONDS: f64 = 0.6;
const PEAK_SAMPLE_RATE: u32 = 8000;
const SAMPLES_PER_PEAK: usize = (PEAK_SAMPLE_RATE / PEAKS_PER_SECOND) as usize;
const FORMAT_VERSION: u32 = 2;
/// Default disk budget for prepared media.
pub const DEFAULT_GRID_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
/// Environment override for the prepared-media budget in MiB.
pub const GRID_CACHE_ENV_VAR: &str = "BORNCUT_GRID_CACHE_MB";
const MANIFEST_FILE: &str = "manifest.json";
const PEAKS_FILE: &str = "peaks.u16";
const AUDIO_TEMP: &str = "audio.s16";
const SCRUB_TEMP: &str = "scrub-pass.mjpeg";
const SCRUB_PACK: &str = "scrub-keys.mjpeg";
const SCRUB_INDEX: &str = "scrub-keys.json";
// JPEG readers interpret YCbCr as BT.601. Convert the source matrix before encoding.
const SCRUB_SCALE: &str = "scale=480:270:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=area:out_color_matrix=bt601";
const FIXED_TIMEOUT_SECONDS: f64 = 30.0;
const TIMEOUT_SECONDS_PER_SOURCE_SECOND: f64 = 2.0;
const WATCH_INTERVAL: Duration = Duration::from_millis(20);
/// Extra source time decoded past each pass so the last tile has a frame at or after it.
const PASS_TAIL_SECONDS: f64 = 1.0;
/// Shortest span one FFmpeg pass decodes (2 s of tiles).
const MIN_PASS_TILES: u32 = 4;

/// Kind of prepared source. The namespace keeps clip grids and song envelopes apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepKind {
    Clip,
    Song,
}

impl PrepKind {
    fn namespace(self) -> &'static str {
        match self {
            Self::Clip => "grid-v2",
            Self::Song => "audio-v2",
        }
    }
}

/// Half-open range of tile indices (half-second steps from the source start).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

/// Tiles needed to show `[start_s, end_s]`, including the tile at or after `end_s`.
pub fn span_for_seconds(start_s: f64, end_s: f64) -> Span {
    let per_second = f64::from(TILES_PER_SECOND);
    let start = (start_s.max(0.0) * per_second).floor() as u32;
    let end = (end_s.max(0.0) * per_second).ceil() as u32 + 1;
    Span {
        start,
        end: end.max(start),
    }
}

/// Sorts and merges overlapping or touching spans; empty spans are dropped.
pub fn merge_spans(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|span| span.end > span.start);
    spans.sort();
    let mut merged: Vec<Span> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

/// Parts of `wanted` that `covered` does not already cover. `covered` must be merged.
pub fn missing_spans(covered: &[Span], wanted: Span) -> Vec<Span> {
    let mut missing = Vec::new();
    let mut cursor = wanted.start;
    for span in covered {
        if span.end <= cursor {
            continue;
        }
        if span.start >= wanted.end {
            break;
        }
        if span.start > cursor {
            missing.push(Span {
                start: cursor,
                end: span.start,
            });
        }
        cursor = cursor.max(span.end);
    }
    if cursor < wanted.end {
        missing.push(Span {
            start: cursor,
            end: wanted.end,
        });
    }
    missing
}

fn covers(covered: &[Span], index: u32) -> bool {
    covered
        .iter()
        .any(|span| span.start <= index && index < span.end)
}

/// Manifest written last inside every source directory.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GridManifest {
    pub version: u32,
    pub has_audio: bool,
    /// True when any range of this source needed exact-frame decoding.
    pub sparse: bool,
    pub peak_count: u32,
    pub covered: Vec<Span>,
    #[serde(default)]
    pub source_height: u32,
}

/// A prepared source with its peak envelope loaded (a few kilobytes per minute of audio).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedSource {
    pub key: String,
    pub dir: PathBuf,
    pub manifest: GridManifest,
    pub peaks: Vec<u16>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ScrubFrame {
    pub time: f64,
    offset: u64,
    len: u32,
}

#[derive(Default, Serialize, Deserialize)]
struct ScrubIndex {
    covered: Vec<Span>,
    frames: Vec<ScrubFrame>,
}

fn scrub_index(dir: &Path) -> ScrubIndex {
    if !dir.join(SCRUB_PACK).is_file() {
        return ScrubIndex::default();
    }
    fs::read(dir.join(SCRUB_INDEX))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

/// Finds a prepared keyframe for this time. The clip's own pictures take priority.
pub fn scrub_frame(dir: &Path, time: f64, start: f64, end: f64) -> Option<ScrubFrame> {
    let index = scrub_index(dir);
    if !time.is_finite() || time < 0.0 || !covers(&index.covered, (time * 2.0).floor() as u32) {
        return None;
    }
    index.frames.iter().copied().filter(|frame| {
        (start <= frame.time && frame.time < end) || (frame.time - time).abs() <= 1.0
    })
        .min_by(|a, b| {
            let outside = |frame: &ScrubFrame| frame.time < start || frame.time >= end;
            outside(a).cmp(&outside(b))
                .then_with(|| (a.time - time).abs().total_cmp(&(b.time - time).abs()))
        })
}

pub fn read_scrub_frame(dir: &Path, frame: ScrubFrame) -> std::io::Result<Vec<u8>> {
    if frame.len > 1024 * 1024 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut file = fs::File::open(dir.join(SCRUB_PACK))?;
    let mut bytes = vec![0; frame.len as usize];
    file.seek(SeekFrom::Start(frame.offset))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn store_scrub(dir: &Path, span: Span, keyframes: &[f64]) -> std::io::Result<()> {
    let path = dir.join(SCRUB_TEMP);
    let raw = if keyframes.is_empty() { Vec::new() } else { fs::read(&path)? };
    let mut pictures = Vec::new();
    let mut rest = raw.as_slice();
    while let Some(start) = find(rest, &[0xff, 0xd8]) {
        let Some(end) = find(&rest[start + 2..], &[0xff, 0xd9]) else { break };
        let stop = start + 2 + end + 2;
        pictures.push(&rest[start..stop]);
        rest = &rest[stop..];
    }
    if pictures.len() != keyframes.len() {
        return Ok(());
    }
    let mut index = scrub_index(dir);
    let mut pack = fs::OpenOptions::new().create(true).append(true).open(dir.join(SCRUB_PACK))?;
    let mut offset = pack.metadata()?.len();
    for (time, picture) in keyframes.iter().zip(pictures) {
        let time = f64::from(span.start) / 2.0 + time;
        if index.frames.iter().any(|frame| (frame.time - time).abs() < 0.000_1) {
            continue;
        }
        pack.write_all(picture)?;
        index.frames.push(ScrubFrame { time, offset, len: picture.len() as u32 });
        offset += picture.len() as u64;
    }
    index.covered.push(span);
    index.covered = merge_spans(index.covered);
    write_atomic(&dir.join(SCRUB_INDEX), &serde_json::to_vec(&index)?)
        .map_err(|error| std::io::Error::other(error.to_string()))
}

impl PreparedSource {
    pub fn fill_scrub(&self, ffmpeg: &Path, source: &Path, cancel: &CancelFlag) -> Result<(), PrepError> {
        let lock = key_lock(&self.key);
        let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let spans = scrub_index(&self.dir).covered;
        let mut height = self.manifest.source_height;
        for span in self.manifest.covered.iter().flat_map(|&span| missing_spans(&spans, span)) {
            if height == 0 {
                height = source_headers(ffmpeg, source).1;
            }
            let start = (f64::from(span.start) / 2.0).to_string();
            let seconds = f64::from(span.end - span.start) / 2.0 + PASS_TAIL_SECONDS;
            let length = seconds.to_string();
            let output = self.dir.join(SCRUB_TEMP);
            let _ = fs::remove_file(&output);
            let scale = scrub_scale(height);
            let filter = format!("trim=duration={length},showinfo@scrub,{scale}");
            let args = ffmpeg_args(
                &["-y", "-v", "info", "-nostats", "-ss", &start, "-t", &length, "-skip_frame", "nokey", "-i"],
                source,
                &["-map", "0:v:0", "-vf", &filter, "-fps_mode", "passthrough", "-c:v", "mjpeg", "-q:v", "9", "-f", "mjpeg", &output.to_string_lossy()],
            );
            let result = run_ffmpeg(ffmpeg, &args, job_timeout(seconds), cancel, None);
            if let Ok(stderr) = &result {
                let times = parse_frame_times(stderr, "showinfo@scrub");
                let _ = store_scrub(&self.dir, span, &times);
            }
            let _ = fs::remove_file(&output);
            result?;
        }
        Ok(())
    }

    /// Tile file covering source time `seconds` (the first tile at or after it). `None` when that
    /// tile is outside the prepared ranges or its file is missing.
    pub fn tile_path(&self, seconds: f64) -> Option<PathBuf> {
        if !seconds.is_finite() {
            return None;
        }
        let index = (seconds.max(0.0) * f64::from(TILES_PER_SECOND) - 1e-9).ceil() as u32;
        if !covers(&self.manifest.covered, index) {
            return None;
        }
        let path = self.dir.join(tile_name(index));
        path.is_file().then_some(path)
    }

    /// True when every tile and peak of `[start_s, end_s]` lies inside the prepared ranges.
    pub fn covers_range(&self, start_s: f64, end_s: f64) -> bool {
        if !start_s.is_finite() || !end_s.is_finite() {
            return false;
        }
        let mut wanted = span_for_seconds(start_s, end_s);
        // Nothing to prepare lies past the source's end: a longer range is silent there.
        let last = self.manifest.peak_count.div_ceil(PEAKS_PER_TILE);
        wanted.end = wanted.end.min(last).max(wanted.start);
        missing_spans(&self.manifest.covered, wanted).is_empty()
    }

    /// Loudest peak per bin over `[start_s, end_s)`, scaled to `0..=1`. `None` when the range is
    /// not prepared or the source has no audio.
    pub fn wave_bins(&self, start_s: f64, end_s: f64, bins: u16) -> Option<Vec<f32>> {
        if !self.manifest.has_audio || bins == 0 || end_s.partial_cmp(&start_s) != Some(std::cmp::Ordering::Greater) {
            return None;
        }
        if !self.covers_range(start_s, end_s) {
            return None;
        }
        let per_bin = (end_s - start_s) / f64::from(bins);
        let per_second = f64::from(PEAKS_PER_SECOND);
        let values = (0..bins)
            .map(|bin| {
                let from = start_s + per_bin * f64::from(bin);
                let to = from + per_bin;
                let first = (from * per_second).floor() as usize;
                let last = ((to * per_second).ceil() as usize).max(first + 1);
                let loudest = self
                    .peaks
                    .get(first..last.min(self.peaks.len()))
                    .and_then(|slice| slice.iter().copied().max())
                    .unwrap_or(0);
                f32::from(loudest) / 32768.0
            })
            .collect();
        Some(values)
    }

    /// Peak at source time `seconds`, or `None` outside the prepared ranges.
    pub fn peak_at(&self, seconds: f64) -> Option<u16> {
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        let peak = (seconds * f64::from(PEAKS_PER_SECOND)).floor() as u32;
        if !covers(&self.manifest.covered, peak / PEAKS_PER_TILE) {
            return None;
        }
        self.peaks.get(peak as usize).copied()
    }
}

/// Why a source could not be prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepError {
    Cancelled,
    Missing(PathBuf),
    NoVideo,
    NoAudio,
    Timeout,
    Failed(String),
    Io(String),
}

impl fmt::Display for PrepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "Cancelled."),
            Self::Missing(path) => write!(f, "Source file is missing: {}", path.display()),
            Self::NoVideo => write!(f, "No video frames."),
            Self::NoAudio => write!(f, "No audio stream."),
            Self::Timeout => write!(f, "Timed out."),
            Self::Failed(message) | Self::Io(message) => write!(f, "{message}"),
        }
    }
}

/// Filmstrip and waveform cache rooted at one folder, bounded to `max_bytes`.
#[derive(Clone, Debug)]
pub struct PrepCache {
    root: PathBuf,
    max_bytes: u64,
}

impl PrepCache {
    pub fn new(root: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            root: root.into(),
            max_bytes,
        }
    }

    /// `%LOCALAPPDATA%\BornCut\cache\timeline\grid` (or `BORNCUT_DATA_DIR`), with the budget
    /// from `BORNCUT_GRID_CACHE_MB`.
    pub fn from_env() -> Self {
        let max = std::env::var(GRID_CACHE_ENV_VAR)
            .ok()
            .and_then(|text| crate::media_cache::parse_max_bytes_mb(&text))
            .unwrap_or(DEFAULT_GRID_CACHE_BYTES);
        Self::new(default_root().join("grid"), max)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Cache key for `source` of `kind`, from its canonical path, size and mtime.
    pub fn key_for(&self, kind: PrepKind, source: &Path) -> Option<String> {
        let (path, size, mtime_ns) = media_identity(source)?;
        let size = size.to_string();
        let mtime_ns = mtime_ns.to_string();
        let percent = TILE_PERCENT.load(Ordering::Relaxed);
        let tiles = format!("tiles{percent}");
        let mut parts = vec![path.as_str(), size.as_str(), mtime_ns.as_str()];
        if percent != 100 && kind == PrepKind::Clip {
            parts.push(&tiles);
        }
        Some(cache_key(kind.namespace(), &parts))
    }

    /// Total bytes of all entries under the root.
    pub fn total_bytes(&self) -> u64 {
        self.entries().iter().map(|entry| entry.bytes).sum()
    }

    /// Removes the least recently used entries that are not in `pinned` until the root fits the
    /// budget. Returns the bytes freed. Pinned entries are never removed.
    pub fn evict(&self, pinned: &HashSet<String>) -> u64 {
        let mut entries = self.entries();
        let mut total: u64 = entries.iter().map(|entry| entry.bytes).sum();
        let mut freed = 0;
        entries.sort_by_key(|entry| entry.modified);
        for entry in entries {
            if total <= self.max_bytes {
                break;
            }
            if pinned.contains(&entry.name) {
                continue;
            }
            if fs::remove_dir_all(&entry.path).is_ok() {
                total = total.saturating_sub(entry.bytes);
                freed += entry.bytes;
            }
        }
        freed
    }

    fn entries(&self) -> Vec<EntryInfo> {
        let Ok(read) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for item in read.flatten() {
            let path = item.path();
            if !path.is_dir() {
                continue;
            }
            let modified = fs::metadata(path.join(MANIFEST_FILE))
                .and_then(|meta| meta.modified())
                .or_else(|_| item.metadata().and_then(|meta| meta.modified()))
                .unwrap_or(UNIX_EPOCH);
            found.push(EntryInfo {
                name: item.file_name().to_string_lossy().into_owned(),
                bytes: dir_bytes(&path),
                path,
                modified,
            });
        }
        found
    }
}

struct EntryInfo {
    name: String,
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(read) = fs::read_dir(dir) else {
        return 0;
    };
    read.flatten()
        .filter_map(|item| item.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

fn io_error(path: &Path, error: &std::io::Error) -> PrepError {
    PrepError::Io(format!("{}: {error}", path.display()))
}

fn tile_name(index: u32) -> String {
    format!("{index:06}.jpg")
}

/// Pass timeout: a fixed minimum plus a share of the decoded length.
pub fn job_timeout(seconds: f64) -> Duration {
    Duration::from_secs_f64(
        FIXED_TIMEOUT_SECONDS + seconds.max(0.0) * TIMEOUT_SECONDS_PER_SOURCE_SECOND,
    )
}

/// Peak per 40 samples (200 per second at 8 kHz): the absolute maximum of each chunk.
pub fn peaks_from_s16le(pcm: &[u8]) -> Vec<u16> {
    let samples = pcm.len() / 2;
    let count = samples.div_ceil(SAMPLES_PER_PEAK);
    (0..count)
        .map(|peak| {
            let start = peak * SAMPLES_PER_PEAK;
            let end = (start + SAMPLES_PER_PEAK).min(samples);
            let mut max = 0i32;
            for index in start..end {
                let sample = i16::from_le_bytes([pcm[index * 2], pcm[index * 2 + 1]]);
                max = max.max(i32::from(sample).abs());
            }
            max as u16
        })
        .collect()
}

/// Lock per cache key, so two jobs never write the same entry at once.
fn key_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map.lock().unwrap_or_else(|error| error.into_inner());
    map.entry(key.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), PrepError> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|error| io_error(&tmp, &error))?;
    fs::rename(&tmp, path).map_err(|error| io_error(path, &error))
}

fn read_manifest(dir: &Path) -> Option<GridManifest> {
    let raw = fs::read(dir.join(MANIFEST_FILE)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn save_manifest(dir: &Path, manifest: &GridManifest) -> Result<(), PrepError> {
    let raw = serde_json::to_vec(manifest).map_err(|error| PrepError::Io(error.to_string()))?;
    write_atomic(&dir.join(MANIFEST_FILE), &raw)
}

fn peak_count_for(duration: f64) -> u32 {
    (duration.max(0.0) * f64::from(PEAKS_PER_SECOND)).ceil() as u32
}

/// Writes `pcm` (8 kHz mono s16le starting at tile index `first_tile`) into the peak file.
fn store_peaks(dir: &Path, peak_count: u32, first_tile: u32, pcm: &[u8]) -> Result<(), PrepError> {
    let path = dir.join(PEAKS_FILE);
    let expected = peak_count as usize * 2;
    let mut raw = fs::read(&path).unwrap_or_default();
    if raw.len() != expected {
        raw = vec![0u8; expected];
    }
    let base = first_tile as usize * PEAKS_PER_TILE as usize;
    for (index, peak) in peaks_from_s16le(pcm).into_iter().enumerate() {
        let at = base + index;
        if at >= peak_count as usize {
            break;
        }
        raw[at * 2..at * 2 + 2].copy_from_slice(&peak.to_le_bytes());
    }
    write_atomic(&path, &raw)
}

fn load_prepared(dir: &Path, key: &str, manifest: GridManifest) -> Result<PreparedSource, PrepError> {
    let path = dir.join(PEAKS_FILE);
    let raw = fs::read(&path).map_err(|error| io_error(&path, &error))?;
    if raw.len() != manifest.peak_count as usize * 2 {
        return Err(PrepError::Io(format!(
            "Peaks file is incomplete: {}",
            path.display()
        )));
    }
    let peaks = (0..raw.len() / 2)
        .map(|index| u16::from_le_bytes([raw[index * 2], raw[index * 2 + 1]]))
        .collect();
    Ok(PreparedSource {
        key: key.to_string(),
        dir: dir.to_path_buf(),
        manifest,
        peaks,
    })
}

/// Opens the entry for `key`. An entry from another format version or duration is replaced.
fn open_entry(
    cache: &PrepCache,
    key: &str,
    ffmpeg: &Path,
    source: &Path,
    duration: f64,
) -> Result<(PathBuf, GridManifest), PrepError> {
    let dir = cache.root.join(key);
    let peak_count = peak_count_for(duration);
    if let Some(manifest) = read_manifest(&dir)
        && manifest.version == FORMAT_VERSION
        && manifest.peak_count == peak_count
    {
        return Ok((dir, manifest));
    }
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|error| io_error(&dir, &error))?;
    let (has_audio, source_height) = source_headers(ffmpeg, source);
    let manifest = GridManifest {
        version: FORMAT_VERSION,
        has_audio,
        sparse: false,
        peak_count,
        covered: Vec::new(),
        source_height,
    };
    store_peaks(&dir, peak_count, 0, &[])?;
    save_manifest(&dir, &manifest)?;
    Ok((dir, manifest))
}

/// Runs FFmpeg with the given arguments and returns its stderr. When `sink` is given, stdout is
/// streamed into it. The child is killed when `cancel` flips or `timeout` passes.
/// Receives FFmpeg's stdout in order.
type ChunkSink<'a> = &'a mut dyn FnMut(&[u8]) -> Result<(), PrepError>;

/// The first audio stream of `source` as mono 32-bit float at `rate`, at most `max_seconds`.
pub(crate) fn decode_mono_f32(
    ffmpeg: &Path,
    source: &Path,
    rate: u32,
    max_seconds: u32,
    timeout: Duration,
    cancel: &CancelFlag,
) -> Result<Vec<f32>, PrepError> {
    let rate = rate.to_string();
    let length = max_seconds.to_string();
    let args = ffmpeg_args(
        &["-v", "error", "-nostdin", "-i"],
        source,
        &[
            "-map", "0:a:0", "-t", &length, "-vn", "-ac", "1", "-ar", &rate, "-f", "f32le",
            "pipe:1",
        ],
    );
    let mut bytes = Vec::new();
    let mut sink = |chunk: &[u8]| {
        bytes.extend_from_slice(chunk);
        Ok(())
    };
    run_ffmpeg(ffmpeg, &args, timeout, cancel, Some(&mut sink))?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[OsString],
    timeout: Duration,
    cancel: &CancelFlag,
    mut sink: Option<ChunkSink<'_>>,
) -> Result<Vec<u8>, PrepError> {
    if cancel.is_cancelled() {
        return Err(PrepError::Cancelled);
    }
    let mut command = hidden_command_below_normal(ffmpeg);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(if sink.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| PrepError::Failed(format!("Could not start FFmpeg: {error}")))?;
    let job = JobGuard::attach(&child).map(Arc::new);
    let stdout = child.stdout.take();
    let stderr_thread = child.stderr.take().map(drain_stderr);
    let child = Arc::new(Mutex::new(child));

    // One flag for both causes: the caller's cancel and the timeout kill the child through the
    // same watcher.
    let job_cancel = crate::CancelFlag::new();
    let finished = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + timeout;
    let watchdog = {
        let job_cancel = job_cancel.clone();
        let parent = cancel.clone();
        let finished = Arc::clone(&finished);
        let timed_out = Arc::clone(&timed_out);
        thread::spawn(move || {
            while !finished.load(Ordering::SeqCst) {
                if parent.is_cancelled() {
                    job_cancel.cancel();
                    return;
                }
                if Instant::now() >= deadline {
                    timed_out.store(true, Ordering::SeqCst);
                    job_cancel.cancel();
                    return;
                }
                thread::sleep(WATCH_INTERVAL);
            }
        })
    };
    let watcher = CancelWatcher::spawn(&child, job.clone(), job_cancel.clone());

    let mut failure: Option<PrepError> = None;
    if let Some(sink) = sink.as_mut() {
        match stdout {
            Some(mut out) => {
                let mut buffer = vec![0u8; 64 * 1024];
                loop {
                    if job_cancel.is_cancelled() {
                        break;
                    }
                    match out.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => {
                            if let Err(error) = sink(&buffer[..read]) {
                                failure = Some(error);
                                break;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => {
                            failure = Some(PrepError::Io(format!(
                                "Could not read FFmpeg output: {error}"
                            )));
                            break;
                        }
                    }
                }
            }
            None => failure = Some(PrepError::Io("FFmpeg stdout pipe unavailable.".into())),
        }
    }
    if failure.is_some() || job_cancel.is_cancelled() {
        stop_child(&child, &job);
    }
    let stderr = join_stderr(stderr_thread);
    finished.store(true, Ordering::SeqCst);
    watcher.finish();
    let _ = watchdog.join();
    let status = child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .wait();

    if cancel.is_cancelled() {
        return Err(PrepError::Cancelled);
    }
    if timed_out.load(Ordering::SeqCst) {
        return Err(PrepError::Timeout);
    }
    if let Some(error) = failure {
        return Err(error);
    }
    let status =
        status.map_err(|error| PrepError::Io(format!("Could not wait for FFmpeg: {error}")))?;
    if !status.success() {
        return Err(PrepError::Failed(stderr_details(&stderr)));
    }
    Ok(stderr)
}

/// Reads headers for the audio stream and original picture height.
fn source_headers(ffmpeg: &Path, source: &Path) -> (bool, u32) {
    let mut command = hidden_command_below_normal(ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-i"]).arg(source);
    match command.stdin(Stdio::null()).job_output() {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stderr);
            let audio = text.lines().any(|line| line.trim_start().starts_with("Stream #") && line.contains("Audio:"));
            (audio, crate::parse_media_info(&text).map_or(0, |info| info.height))
        }
        Err(_) => (false, 0),
    }
}

fn scrub_scale(height: u32) -> String {
    // The NV12 reader's standard-definition matrix is BT.601 and its HD matrix
    // is BT.709 when Media Foundation does not attach a matrix.
    let matrix = match height {
        0 => "auto",
        1..720 => "bt601",
        _ => "bt709",
    };
    format!("{SCRUB_SCALE}:in_color_matrix={matrix}")
}

fn check_source(source: &Path, cancel: &CancelFlag) -> Result<(), PrepError> {
    if cancel.is_cancelled() {
        return Err(PrepError::Cancelled);
    }
    if media_identity(source).is_none() {
        return Err(PrepError::Missing(source.to_path_buf()));
    }
    Ok(())
}

/// Splits the MJPEG byte stream from FFmpeg into complete JPEG frames. Frame `n` is tile
/// `first + n`; only frames below `limit` are written.
struct TileSplitter {
    buffer: Vec<u8>,
    dir: PathBuf,
    first: u32,
    limit: u32,
    next: u32,
}

impl TileSplitter {
    fn new(dir: PathBuf, first: u32, limit: u32) -> Self {
        Self {
            buffer: Vec::new(),
            dir,
            first,
            limit,
            next: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), PrepError> {
        self.buffer.extend_from_slice(bytes);
        loop {
            match find(&self.buffer, &[0xFF, 0xD8]) {
                Some(0) => {}
                Some(start) => {
                    self.buffer.drain(..start);
                }
                None => {
                    let keep = usize::from(self.buffer.last() == Some(&0xFF));
                    let cut = self.buffer.len() - keep;
                    self.buffer.drain(..cut);
                    return Ok(());
                }
            }
            let Some(end) = find(&self.buffer[2..], &[0xFF, 0xD9]).map(|at| at + 2) else {
                return Ok(());
            };
            let frame: Vec<u8> = self.buffer.drain(..end + 2).collect();
            let index = self.first + self.next;
            if index < self.limit {
                let path = self.dir.join(tile_name(index));
                fs::write(&path, &frame).map_err(|error| io_error(&path, &error))?;
            }
            self.next += 1;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8; 2]) -> Option<usize> {
    haystack.windows(2).position(|pair| pair == needle)
}

/// Keyframe times (seconds from the pass start) that FFmpeg reported through `showinfo`.
fn parse_keyframes(stderr: &[u8]) -> Vec<f64> {
    parse_frame_times(stderr, "Parsed_showinfo")
}

fn parse_frame_times(stderr: &[u8], filter: &str) -> Vec<f64> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| line.contains(filter))
        .filter_map(|line| line.split("pts_time:").nth(1))
        .filter_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .collect()
}

/// True when two consecutive keyframes (or the pass start and the first one) are too far apart.
fn keyframes_too_sparse(keyframes: &[f64]) -> bool {
    let mut previous = 0.0;
    for &keyframe in keyframes {
        if keyframe - previous > MAX_KEYFRAME_GAP_SECONDS {
            return true;
        }
        previous = keyframe;
    }
    false
}

/// Tiles whose time is at or before the last keyframe: each has a decoded frame at or after it.
fn valid_tile_count(emitted: u32, keyframes: &[f64]) -> u32 {
    match keyframes.last() {
        None => 0,
        Some(&last) => {
            let count = (last * f64::from(TILES_PER_SECOND) + 1e-6).floor() as u32 + 1;
            emitted.min(count)
        }
    }
}

struct ClipPass {
    emitted: u32,
    keyframes: Vec<f64>,
    pcm: Vec<u8>,
}

/// One FFmpeg process per range: tiles to the grid, audio to a temp file.
#[allow(clippy::too_many_arguments)]
fn run_clip_pass(
    ffmpeg: &Path,
    source: &Path,
    dir: &Path,
    has_audio: bool,
    source_height: u32,
    missing: Span,
    exact: bool,
    timeout: Duration,
    cancel: &CancelFlag,
) -> Result<ClipPass, PrepError> {
    let start_s = f64::from(missing.start) / f64::from(TILES_PER_SECOND);
    let length_s = f64::from(missing.end - missing.start) / f64::from(TILES_PER_SECOND)
        + PASS_TAIL_SECONDS;
    let start = format!("{start_s:.3}");
    let length = format!("{length_s:.3}");
    let audio_path = dir.join(AUDIO_TEMP);
    // A temp file left by an interrupted pass would make FFmpeg stop at its overwrite prompt
    // (stdin is closed), so it is removed before every pass and `-y` is passed.
    let _ = fs::remove_file(&audio_path);
    let audio_arg = audio_path.to_string_lossy().into_owned();
    let (width, height) = tile_size(TILE_PERCENT.load(Ordering::Relaxed));
    let tile_filter = format!(
        "{}fps={TILES_PER_SECOND}:round=up,scale={width}:{height}:flags=area",
        if exact { "" } else { "showinfo," }
    );
    let mut head: Vec<&str> = vec!["-y", "-v", "info", "-hide_banner", "-nostdin", "-nostats", "-ss", &start];
    if !exact {
        head.extend(["-skip_frame", "nokey"]);
    }
    head.push("-i");
    let scrub_path = dir.join(SCRUB_TEMP);
    let scrub_arg = scrub_path.to_string_lossy();
    let scale = scrub_scale(source_height);
    let graph = format!(
        "[0:v]split[t][s];[t]{tile_filter}[tile];[s]trim=duration={length},showinfo@scrub,{scale}[scrub]"
    );
    let mut tail: Vec<&str> = vec![
        "-map", "0:v:0", "-t", &length, "-vf", &tile_filter,
    ];
    if !exact {
        tail = vec!["-filter_complex_threads", "1", "-filter_complex", &graph, "-map", "[tile]", "-t", &length];
    }
    tail.extend(["-c:v", "mjpeg", "-q:v", "6", "-f", "mjpeg", "pipe:1"]);
    if !exact {
        let _ = fs::remove_file(&scrub_path);
        tail.extend(["-map", "[scrub]", "-fps_mode", "passthrough", "-c:v", "mjpeg", "-q:v", "9", "-f", "mjpeg", &scrub_arg]);
    }
    if has_audio {
        tail.extend([
            "-map", "0:a:0", "-t", &length, "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le",
            audio_arg.as_str(),
        ]);
    }
    let args = ffmpeg_args(&head, source, &tail);
    let mut splitter = TileSplitter::new(dir.to_path_buf(), missing.start, missing.end);
    let mut sink = |bytes: &[u8]| splitter.push(bytes);
    let stderr = run_ffmpeg(ffmpeg, &args, timeout, cancel, Some(&mut sink))?;
    if !exact {
        let times = parse_frame_times(&stderr, "showinfo@scrub");
        let _ = store_scrub(dir, missing, &times);
        let _ = fs::remove_file(&scrub_path);
    }
    let emitted = splitter.next;
    if emitted == 0 {
        let _ = fs::remove_file(&audio_path);
        return Err(PrepError::NoVideo);
    }
    let pcm = if has_audio {
        let pcm = fs::read(&audio_path).map_err(|error| io_error(&audio_path, &error))?;
        let _ = fs::remove_file(&audio_path);
        pcm
    } else {
        Vec::new()
    };
    let keyframes = if exact {
        Vec::new()
    } else {
        parse_keyframes(&stderr)
    };
    Ok(ClipPass {
        emitted,
        keyframes,
        pcm,
    })
}

/// Builds the tiles for one missing span. Returns the tiles that are now valid and whether the
/// span needed exact decoding.
fn fill_clip_span(
    ffmpeg: &Path,
    source: &Path,
    dir: &Path,
    manifest: &GridManifest,
    missing: Span,
    pass_timeout: Option<Duration>,
    cancel: &CancelFlag,
) -> Result<(Span, bool, Vec<u8>), PrepError> {
    // Seeking to the last moment of a source can yield no frame at all, so a sliver is decoded
    // together with the tiles before it.
    let missing = Span {
        start: missing.start.min(missing.end.saturating_sub(MIN_PASS_TILES)),
        end: missing.end,
    };
    let needed = missing.end - missing.start;
    let length_s = f64::from(needed) / f64::from(TILES_PER_SECOND) + PASS_TAIL_SECONDS;
    let timeout = pass_timeout.unwrap_or_else(|| job_timeout(length_s));
    let mut exact = false;
    loop {
        let pass = run_clip_pass(
            ffmpeg,
            source,
            dir,
            manifest.has_audio,
            manifest.source_height,
            missing,
            exact,
            timeout,
            cancel,
        );
        let pass = match pass {
            // A short span can hold no keyframe at all, so nothing comes out and FFmpeg fails.
            Err(PrepError::Failed(_) | PrepError::NoVideo) if !exact => {
                exact = true;
                continue;
            }
            pass => pass?,
        };
        if exact {
            return Ok((missing, true, pass.pcm));
        }
        let sparse = keyframes_too_sparse(&pass.keyframes);
        let valid = valid_tile_count(pass.emitted, &pass.keyframes).min(needed);
        if sparse || valid < needed {
            exact = true;
            continue;
        }
        return Ok((missing, sparse, pass.pcm));
    }
}

/// Builds (or reuses) the filmstrip and peaks for the given source-time ranges of a clip. Only
/// ranges not yet covered are decoded, and the entry is extended in place.
pub fn prepare_clip(
    cache: &PrepCache,
    ffmpeg: &Path,
    source: &Path,
    duration: f64,
    seconds: &[(f64, f64)],
    cancel: &CancelFlag,
) -> Result<PreparedSource, PrepError> {
    prepare_clip_with_timeout(cache, ffmpeg, source, duration, seconds, cancel, None)
}

/// [`prepare_clip`] with a fixed timeout per FFmpeg pass (tests use short timeouts).
pub fn prepare_clip_with_timeout(
    cache: &PrepCache,
    ffmpeg: &Path,
    source: &Path,
    duration: f64,
    seconds: &[(f64, f64)],
    cancel: &CancelFlag,
    pass_timeout: Option<Duration>,
) -> Result<PreparedSource, PrepError> {
    check_source(source, cancel)?;
    let key = cache
        .key_for(PrepKind::Clip, source)
        .ok_or_else(|| PrepError::Missing(source.to_path_buf()))?;
    let lock = key_lock(&key);
    let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    let (dir, mut manifest) = open_entry(cache, &key, ffmpeg, source, duration)?;

    let max_tile = span_for_seconds(0.0, duration.max(0.0)).end;
    let wanted: Vec<Span> = seconds
        .iter()
        .filter(|(start, end)| end > start)
        .map(|(start, end)| span_for_seconds(*start, *end))
        .map(|span| Span {
            start: span.start.min(max_tile),
            end: span.end.min(max_tile),
        })
        .collect();
    for want in merge_spans(wanted) {
        for missing in missing_spans(&manifest.covered, want) {
            if cancel.is_cancelled() {
                return Err(PrepError::Cancelled);
            }
            if manifest.source_height == 0 {
                manifest.source_height = source_headers(ffmpeg, source).1;
            }
            let (covered, sparse, pcm) = fill_clip_span(
                ffmpeg,
                source,
                &dir,
                &manifest,
                missing,
                pass_timeout,
                cancel,
            )?;
            if cancel.is_cancelled() {
                return Err(PrepError::Cancelled);
            }
            store_peaks(&dir, manifest.peak_count, covered.start, &pcm)?;
            manifest.covered.push(covered);
            manifest.covered = merge_spans(std::mem::take(&mut manifest.covered));
            manifest.sparse |= sparse;
            save_manifest(&dir, &manifest)?;
        }
    }
    load_prepared(&dir, &key, manifest)
}

/// Builds (or reuses) the peak envelope of a song. Songs are prepared whole.
pub fn prepare_song(
    cache: &PrepCache,
    ffmpeg: &Path,
    song: &Path,
    duration: f64,
    cancel: &CancelFlag,
) -> Result<PreparedSource, PrepError> {
    check_source(song, cancel)?;
    let key = cache
        .key_for(PrepKind::Song, song)
        .ok_or_else(|| PrepError::Missing(song.to_path_buf()))?;
    let lock = key_lock(&key);
    let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    let (dir, mut manifest) = open_entry(cache, &key, ffmpeg, song, duration)?;
    let whole = Span {
        start: 0,
        end: manifest.peak_count / PEAKS_PER_TILE + 1,
    };
    if merge_spans(manifest.covered.clone()) == vec![whole] {
        return load_prepared(&dir, &key, manifest);
    }
    if !manifest.has_audio {
        return Err(PrepError::NoAudio);
    }
    let audio_path = dir.join(AUDIO_TEMP);
    let audio_arg = audio_path.to_string_lossy().into_owned();
    let args = ffmpeg_args(
        &["-y", "-v", "error", "-hide_banner", "-nostdin", "-i"],
        song,
        &[
            "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", audio_arg.as_str(),
        ],
    );
    run_ffmpeg(ffmpeg, &args, job_timeout(duration), cancel, None)?;
    let pcm = fs::read(&audio_path).map_err(|error| io_error(&audio_path, &error))?;
    let _ = fs::remove_file(&audio_path);
    store_peaks(&dir, manifest.peak_count, 0, &pcm)?;
    manifest.covered = vec![whole];
    save_manifest(&dir, &manifest)?;
    load_prepared(&dir, &key, manifest)
}

fn ffmpeg_args(head: &[&str], source: &Path, tail: &[&str]) -> Vec<OsString> {
    let mut args: Vec<OsString> = head.iter().map(OsString::from).collect();
    args.push(source.as_os_str().to_owned());
    args.extend(tail.iter().map(OsString::from));
    args
}

/// One unit of preparation work.
#[derive(Clone, Debug, PartialEq)]
pub struct PrepJob {
    pub id: String,
    pub name: String,
    pub kind: PrepKind,
    pub source: PathBuf,
    pub duration: f64,
    /// Source-time ranges to prepare (clips). Ignored for songs, which are prepared whole.
    pub seconds: Vec<(f64, f64)>,
}

impl PrepJob {
    /// Work estimate in source seconds, used for progress.
    fn weight(&self) -> f64 {
        match self.kind {
            PrepKind::Song => self.duration.max(1.0),
            PrepKind::Clip => self
                .seconds
                .iter()
                .map(|(start, end)| (end - start).max(0.0))
                .sum::<f64>()
                .max(1.0),
        }
    }
}

/// Progress after each finished job. Weights are source seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct PrepUpdate {
    pub done_jobs: usize,
    pub total_jobs: usize,
    pub done_seconds: f64,
    pub total_seconds: f64,
    pub name: String,
}

impl PrepUpdate {
    /// Percent of the weighted work done.
    pub fn percent(&self) -> f64 {
        if self.total_seconds <= 0.0 {
            return 100.0;
        }
        (self.done_seconds / self.total_seconds * 100.0).clamp(0.0, 100.0)
    }
}

/// Result of one job.
#[derive(Debug)]
pub struct PrepOutcome {
    pub id: String,
    pub name: String,
    pub result: Result<PreparedSource, PrepError>,
}

/// Runs `jobs` on `workers` threads, reporting each finished job on the calling thread. Returns
/// `true` when cancelled: jobs not yet started are dropped, and running FFmpeg processes are
/// killed by their own cancel watchers.
pub fn prepare_jobs(
    cache: &PrepCache,
    ffmpeg: &Path,
    jobs: Vec<PrepJob>,
    workers: usize,
    cancel: &CancelFlag,
    on_update: impl FnMut(PrepUpdate),
    on_outcome: impl FnMut(PrepOutcome),
) -> bool {
    prepare_ranked_jobs(cache, ffmpeg, jobs, workers, cancel, |_| 0, on_update, on_outcome)
}

/// Ranks pending work when a worker becomes free. Running work is never duplicated or restarted.
#[allow(clippy::too_many_arguments)]
pub fn prepare_ranked_jobs(
    cache: &PrepCache,
    ffmpeg: &Path,
    jobs: Vec<PrepJob>,
    workers: usize,
    cancel: &CancelFlag,
    rank: impl Fn(&PrepJob) -> usize + Sync,
    mut on_update: impl FnMut(PrepUpdate),
    mut on_outcome: impl FnMut(PrepOutcome),
) -> bool {
    let total_jobs = jobs.len();
    let weights: Vec<(String, f64)> = jobs.iter().map(|job| (job.id.clone(), job.weight())).collect();
    let total_seconds: f64 = weights.iter().map(|(_, weight)| weight).sum();
    let queue = Mutex::new(VecDeque::from(jobs));
    let (tx, rx) = mpsc::channel::<PrepOutcome>();
    let job_scope = crate::proc::current_scope();
    thread::scope(|scope| {
        for _ in 0..workers.max(1) {
            let tx = tx.clone();
            let queue = &queue;
            let rank = &rank;
            let job_scope = job_scope.clone();
            scope.spawn(move || {
                // FFmpeg started here belongs to the same background job as its caller.
                let _scope = job_scope.as_ref().map(crate::proc::ProcScope::enter);
                loop {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let next = {
                        let mut pending = queue.lock().unwrap_or_else(|error| error.into_inner());
                        let at = pending.iter().enumerate().min_by_key(|(_, job)| rank(job))
                            .map(|(at, _)| at);
                        at.and_then(|at| pending.remove(at))
                    };
                    let Some(job) = next else {
                        break;
                    };
                    let result = match job.kind {
                        PrepKind::Clip => prepare_clip(
                            cache,
                            ffmpeg,
                            &job.source,
                            job.duration,
                            &job.seconds,
                            cancel,
                        ),
                        PrepKind::Song => {
                            prepare_song(cache, ffmpeg, &job.source, job.duration, cancel)
                        }
                    };
                    let outcome = PrepOutcome {
                        id: job.id,
                        name: job.name,
                        result,
                    };
                    if tx.send(outcome).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut done_seconds = 0.0;
        for (index, outcome) in rx.into_iter().enumerate() {
            let done_jobs = index + 1;
            if let Some((_, weight)) = weights.iter().find(|(id, _)| *id == outcome.id) {
                done_seconds += weight;
            }
            on_update(PrepUpdate {
                done_jobs,
                total_jobs,
                done_seconds,
                total_seconds,
                name: outcome.name.clone(),
            });
            on_outcome(outcome);
        }
    });
    cancel.is_cancelled()
}

/// Runs `main` while one more thread prepares whatever `next` hands out, so that clips already
/// analysed are not left waiting for the last one. The thread ends with `main`.
pub fn prepare_while<T>(
    cache: &PrepCache,
    ffmpeg: &Path,
    cancel: &CancelFlag,
    mut next: impl FnMut() -> Option<PrepJob> + Send,
    main: impl FnOnce() -> T,
) -> T {
    let done = std::sync::atomic::AtomicBool::new(false);
    let job_scope = crate::proc::current_scope();
    thread::scope(|scope| {
        let done = &done;
        scope.spawn(move || {
            let _scope = job_scope.as_ref().map(crate::proc::ProcScope::enter);
            while !done.load(std::sync::atomic::Ordering::Relaxed) && !cancel.is_cancelled() {
                match next() {
                    // A failure shows up again, and is reported, when the editor prepares.
                    Some(job) => {
                        let _ = prepare_clip(
                            cache,
                            ffmpeg,
                            &job.source,
                            job.duration,
                            &job.seconds,
                            cancel,
                        );
                    }
                    None => thread::sleep(Duration::from_millis(200)),
                }
            }
        });
        let result = main();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        result
    })
}

#[cfg(test)]
mod tile_size_tests {
    #[test]
    fn tiles_grow_with_the_display() {
        assert_eq!(super::tile_size(100), (128, 72));
        assert_eq!(super::tile_size(125), (160, 90));
        assert_eq!(super::tile_size(150), (192, 108));
        assert_eq!(super::tile_size(200), (256, 144));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn test_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../test-output/prep-tests")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("test dir");
        dir
    }

    /// Real FFmpeg for end-to-end tests: `BORNCUT_TEST_FFMPEG`, else the staged `dist` copy.
    fn real_ffmpeg() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("BORNCUT_TEST_FFMPEG").map(PathBuf::from) {
            return path.is_file().then_some(path);
        }
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dist/ffmpeg.exe");
        path.is_file().then_some(path)
    }

    /// Writes a test clip. `gop` is the keyframe interval in frames at 30 fps.
    fn make_clip(ffmpeg: &Path, path: &Path, seconds: f64, audio: bool, gop: u32) {
        make_clip_at(ffmpeg, path, seconds, audio, gop, "30");
    }

    fn make_clip_at(ffmpeg: &Path, path: &Path, seconds: f64, audio: bool, gop: u32, rate: &str) {
        let source = format!("testsrc=duration={seconds}:size=320x180:rate={rate}");
        let mut command = std::process::Command::new(ffmpeg);
        command.args(["-v", "error", "-y", "-f", "lavfi", "-i", &source]);
        if audio {
            let tone = format!("sine=frequency=440:duration={seconds}");
            command.args(["-f", "lavfi", "-i", &tone, "-c:a", "aac", "-shortest"]);
        }
        let gop = gop.to_string();
        command.args([
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", gop.as_str(), "-keyint_min", gop.as_str(),
            "-sc_threshold", "0", "-preset", "ultrafast",
        ]);
        command.arg(path);
        assert!(command.status().expect("make clip").success());
    }

    fn real_clip(name: &str, seconds: f64, audio: bool, gop: u32) -> Option<(PathBuf, PathBuf, PathBuf)> {
        let ffmpeg = real_ffmpeg()?;
        let dir = test_dir(name);
        let source = dir.join("clip.mp4");
        make_clip(&ffmpeg, &source, seconds, audio, gop);
        Some((ffmpeg, dir, source))
    }

    #[test]
    fn peaks_take_the_maximum_of_each_chunk_and_keep_a_partial_last_chunk() {
        let mut pcm = Vec::new();
        for index in 0..45i16 {
            let sample = if index == 7 { -1200i16 } else { 100 };
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(peaks_from_s16le(&pcm), vec![1200, 100]);
        assert!(peaks_from_s16le(&[]).is_empty());
    }

    #[test]
    fn a_montage_longer_than_the_song_still_gets_its_waveform() {
        // 10.5 s of song, prepared whole.
        let peaks = vec![16384u16; 2100];
        let prepared = PreparedSource {
            key: "song".into(),
            dir: PathBuf::new(),
            manifest: GridManifest {
                version: FORMAT_VERSION,
                has_audio: true,
                sparse: false,
                peak_count: 2100,
                source_height: 0,
                covered: vec![Span {
                    start: 0,
                    end: 2100 / PEAKS_PER_TILE + 1,
                }],
            },
            peaks,
        };
        for to in [10.5, 30.0] {
            let bins = prepared.wave_bins(0.0, to, 3).expect("drawn");
            assert!(bins[0] > 0.4, "to {to}: {bins:?}");
        }
        assert_eq!(prepared.wave_bins(0.0, 30.0, 3).unwrap()[2], 0.0, "silent past the end");
    }

    #[test]
    fn prepared_coverage_and_waves_follow_the_covered_ranges() {
        let mut peaks = vec![0u16; 200 * 10];
        // A loud peak at 2.5 s.
        peaks[500] = 16384;
        let prepared = PreparedSource {
            key: "k".into(),
            dir: PathBuf::from("unused"),
            manifest: GridManifest {
                version: FORMAT_VERSION,
                has_audio: true,
                sparse: false,
                peak_count: peaks.len() as u32,
                source_height: 0,
                covered: vec![Span { start: 2, end: 12 }],
            },
            peaks,
        };
        assert!(prepared.covers_range(1.0, 5.0));
        assert!(!prepared.covers_range(0.0, 5.0), "tile 0 is outside");
        assert!(!prepared.covers_range(1.0, 7.0), "past the covered end");
        let bins = prepared.wave_bins(2.0, 3.0, 4).expect("covered");
        assert_eq!(bins.len(), 4);
        // Bins are 0.25 s wide: the peak at 2.5 s is the first sample of bin 2.
        assert!((bins[2] - 0.5).abs() < 1e-6, "{bins:?}");
        assert_eq!(bins[0], 0.0);
        assert_eq!(bins[1], 0.0);
        assert!(prepared.wave_bins(0.0, 1.0, 4).is_none());
        let silent = PreparedSource {
            manifest: GridManifest {
                has_audio: false,
                ..prepared.manifest.clone()
            },
            ..prepared.clone()
        };
        assert!(silent.wave_bins(2.0, 3.0, 4).is_none());
    }

    #[test]
    fn spans_merge_and_report_only_the_missing_parts() {
        let shots = [span_for_seconds(1.0, 2.0), span_for_seconds(2.5, 3.0)];
        let merged = merge_spans(shots.to_vec());
        assert_eq!(merged, vec![Span { start: 2, end: 7 }]);
        let covered = vec![Span { start: 4, end: 6 }];
        assert_eq!(
            missing_spans(&covered, Span { start: 2, end: 10 }),
            vec![Span { start: 2, end: 4 }, Span { start: 6, end: 10 }]
        );
        assert!(missing_spans(&covered, Span { start: 4, end: 6 }).is_empty());
    }

    #[test]
    fn a_short_extension_between_two_keyframes_is_still_prepared() {
        // Keyframes every 20 s: nothing but P frames for a long way around 2 s.
        let Some((ffmpeg, dir, source)) = real_clip("between", 20.0, true, 600) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), DEFAULT_GRID_CACHE_BYTES);
        let cancel = CancelFlag::new();
        let prepared = prepare_clip(&cache, &ffmpeg, &source, 20.0, &[(2.0, 2.5)], &cancel)
            .expect("prepared");
        assert!(prepared.covers_range(2.0, 2.5));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extending_a_clip_into_the_last_tile_of_its_source_is_prepared() {
        let Some(ffmpeg) = real_ffmpeg() else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let dir = test_dir("tail");
        let source = dir.join("clip.mp4");
        // NTSC frame times fall between the half-second tiles, as game recordings do.
        make_clip_at(&ffmpeg, &source, 8.4, true, 15, "30000/1001");
        let cache = PrepCache::new(dir.join("cache"), DEFAULT_GRID_CACHE_BYTES);
        let cancel = CancelFlag::new();
        prepare_clip(&cache, &ffmpeg, &source, 8.4, &[(4.0, 7.4)], &cancel).expect("first");
        let prepared = prepare_clip(&cache, &ffmpeg, &source, 8.4, &[(4.0, 8.4)], &cancel)
            .expect("extended");
        assert!(prepared.covers_range(4.0, 8.4));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_clip_is_prepared_once_then_reused_without_ffmpeg() {
        let Some((ffmpeg, dir, source)) = real_clip("warm", 4.0, true, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let ranges = [(0.5, 3.0)];
        let cold = prepare_clip(&cache, &ffmpeg, &source, 4.0, &ranges, &CancelFlag::new()).unwrap();
        assert!(cold.manifest.has_audio);
        assert!(cold.tile_path(1.0).is_some());
        assert!(cold.peak_at(1.0).is_some());
        let loud = cold.peaks.iter().copied().max().unwrap();
        assert!(loud > 1000, "{loud}");
        let warm = prepare_clip(
            &cache,
            Path::new("Z:/does/not/exist.exe"),
            &source,
            4.0,
            &ranges,
            &CancelFlag::new(),
        )
        .unwrap();
        assert_eq!(warm, cold);
    }

    #[test]
    fn adding_a_range_extends_the_entry_without_rebuilding_it() {
        let Some((ffmpeg, dir, source)) = real_clip("extend", 8.0, true, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let first = prepare_clip(&cache, &ffmpeg, &source, 8.0, &[(0.0, 1.0)], &CancelFlag::new()).unwrap();
        let first_tile = first.dir.join(tile_name(0));
        let stamp = fs::metadata(&first_tile).unwrap().modified().unwrap();
        let second = prepare_clip(&cache, &ffmpeg, &source, 8.0, &[(5.0, 6.0)], &CancelFlag::new()).unwrap();
        assert_eq!(fs::metadata(&first_tile).unwrap().modified().unwrap(), stamp);
        assert_eq!(second.manifest.covered.len(), 2, "{:?}", second.manifest.covered);
        assert!(second.tile_path(0.5).is_some());
        assert!(second.tile_path(5.5).is_some());
        assert!(second.tile_path(3.0).is_none(), "uncovered middle");
    }

    #[test]
    fn the_same_grid_tile_is_identical_whichever_range_produced_it() {
        let Some((ffmpeg, dir, source)) = real_clip("align", 8.0, false, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let whole = PrepCache::new(dir.join("whole"), 1 << 30);
        let split = PrepCache::new(dir.join("split"), 1 << 30);
        let cancel = CancelFlag::new();
        let one = prepare_clip(&whole, &ffmpeg, &source, 8.0, &[(0.0, 4.0)], &cancel).unwrap();
        prepare_clip(&split, &ffmpeg, &source, 8.0, &[(0.0, 1.0)], &cancel).unwrap();
        let two = prepare_clip(&split, &ffmpeg, &source, 8.0, &[(1.0, 4.0)], &cancel).unwrap();
        for index in [2u32, 3, 4, 6] {
            let a = fs::read(one.dir.join(tile_name(index))).unwrap();
            let b = fs::read(two.dir.join(tile_name(index))).unwrap();
            assert_eq!(a, b, "tile {index} differs between ranges");
        }
    }

    #[test]
    fn dense_keyframes_use_keyframe_passes_and_sparse_ones_use_exact_frames() {
        let Some((ffmpeg, dir, source)) = real_clip("dense", 4.0, false, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let dense = prepare_clip(&cache, &ffmpeg, &source, 4.0, &[(0.0, 3.0)], &CancelFlag::new()).unwrap();
        assert!(!dense.manifest.sparse);
        let still = scrub_frame(&dense.dir, 1.1, 0.9, 1.6).expect("dense scrub picture");
        assert!((still.time - 1.0).abs() < 0.01);
        assert!(read_scrub_frame(&dense.dir, still).unwrap().starts_with(&[0xff, 0xd8]));
        let interior = scrub_frame(&dense.dir, 1.1, 1.3, 1.7).expect("interior keyframe");
        assert!((interior.time - 1.5).abs() < 0.01);
        assert!(scrub_frame(&dense.dir, 8.0, 7.0, 9.0).is_none());
        let tile = dense.tile_path(1.0).unwrap();
        let before = fs::read(&tile).unwrap();
        fs::remove_file(dense.dir.join(SCRUB_INDEX)).unwrap();
        fs::remove_file(dense.dir.join(SCRUB_PACK)).unwrap();
        dense.fill_scrub(&ffmpeg, &source, &CancelFlag::new()).unwrap();
        assert!(scrub_frame(&dense.dir, 1.1, 0.9, 1.6).is_some());
        assert_eq!(fs::read(tile).unwrap(), before);

        let sparse_source = dir.join("sparse.mp4");
        make_clip(&ffmpeg, &sparse_source, 4.0, false, 60);
        let sparse = prepare_clip(&cache, &ffmpeg, &sparse_source, 4.0, &[(0.0, 3.0)], &CancelFlag::new()).unwrap();
        assert!(sparse.manifest.sparse);
        assert!(sparse.tile_path(2.9).is_some(), "tail tile exists");
    }

    #[test]
    fn stale_audio_temp_file_does_not_stop_a_pass() {
        let Some((ffmpeg, dir, source)) = real_clip("stale-audio", 6.0, true, 15) else {
            return;
        };
        // What an interrupted earlier pass leaves behind.
        fs::write(dir.join(AUDIO_TEMP), b"stale").expect("stale temp file");
        let pass = run_clip_pass(
            &ffmpeg,
            &source,
            &dir,
            true,
            72,
            Span { start: 0, end: 8 },
            false,
            Duration::from_secs(60),
            &crate::CancelFlag::new(),
        )
        .expect("a pass with a stale temp file still runs");
        assert!(pass.emitted > 0, "frames were emitted");
        assert!(pass.pcm.len() > 1000, "audio replaced the 5-byte stale file");
    }

    #[test]
    fn clip_without_audio_keeps_its_grid_and_has_no_peaks() {
        let Some((ffmpeg, dir, source)) = real_clip("no-audio", 3.0, false, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let prepared = prepare_clip(&cache, &ffmpeg, &source, 3.0, &[(0.0, 2.0)], &CancelFlag::new()).unwrap();
        assert!(!prepared.manifest.has_audio);
        assert!(prepared.peaks.iter().all(|peak| *peak == 0));
        assert!(prepared.tile_path(1.5).is_some());
    }

    #[test]
    fn corrupt_missing_and_timed_out_clips_leave_nothing_referenced() {
        let Some((ffmpeg, dir, _)) = real_clip("failures", 1.0, false, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let corrupt = dir.join("corrupt.mp4");
        fs::write(&corrupt, vec![0x5Au8; 4096]).unwrap();
        let error = prepare_clip(&cache, &ffmpeg, &corrupt, 3.0, &[(0.0, 2.0)], &CancelFlag::new()).unwrap_err();
        assert!(matches!(error, PrepError::Failed(_) | PrepError::NoVideo), "{error:?}");

        let missing = dir.join("gone.mp4");
        let error = prepare_clip(&cache, &ffmpeg, &missing, 3.0, &[(0.0, 2.0)], &CancelFlag::new()).unwrap_err();
        assert_eq!(error, PrepError::Missing(missing.clone()));

        let good = dir.join("good.mp4");
        make_clip(&ffmpeg, &good, 3.0, true, 15);
        let error = prepare_clip_with_timeout(
            &cache,
            &ffmpeg,
            &good,
            3.0,
            &[(0.0, 2.0)],
            &CancelFlag::new(),
            Some(Duration::from_millis(1)),
        )
        .unwrap_err();
        assert_eq!(error, PrepError::Timeout);
        let key = cache.key_for(PrepKind::Clip, &good).unwrap();
        let manifest = read_manifest(&cache.root().join(key)).unwrap();
        assert!(manifest.covered.is_empty());
    }

    #[test]
    fn cancel_during_a_long_clip_kills_ffmpeg_and_keeps_no_coverage() {
        let Some((ffmpeg, dir, source)) = real_clip("cancel-mid", 40.0, true, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let cancel = CancelFlag::new();
        let trigger = cancel.clone();
        let started = Instant::now();
        let flipper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            trigger.cancel();
        });
        let error = prepare_clip(&cache, &ffmpeg, &source, 40.0, &[(0.0, 40.0)], &cancel).unwrap_err();
        flipper.join().unwrap();
        assert_eq!(error, PrepError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        let key = cache.key_for(PrepKind::Clip, &source).unwrap();
        let manifest = read_manifest(&cache.root().join(key)).unwrap();
        assert!(manifest.covered.is_empty());
    }

    #[test]
    fn cancelled_job_runs_drop_queued_work_and_report_cancel() {
        let Some((ffmpeg, dir, source)) = real_clip("cancel-queue", 2.0, false, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let jobs: Vec<PrepJob> = (0..6)
            .map(|index| PrepJob {
                id: format!("job-{index}"),
                name: format!("job-{index}"),
                kind: PrepKind::Clip,
                source: source.clone(),
                duration: 2.0,
                seconds: vec![(0.0, 1.0)],
            })
            .collect();
        let cancel = CancelFlag::new();
        cancel.cancel();
        let mut outcomes = 0;
        let cancelled = prepare_jobs(&cache, &ffmpeg, jobs, 2, &cancel, |_| {}, |_| outcomes += 1);
        assert!(cancelled);
        assert_eq!(outcomes, 0, "nothing starts after cancel");
    }

    #[test]
    fn job_runner_reports_every_outcome_and_survives_bad_sources() {
        let Some((ffmpeg, dir, good)) = real_clip("jobs", 2.0, true, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let corrupt = dir.join("corrupt.mp4");
        fs::write(&corrupt, vec![0x33u8; 2048]).unwrap();
        let missing = dir.join("missing.mp4");
        let job = |id: &str, source: &Path| PrepJob {
            id: id.into(),
            name: id.into(),
            kind: PrepKind::Clip,
            source: source.to_path_buf(),
            duration: 2.0,
            seconds: vec![(0.0, 1.0)],
        };
        let cache = PrepCache::new(dir.join("cache"), 1 << 30);
        let mut updates = Vec::new();
        let mut outcomes = Vec::new();
        let cancelled = prepare_ranked_jobs(
            &cache,
            &ffmpeg,
            vec![job("a", &good), job("b", &corrupt), job("c", &missing)],
            1,
            &CancelFlag::new(),
            |job| if job.id == "c" { 0 } else { 1 },
            |update| updates.push(update),
            |outcome| outcomes.push(outcome),
        );
        assert!(!cancelled);
        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes.iter().map(|outcome| outcome.id.as_str()).collect::<Vec<_>>(), ["c", "a", "b"]);
        assert_eq!(outcomes.iter().filter(|outcome| outcome.result.is_ok()).count(), 1);
        assert!((updates.last().unwrap().percent() - 100.0).abs() < 1e-9);
    }

    #[test]
    fn a_changed_source_gets_a_new_entry_and_pinned_entries_survive_eviction() {
        let Some((ffmpeg, dir, source)) = real_clip("changed", 2.0, true, 15) else {
            eprintln!("skipped: no ffmpeg");
            return;
        };
        let cache = PrepCache::new(dir.join("cache"), 1);
        let first_key = cache.key_for(PrepKind::Clip, &source).unwrap();
        let first = prepare_clip(&cache, &ffmpeg, &source, 2.0, &[(0.0, 1.0)], &CancelFlag::new()).unwrap();
        let pinned: HashSet<String> = [first_key.clone()].into_iter().collect();
        assert_eq!(cache.evict(&pinned), 0);
        assert!(cache.root().join(&first_key).is_dir());
        cache.evict(&HashSet::new());
        assert!(!cache.root().join(&first_key).exists());

        make_clip(&ffmpeg, &source, 4.0, true, 15);
        let second = prepare_clip(&cache, &ffmpeg, &source, 4.0, &[(0.0, 1.0)], &CancelFlag::new()).unwrap();
        assert_ne!(second.key, first.key);
    }

    /// Measurement on the 54-file benchmark project. Run explicitly:
    /// `cargo test -p borncut-core --lib measure_apex_54 -- --ignored --nocapture`
    /// Ranges are the shots plus the margin, read from the project file.
    #[test]
    #[ignore = "measurement on test-output/apex-54"]
    fn measure_apex_54_cold_and_warm() {
        let ffmpeg = real_ffmpeg().expect("dist/ffmpeg.exe");
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../test-output/apex-54");
        let project_path = std::env::var_os("BORNCUT_MEASURE_PROJECT")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("apex54.json"));
        let raw = fs::read(project_path).expect("project json");
        let project: serde_json::Value = serde_json::from_slice(&raw).expect("valid json");
        let mut ranges: HashMap<String, Vec<(f64, f64)>> = HashMap::new();
        for shot in project["shots"].as_array().expect("shots") {
            let file = shot["source"].as_str().unwrap_or_default().to_string();
            let start = shot["start"].as_f64().unwrap_or(0.0);
            let end = shot["end"].as_f64().unwrap_or(start);
            let margin = RANGE_MARGIN_SECONDS;
            ranges.entry(file).or_default().push(((start - margin).max(0.0), end + margin));
        }
        let jobs: Vec<PrepJob> = project["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|file| {
                let id = file["id"].as_str().unwrap_or_default().to_string();
                PrepJob {
                    name: file["name"].as_str().unwrap_or_default().into(),
                    kind: PrepKind::Clip,
                    source: PathBuf::from(file["path"].as_str().unwrap_or_default()),
                    duration: file["duration"].as_f64().unwrap_or(1.0),
                    seconds: ranges.get(&id).cloned().unwrap_or_default(),
                    id,
                }
            })
            .collect();
        let cache_root = root.join("grid-cache");
        let _ = fs::remove_dir_all(&cache_root);
        let cache = PrepCache::new(&cache_root, DEFAULT_GRID_CACHE_BYTES);
        let workers: usize = std::env::var("BORNCUT_PREP_WORKERS")
            .ok()
            .and_then(|text| text.parse().ok())
            .unwrap_or(3);
        println!("workers={workers} jobs={} ranges={}", jobs.len(), jobs.iter().map(|job| job.seconds.len()).sum::<usize>());
        for pass in ["cold", "warm"] {
            let started = Instant::now();
            let mut failures = Vec::new();
            let mut done = 0usize;
            let cancelled = prepare_jobs(
                &cache,
                &ffmpeg,
                jobs.clone(),
                workers,
                &CancelFlag::new(),
                |_| done += 1,
                |outcome| {
                    if let Err(error) = outcome.result {
                        failures.push(format!("{}: {error}", outcome.name));
                    }
                },
            );
            println!(
                "{pass}: {:.2}s cancelled={cancelled} jobs_done={done} cache_bytes={} failures={failures:?}",
                started.elapsed().as_secs_f64(),
                cache.total_bytes()
            );
        }
    }
}
