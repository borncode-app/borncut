//! Montage rendering, reading every shot from its original clip.
//!
//! Each shot is an input trimmed with `-ss`/`-t`; a filter graph normalises every segment to the
//! output size and 60 fps, concatenates video and audio, and optionally mixes a song that fades
//! out at the end. Per-shot source audio uses hard gap compensation (`>= 15 ms`), so source
//! packet PTS gaps (seen in some DVR captures) are filled with silence at the same timeline
//! position instead of collapsing and shifting later audio earlier relative to video. YouTube,
//! TikTok, Instagram and Facebook outputs use the chosen quality level (12/24/50 or 12/18/25
//! Mbps; 5-50 with CLI `--bitrate`; Instagram capped at 25 Mbps including `-maxrate`). Vertical
//! platforms with identical encoder settings render once and copy the verified file. Discord
//! outputs have a hard byte cap: any result over the cap is encoded again (NVENC falls back to
//! x264, then x264 lowers its bitrate) up to four attempts.
//!
//! Montages of up to the tuning's chunk size render in a single FFmpeg pass. Larger montages
//! render sequentially in bounded chunks (size chosen by encoder + decode mode, at most
//! [`RENDER_CHUNK_CUTS`] cuts; same per-shot inputs, filters and video encoder, PCM audio in MOV)
//! so only a bounded number of decoders are open at once; the chunks are then concatenated with
//! video stream copy and the song/levels are mixed and encoded to AAC once in the final mux.
//! When the real probe succeeds, cut inputs decode with NVDEC and GPU frames downloaded as CPU
//! nv12 before the CPU filters; otherwise they fall back to bounded software decode (software
//! NVENC chunk 4 / 8 decode threads). Measured tradeoff: hardware ~0.69 GB working set / ~2.2 GB
//! private commit / ~1.48 GB GPU delta at ~2.4x, software ~0.93 GB working set / ~1.04 GB
//! private commit / ~0.11 GB GPU delta at ~2.0-2.26x when idle (1.84-1.89x under load).
//! `BORNCUT_CUDA_DECODE=0` forces software decode for memory-constrained machines.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::model::{GameId, MontageMode, MusicRef, Platform, Project, ShotKind};
use crate::proc::{CancelWatcher, JobGuard, hidden_command, hidden_command_below_normal};
use crate::{
    AUDIO_BITRATE_KBPS, CancelFlag, DISCORD_AUDIO_BITRATE_KBPS, DISCORD_HEADROOM_FRACTION,
    DISCORD_HEADROOM_MB, DISCORD_MAX_TARGET_MB, DISCORD_MIN_TARGET_MB, Encoder, FPS_NUM,
    MAX_BITRATE_MBPS, MAX_DISCORD_ATTEMPTS, MIN_BITRATE_MBPS, MIN_VIDEO_BITRATE_KBPS,
    OUTPUT_HEIGHT, OUTPUT_WIDTH, RETRY_MARGIN, SONG_FADE_SECONDS, VERTICAL_HEIGHT, VERTICAL_WIDTH,
    export_base_name, parse_ffmpeg_time, probe_media, remove_partial_output, seconds_to_frames,
    tail_of,
};

const CREATE_NO_WINDOW_FALLBACK: Duration = Duration::from_millis(0);

/// Frames decoded before a cut (up to 1 s) so a shot that starts inside a variable-frame-rate
/// gap can hold the frame *before* the gap, and so the 60 fps grid is anchored before the cut.
const PRE_ROLL_FRAMES: i64 = 60;

/// Decoder threads per cut input. A montage graph can have several inputs in one FFmpeg process;
/// each h264 decoder's auto thread count multiplies into thousands of threads and multi-GB RSS
/// and fails decoding (get_buffer()/thread_get_buffer()), so cut inputs are capped explicitly.
/// NVDEC decode keeps the same bounded input threads.
const CUDA_DECODE_THREADS: usize = 4;
/// Software decode threads with NVENC: chunk size 4 with 8 decode threads has ~0.93 GB working
/// set and ~1.04 GB decimal private commit (~0.99 GiB), vs ~2.2 GB private commit for the CUDA
/// decode path.
const SOFTWARE_DECODE_THREADS: usize = 8;
/// Software decode threads with x264: x264 is CPU-encode bound, so decode stays at 4 threads.
const X264_SOFTWARE_DECODE_THREADS: usize = 4;

/// Cuts per chunk (and single-pass threshold) measured for each encoder + decode mode and
/// output orientation. Vertical crop-first normalisation still needs smaller chunks to stay
/// within the memory budget, most visibly for NVENC + CUDA (6 horizontal vs 4 vertical).
const NVENC_CUDA_CHUNK_CUTS: usize = 6;
const NVENC_CUDA_VERTICAL_CHUNK_CUTS: usize = 4;
const NVENC_SOFTWARE_CHUNK_CUTS: usize = 4;
const NVENC_SOFTWARE_VERTICAL_CHUNK_CUTS: usize = 3;
const X264_CUDA_CHUNK_CUTS: usize = 3;
const X264_CUDA_VERTICAL_CHUNK_CUTS: usize = 2;
const X264_SOFTWARE_CHUNK_CUTS: usize = 2;
const X264_SOFTWARE_VERTICAL_CHUNK_CUTS: usize = 2;

/// Output encoder thread cap for x264 (min with logical CPUs).
const X264_CUDA_MAX_OUTPUT_THREADS: usize = 12;
const X264_SOFTWARE_MAX_OUTPUT_THREADS: usize = 8;

/// Largest number of cuts rendered in one FFmpeg invocation (the NVENC + CUDA tuning).
/// Opening many h264 decoders at once exhausts memory, so larger montages render in sequential
/// chunks; each encoder/decode tuning picks its own measured chunk size at or below this maximum.
pub const RENDER_CHUNK_CUTS: usize = NVENC_CUDA_CHUNK_CUTS;

/// Filter prefix that downloads NVDEC frames as CPU nv12 before the CPU `fps`/trim/scale chain.
const CUDA_DECODE_FILTER_PREFIX: &str = "hwdownload,format=nv12,";

/// Time limit for each step of the real CUDA decode probe.
const CUDA_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// How cut inputs are decoded in the render FFmpeg process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodeMode {
    /// NVDEC hardware decode (`-hwaccel cuda -hwaccel_output_format cuda`) with frames downloaded
    /// to CPU nv12 before the CPU filters.
    Cuda,
    /// CPU H.264 decode with bounded `-threads`.
    Software,
}

/// Measured render tuning for one encoder + decode mode: per-input decode settings, chunk size
/// (also the single-pass threshold) and optional x264 output threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RenderTuning {
    decode: DecodeMode,
    decode_threads: usize,
    /// Maximum cuts per chunk; montages with at most this many cuts render in a single pass.
    chunk_cuts: usize,
    /// `-threads` for the x264 output encoder; `None` for the NVENC hardware encoder.
    x264_output_threads: Option<usize>,
}

impl RenderTuning {
    fn for_encoder(encoder: Encoder, decode: DecodeMode, vertical: bool) -> Self {
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1);
        let chunk_cuts = match (encoder, decode, vertical) {
            (Encoder::Nvenc, DecodeMode::Cuda, false) => NVENC_CUDA_CHUNK_CUTS,
            (Encoder::Nvenc, DecodeMode::Cuda, true) => NVENC_CUDA_VERTICAL_CHUNK_CUTS,
            (Encoder::Nvenc, DecodeMode::Software, false) => NVENC_SOFTWARE_CHUNK_CUTS,
            (Encoder::Nvenc, DecodeMode::Software, true) => NVENC_SOFTWARE_VERTICAL_CHUNK_CUTS,
            (Encoder::X264, DecodeMode::Cuda, false) => X264_CUDA_CHUNK_CUTS,
            (Encoder::X264, DecodeMode::Cuda, true) => X264_CUDA_VERTICAL_CHUNK_CUTS,
            (Encoder::X264, DecodeMode::Software, false) => X264_SOFTWARE_CHUNK_CUTS,
            (Encoder::X264, DecodeMode::Software, true) => X264_SOFTWARE_VERTICAL_CHUNK_CUTS,
        };
        let (decode_threads, x264_output_threads) = match (encoder, decode) {
            (Encoder::Nvenc, DecodeMode::Cuda) => (CUDA_DECODE_THREADS, None),
            (Encoder::Nvenc, DecodeMode::Software) => (SOFTWARE_DECODE_THREADS, None),
            (Encoder::X264, DecodeMode::Cuda) => (
                CUDA_DECODE_THREADS,
                Some(X264_CUDA_MAX_OUTPUT_THREADS.min(cpus).max(1)),
            ),
            (Encoder::X264, DecodeMode::Software) => (
                X264_SOFTWARE_DECODE_THREADS,
                Some(X264_SOFTWARE_MAX_OUTPUT_THREADS.min(cpus).max(1)),
            ),
        };
        Self {
            decode,
            decode_threads,
            chunk_cuts,
            x264_output_threads,
        }
    }
}

/// Parses the `BORNCUT_CUDA_DECODE` override (`1` forces CUDA decode on, `0` forces software).
fn parse_cuda_decode_override(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn cuda_decode_cache() -> &'static Mutex<HashMap<PathBuf, bool>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Spawns `command` and waits up to `timeout`; returns `(status, stderr)` or `None` on spawn
/// failure, timeout or wait error (killing the child on timeout).
fn run_probe_command(mut command: Command, timeout: Duration) -> Option<(ExitStatus, Vec<u8>)> {
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_end(&mut stderr);
    }
    Some((status, stderr))
}

struct ProbeTempFile(PathBuf);

impl Drop for ProbeTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Real NVDEC probe: encodes a tiny H.264 elementary stream with `libx264`, then decodes it with
/// `-hwaccel cuda -hwaccel_output_format cuda -threads 4` and `hwdownload,format=nv12`. Returns
/// true only when both steps succeed within [`CUDA_PROBE_TIMEOUT`] and the decode writes no error
/// output (and no `Failed setup`/`CUDA_ERROR`). Any failure falls back to software decode.
fn cuda_decode_probe(ffmpeg: &Path) -> bool {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!(
        "borncut-cuda-probe-{}-{n}.h264",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let _cleanup = ProbeTempFile(path.clone());

    let mut encode = hidden_command(ffmpeg);
    encode
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=128x72:rate=30",
            "-frames:v",
            "6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "h264",
        ])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let Some((encode_status, _)) = run_probe_command(encode, CUDA_PROBE_TIMEOUT) else {
        return false;
    };
    if !encode_status.success() {
        return false;
    }
    if fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) == 0 {
        return false;
    }

    let mut decode = hidden_command(ffmpeg);
    decode
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-hwaccel",
            "cuda",
            "-hwaccel_output_format",
            "cuda",
            "-threads",
        ])
        .arg(CUDA_DECODE_THREADS.to_string())
        .arg("-i")
        .arg(&path)
        .args([
            "-vf",
            "hwdownload,format=nv12",
            "-c:v",
            "rawvideo",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let Some((decode_status, stderr)) = run_probe_command(decode, CUDA_PROBE_TIMEOUT) else {
        return false;
    };
    if !decode_status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&stderr);
    let lower = text.to_ascii_lowercase();
    text.trim().is_empty() && !lower.contains("failed setup") && !lower.contains("cuda_error")
}

/// Whether `ffmpeg` can decode H.264 with NVDEC and download frames as CPU nv12. The probe runs
/// once per FFmpeg path and is cached (like encoder detection); `BORNCUT_CUDA_DECODE=1|0`
/// overrides it (tests, or forcing software decode for memory-constrained machines). Any probe
/// failure returns false. Analysis uses this probe for hybrid workers; rendering uses NVDEC with
/// GPU frames when the probe succeeds and bounded software decode as the fallback.
pub fn detect_cuda_decode(ffmpeg: &Path) -> bool {
    let forced = std::env::var("BORNCUT_CUDA_DECODE").ok();
    detect_cuda_decode_with(ffmpeg, forced.as_deref())
}

fn detect_cuda_decode_with(ffmpeg: &Path, forced: Option<&str>) -> bool {
    if let Some(forced) = forced.and_then(parse_cuda_decode_override) {
        return forced;
    }
    if let Some(cached) = cuda_decode_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(ffmpeg)
    {
        return *cached;
    }
    let available = cuda_decode_probe(ffmpeg);
    cuda_decode_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(ffmpeg.to_path_buf(), available);
    available
}

fn decode_mode_for(ffmpeg: &Path) -> DecodeMode {
    if detect_cuda_decode(ffmpeg) {
        DecodeMode::Cuda
    } else {
        DecodeMode::Software
    }
}

/// Instagram's video bitrate ceiling in Mbps (Meta Reels maximum).
pub const INSTAGRAM_MAX_BITRATE_MBPS: f64 = 25.0;

/// One output type. Discord carries its own target in decimal MB.
#[derive(Clone, Debug, PartialEq)]
pub enum OutputKind {
    Youtube,
    TikTok,
    Instagram,
    Facebook,
    Discord { target_mb: f64 },
}

impl OutputKind {
    pub fn resolution(&self) -> (u32, u32) {
        match self {
            Self::Youtube | Self::Discord { .. } => (OUTPUT_WIDTH, OUTPUT_HEIGHT),
            Self::TikTok | Self::Instagram | Self::Facebook => (VERTICAL_WIDTH, VERTICAL_HEIGHT),
        }
    }

    pub fn is_vertical(&self) -> bool {
        matches!(self, Self::TikTok | Self::Instagram | Self::Facebook)
    }

    pub fn audio_kbps(&self) -> u32 {
        match self {
            Self::Discord { .. } => DISCORD_AUDIO_BITRATE_KBPS,
            _ => AUDIO_BITRATE_KBPS,
        }
    }

    /// The platform named in the output file: `<name> - YouTube.mp4`.
    pub fn platform_name(&self) -> &'static str {
        match self {
            Self::Youtube => "YouTube",
            Self::TikTok => "TikTok",
            Self::Instagram => "Instagram",
            Self::Facebook => "Facebook",
            Self::Discord { .. } => "Discord",
        }
    }

    /// Hard ceiling for `-maxrate` in kbps, when the platform publishes one (Instagram 25 Mbps).
    pub fn maxrate_cap_kbps(&self) -> Option<f64> {
        match self {
            Self::Instagram => Some(INSTAGRAM_MAX_BITRATE_MBPS * 1000.0),
            _ => None,
        }
    }

    pub fn target_label(&self) -> String {
        match self {
            Self::Youtube => "YouTube".to_string(),
            Self::TikTok => "TikTok".to_string(),
            Self::Instagram => "Instagram".to_string(),
            Self::Facebook => "Facebook".to_string(),
            Self::Discord { target_mb } => format!("Discord {} MB", format_rate(*target_mb)),
        }
    }

    /// Target suffix for the copy chrome / labels.
    pub fn short_name(&self) -> &'static str {
        match self {
            Self::Youtube => "YouTube 1920x1080",
            Self::TikTok => "TikTok 1080x1920",
            Self::Instagram => "Instagram 1080x1920",
            Self::Facebook => "Facebook 1080x1920",
            Self::Discord { .. } => "Discord",
        }
    }
}

/// `12`, `12.5`, `19` — trims trailing zeros from a rate.
pub fn format_rate(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

pub fn validate_bitrate(bitrate_mbps: f64) -> Result<(), String> {
    if !bitrate_mbps.is_finite() || !(MIN_BITRATE_MBPS..=MAX_BITRATE_MBPS).contains(&bitrate_mbps) {
        return Err(format!(
            "Bitrate must be between {MIN_BITRATE_MBPS:.0} and {MAX_BITRATE_MBPS:.0} Mbps."
        ));
    }
    Ok(())
}

/// Bitrate limits for one output: Instagram stops at 25 Mbps, the rest at 50.
pub fn validate_output_bitrate(kind: &OutputKind, bitrate_mbps: f64) -> Result<(), String> {
    match kind {
        OutputKind::Instagram => {
            if !bitrate_mbps.is_finite()
                || !(MIN_BITRATE_MBPS..=INSTAGRAM_MAX_BITRATE_MBPS).contains(&bitrate_mbps)
            {
                return Err(format!(
                    "Instagram bitrate must be between {MIN_BITRATE_MBPS:.0} and {INSTAGRAM_MAX_BITRATE_MBPS:.0} Mbps."
                ));
            }
            Ok(())
        }
        _ => validate_bitrate(bitrate_mbps),
    }
}

pub fn validate_discord_target(target_mb: f64) -> Result<(), String> {
    if !target_mb.is_finite()
        || !(DISCORD_MIN_TARGET_MB..=DISCORD_MAX_TARGET_MB).contains(&target_mb)
    {
        return Err(format!(
            "Discord size must be between {DISCORD_MIN_TARGET_MB:.0} and {DISCORD_MAX_TARGET_MB:.0} MB."
        ));
    }
    Ok(())
}

/// Hard byte cap for a Discord target in decimal MB (19 MB -> 19,000,000 bytes, BornCompress).
pub fn discord_cap_bytes(target_mb: f64) -> u64 {
    (target_mb * 1_000_000.0).floor().max(0.0) as u64
}

/// Bitrate budget in MB before container/encoder overhead. At 19 MB this is 17.5 MB, the
/// BornCompress target; smaller targets keep a proportionally smaller margin.
pub fn discord_bitrate_target_mb(target_mb: f64) -> f64 {
    let headroom = DISCORD_HEADROOM_MB.min(target_mb * DISCORD_HEADROOM_FRACTION);
    (target_mb - headroom).max(0.0)
}

/// BornCompress bitrate formula: total kbps = target MB x 8 x 1024 / seconds, minus audio.
pub fn calculate_video_bitrate(duration: f64, target_mb: f64, audio_kbps: u32) -> f64 {
    if duration <= 0.0 {
        return 0.0;
    }
    (target_mb * 8.0 * 1024.0) / duration - f64::from(audio_kbps)
}

/// One shot resolved against its source file, ready for rendering or timeline export.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedShot {
    pub shot_id: String,
    pub audio: crate::model::ShotAudio,
    pub file_id: String,
    pub path: PathBuf,
    pub start: f64,
    pub end: f64,
    pub duration: f64,
    pub has_audio: bool,
    pub game: GameId,
    pub kind: ShotKind,
    pub reason: String,
    pub name: String,
    pub source_duration: f64,
    pub source_fps: f64,
    pub width: u32,
    pub height: u32,
    pub manual: bool,
    /// The source carries a display rotation. Set when the export starts, from the file itself.
    pub rotated: bool,
}

impl ResolvedShot {
    /// Label shown on the timeline clip and in markers, e.g. `Knocked down - Apex Legends`.
    pub fn clip_name(&self) -> String {
        let reason = if self.reason.trim().is_empty() {
            self.kind.label_for(self.game).to_string()
        } else {
            self.reason.trim().to_string()
        };
        format!("{reason} - {}", self.game.display_name())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Montage {
    /// File stem for outputs (`borncut`, `apex-legends`, ...).
    pub key: String,
    pub title: String,
    pub shots: Vec<ResolvedShot>,
}

impl Montage {
    pub fn duration(&self) -> f64 {
        self.shots.iter().map(|shot| shot.duration).sum()
    }
}

/// Frame-exact cut of a shot at the 60 fps output rate: `(start_frame, frame_count)`.
///
/// `start_frame = round(start * 60)` (the same mapping timeline export uses) and the count is
/// `max(1, round(end * 60) - start_frame)`. Cutting is always by time on the shared zero, then
/// trimmed to this exact frame count — never by raw source frame index (VFR clips would run
/// fast and lose audio sync).
pub fn shot_frame_range(start: f64, end: f64) -> (i64, i64) {
    let start_frame = seconds_to_frames(start);
    let end_frame = seconds_to_frames(end);
    (start_frame, (end_frame - start_frame).max(1))
}

/// Total output frames of a montage after frame-exact cutting.
pub fn montage_frames(montage: &Montage) -> i64 {
    montage
        .shots
        .iter()
        .map(|shot| shot_frame_range(shot.start, shot.end).1)
        .sum()
}

/// Exact timeline duration of a montage: `frames / 60` seconds.
pub fn montage_duration(montage: &Montage) -> f64 {
    montage_frames(montage) as f64 / f64::from(FPS_NUM)
}

/// `-t` value for `frames`: `frames / 60` rounded up at 6 decimals so the last frame is never
/// dropped by timestamp rounding. Integer math avoids float rounding artifacts at exact values.
fn output_duration_arg(frames: i64) -> String {
    let micros = (frames.max(1) as u64 * 1_000_000).div_ceil(u64::from(FPS_NUM));
    format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)
}

/// Resolves one shot when it is included in exports.
pub fn resolve_shot(project: &Project, shot_id: &str) -> Option<ResolvedShot> {
    let shot = project.shot(shot_id)?;
    if !project.shot_included(shot) {
        return None;
    }
    let file = project.file(&shot.source)?;
    let (start, end) = crate::model::clamp_range(shot.start, shot.end, file.duration);
    let duration = end - start;
    if duration <= 0.0 {
        return None;
    }
    Some(ResolvedShot {
        shot_id: shot.id.clone(),
        audio: shot.audio,
        file_id: file.id.clone(),
        path: file.path.clone(),
        start,
        end,
        duration,
        has_audio: file.has_audio,
        game: file.game,
        kind: shot.kind,
        reason: shot.reason.clone(),
        name: file.name.clone(),
        source_duration: file.duration,
        source_fps: file.fps,
        width: file.width,
        height: file.height,
        manual: shot.manual,
        rotated: false,
    })
}

/// All included shots in list order.
pub fn resolved_included(project: &Project) -> Vec<ResolvedShot> {
    project
        .shots
        .iter()
        .filter(|shot| project.shot_included(shot))
        .filter_map(|shot| resolve_shot(project, &shot.id))
        .collect()
}

/// Builds the montage(s) for the chosen mode. Empty montages are omitted.
pub fn build_montages(project: &Project, mode: MontageMode, single_game: GameId) -> Vec<Montage> {
    let shots = resolved_included(project);
    match mode {
        MontageMode::All => {
            if shots.is_empty() {
                Vec::new()
            } else {
                vec![Montage {
                    key: "borncut".to_string(),
                    title: "BornCut montage".to_string(),
                    shots,
                }]
            }
        }
        MontageMode::OneGame => {
            let filtered: Vec<ResolvedShot> = shots
                .into_iter()
                .filter(|shot| shot.game == single_game)
                .collect();
            if filtered.is_empty() {
                Vec::new()
            } else {
                vec![Montage {
                    key: single_game.slug().to_string(),
                    title: single_game.display_name().to_string(),
                    shots: filtered,
                }]
            }
        }
        MontageMode::PerGame => GameId::ALL
            .into_iter()
            .filter_map(|game| {
                let filtered: Vec<ResolvedShot> = shots
                    .iter()
                    .filter(|shot| shot.game == game)
                    .cloned()
                    .collect();
                (!filtered.is_empty()).then(|| Montage {
                    key: game.slug().to_string(),
                    title: game.display_name().to_string(),
                    shots: filtered,
                })
            })
            .collect(),
    }
}

/// Default output file name (before collision numbering): `<name> - YouTube.mp4`.
pub fn output_file_name(base_name: &str, kind: &OutputKind) -> String {
    format!("{base_name} - {}.mp4", kind.platform_name())
}

/// Everything needed to render one montage to one output. `aliases` lists other platforms whose
/// encoder settings are identical to `kind`: the output is rendered once and copied to their names.
#[derive(Clone, Debug)]
pub struct RenderJob {
    pub ffmpeg: PathBuf,
    pub encoder: Encoder,
    pub montage: Montage,
    pub kind: OutputKind,
    pub bitrate_mbps: f64,
    pub out_dir: PathBuf,
    pub music: Option<MusicRef>,
    pub game_level: u8,
    pub music_level: u8,
    /// Safe output base name (`export_base_name`).
    pub base_name: String,
    /// Platforms published as copies of this render.
    pub aliases: Vec<OutputKind>,
}

/// Number of encode passes a job will use with its encoder (1 = single pass). Runs the cached
/// CUDA decode probe, as the render itself would.
pub fn planned_chunks(job: &RenderJob) -> usize {
    planned_chunks_for(
        job.montage.shots.len(),
        job.encoder,
        job.kind.is_vertical(),
        &job.ffmpeg,
    )
}

fn planned_chunks_for(shots: usize, encoder: Encoder, vertical: bool, ffmpeg: &Path) -> usize {
    let tuning = RenderTuning::for_encoder(encoder, decode_mode_for(ffmpeg), vertical);
    if shots > tuning.chunk_cuts {
        chunk_ranges(shots, tuning.chunk_cuts).len().max(1)
    } else {
        1
    }
}

#[derive(Clone, Debug)]
pub struct RenderPlan {
    pub args: Vec<OsString>,
    pub filter_script: String,
    /// Exact output duration in seconds: total frames / 60.
    pub duration: f64,
    /// Total output frames after frame-exact cutting at 60 fps.
    pub frames: i64,
    pub video_kbps: f64,
    pub audio_kbps: u32,
    pub cap_bytes: Option<u64>,
}

/// Builds the single-pass FFmpeg arguments and filter graph. `output` is the file FFmpeg writes.
/// Uses the deterministic software-decode tuning for the job's encoder (no FFmpeg probe);
/// production renders use [`build_render_plan_with`] with the tuning detected for the attempt.
pub fn build_render_plan(job: &RenderJob, output: &Path) -> Result<RenderPlan, String> {
    let tuning =
        RenderTuning::for_encoder(job.encoder, DecodeMode::Software, job.kind.is_vertical());
    build_render_plan_with(job, output, tuning)
}

/// Single-pass plan with an explicit tuning: cut input decode args, CUDA download filter prefix,
/// x264 output threads and scale/pad skipping all come from `tuning`.
fn build_render_plan_with(
    job: &RenderJob,
    output: &Path,
    tuning: RenderTuning,
) -> Result<RenderPlan, String> {
    if job.montage.shots.is_empty() {
        return Err("No shots to export.".to_string());
    }
    let (width, height) = job.kind.resolution();
    let vertical = job.kind.is_vertical();
    let audio_kbps = job.kind.audio_kbps();
    let frames = montage_frames(&job.montage);
    let duration = frames as f64 / f64::from(FPS_NUM);
    if !(duration.is_finite() && duration > 0.0) {
        return Err("No shots to export.".to_string());
    }
    let (cap_bytes, video_kbps) = match &job.kind {
        OutputKind::Discord { target_mb } => {
            validate_discord_target(*target_mb)?;
            let cap = discord_cap_bytes(*target_mb);
            let kbps = calculate_video_bitrate(
                duration,
                discord_bitrate_target_mb(*target_mb),
                audio_kbps,
            );
            (Some(cap), kbps)
        }
        _ => {
            validate_output_bitrate(&job.kind, job.bitrate_mbps)?;
            (None, job.bitrate_mbps * 1000.0)
        }
    };
    if video_kbps < MIN_VIDEO_BITRATE_KBPS {
        return Err(match &job.kind {
            OutputKind::Discord { target_mb } => format!(
                "Too long for {} MB. Shorten the montage or raise the target size.",
                format_rate(*target_mb)
            ),
            _ => "Video bitrate is too low.".to_string(),
        });
    }
    if let Some(music) = &job.music
        && !music.path.is_file()
    {
        return Err(format!("Song file is missing: {}", music.path.display()));
    }

    let mut args: Vec<OsString> = [
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-stats_period",
        "0.25",
    ]
    .map(OsString::from)
    .to_vec();

    let mut filter = String::new();
    let mut concat_inputs = String::new();
    let input_index = {
        let mut graph = ShotGraph {
            width,
            height,
            vertical,
            tuning,
            args: &mut args,
            filter: &mut filter,
            input_index: 0,
            montage: &job.montage,
        };
        for (position, shot) in job.montage.shots.iter().enumerate() {
            graph.push_shot(shot, position)?;
            concat_inputs.push_str(&format!("[v{position}][a{position}]"));
        }
        graph.input_index
    };
    let count = job.montage.shots.len();
    filter.push_str(&format!(
        "{concat_inputs}concat=n={count}:v=1:a=1[vcat][acat];\n"
    ));
    filter.push_str("[vcat]format=yuv420p[vout];\n");

    if let Some(music) = &job.music {
        args.push(OsString::from("-i"));
        args.push(music.path.as_os_str().to_owned());
    }
    filter.push_str(&audio_mix_filter(
        &job.ffmpeg,
        "acat",
        job.music.as_ref(),
        input_index,
        (job.game_level, job.music_level),
        duration,
        job.montage
            .shots
            .iter()
            .any(|shot| !shot.audio.is_default()),
    ));

    args.push(OsString::from("-/filter_complex"));
    args.push(OsString::from("__FILTER_SCRIPT__"));
    args.push(OsString::from("-map"));
    args.push(OsString::from("[vout]"));
    args.push(OsString::from("-map"));
    args.push(OsString::from("[aout]"));
    push_video_encoder_args(
        &mut args,
        job.encoder,
        video_kbps,
        tuning.x264_output_threads,
        job.kind.maxrate_cap_kbps(),
    );
    args.extend(
        [
            "-pix_fmt",
            "yuv420p",
            "-r",
            "60",
            "-fps_mode",
            "cfr",
            "-c:a",
            "aac",
            "-b:a",
        ]
        .map(OsString::from),
    );
    args.push(OsString::from(format!("{audio_kbps}k")));
    args.extend(["-ar", "48000", "-ac", "2", "-movflags", "+faststart"].map(OsString::from));
    // Exact output length: K frames total, bounded by `-frames:v` and a `-t` rounded up at the
    // 6th decimal so the final frame is never dropped.
    args.push(OsString::from("-frames:v"));
    args.push(OsString::from(frames.to_string()));
    args.push(OsString::from("-t"));
    args.push(OsString::from(output_duration_arg(frames)));
    args.push(output.as_os_str().to_owned());

    Ok(RenderPlan {
        args,
        filter_script: filter,
        duration,
        frames,
        video_kbps,
        audio_kbps,
        cap_bytes,
    })
}

/// Shared per-shot graph writer: appends each cut's input arguments (bounded decode threads and,
/// for CUDA decode, `-hwaccel cuda -hwaccel_output_format cuda` before `-ss`, then `-ss`/`-t`,
/// clip `-i`, plus `anullsrc` for silent clips) and its video/audio filter bands, labelled
/// `[v{position}]`/`[a{position}]`. The single-pass plan and every chunk plan use this so the
/// frame grid, scaling and audio gap-fill chain stay identical.
struct ShotGraph<'a> {
    width: u32,
    height: u32,
    vertical: bool,
    tuning: RenderTuning,
    args: &'a mut Vec<OsString>,
    filter: &'a mut String,
    input_index: usize,
    montage: &'a Montage,
}

impl ShotGraph<'_> {
    fn push_shot(&mut self, shot: &ResolvedShot, position: usize) -> Result<(), String> {
        if !shot.path.is_file() {
            return Err(format!("Source file is missing: {}", shot.path.display()));
        }
        let (start_frame, shot_frames) = shot_frame_range(shot.start, shot.end);
        // Decode a short pre-roll before the cut (never before the clip start). The 60 fps grid is
        // anchored at the pre-roll start, and the shot is frames [lead, lead + N) of that grid.
        let lead_frames = start_frame.min(PRE_ROLL_FRAMES);
        let seek_frame = start_frame - lead_frames;
        let grid_frames = lead_frames + shot_frames;
        let lead_seconds = format!("{:.6}", lead_frames as f64 / f64::from(FPS_NUM));
        let seek_seconds = format!("{:.6}", seek_frame as f64 / f64::from(FPS_NUM));
        let input_seconds = format!("{:.6}", grid_frames as f64 / f64::from(FPS_NUM));
        let seconds = format!("{:.6}", shot_frames as f64 / f64::from(FPS_NUM));
        // 48000 Hz / 60 fps = 800 audio samples per video frame.
        let samples = shot_frames * (48_000 / i64::from(FPS_NUM));
        // Frames kept on the GPU cannot be turned upright, so a rotated source is decoded on
        // the CPU.
        let decode = if shot.rotated {
            DecodeMode::Software
        } else {
            self.tuning.decode
        };
        if decode == DecodeMode::Cuda {
            self.args
                .extend(["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"].map(OsString::from));
        }
        self.args.push(OsString::from("-threads"));
        self.args
            .push(OsString::from(self.tuning.decode_threads.to_string()));
        self.args.push(OsString::from("-ss"));
        self.args.push(OsString::from(seek_seconds));
        self.args.push(OsString::from("-t"));
        self.args.push(OsString::from(input_seconds.clone()));
        self.args.push(OsString::from("-i"));
        self.args.push(shot.path.as_os_str().to_owned());
        let video_input = self.input_index;
        self.input_index += 1;

        // Normalising a source that already matches the output dimensions is a no-op; skipping
        // the scale/pad (or crop/scale) stage avoids needless filter work and bytes are identical.
        // A rotated source is always scaled and padded: its stored size may predate the rotation.
        // Vertical output crops to the target aspect *before* scaling (crop the longest dimension
        // to the output aspect, then scale once) so no huge upscaled intermediate is allocated;
        // the single quotes protect the expression commas in the filtergraph.
        let normalise = if !shot.rotated && shot.width == self.width && shot.height == self.height {
            String::new()
        } else if self.vertical {
            // `exact=1` keeps the crop aspect exact instead of rounding the crop size to even
            // pixels.
            format!(
                "crop=w='min(iw,ih*{width}/{height})':h='min(ih,iw*{height}/{width})':exact=1,scale={width}:{height},",
                width = self.width,
                height = self.height
            )
        } else {
            format!(
                "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2:color=black,",
                self.width, self.height, self.width, self.height
            )
        };
        let decode_prefix = match decode {
            // FFmpeg turns the frames upright but keeps the rotation tag on them, which would
            // turn the finished video a second time in a player.
            DecodeMode::Software if shot.rotated => "sidedata=mode=delete:type=DISPLAYMATRIX,",
            DecodeMode::Cuda => CUDA_DECODE_FILTER_PREFIX,
            DecodeMode::Software => "",
        };
        // Resample to 60 fps by timestamp on a grid anchored at the pre-roll start (`-ss` shifts
        // the input so that start is t=0). Frame k of the grid is source time seek + k/60: `fps`
        // fills gaps with the frame in effect, `tpad` holds the last frame for up to the whole
        // input window so a gap at the tail still reaches the end, and `trim` keeps exactly the
        // shot's N frames [lead, lead + N) and resets PTS to zero for the concat. With NVDEC the
        // GPU frames are downloaded to CPU nv12 before the CPU filters run.
        self.filter.push_str(&format!(
            "[{video_input}:v]{decode_prefix}fps={FPS_NUM}:start_time=0,tpad=stop_mode=clone:stop_duration={input_seconds},trim=start_frame={lead_frames}:end_frame={grid_frames},setpts=PTS-STARTPTS,{normalise}setsar=1,format=yuv420p[v{position}];\n"
        ));

        if shot.has_audio {
            // The clip's own audio comes from the same `-i` input as its video and is cut to the
            // same [lead, lead + S) window (samples = N * 800 at 48 kHz). Hard compensation of
            // 15 ms or more fills source packet PTS gaps with silence at the same timeline position
            // instead of collapsing them (which would shift all later audio earlier than video);
            // `max_soft_comp=0` disables slow drift stretching and `first_pts=0` anchors the
            // resampled stream at the shot's first sample.
            let mut gain_filter = String::new();
            let gain = shot.audio.gain(100);
            if gain != 1.0 {
                gain_filter.push_str(&format!(",volume={gain:.2}"));
            }
            if let Some(index) = self
                .montage
                .shots
                .iter()
                .position(|candidate| candidate.shot_id == shot.shot_id)
            {
                let ramp = crate::model::SHOT_GAIN_RAMP.min(samples / 2);
                if index > 0 && self.montage.shots[index - 1].audio.gain(100) != gain {
                    gain_filter.push_str(&format!(",afade=t=in:ss=0:ns={ramp}"));
                }
                if self
                    .montage
                    .shots
                    .get(index + 1)
                    .is_some_and(|next| next.audio.gain(100) != gain)
                {
                    let start = samples - ramp;
                    gain_filter.push_str(&format!(",afade=t=out:ss={start}:ns={ramp}"));
                }
            }
            self.filter.push_str(&format!(
                "[{video_input}:a]atrim=start={lead_seconds}:duration={seconds},asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample={samples},asetpts=PTS-STARTPTS{gain_filter}[a{position}];\n"
            ));
        } else {
            self.args.push(OsString::from("-f"));
            self.args.push(OsString::from("lavfi"));
            self.args.push(OsString::from("-t"));
            self.args.push(OsString::from(seconds.clone()));
            self.args.push(OsString::from("-i"));
            self.args.push(OsString::from(
                "anullsrc=channel_layout=stereo:sample_rate=48000",
            ));
            let silent_input = self.input_index;
            self.input_index += 1;
            self.filter.push_str(&format!(
                "[{silent_input}:a]atrim=duration={seconds},asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample={samples},asetpts=PTS-STARTPTS[a{position}];\n"
            ));
        }
        Ok(())
    }
}

/// `-b:v`, `-maxrate` and `-bufsize` for a video bitrate; `maxrate_cap_kbps` caps the peak
/// (Instagram 25 Mbps) instead of the usual 1.5x.
pub fn rate_args(video_kbps: f64, maxrate_cap_kbps: Option<f64>) -> (String, String, String) {
    let bitrate = format!("{}k", video_kbps.trunc().max(1.0) as i64);
    let peak = video_kbps * 1.5;
    let peak = match maxrate_cap_kbps {
        Some(cap) => peak.min(cap),
        None => peak,
    };
    let maxrate = format!("{}k", peak.trunc().max(1.0) as i64);
    let bufsize = format!("{}k", (video_kbps * 2.0).trunc().max(1.0) as i64);
    (bitrate, maxrate, bufsize)
}

/// Appends the chosen video encoder with the same rate flags for the single-pass plan and chunks.
/// x264 adds an output `-threads` cap from the tuning; NVENC uses the hardware encoder's threads.
fn push_video_encoder_args(
    args: &mut Vec<OsString>,
    encoder: Encoder,
    video_kbps: f64,
    x264_output_threads: Option<usize>,
    maxrate_cap_kbps: Option<f64>,
) {
    let (bitrate, maxrate, bufsize) = rate_args(video_kbps, maxrate_cap_kbps);
    match encoder {
        Encoder::Nvenc => args.extend(
            [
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
                "-profile:v",
                "high",
                "-b:v",
                bitrate.as_str(),
                "-maxrate",
                maxrate.as_str(),
                "-bufsize",
                bufsize.as_str(),
            ]
            .map(OsString::from),
        ),
        Encoder::X264 => {
            args.extend(
                [
                    "-c:v",
                    "libx264",
                    "-preset",
                    "faster",
                    "-profile:v",
                    "high",
                    "-b:v",
                    bitrate.as_str(),
                    "-maxrate",
                    maxrate.as_str(),
                    "-bufsize",
                    bufsize.as_str(),
                ]
                .map(OsString::from),
            );
            if let Some(threads) = x264_output_threads {
                args.push(OsString::from("-threads"));
                args.push(OsString::from(threads.to_string()));
            }
        }
    }
}

/// Audio filter lines that apply game/music levels and optionally mix the song. `game_input` is
/// the label of the concatenated game audio (no brackets) and `music_input` the FFmpeg input
/// index of the song. Shared by the single-pass graph and the chunked pipeline's final mux.
pub(crate) fn audio_mix_filter(
    ffmpeg: &Path,
    game_input: &str,
    music: Option<&MusicRef>,
    music_input: usize,
    levels: (u8, u8),
    duration: f64,
    limit_game: bool,
) -> String {
    let (game_level, music_level) = levels;
    let game_level = f64::from(game_level.min(200)) / 100.0;
    let mut filter = String::new();
    match music {
        None => {
            let limiter = if limit_game {
                ",alimiter=limit=0.95:level=disabled:latency=1"
            } else {
                ""
            };
            filter.push_str(&format!(
                "[{game_input}]volume={game_level:.3}{limiter}[aout];\n"
            ));
        }
        Some(music) => {
            let song_duration = if music.duration.is_finite() && music.duration > 0.0 {
                music.duration
            } else {
                // Without a stored duration, probe the song; a missing/zero duration falls back
                // to the montage length so the song chain and fade stay bounded.
                probe_media(ffmpeg, &music.path)
                    .ok()
                    .map(|info| info.duration)
                    .filter(|duration| duration.is_finite() && *duration > 0.0)
                    .unwrap_or(duration)
            };
            let offset = if music.duration.is_finite() && music.duration > 0.0 {
                music.effective_offset()
            } else if music.offset.is_finite() {
                // The duration came from the probe/fallback: clamp the raw offset to that
                // resolved length (`effective_offset` would see the stored duration 0 and
                // drop it).
                music.offset.clamp(0.0, song_duration)
            } else {
                0.0
            };
            // The fade runs at the end of what is left of the song after the offset trim, in
            // output-timeline seconds (i.e. after the trim's `asetpts=PTS-STARTPTS`).
            let remaining = (music.effective_end(song_duration) - offset).max(0.0);
            let fade = song_fade(remaining, duration);
            // A trimmed tail ends the song early; the rest of the montage has game audio only.
            let played = if music.end.is_some() {
                duration.min(remaining.max(0.001))
            } else {
                duration
            };
            let music_level = f64::from(music_level.min(200)) / 100.0;
            // Offset 0 keeps the historical `atrim=duration=...` filter verbatim.
            let trim = if offset > 0.0 {
                format!("atrim=start={offset:.6}:duration={played:.6}")
            } else {
                format!("atrim=duration={played:.6}")
            };
            let mut music_chain = format!(
                "[{music_input}:a]{trim},asetpts=PTS-STARTPTS,aresample=48000:async=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume={music_level:.3}"
            );
            if let Some((start, fade)) = fade {
                music_chain.push_str(&format!(",afade=t=out:st={start:.3}:d={fade:.3}"));
            }
            filter.push_str(&format!("{music_chain}[mus];\n"));
            filter.push_str(&format!(
                "[{game_input}]volume={game_level:.3}[game];\n[game][mus]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=disabled:latency=1[aout];\n"
            ));
        }
    }
    filter
}

/// Out-fade `(start_seconds, duration_seconds)` for the song on the output timeline.
///
/// `remaining` is the song left after the offset trim and `duration` is the montage length. The
/// fade ends where the audible song ends (`min(remaining, duration)`) and lasts at most half of
/// that span (capped at [`SONG_FADE_SECONDS`]); spans with a fade shorter than 50 ms get none.
/// The start is never negative. Returns `None` when the song contributes no fade.
pub fn song_fade(remaining: f64, duration: f64) -> Option<(f64, f64)> {
    let remaining = if remaining.is_finite() {
        remaining.max(0.0)
    } else {
        0.0
    };
    let duration = if duration.is_finite() {
        duration.max(0.0)
    } else {
        0.0
    };
    let end = remaining.min(duration);
    let fade = SONG_FADE_SECONDS.min(end / 2.0);
    if fade >= 0.05 {
        Some(((end - fade).max(0.0), fade))
    } else {
        None
    }
}

/// Splits `n` cuts into sequential `(start, end)` batches of at most `size` (at least 1).
pub fn chunk_ranges(n: usize, size: usize) -> Vec<(usize, usize)> {
    let size = size.max(1);
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < n {
        let end = (start + size).min(n);
        ranges.push((start, end));
        start = end;
    }
    ranges
}

/// Escapes a chunk file name for a single-quoted `file '...'` line in an ffconcat list.
pub(crate) fn ffconcat_quote(name: &str) -> String {
    name.replace('\\', "/").replace('\'', "'\\''")
}

/// Header shared by chunk encodes and the final mux. `-stats` keeps FFmpeg's progress lines
/// coming at `-loglevel error` so chunk progress can be aggregated.
fn chunked_header_args() -> Vec<OsString> {
    [
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-stats",
        "-stats_period",
        "0.25",
    ]
    .map(OsString::from)
    .to_vec()
}

/// Plan for one chunk of a large montage: H.264 video + uncompressed PCM audio in a MOV.
#[derive(Clone, Debug)]
pub struct ChunkPlan {
    pub args: Vec<OsString>,
    pub filter_script: String,
    /// Exact frames in this chunk.
    pub frames: i64,
    /// Exact chunk duration in seconds: frames / 60.
    pub duration: f64,
}

/// Plan for the final mux: concatenate the chunks (video stream copy), mix/level audio once and
/// encode AAC into the final MP4.
#[derive(Clone, Debug)]
pub struct MuxPlan {
    pub args: Vec<OsString>,
    pub filter_script: String,
    pub frames: i64,
    pub duration: f64,
}

/// Builds the plan for one sequential chunk (`cuts`, normally at most the tuning's chunk size):
/// the same per-shot inputs, video/audio filters and video encoder settings as the single-pass
/// plan, with PCM audio in MOV so only the final mux encodes AAC. Music is never mixed into a
/// chunk. Public API uses the deterministic software-decode tuning for the job's encoder;
/// production renders call [`build_chunk_plan_with`] with the detected tuning.
pub fn build_chunk_plan(
    job: &RenderJob,
    cuts: Range<usize>,
    video_kbps: f64,
    output: &Path,
) -> Result<ChunkPlan, String> {
    let tuning =
        RenderTuning::for_encoder(job.encoder, DecodeMode::Software, job.kind.is_vertical());
    build_chunk_plan_with(job, cuts, video_kbps, output, tuning)
}

/// Chunk plan with an explicit tuning: cut input decode args, CUDA download filter prefix,
/// x264 output threads and scale/pad skipping all come from `tuning`.
fn build_chunk_plan_with(
    job: &RenderJob,
    cuts: Range<usize>,
    video_kbps: f64,
    output: &Path,
    tuning: RenderTuning,
) -> Result<ChunkPlan, String> {
    let shots = job
        .montage
        .shots
        .get(cuts)
        .filter(|shots| !shots.is_empty())
        .ok_or_else(|| "No shots to export.".to_string())?;
    let (width, height) = job.kind.resolution();
    let vertical = job.kind.is_vertical();
    let mut args = chunked_header_args();
    let mut filter = String::new();
    let mut concat_inputs = String::new();
    let mut frames = 0i64;
    {
        let mut graph = ShotGraph {
            width,
            height,
            vertical,
            tuning,
            args: &mut args,
            filter: &mut filter,
            input_index: 0,
            montage: &job.montage,
        };
        for (position, shot) in shots.iter().enumerate() {
            graph.push_shot(shot, position)?;
            frames += shot_frame_range(shot.start, shot.end).1;
            concat_inputs.push_str(&format!("[v{position}][a{position}]"));
        }
    }
    let count = shots.len();
    filter.push_str(&format!(
        "{concat_inputs}concat=n={count}:v=1:a=1[vcat][acat];\n"
    ));
    filter.push_str("[vcat]format=yuv420p[vout];\n");

    args.push(OsString::from("-/filter_complex"));
    args.push(OsString::from("__FILTER_SCRIPT__"));
    args.push(OsString::from("-map"));
    args.push(OsString::from("[vout]"));
    args.push(OsString::from("-map"));
    args.push(OsString::from("[acat]"));
    push_video_encoder_args(
        &mut args,
        job.encoder,
        video_kbps,
        tuning.x264_output_threads,
        job.kind.maxrate_cap_kbps(),
    );
    args.extend(
        [
            "-pix_fmt",
            "yuv420p",
            "-r",
            "60",
            "-fps_mode",
            "cfr",
            "-video_track_timescale",
            "60000",
            "-c:a",
            if job
                .montage
                .shots
                .iter()
                .any(|shot| !shot.audio.is_default())
            {
                "pcm_f32le"
            } else {
                "pcm_s16le"
            },
            "-ar",
            "48000",
            "-ac",
            "2",
            "-f",
            "mov",
        ]
        .map(OsString::from),
    );
    // Exact chunk length: sum of frames bounded by `-frames:v` and a 6th-decimal round-up `-t`.
    args.push(OsString::from("-frames:v"));
    args.push(OsString::from(frames.to_string()));
    args.push(OsString::from("-t"));
    args.push(OsString::from(output_duration_arg(frames)));
    args.push(output.as_os_str().to_owned());

    Ok(ChunkPlan {
        args,
        filter_script: filter,
        frames,
        duration: frames as f64 / f64::from(FPS_NUM),
    })
}

/// Builds the final mux: concat the chunk list, copy its H.264 video untouched, apply the
/// game/music levels and optional song fade once, and encode AAC once into `output`.
pub fn build_mux_plan(job: &RenderJob, list_path: &Path, output: &Path) -> Result<MuxPlan, String> {
    if job.montage.shots.is_empty() {
        return Err("No shots to export.".to_string());
    }
    let frames = montage_frames(&job.montage);
    let duration = frames as f64 / f64::from(FPS_NUM);
    if !(duration.is_finite() && duration > 0.0) {
        return Err("No shots to export.".to_string());
    }
    if let Some(music) = &job.music
        && !music.path.is_file()
    {
        return Err(format!("Song file is missing: {}", music.path.display()));
    }
    let audio_kbps = job.kind.audio_kbps();
    let mut args = chunked_header_args();
    args.extend(["-f", "concat", "-safe", "0", "-i"].map(OsString::from));
    args.push(list_path.as_os_str().to_owned());
    let music_input = 1usize;
    if let Some(music) = &job.music {
        args.push(OsString::from("-i"));
        args.push(music.path.as_os_str().to_owned());
    }
    let filter = audio_mix_filter(
        &job.ffmpeg,
        "0:a",
        job.music.as_ref(),
        music_input,
        (job.game_level, job.music_level),
        duration,
        job.montage
            .shots
            .iter()
            .any(|shot| !shot.audio.is_default()),
    );
    args.push(OsString::from("-/filter_complex"));
    args.push(OsString::from("__FILTER_SCRIPT__"));
    args.extend(
        [
            "-map", "0:v:0", "-map", "[aout]", "-c:v", "copy", "-c:a", "aac", "-b:a",
        ]
        .map(OsString::from),
    );
    args.push(OsString::from(format!("{audio_kbps}k")));
    args.extend(
        [
            "-ar",
            "48000",
            "-ac",
            "2",
            "-video_track_timescale",
            "60000",
            "-movflags",
            "+faststart",
        ]
        .map(OsString::from),
    );
    args.push(OsString::from("-frames:v"));
    args.push(OsString::from(frames.to_string()));
    args.push(OsString::from("-t"));
    args.push(OsString::from(output_duration_arg(frames)));
    args.push(output.as_os_str().to_owned());

    Ok(MuxPlan {
        args,
        filter_script: filter,
        frames,
        duration,
    })
}

/// Fills the filter script placeholder and writes the graph to `script_path`.
fn materialise_args(args: &[OsString], script_path: &Path) -> Vec<OsString> {
    args.iter()
        .map(|arg| {
            if arg == "__FILTER_SCRIPT__" {
                script_path.as_os_str().to_owned()
            } else {
                arg.clone()
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VerifyError {
    OverCap { bytes: u64, cap: u64 },
    Invalid(String),
}

/// Checks a finished output: size cap (when any), stream metadata from `ffmpeg -i`, and a full
/// decode with `-xerror` so a truncated or corrupt file is never reported as done.
pub fn verify_output(
    ffmpeg: &Path,
    path: &Path,
    expected_duration: f64,
    width: u32,
    height: u32,
    cap_bytes: Option<u64>,
    cancel: &CancelFlag,
) -> Result<OutputInfo, VerifyError> {
    verify_output_with_progress(
        ffmpeg,
        path,
        expected_duration,
        width,
        height,
        cap_bytes,
        cancel,
        &mut |_| {},
    )
}

#[allow(clippy::too_many_arguments)]
fn verify_output_with_progress(
    ffmpeg: &Path,
    path: &Path,
    expected_duration: f64,
    width: u32,
    height: u32,
    cap_bytes: Option<u64>,
    cancel: &CancelFlag,
    on_progress: &mut dyn FnMut(f64),
) -> Result<OutputInfo, VerifyError> {
    let bytes = fs::metadata(path)
        .map_err(|error| VerifyError::Invalid(format!("Output file not found: {error}")))?
        .len();
    if bytes == 0 {
        return Err(VerifyError::Invalid("Output file is empty.".to_string()));
    }
    if let Some(cap) = cap_bytes
        && bytes > cap
    {
        return Err(VerifyError::OverCap { bytes, cap });
    }
    let info = probe_media(ffmpeg, path)
        .map_err(|error| VerifyError::Invalid(format!("Could not read the output: {error}")))?;
    if info.width != width || info.height != height {
        return Err(VerifyError::Invalid(format!(
            "Output is {}x{}, expected {width}x{height}.",
            info.width, info.height
        )));
    }
    let tolerance = (expected_duration * 0.01).max(0.5);
    if (info.duration - expected_duration).abs() > tolerance {
        return Err(VerifyError::Invalid(format!(
            "Output is {:.2} s, expected {:.2} s.",
            info.duration, expected_duration
        )));
    }
    if !info.has_audio {
        return Err(VerifyError::Invalid(
            "Output has no audio track.".to_string(),
        ));
    }
    // A full decode takes long, so it runs under the same cancel watcher as the encode.
    let mut args: Vec<OsString> = [
        "-v",
        "error",
        "-xerror",
        "-stats",
        "-stats_period",
        "0.25",
        "-i",
    ]
    .map(OsString::from)
    .into();
    args.push(path.as_os_str().to_owned());
    args.extend(["-c:v", "rawvideo", "-c:a", "pcm_s16le", "-f", "null", "-"].map(OsString::from));
    match run_plan(ffmpeg, &args, path, expected_duration, cancel, on_progress) {
        AttemptOutcome::Done => {}
        AttemptOutcome::Cancelled => {
            return Err(VerifyError::Invalid("Cancelled.".to_string()));
        }
        AttemptOutcome::Failed { details } => {
            return Err(VerifyError::Invalid(format!(
                "The output does not decode cleanly: {}",
                tail_of(&details, 600)
            )));
        }
    }
    Ok(OutputInfo {
        duration: info.duration,
        width: info.width,
        height: info.height,
        has_audio: info.has_audio,
    })
}

/// Stage of one render attempt, reported for the export time estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderStage {
    Encode,
    Mux,
    Verify,
    Publish,
}

/// Progress of one render job. `percent` is the job's overall 0..100 value (never decreasing);
/// `fraction` is progress within `stage` for the current `attempt`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderProgress {
    pub percent: f64,
    pub stage: RenderStage,
    pub fraction: f64,
    pub attempt: u32,
    pub encoder: Encoder,
    pub frames: i64,
    pub chunks: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RenderOutcome {
    Done {
        output: PathBuf,
        /// Copies published for alias platforms that share this render.
        copies: Vec<PathBuf>,
        bytes: u64,
        info: OutputInfo,
        attempts: u32,
        encoder: Encoder,
    },
    Cancelled,
    Failed {
        message: String,
        details: String,
    },
}

enum AttemptOutcome {
    Done,
    Cancelled,
    Failed { details: String },
}

/// Removes the work folders that exports of processes now gone left in `out_dir`. Only a folder
/// with the exact name and nothing but the files an export writes is touched.
const WORK_OWNER: &str = ".borncut-render-work-v1";

fn remove_dead_work_dirs(out_dir: &Path) {
    let Ok(entries) = fs::read_dir(out_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, n)) = name
            .to_str()
            .and_then(|name| name.strip_prefix(".borncut-tmp-"))
            .and_then(|rest| rest.split_once('-'))
        else {
            continue;
        };
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        if !digits(pid)
            || !digits(n)
            || !entry.metadata().is_ok_and(|meta| {
                use std::os::windows::fs::MetadataExt;
                meta.is_dir() && meta.file_attributes() & 0x400 == 0 // reparse point
            })
        {
            continue;
        }
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if !process_alive(pid) {
            remove_owned_work_dir(&entry.path());
        }
    }
}

fn remove_owned_work_dir(path: &Path) {
    use std::os::windows::fs::MetadataExt;
    if !fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & 0x400 == 0)
        || !holds_only_work_files(path)
        || !path.file_name().is_some_and(|name| {
            fs::read(path.join(WORK_OWNER)).is_ok_and(|owner| owner == name.as_encoded_bytes())
        })
    {
        return;
    }
    // Don't recurse into a child that appeared after validation.
    if let Ok(files) = fs::read_dir(path) {
        for file in files.flatten().filter(is_work_file) {
            if file.file_name() != WORK_OWNER {
                let _ = fs::remove_file(file.path());
            }
        }
        let _ = fs::remove_file(path.join(WORK_OWNER));
        let _ = fs::remove_dir(path);
    }
}

fn holds_only_work_files(dir: &Path) -> bool {
    let Ok(mut entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.all(|entry| entry.is_ok_and(|entry| is_work_file(&entry)))
}

fn is_work_file(entry: &fs::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().into_owned();
    let numeric = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let filter = name
        .strip_prefix("filter-")
        .and_then(|rest| rest.strip_suffix(".txt"))
        .is_some_and(numeric);
    let generated = name.strip_prefix("attempt-").is_some_and(|rest| {
        let Some((stem, ext)) = rest.rsplit_once('.') else {
            return false;
        };
        match stem.split_once('-') {
            None => numeric(stem) && ext == "mp4",
            Some((n, "chunks" | "mux")) => numeric(n) && ext == "txt",
            Some((n, chunk)) => {
                numeric(n)
                    && chunk.strip_prefix("chunk-").is_some_and(numeric)
                    && matches!(ext, "mov" | "txt")
            }
        }
    });
    (name == WORK_OWNER || generated || filter)
        && entry.file_type().is_ok_and(|kind| kind.is_file())
}

/// Whether a process has this id. "Yes" when it cannot be told.
fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the handle is checked, used for one query and closed.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0;
        let read = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        !read || code == STILL_ACTIVE as u32
    }
}

struct TempWorkDir {
    path: PathBuf,
}

impl TempWorkDir {
    fn create(out_dir: &Path) -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let name = format!(".borncut-tmp-{}-{n}", std::process::id());
            let path = out_dir.join(&name);
            match fs::create_dir(&path) {
                Ok(()) => {
                    if let Err(error) = fs::write(path.join(WORK_OWNER), name) {
                        let _ = fs::remove_dir(&path);
                        return Err(format!("Couldn't mark the output folder: {error}"));
                    }
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("Couldn't create the output folder: {error}")),
            }
        }
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        remove_owned_work_dir(&self.path);
    }
}

/// Renders one output from the original clips. Never overwrites: the finished file is published
/// under the first free name in `job.out_dir`. Detects CUDA H.264 decode once per FFmpeg path
/// (using NVDEC with GPU frames when the real probe succeeds, bounded software decode otherwise;
/// `BORNCUT_CUDA_DECODE=0` forces software) and derives the tuning for the current encoder on
/// every attempt, so a retry from NVENC to x264 switches chunk size/decode tuning accordingly.
pub fn render_output(
    job: &RenderJob,
    cancel: &CancelFlag,
    mut on_progress: impl FnMut(f64),
) -> RenderOutcome {
    let mut last = -1.0_f64;
    render_output_tracked(job, cancel, |event| {
        let percent = event.percent.clamp(0.0, 100.0);
        if percent > last {
            last = percent;
            on_progress(percent);
        }
    })
}

/// Like [`render_output`], reporting the stage, attempt and within-stage fraction of the same
/// progress callbacks (no extra FFmpeg work). `percent` stays the job's overall 0..100 value.
pub fn render_output_tracked(
    job: &RenderJob,
    cancel: &CancelFlag,
    mut on_progress: impl FnMut(RenderProgress),
) -> RenderOutcome {
    let decode = decode_mode_for(&job.ffmpeg);
    let job = &with_rotation(job, cancel);
    let vertical = job.kind.is_vertical();
    let mut sink = ProgressSink {
        callback: &mut on_progress,
        last_percent: 0.0,
        attempt: 0,
        encoder: job.encoder,
        frames: montage_frames(&job.montage).max(0),
        chunks: 1,
    };
    let outcome = render_output_with_tuning(job, cancel, &mut sink, &|encoder| {
        RenderTuning::for_encoder(encoder, decode, vertical)
    });
    // The probe only proves that NVDEC decodes H.264. A source it cannot decode (AV1 on a card
    // older than the RTX 30 series, say) is rendered again with software decode.
    match outcome {
        RenderOutcome::Failed { ref details, .. }
            if decode == DecodeMode::Cuda && is_gpu_decode_error(details) =>
        {
            render_output_with_tuning(job, cancel, &mut sink, &|encoder| {
                RenderTuning::for_encoder(encoder, DecodeMode::Software, vertical)
            })
        }
        outcome => outcome,
    }
}

struct ProgressSink<'a> {
    callback: &'a mut dyn FnMut(RenderProgress),
    last_percent: f64,
    attempt: u32,
    encoder: Encoder,
    frames: i64,
    chunks: usize,
}

impl ProgressSink<'_> {
    fn emit(&mut self, stage: RenderStage, fraction: f64, percent: f64) {
        let percent = percent.clamp(0.0, 100.0).max(self.last_percent);
        self.last_percent = percent;
        (self.callback)(RenderProgress {
            percent,
            stage,
            fraction: fraction.clamp(0.0, 1.0),
            attempt: self.attempt,
            encoder: self.encoder,
            frames: self.frames,
            chunks: self.chunks,
        });
    }
}

/// The job with each shot's rotation read from its file now: a project scanned by an older build
/// does not know it.
fn with_rotation(job: &RenderJob, cancel: &CancelFlag) -> RenderJob {
    let mut job = job.clone();
    let mut known = std::collections::HashMap::<PathBuf, bool>::new();
    for shot in &mut job.montage.shots {
        if cancel.is_cancelled() {
            break;
        }
        shot.rotated = *known
            .entry(shot.path.clone())
            .or_insert_with(|| crate::probe_rotation(&job.ffmpeg, &shot.path) != 0);
    }
    job
}

fn is_gpu_decode_error(details: &str) -> bool {
    ["format cuda", "hwaccel", "hwdownload", "cuvid"]
        .iter()
        .any(|sign| details.contains(sign))
}

/// Renders with an explicit per-encoder tuning resolver (production resolves it from the CUDA
/// decode probe: NVDEC when available, software fallback; tests can inject deterministic tunings
/// without a GPU).
fn render_output_with_tuning(
    job: &RenderJob,
    cancel: &CancelFlag,
    sink: &mut ProgressSink,
    tuning_for: &dyn Fn(Encoder) -> RenderTuning,
) -> RenderOutcome {
    let fail = |message: String, details: String| RenderOutcome::Failed { message, details };
    if let Err(message) = fs::create_dir_all(&job.out_dir) {
        return fail(
            "Couldn't save the output.".to_string(),
            format!("Couldn't create {}: {message}", job.out_dir.display()),
        );
    }
    remove_dead_work_dirs(&job.out_dir);
    let work = match TempWorkDir::create(&job.out_dir) {
        Ok(work) => work,
        Err(error) => return fail("Couldn't save the output.".to_string(), error),
    };
    let audio_kbps = job.kind.audio_kbps();
    let (width, height) = job.kind.resolution();
    let duration = montage_duration(&job.montage);
    let cap = match &job.kind {
        OutputKind::Discord { target_mb } => {
            if let Err(message) = validate_discord_target(*target_mb) {
                return fail(message, String::new());
            }
            Some(discord_cap_bytes(*target_mb))
        }
        _ => {
            if let Err(message) = validate_output_bitrate(&job.kind, job.bitrate_mbps) {
                return fail(message, String::new());
            }
            None
        }
    };

    let mut encoder = job.encoder;
    let mut target_mb = match &job.kind {
        OutputKind::Discord { target_mb } => Some(discord_bitrate_target_mb(*target_mb)),
        _ => None,
    };
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        if cancel.is_cancelled() {
            return RenderOutcome::Cancelled;
        }
        let video_kbps = match target_mb {
            Some(mb) => calculate_video_bitrate(duration, mb, audio_kbps),
            None => job.bitrate_mbps * 1000.0,
        };
        if video_kbps < MIN_VIDEO_BITRATE_KBPS {
            return fail(
                match &job.kind {
                    OutputKind::Discord { target_mb } => format!(
                        "Too long for {} MB. Shorten the montage or raise the target size.",
                        format_rate(*target_mb)
                    ),
                    _ => "Video bitrate is too low.".to_string(),
                },
                String::new(),
            );
        }
        let attempt_job = RenderJob {
            encoder,
            ..job.clone()
        };
        // Recomputed for the current encoder so an NVENC -> x264 retry changes chunk/decode tuning.
        let tuning = tuning_for(encoder);
        let chunked = job.montage.shots.len() > tuning.chunk_cuts;
        sink.attempt += 1;
        sink.encoder = encoder;
        sink.frames = montage_frames(&job.montage).max(0);
        sink.chunks = if chunked {
            chunk_ranges(job.montage.shots.len(), tuning.chunk_cuts)
                .len()
                .max(1)
        } else {
            1
        };
        sink.emit(RenderStage::Encode, 0.0, sink.last_percent);
        let attempt_output = work.path.join(format!("attempt-{attempts}.mp4"));
        // Small montages keep the single-pass graph; large ones render in bounded chunks.
        let outcome = if chunked {
            match run_chunked_attempt(
                &attempt_job,
                &work.path,
                attempts,
                video_kbps,
                &attempt_output,
                tuning,
                cancel,
                sink,
            ) {
                Ok(outcome) => outcome,
                Err((message, details)) => return fail(message, details),
            }
        } else {
            let mut plan = match build_render_plan_with(&attempt_job, &attempt_output, tuning) {
                Ok(plan) => plan,
                Err(message) => return fail(message, String::new()),
            };
            if target_mb.is_some() {
                // Keep the ratio of the formula but honour the adjusted budget exactly.
                plan.video_kbps = video_kbps;
                let (bitrate, maxrate, bufsize) =
                    rate_args(video_kbps, job.kind.maxrate_cap_kbps());
                replace_arg(&mut plan.args, "-b:v", &bitrate);
                replace_arg(&mut plan.args, "-maxrate", &maxrate);
                replace_arg(&mut plan.args, "-bufsize", &bufsize);
            }
            let script_path = work.path.join(format!("filter-{attempts}.txt"));
            if let Err(error) = fs::write(&script_path, &plan.filter_script) {
                return fail(
                    "Couldn't save the output.".to_string(),
                    format!("Couldn't write the filter script: {error}"),
                );
            }
            let args = materialise_args(&plan.args, &script_path);
            let mut encode_progress = |percent: f64| {
                sink.emit(RenderStage::Encode, percent / 100.0, percent);
            };
            run_plan(
                &job.ffmpeg,
                &args,
                &attempt_output,
                duration,
                cancel,
                &mut encode_progress,
            )
        };
        match outcome {
            AttemptOutcome::Cancelled => return RenderOutcome::Cancelled,
            AttemptOutcome::Failed { details } => {
                remove_partial_output(&attempt_output);
                return fail(classify_render_failure(&details), details);
            }
            AttemptOutcome::Done => {
                if !chunked {
                    sink.emit(RenderStage::Encode, 1.0, sink.last_percent);
                }
            }
        }
        sink.emit(RenderStage::Verify, 0.0, sink.last_percent);
        let verified = {
            let mut verify_progress = |percent: f64| {
                let current = sink.last_percent;
                sink.emit(RenderStage::Verify, percent / 100.0, current);
            };
            verify_output_with_progress(
                &job.ffmpeg,
                &attempt_output,
                duration,
                width,
                height,
                cap,
                cancel,
                &mut verify_progress,
            )
        };
        match verified {
            Err(VerifyError::Invalid(_)) if cancel.is_cancelled() => {
                return RenderOutcome::Cancelled;
            }
            Ok(info) => {
                sink.emit(RenderStage::Verify, 1.0, sink.last_percent);
                let bytes = fs::metadata(&attempt_output)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                // A cancel during the check still counts: nothing is published.
                if cancel.is_cancelled() {
                    return RenderOutcome::Cancelled;
                }
                sink.emit(RenderStage::Publish, 0.0, sink.last_percent);
                match publish_output(&attempt_output, &job.out_dir, &job.base_name, &job.kind) {
                    Ok(output) => {
                        let total = job.aliases.len() + 1;
                        sink.emit(RenderStage::Publish, 1.0 / total as f64, sink.last_percent);
                        let mut copies = Vec::new();
                        for (at, alias) in job.aliases.iter().enumerate() {
                            match copy_to_free_name(&output, &job.out_dir, &job.base_name, alias) {
                                Ok(copy) => {
                                    copies.push(copy);
                                    sink.emit(
                                        RenderStage::Publish,
                                        (at + 2) as f64 / total as f64,
                                        sink.last_percent,
                                    );
                                }
                                Err(error) => {
                                    return fail("Couldn't save the output.".to_string(), error);
                                }
                            }
                        }
                        sink.emit(RenderStage::Publish, 1.0, 100.0);
                        return RenderOutcome::Done {
                            output,
                            copies,
                            bytes,
                            info,
                            attempts,
                            encoder,
                        };
                    }
                    Err(error) => return fail("Couldn't save the output.".to_string(), error),
                }
            }
            Err(VerifyError::OverCap { bytes, cap }) => {
                remove_partial_output(&attempt_output);
                if attempts >= MAX_DISCORD_ATTEMPTS {
                    return fail(
                        "Output stayed over the size limit.".to_string(),
                        format!("Last attempt was {bytes} bytes; limit is {cap}."),
                    );
                }
                match encoder {
                    Encoder::Nvenc => encoder = Encoder::X264,
                    Encoder::X264 => {
                        if let Some(mb) = target_mb.as_mut() {
                            *mb *= RETRY_MARGIN * cap as f64 / bytes.max(1) as f64;
                        }
                    }
                }
            }
            Err(VerifyError::Invalid(details)) => {
                remove_partial_output(&attempt_output);
                return fail("Output check failed.".to_string(), details);
            }
        }
    }
}

struct ChunkTask {
    index: usize,
    range: Range<usize>,
    path: PathBuf,
    plan: ChunkPlan,
}

/// Runs one chunked attempt: sequential chunk encodes (at most `tuning.chunk_cuts` cuts each,
/// aggregated progress by frames) followed by the final concat/mix mux into `attempt_output`.
/// `Err((message, details))` is reserved for setup errors (missing sources, bad settings).
#[allow(clippy::too_many_arguments)]
fn run_chunked_attempt(
    job: &RenderJob,
    work_dir: &Path,
    attempt: u32,
    video_kbps: f64,
    attempt_output: &Path,
    tuning: RenderTuning,
    cancel: &CancelFlag,
    sink: &mut ProgressSink,
) -> Result<AttemptOutcome, (String, String)> {
    let total_frames = montage_frames(&job.montage);
    let ranges = chunk_ranges(job.montage.shots.len(), tuning.chunk_cuts);
    if ranges.is_empty() || total_frames <= 0 {
        return Err(("No shots to export.".to_string(), String::new()));
    }
    if let Some(music) = &job.music
        && !music.path.is_file()
    {
        return Err((
            format!("Song file is missing: {}", music.path.display()),
            String::new(),
        ));
    }
    let mut chunks: Vec<ChunkTask> = Vec::with_capacity(ranges.len());
    for (index, (start, end)) in ranges.into_iter().enumerate() {
        let range = start..end;
        let path = work_dir.join(format!("attempt-{attempt}-chunk-{index}.mov"));
        let plan = build_chunk_plan_with(job, range.clone(), video_kbps, &path, tuning)
            .map_err(|message| (message, String::new()))?;
        chunks.push(ChunkTask {
            index,
            range,
            path,
            plan,
        });
    }
    let list_path = work_dir.join(format!("attempt-{attempt}-chunks.txt"));
    let mut list_text = String::new();
    for chunk in &chunks {
        let name = chunk
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| ("Couldn't save the output.".to_string(), String::new()))?;
        list_text.push_str(&format!("file '{}'\n", ffconcat_quote(name)));
    }
    if let Err(error) = fs::write(&list_path, &list_text) {
        return Err((
            "Couldn't save the output.".to_string(),
            format!("Couldn't write the concat list: {error}"),
        ));
    }
    let mux_plan = build_mux_plan(job, &list_path, attempt_output)
        .map_err(|message| (message, String::new()))?;

    let mut frames_before = 0i64;
    let chunk_count = chunks.len();
    for chunk in &chunks {
        if cancel.is_cancelled() {
            return Ok(AttemptOutcome::Cancelled);
        }
        let script_path = work_dir.join(format!("attempt-{attempt}-chunk-{}.txt", chunk.index));
        if let Err(error) = fs::write(&script_path, &chunk.plan.filter_script) {
            return Err((
                "Couldn't save the output.".to_string(),
                format!("Couldn't write the filter script: {error}"),
            ));
        }
        let args = materialise_args(&chunk.plan.args, &script_path);
        let chunk_frames = chunk.plan.frames;
        let base_frames = frames_before;
        let mut chunk_progress = |percent: f64| {
            let fraction = (percent / 100.0).clamp(0.0, 1.0);
            let done = base_frames as f64 + fraction * chunk_frames as f64;
            let overall = (done / total_frames as f64).clamp(0.0, 1.0);
            sink.emit(RenderStage::Encode, overall, overall * 99.0);
        };
        match run_plan(
            &job.ffmpeg,
            &args,
            &chunk.path,
            chunk.plan.duration,
            cancel,
            &mut chunk_progress,
        ) {
            AttemptOutcome::Done => frames_before += chunk_frames,
            AttemptOutcome::Cancelled => return Ok(AttemptOutcome::Cancelled),
            AttemptOutcome::Failed { details } => {
                remove_partial_output(&chunk.path);
                return Ok(AttemptOutcome::Failed {
                    details: format!(
                        "Chunk {} of {} (cuts {}-{} of {}) failed: {details}",
                        chunk.index + 1,
                        chunk_count,
                        chunk.range.start + 1,
                        chunk.range.end,
                        job.montage.shots.len()
                    ),
                });
            }
        }
    }
    sink.emit(RenderStage::Encode, 1.0, 99.0);
    let mux_script = work_dir.join(format!("attempt-{attempt}-mux.txt"));
    if let Err(error) = fs::write(&mux_script, &mux_plan.filter_script) {
        return Err((
            "Couldn't save the output.".to_string(),
            format!("Couldn't write the filter script: {error}"),
        ));
    }
    let mux_args = materialise_args(&mux_plan.args, &mux_script);
    sink.emit(RenderStage::Mux, 0.0, 99.0);
    let mut mux_progress = |percent: f64| {
        sink.emit(RenderStage::Mux, percent / 100.0, 99.0);
    };
    let outcome = run_plan(
        &job.ffmpeg,
        &mux_args,
        attempt_output,
        mux_plan.duration,
        cancel,
        &mut mux_progress,
    );
    if matches!(&outcome, AttemptOutcome::Done) {
        sink.emit(RenderStage::Mux, 1.0, 99.0);
    }
    match outcome {
        AttemptOutcome::Done => Ok(AttemptOutcome::Done),
        AttemptOutcome::Cancelled => Ok(AttemptOutcome::Cancelled),
        AttemptOutcome::Failed { details } => Ok(AttemptOutcome::Failed {
            details: format!("Final mux failed: {details}"),
        }),
    }
}

fn replace_arg(args: &mut [OsString], flag: &str, value: &str) {
    if let Some(position) = args.iter().position(|arg| arg == flag)
        && position + 1 < args.len()
    {
        args[position + 1] = OsString::from(value);
    }
}

fn classify_render_failure(details: &str) -> String {
    let lower = details.to_ascii_lowercase();
    if lower.contains("no space left")
        || lower.contains("permission denied")
        || lower.contains("error opening output")
        || lower.contains("could not open file")
    {
        "Couldn't save the output.".to_string()
    } else if lower.contains("no such file") || lower.contains("not found") {
        "A source file is missing.".to_string()
    } else {
        "Export failed.".to_string()
    }
}

/// Copies a verified output to the first free name for an alias platform.
fn copy_to_free_name(
    source: &Path,
    out_dir: &Path,
    base_name: &str,
    kind: &OutputKind,
) -> Result<PathBuf, String> {
    let base = out_dir.join(output_file_name(base_name, kind));
    let candidate = crate::free_output_path(&base);
    if candidate.exists() {
        return Err("Couldn't find a free output name.".to_string());
    }
    fs::copy(source, &candidate).map_err(|error| error.to_string())?;
    Ok(candidate)
}

/// Moves the finished temp file to the first free name in `out_dir` without replacing anything.
fn publish_output(
    temp_output: &Path,
    out_dir: &Path,
    base_name: &str,
    kind: &OutputKind,
) -> Result<PathBuf, String> {
    let base = out_dir.join(output_file_name(base_name, kind));
    for _ in 0..1000 {
        let candidate = crate::free_output_path(&base);
        match fs::hard_link(temp_output, &candidate) {
            Ok(()) => {
                let _ = fs::remove_file(temp_output);
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // File systems without hard links: rename is atomic and replaces on Windows, so
                // check again right before moving and fall back to copy when the target exists.
                if candidate.exists() {
                    continue;
                }
                match fs::rename(temp_output, &candidate) {
                    Ok(()) => return Ok(candidate),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(_) => {
                        fs::copy(temp_output, &candidate).map_err(|error| error.to_string())?;
                        let _ = fs::remove_file(temp_output);
                        return Ok(candidate);
                    }
                }
            }
        }
    }
    Err("Couldn't find a free output name.".to_string())
}

fn run_plan(
    ffmpeg: &Path,
    args: &[OsString],
    output: &Path,
    duration: f64,
    cancel: &CancelFlag,
    on_progress: &mut dyn FnMut(f64),
) -> AttemptOutcome {
    let budget: usize = args.iter().map(|arg| arg.len() + 3).sum();
    if budget > 30_000 {
        return AttemptOutcome::Failed {
            details: format!(
                "Too many shots or path too long for one FFmpeg pass ({budget} characters)."
            ),
        };
    }
    let _ = CREATE_NO_WINDOW_FALLBACK;
    let mut command = hidden_command_below_normal(ffmpeg);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return AttemptOutcome::Failed {
                details: error.to_string(),
            };
        }
    };
    let job = JobGuard::attach(&child).map(Arc::new);
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return AttemptOutcome::Failed {
            details: "FFmpeg stderr pipe unavailable".to_string(),
        };
    };
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, job, cancel.clone());
    let mut tail = String::new();
    let mut last_percent = -1i32;
    {
        let mut reader = stderr;
        let mut buffer = [0u8; 4096];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    pending.extend_from_slice(&buffer[..read]);
                    while let Some(position) =
                        pending.iter().position(|&b| b == b'\r' || b == b'\n')
                    {
                        let segment: Vec<u8> = pending.drain(..=position).collect();
                        let text =
                            String::from_utf8_lossy(&segment[..segment.len() - 1]).into_owned();
                        handle_progress_segment(&text, duration, &mut last_percent, on_progress);
                        tail.push_str(&text);
                        tail.push('\n');
                        if tail.len() > crate::MAX_TAIL_BYTES {
                            trim_tail(&mut tail, crate::MAX_TAIL_BYTES);
                        }
                    }
                }
            }
        }
        if !pending.is_empty() {
            let text = String::from_utf8_lossy(&pending).into_owned();
            handle_progress_segment(&text, duration, &mut last_percent, on_progress);
            tail.push_str(&text);
        }
    }
    watcher.finish();
    let status = {
        let mut guard = child.lock().unwrap_or_else(|error| error.into_inner());
        guard.wait()
    };
    if cancel.is_cancelled() {
        return AttemptOutcome::Cancelled;
    }
    match status {
        Ok(status) if status.success() => {
            if output.is_file() {
                AttemptOutcome::Done
            } else {
                AttemptOutcome::Failed {
                    details: "Output file missing after encode.".to_string(),
                }
            }
        }
        Ok(status) => AttemptOutcome::Failed {
            details: if tail.trim().is_empty() {
                format!("FFmpeg exited with code {:?}.", status.code())
            } else {
                tail.trim().to_string()
            },
        },
        Err(error) => AttemptOutcome::Failed {
            details: error.to_string(),
        },
    }
}

/// Drops the start of `tail` so that at most `max` bytes stay, cutting between characters.
fn trim_tail(tail: &mut String, max: usize) {
    if tail.len() > max {
        let mut cut = tail.len() - max;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

fn handle_progress_segment(
    text: &str,
    duration: f64,
    last_percent: &mut i32,
    on_progress: &mut dyn FnMut(f64),
) {
    if let Some(seconds) = parse_ffmpeg_time(text)
        && duration > 0.0
    {
        let percent = ((seconds / duration) * 100.0).clamp(0.0, 100.0) as i32;
        if percent != *last_percent {
            *last_percent = percent;
            on_progress(f64::from(percent.min(99)));
        }
    }
}

/// Encoder settings of a platform output; equal keys mean one render can be copied to both
/// names. `None` for Discord, whose size target is always rendered on its own.
fn render_key(
    kind: &OutputKind,
    bitrate_mbps: f64,
) -> Option<(u32, u32, bool, u32, u64, u64, u64)> {
    if matches!(kind, OutputKind::Discord { .. }) {
        return None;
    }
    let video_kbps = bitrate_mbps * 1000.0;
    let bitrate = video_kbps.trunc().max(1.0) as u64;
    let peak = (video_kbps * 1.5).min(kind.maxrate_cap_kbps().unwrap_or(f64::INFINITY));
    let maxrate = peak.trunc().max(1.0) as u64;
    let bufsize = (video_kbps * 2.0).trunc().max(1.0) as u64;
    let (width, height) = kind.resolution();
    Some((
        width,
        height,
        kind.is_vertical(),
        kind.audio_kbps(),
        bitrate,
        maxrate,
        bufsize,
    ))
}

/// Multi-output job list: expands `ExportSettings` into concrete `RenderJob`s, in an order that
/// renders each montage's outputs together. Vertical platforms with identical encoder settings
/// are merged: the first job carries the others in `aliases` and its verified file is copied to
/// their names.
pub fn planned_jobs(
    ffmpeg: &Path,
    encoder: Encoder,
    project: &Project,
    out_dir: &Path,
    music_override: Option<MusicRef>,
) -> Vec<RenderJob> {
    let export = &project.export;
    let montages = build_montages(project, export.montage_mode, export.single_game);
    let music = music_override.or_else(|| project.music.clone());
    // Mute flags only zero the effective levels; the filter graph stays identical (volume 0).
    let game_level = export.effective_game_level();
    let music_level = export.effective_music_level();
    let base_name = export_base_name(project);
    let mut jobs: Vec<RenderJob> = Vec::new();
    for montage in montages {
        let mut kinds: Vec<(OutputKind, f64)> = Vec::new();
        if export.platform_enabled(Platform::YouTube) {
            kinds.push((OutputKind::Youtube, export.platform_mbps(Platform::YouTube)));
        }
        if export.platform_enabled(Platform::TikTok) {
            kinds.push((OutputKind::TikTok, export.platform_mbps(Platform::TikTok)));
        }
        if export.platform_enabled(Platform::Instagram) {
            kinds.push((
                OutputKind::Instagram,
                export.platform_mbps(Platform::Instagram),
            ));
        }
        if export.platform_enabled(Platform::Facebook) {
            kinds.push((
                OutputKind::Facebook,
                export.platform_mbps(Platform::Facebook),
            ));
        }
        if export.discord {
            kinds.push((
                OutputKind::Discord {
                    target_mb: export.discord_mb,
                },
                0.0,
            ));
        }
        let first = jobs.len();
        for (kind, bitrate_mbps) in kinds {
            let key = render_key(&kind, bitrate_mbps);
            if let Some(key) = key
                && let Some(existing) = jobs[first..]
                    .iter_mut()
                    .find(|job| render_key(&job.kind, job.bitrate_mbps) == Some(key))
            {
                existing.aliases.push(kind);
                continue;
            }
            jobs.push(RenderJob {
                ffmpeg: ffmpeg.to_path_buf(),
                encoder,
                montage: montage.clone(),
                kind,
                bitrate_mbps,
                out_dir: out_dir.to_path_buf(),
                music: music.clone(),
                game_level,
                music_level,
                base_name: base_name.clone(),
                aliases: Vec::new(),
            });
        }
    }
    jobs
}

/// Rough total size of every planned video output at the chosen bitrates (video + audio).
pub fn estimated_output_bytes(project: &Project) -> u64 {
    let jobs = planned_jobs(
        Path::new("ffmpeg"),
        Encoder::X264,
        project,
        Path::new(""),
        None,
    );
    let mut total = 0u64;
    for job in &jobs {
        let duration = montage_duration(&job.montage);
        if !(duration.is_finite() && duration > 0.0) {
            continue;
        }
        let copies = 1 + job.aliases.len() as u64;
        let video_kbps = match &job.kind {
            OutputKind::Discord { target_mb } => calculate_video_bitrate(
                duration,
                discord_bitrate_target_mb(*target_mb),
                job.kind.audio_kbps(),
            ),
            _ => job.bitrate_mbps * 1000.0,
        }
        .max(0.0);
        let per_output =
            ((video_kbps + f64::from(job.kind.audio_kbps())) * 1000.0 / 8.0 * duration) as u64;
        total = total.saturating_add(per_output.saturating_mul(copies));
    }
    total
}

#[cfg(test)]
mod gpu_fallback_tests {
    #[test]
    fn only_decoder_errors_fall_back_to_software() {
        let av1 = "[av1 @ 0] Failed setup for format cuda: hwaccel initialisation returned error.";
        assert!(super::is_gpu_decode_error(av1));
        assert!(!super::is_gpu_decode_error("No space left on device"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaInfo;
    use crate::model::{GameGroups, MediaFile, Shot, ShotKind};

    fn info(duration: f64, has_audio: bool) -> MediaInfo {
        MediaInfo {
            duration,
            size: 100,
            width: 1920,
            height: 1080,
            fps: 60.0,
            has_audio,
        }
    }

    pub(crate) fn demo_project(dir: &Path) -> Project {
        let mut project = Project::default();
        let apex = dir.join("Apex Legends 1.mp4");
        let val = dir.join("Valorant 1.mp4");
        std::fs::write(&apex, b"a").unwrap();
        std::fs::write(&val, b"v").unwrap();
        let (f1, _) = project.add_file(
            &apex,
            &info(30.0, true),
            GameId::Apex,
            crate::GameSource::Filename,
        );
        let (f2, _) = project.add_file(
            &val,
            &info(20.0, false),
            GameId::Valorant,
            crate::GameSource::Filename,
        );
        project.files[1].has_audio = false;
        for (id, source, start, end, kind, enabled) in [
            ("s1", f1.clone(), 2.0, 5.0, ShotKind::KnockedDown, true),
            ("s2", f2.clone(), 1.0, 4.5, ShotKind::Manual, true),
            ("s3", f1.clone(), 10.0, 12.0, ShotKind::Assist, false),
        ] {
            project.shots.push(Shot {
                id: id.into(),
                source,
                start,
                end,
                detected_in: start,
                detected_out: end,
                kind,
                reason: kind.label().into(),
                score: 0.9,
                enabled,
                detected_enabled: None,
                manual: kind == ShotKind::Manual,
                profile: None,
                timing: None,
                starred: false,
                pick_unticked: false,
                bar_sync_range: None,
                audio: Default::default(),
            });
        }
        project.next_id = 100;
        project
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("borncut-render-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn job_for(dir: &Path, kind: OutputKind, mode: MontageMode, game: GameId) -> RenderJob {
        let project = demo_project(dir);
        let montage = build_montages(&project, mode, game).remove(0);
        RenderJob {
            ffmpeg: PathBuf::from("ffmpeg"),
            encoder: Encoder::X264,
            montage,
            kind,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: dir.join("out"),
            music: None,
            game_level: 100,
            music_level: 80,
        }
    }

    fn arg_texts(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn args_text(plan: &RenderPlan) -> Vec<String> {
        arg_texts(&plan.args)
    }

    fn available_parallelism() -> usize {
        std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
    }

    fn expected_x264_threads(limit: usize) -> String {
        limit.min(available_parallelism()).max(1).to_string()
    }

    #[test]
    fn montage_modes_group_and_filter_shots() {
        let dir = temp_dir("modes");
        let project = demo_project(&dir);
        let all = build_montages(&project, MontageMode::All, GameId::Apex);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].key, "borncut");
        assert_eq!(all[0].shots.len(), 2);
        assert_eq!(all[0].duration(), 6.5);
        let one = build_montages(&project, MontageMode::OneGame, GameId::Apex);
        assert_eq!(one[0].key, "apex-legends");
        assert_eq!(one[0].shots.len(), 1);
        let none = build_montages(&project, MontageMode::OneGame, GameId::Unknown);
        assert!(none.is_empty());
        let per = build_montages(&project, MontageMode::PerGame, GameId::Apex);
        let keys: Vec<&str> = per.iter().map(|montage| montage.key.as_str()).collect();
        assert_eq!(keys, vec!["apex-legends", "valorant"]);
        assert_eq!(per[1].shots[0].game, GameId::Valorant);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_is_one_montage_of_every_included_shot_whatever_the_stored_mode() {
        let dir = temp_dir("export-all");
        let mut project = demo_project(&dir);
        // The GUI exports every included shot in one montage, whatever mode the file holds.
        project.export.montage_mode = MontageMode::OneGame;
        project.export.single_game = GameId::Valorant;
        let mut exported = project.clone();
        exported.export.montage_mode = MontageMode::All;
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &exported, &dir, None);
        assert!(!jobs.is_empty());
        for job in &jobs {
            // Mixed games: Apex s1 and Valorant s2 are both in; disabled s3 is left out.
            assert_eq!(job.montage.shots.len(), 2);
            assert_eq!(job.montage.duration(), 6.5);
        }
        // The timeline length is the same montage duration as the exported length.
        let timeline = build_montages(&exported, MontageMode::All, GameId::Apex).remove(0);
        assert_eq!(timeline.duration(), jobs[0].montage.duration());
        // A game switch that is off removes its shots from the same montage.
        let mut one_game = exported.clone();
        one_game.group_enabled.set(GameId::Valorant, false);
        let only_apex = build_montages(&one_game, MontageMode::All, GameId::Apex).remove(0);
        assert_eq!(only_apex.shots.len(), 1);
        assert_eq!(only_apex.duration(), 3.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_saved_in_single_game_mode_still_loads_and_exports_all_shots() {
        let dir = temp_dir("old-mode");
        let project = demo_project(&dir);
        let mut text = project.to_json().unwrap();
        let before = text.matches("\"montage_mode\": \"all\"").count();
        assert_eq!(before, 1, "the saved text has one montage mode field");
        text = text.replace(
            "\"montage_mode\": \"all\"",
            "\"montage_mode\": \"one_game\"",
        );
        let loaded = Project::from_json(&text).expect("old single-game project loads");
        assert_eq!(loaded.export.montage_mode, MontageMode::OneGame);
        let mut exported = loaded.clone();
        exported.export.montage_mode = MontageMode::All;
        let montage = build_montages(&exported, MontageMode::All, GameId::Apex).remove(0);
        assert_eq!(montage.shots.len(), 2);
        // The file itself keeps the old field, so it stays readable by older builds.
        assert_eq!(loaded.to_json().unwrap().matches("one_game").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn video_bands(filter: &str) -> Vec<&str> {
        filter.lines().filter(|line| line.contains(":v]")).collect()
    }

    fn shot_frame_counts(filter: &str) -> Vec<i64> {
        video_bands(filter)
            .into_iter()
            .map(|line| {
                let rest = line
                    .split_once("trim=start_frame=")
                    .unwrap_or_else(|| panic!("video band has no frame trim: {line}"))
                    .1;
                let (start, rest) = rest
                    .split_once(":end_frame=")
                    .unwrap_or_else(|| panic!("video band has no frame trim: {line}"));
                let start: i64 = start.parse().unwrap();
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                let end: i64 = digits.parse().unwrap();
                end - start
            })
            .collect()
    }

    fn last_arg_value(args: &[String], flag: &str) -> String {
        let position = args
            .iter()
            .rposition(|arg| arg == flag)
            .unwrap_or_else(|| panic!("missing {flag} in {args:?}"));
        args[position + 1].clone()
    }

    #[test]
    fn youtube_plan_has_per_shot_inputs_concat_and_bitrate() {
        let dir = temp_dir("plan-youtube");
        let job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let args = args_text(&plan);
        assert_eq!(plan.video_kbps, 12_000.0);
        assert_eq!(plan.duration, 6.5);
        assert_eq!(plan.frames, 390);
        assert_eq!(plan.audio_kbps, 192);
        assert!(args.contains(&"12000k".to_string()));
        assert!(args.contains(&"libx264".to_string()));
        assert!(args.contains(&"192k".to_string()));
        assert!(args.contains(&"-r".to_string()) && args.contains(&"cfr".to_string()));
        assert_eq!(args.last().unwrap(), "out.mp4");
        assert_eq!(
            args.iter().filter(|arg| *arg == "-i").count(),
            3,
            "two clips + silent audio input"
        );
        // Shot 1: 2.0 s .. 5.0 s -> start frame 120, 180 frames (3.0 s), 60 frames of pre-roll
        // decoded from 1.0 s and 240 grid frames in total (4.0 s).
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-ss" && pair[1] == "1.000000"),
            "{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-t" && pair[1] == "4.000000"),
            "{args:?}"
        );
        // Shot 2: 1.0 s .. 4.5 s -> start frame 60, 210 frames (3.5 s); its pre-roll reaches the
        // clip start, so the input starts at 0 and spans 270 grid frames (4.5 s).
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-ss" && pair[1] == "0.000000"),
            "{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-t" && pair[1] == "4.500000"),
            "{args:?}"
        );
        // Final output length: exactly K = 180 + 210 = 390 frames = 6.5 s.
        assert_eq!(last_arg_value(&args, "-frames:v"), "390");
        assert_eq!(last_arg_value(&args, "-t"), "6.500000");
        let filter = &plan.filter_script;
        // Every shot band resamples by timestamp (`fps=60`) BEFORE trimming to N frames.
        let bands = video_bands(filter);
        assert_eq!(bands.len(), 2, "{filter}");
        for band in &bands {
            let fps_at = band
                .find("fps=60")
                .unwrap_or_else(|| panic!("missing fps=60: {band}"));
            let trim_at = band
                .find("trim=start_frame=")
                .unwrap_or_else(|| panic!("missing trim=start_frame: {band}"));
            assert!(
                fps_at < trim_at,
                "fps=60 must come before trim=start_frame: {band}"
            );
            assert!(
                band.starts_with('[')
                    && band.contains("fps=60:start_time=0,tpad=stop_mode=clone:stop_duration="),
                "{band}"
            );
            assert!(
                !band.contains("setpts=PTS-STARTPTS,fps="),
                "resetting to the first decoded frame shifts the grid when the start falls in a VFR gap: {band}"
            );
            assert!(
                !band.contains("trim=duration="),
                "raw time trimming before fps is not frame-exact: {band}"
            );
        }
        let v0 = bands[0];
        assert!(
            v0.starts_with("[0:v]fps=60:start_time=0,tpad=stop_mode=clone:stop_duration=4.000000,trim=start_frame=60:end_frame=240,setpts=PTS-STARTPTS,"),
            "{v0}"
        );
        assert!(
            !v0.contains("scale="),
            "matching 1920x1080 source must skip scale: {v0}"
        );
        assert!(
            !v0.contains(",pad="),
            "matching 1920x1080 source must skip pad: {v0}"
        );
        assert!(
            v0.ends_with("setpts=PTS-STARTPTS,setsar=1,format=yuv420p[v0];"),
            "{v0}"
        );
        assert!(bands[1].starts_with("[1:v]"));
        assert!(
            bands[1].contains("tpad=stop_mode=clone:stop_duration=4.500000,trim=start_frame=60:end_frame=270,setpts=PTS-STARTPTS,"),
            "{}",
            bands[1]
        );
        // Clip 1 has audio in the same input; clip 2 is silent and uses the lavfi input 2.
        // Both audio bands use the same S = N/60 and trim to N * 800 samples.
        assert!(
            filter.contains("[0:a]atrim=start=1.000000:duration=3.000000,asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=144000,asetpts=PTS-STARTPTS[a0];\n"),
            "{filter}"
        );
        assert!(
            filter.contains("[2:a]atrim=duration=3.500000,asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=168000,asetpts=PTS-STARTPTS[a1];\n"),
            "{filter}"
        );
        assert!(filter.contains("concat=n=2:v=1:a=1[vcat][acat]"));
        assert!(!filter.contains("amix"));
        assert!(!filter.contains("alimiter"));
        assert!(args.contains(&"anullsrc=channel_layout=stereo:sample_rate=48000".to_string()));
        // Total frames = sum of per-shot frame counts, and duration = K / 60 exactly.
        let per_shot = shot_frame_counts(filter);
        assert_eq!(per_shot, vec![180, 210]);
        assert_eq!(per_shot.iter().sum::<i64>(), plan.frames);
        assert!((plan.duration - plan.frames as f64 / 60.0).abs() < 1e-12);
        assert!((plan.duration - 6.5).abs() < 1e-12);
        // Every [n:...] label in the graph must point at a real `-i` input.
        let inputs = args.iter().filter(|arg| *arg == "-i").count();
        for label in filter
            .split('[')
            .skip(1)
            .filter_map(|part| part.split(']').next())
        {
            if let Some((index, _)) = label.split_once(':')
                && let Ok(index) = index.parse::<usize>()
            {
                assert!(index < inputs, "filter references missing input {label}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cut_inputs_cap_decoder_threads() {
        let dir = temp_dir("plan-threads");
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let args = args_text(&plan);
        let input_positions: Vec<usize> = args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| (arg == "-i").then_some(index))
            .collect();
        assert_eq!(input_positions.len(), 4, "two clips + silent lavfi + song");
        assert_eq!(X264_SOFTWARE_DECODE_THREADS, 4);
        let decode_threads = X264_SOFTWARE_DECODE_THREADS.to_string();
        let mut previous_end = 0usize;
        for (input_number, &position) in input_positions.iter().enumerate() {
            let segment = &args[previous_end..position];
            let threads: Vec<usize> = segment
                .iter()
                .enumerate()
                .filter_map(|(index, arg)| (arg == "-threads").then_some(index))
                .collect();
            if input_number < 2 {
                assert_eq!(
                    threads.len(),
                    1,
                    "cut input {input_number} must carry bounded decode threads: {args:?}"
                );
                let at = threads[0];
                assert_eq!(
                    segment[at + 1],
                    decode_threads,
                    "cut input {input_number} decode threads: {args:?}"
                );
                assert_eq!(
                    segment.get(at + 2).map(String::as_str),
                    Some("-ss"),
                    "decode -threads precedes -ss: {args:?}"
                );
            } else {
                assert!(
                    threads.is_empty(),
                    "silent lavfi / music input keeps default threading: {args:?}"
                );
            }
            previous_end = position + 1;
        }
        // x264 output encoder also carries its own bounded -threads after the encoder flags.
        let expected_output_threads = X264_SOFTWARE_MAX_OUTPUT_THREADS
            .min(available_parallelism())
            .max(1);
        assert_eq!(
            last_arg_value(&args, "-threads"),
            expected_output_threads.to_string()
        );
        assert!(
            !args[..input_positions[1]].iter().any(|arg| arg == "cuda"),
            "software tuning has no hwaccel args: {args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cuts_follow_time_and_round_to_60fps_frames() {
        let dir = temp_dir("plan-frames");
        let mut job = job_for(
            &dir,
            OutputKind::Youtube,
            MontageMode::OneGame,
            GameId::Apex,
        );
        job.montage.shots.truncate(1);
        // 0.01 s -> frame 1 (0.6 frames rounds to 1); 0.61 s -> frame 37; N = 36 frames.
        job.montage.shots[0].start = 0.01;
        job.montage.shots[0].end = 0.61;
        job.montage.shots[0].duration = 0.6;
        assert_eq!(shot_frame_range(0.01, 0.61), (1, 36));
        assert_eq!(shot_frame_range(2.0, 2.0), (120, 1));
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let args = args_text(&plan);
        assert_eq!(plan.frames, 36);
        assert!((plan.duration - 0.6).abs() < 1e-12);
        // Start frame 1: the whole 1-frame pre-roll fits before it, so the input starts at 0 and
        // spans 1 + 36 = 37 grid frames (0.616667 s).
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-ss" && pair[1] == "0.000000"),
            "{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-t" && pair[1] == "0.616667"),
            "{args:?}"
        );
        assert_eq!(last_arg_value(&args, "-frames:v"), "36");
        assert_eq!(last_arg_value(&args, "-t"), "0.600000");
        assert!(
            plan.filter_script
                .contains("[0:v]fps=60:start_time=0,tpad=stop_mode=clone:stop_duration=0.616667,trim=start_frame=1:end_frame=37,setpts=PTS-STARTPTS,"),
            "{}",
            plan.filter_script
        );
        assert!(
            plan.filter_script.contains(
                "[0:a]atrim=start=0.016667:duration=0.600000,asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,"
            ),
            "{}",
            plan.filter_script
        );
        assert!(
            plan.filter_script
                .contains("apad,atrim=end_sample=28800,asetpts=PTS-STARTPTS[a0];"),
            "{}",
            plan.filter_script
        );
        // Only the shot's start/end times matter; a stale `duration` field is ignored.
        job.montage.shots[0].duration = 99.0;
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        assert_eq!(plan.frames, 36);
        assert!((plan.duration - 0.6).abs() < 1e-12);
        // A total that is not a 3-decimal second (91 frames) rounds -t UP at 6 decimals.
        job.montage.shots[0].start = 1.0;
        job.montage.shots[0].end = 1.0 + 91.0 / 60.0;
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let args = args_text(&plan);
        assert_eq!(plan.frames, 91);
        assert!((plan.duration - 91.0 / 60.0).abs() < 1e-12);
        assert_eq!(last_arg_value(&args, "-frames:v"), "91");
        assert_eq!(last_arg_value(&args, "-t"), "1.516667");
        // 0.10 s = 6 frames: exact 6-decimal value stays "0.100000" (no float rounding bump).
        job.montage.shots[0].start = 0.0;
        job.montage.shots[0].end = 0.1;
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        assert_eq!(plan.frames, 6);
        assert_eq!(last_arg_value(&args_text(&plan), "-t"), "0.100000");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_roll_anchors_the_grid_before_the_cut() {
        let dir = temp_dir("preroll");
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.montage.shots.truncate(1);
        job.montage.shots[0].start = 10.0;
        job.montage.shots[0].end = 12.0;
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let args = args_text(&plan);
        // Start frame 600, N = 120 frames: 60 frames (1 s) of pre-roll from 9.0 s, 180 grid frames.
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-ss" && pair[1] == "9.000000"),
            "{args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-t" && pair[1] == "3.000000"),
            "{args:?}"
        );
        assert!(
            plan.filter_script.contains("fps=60:start_time=0,tpad=stop_mode=clone:stop_duration=3.000000,trim=start_frame=60:end_frame=180,setpts=PTS-STARTPTS,"),
            "{}",
            plan.filter_script
        );
        assert!(
            plan.filter_script
                .contains("[0:a]atrim=start=1.000000:duration=2.000000,asetpts=PTS-STARTPTS,"),
            "{}",
            plan.filter_script
        );
        assert!(
            plan.filter_script
                .contains("apad,atrim=end_sample=96000,asetpts=PTS-STARTPTS[a0];"),
            "{}",
            plan.filter_script
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_shots_fill_source_pts_gaps_with_hard_compensation() {
        let dir = temp_dir("plan-gap-fill");
        let job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let filter = &plan.filter_script;
        let audio_band = |label: &str| -> String {
            filter
                .lines()
                .find(|line| line.starts_with(&format!("[{label}]")))
                .unwrap_or_else(|| panic!("missing audio line [{label}]: {filter}"))
                .to_string()
        };
        // Clip 1 has audio: hard compensation >= 15 ms fills source PTS gaps with silence at the
        // same timeline position, soft drift compensation is off, and the stream starts at 0.
        let audio = audio_band("0:a");
        assert!(
            audio.contains("asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,"),
            "{audio}"
        );
        assert!(audio.contains("first_pts=0"), "{audio}");
        assert!(
            !audio.contains("aresample=48000:async=1,aformat="),
            "audio shots must not use the old collapsing resampler: {audio}"
        );
        // Clip 2 is silent: the lavfi branch keeps its exact chain with no resample stage.
        assert_eq!(
            audio_band("2:a"),
            "[2:a]atrim=duration=3.500000,asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=168000,asetpts=PTS-STARTPTS[a1];"
        );
        // Music keeps `async=0` with no gap-compensation options.
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let mut with_music = job.clone();
        with_music.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let music_plan = build_render_plan(&with_music, Path::new("out.mp4")).unwrap();
        let music = music_plan
            .filter_script
            .lines()
            .find(|line| line.starts_with("[3:a]"))
            .expect("missing music band");
        assert!(
            music.starts_with("[3:a]atrim=duration=6.500000,asetpts=PTS-STARTPTS,aresample=48000:async=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,"),
            "{music}"
        );
        assert!(!music.contains("min_hard_comp"), "{music}");
        assert!(!music.contains("first_pts"), "{music}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vertical_plan_center_crops_and_nvenc_uses_borncompress_flags() {
        let dir = temp_dir("plan-vertical");
        let mut job = job_for(&dir, OutputKind::TikTok, MontageMode::All, GameId::Apex);
        job.encoder = Encoder::Nvenc;
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let args = args_text(&plan);
        assert!(args.contains(&"h264_nvenc".to_string()));
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-rc" && pair[1] == "vbr")
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "-multipass" && pair[1] == "fullres")
        );
        // Vertical normalisation crops to the target aspect before scaling (no huge upscale).
        assert!(
            plan.filter_script.contains(
                "crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920,setsar=1,format=yuv420p"
            ),
            "{}",
            plan.filter_script
        );
        assert!(
            !plan
                .filter_script
                .contains("force_original_aspect_ratio=increase"),
            "{}",
            plan.filter_script
        );
        let name = output_file_name("borncut", &OutputKind::TikTok);
        assert_eq!(name, "borncut - TikTok.mp4");
        assert_eq!(
            output_file_name("borncut", &OutputKind::Youtube),
            "borncut - YouTube.mp4"
        );
        assert_eq!(
            output_file_name("borncut", &OutputKind::Instagram),
            "borncut - Instagram.mp4"
        );
        assert_eq!(
            output_file_name("borncut", &OutputKind::Facebook),
            "borncut - Facebook.mp4"
        );
        assert_eq!(
            output_file_name("borncut", &OutputKind::Discord { target_mb: 19.0 }),
            "borncut - Discord.mp4"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn music_plan_mixes_levels_trims_and_fades() {
        let dir = temp_dir("plan-music");
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        job.game_level = 90;
        job.music_level = 60;
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let filter = &plan.filter_script;
        // Inputs: clip 1 (audio), clip 2 (silent), silent lavfi, then the song at index 3.
        let song_line = filter
            .lines()
            .find(|line| line.starts_with("[3:a]"))
            .unwrap_or_else(|| panic!("song band at input 3 missing: {filter}"));
        assert!(
            song_line.starts_with(
                "[3:a]atrim=duration=6.500000,asetpts=PTS-STARTPTS,aresample=48000:async=0,"
            ),
            "{song_line}"
        );
        assert_eq!(shot_frame_counts(filter), vec![180, 210]);
        assert_eq!(plan.frames, 390);
        assert!(filter.contains("volume=0.600"));
        assert!(filter.contains("afade=t=out:st=4.500:d=2.000"));
        assert!(filter.contains("[acat]volume=0.900[game]"));
        assert!(filter.contains("amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=disabled:latency=1[aout]"));
        // Compensate the limiter's 5 ms lookahead so the mixed audio stays sample-aligned with video.
        assert!(filter.contains("alimiter=limit=0.95:level=disabled:latency=1"));
        let args = args_text(&plan);
        assert_eq!(args.iter().filter(|arg| *arg == "-i").count(), 4);
        // A song shorter than the montage fades at its own end and is not looped.
        let mut short = job.clone();
        if let Some(music) = short.music.as_mut() {
            music.duration = 4.0;
        }
        let plan = build_render_plan(&short, Path::new("out.mp4")).unwrap();
        assert!(
            plan.filter_script
                .lines()
                .any(|line| line.starts_with("[3:a]atrim=duration=6.500000,")),
            "{}",
            plan.filter_script
        );
        assert!(plan.filter_script.contains("afade=t=out:st=2.000:d=2.000"));
        assert!(!plan.filter_script.contains("aloop"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trimmed_song_ends_early_with_its_fade() {
        let music = MusicRef {
            path: "song.mp3".into(),
            title: String::new(),
            duration: 200.0,
            offset: 10.0,
            end: Some(14.0),
            beat_markers: Vec::new(),
            source_url: None,
        };
        let filter = audio_mix_filter(
            Path::new("ffmpeg"),
            "0:a",
            Some(&music),
            1,
            (90, 60),
            6.5,
            false,
        );
        assert!(
            filter.contains("atrim=start=10.000000:duration=4.000000"),
            "{filter}"
        );
        assert!(filter.contains("afade=t=out:st=2.000:d=2.000"), "{filter}");
        assert!(
            filter.contains("amix=inputs=2:duration=first"),
            "game audio runs on"
        );
    }

    #[test]
    fn song_fade_is_based_on_remaining_song_after_offset() {
        // No offset: ends at the song or montage end, whichever is shorter; fade <= half.
        assert_eq!(song_fade(200.0, 6.5), Some((4.5, 2.0)));
        assert_eq!(song_fade(4.0, 6.5), Some((2.0, 2.0)));
        assert_eq!(song_fade(3.0, 6.5), Some((1.5, 1.5)));
        assert_eq!(song_fade(2.0, 6.5), Some((1.0, 1.0)));
        // Never negative and no fade for a remaining tail shorter than the 50 ms threshold.
        assert_eq!(song_fade(0.09, 6.5), None);
        assert_eq!(song_fade(0.0, 6.5), None);
        assert_eq!(song_fade(-5.0, 6.5), None);
        assert_eq!(song_fade(f64::NAN, 6.5), None);
        assert_eq!(song_fade(10.0, 0.0), None);
        assert_eq!(song_fade(10.0, -1.0), None);
        let (start, fade) = song_fade(0.1, 6.5).unwrap();
        assert_eq!((start, fade), (0.05, 0.05));
        assert!(start >= 0.0);
    }

    #[test]
    fn music_plan_with_offset_trims_from_offset_and_fades_remaining_tail() {
        let dir = temp_dir("plan-music-offset");
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 2.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        job.music_level = 60;
        let song_line = |filter: &str| {
            filter
                .lines()
                .find(|line| line.starts_with("[3:a]"))
                .unwrap_or_else(|| panic!("missing song band: {filter}"))
                .to_string()
        };
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let line = song_line(&plan.filter_script);
        assert!(
            line.starts_with("[3:a]atrim=start=2.000000:duration=6.500000,asetpts=PTS-STARTPTS,aresample=48000:async=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=0.600,"),
            "{line}"
        );
        // Remaining song 198 s > montage 6.5 s: the fade still ends with the montage.
        assert!(line.contains("afade=t=out:st=4.500:d=2.000"), "{line}");
        assert!(!line.contains("st=-"), "{line}");

        // Remaining song 4 s (6 s song, 2 s offset): the fade ends at 4 s, from 2 s.
        if let Some(music) = job.music.as_mut() {
            music.duration = 6.0;
        }
        let line = song_line(
            &build_render_plan(&job, Path::new("out.mp4"))
                .unwrap()
                .filter_script,
        );
        assert!(
            line.starts_with("[3:a]atrim=start=2.000000:duration=6.500000,"),
            "{line}"
        );
        assert!(line.contains("afade=t=out:st=2.000:d=2.000"), "{line}");

        // Remaining song 2 s (5 s song, 3 s offset): the fade is half the tail, from 1 s.
        if let Some(music) = job.music.as_mut() {
            music.duration = 5.0;
            music.offset = 3.0;
        }
        let line = song_line(
            &build_render_plan(&job, Path::new("out.mp4"))
                .unwrap()
                .filter_script,
        );
        assert!(line.contains("afade=t=out:st=1.000:d=1.000"), "{line}");

        // Remaining tail shorter than the fade threshold: trim applies, fade is omitted.
        if let Some(music) = job.music.as_mut() {
            music.duration = 4.04;
            music.offset = 4.0;
        }
        let line = song_line(
            &build_render_plan(&job, Path::new("out.mp4"))
                .unwrap()
                .filter_script,
        );
        assert!(
            line.starts_with("[3:a]atrim=start=4.000000:duration=6.500000,"),
            "{line}"
        );
        assert!(!line.contains("afade"), "{line}");

        // Offset at or past the song end contributes silence: trimmed at the song end, no fade.
        if let Some(music) = job.music.as_mut() {
            music.duration = 10.0;
            music.offset = 50.0;
        }
        let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
        let line = song_line(&plan.filter_script);
        assert!(
            line.starts_with("[3:a]atrim=start=10.000000:duration=6.500000,"),
            "{line}"
        );
        assert!(!line.contains("afade"), "{line}");

        // Negative offsets clamp to 0 and keep the original atrim form.
        if let Some(music) = job.music.as_mut() {
            music.duration = 200.0;
            music.offset = -4.0;
        }
        let line = song_line(
            &build_render_plan(&job, Path::new("out.mp4"))
                .unwrap()
                .filter_script,
        );
        assert!(
            line.starts_with("[3:a]atrim=duration=6.500000,asetpts=PTS-STARTPTS,"),
            "{line}"
        );
        assert!(line.contains("afade=t=out:st=4.500:d=2.000"), "{line}");

        // Unknown stored duration: the probe fails on these fake bytes, so the song length falls
        // back to the montage length. The raw offset is clamped to that resolved length, so the
        // filter stays bounded and the fade still has a non-negative start.
        if let Some(music) = job.music.as_mut() {
            music.duration = 0.0;
            music.offset = 3.0;
        }
        let line = song_line(
            &build_render_plan(&job, Path::new("out.mp4"))
                .unwrap()
                .filter_script,
        );
        assert!(
            line.starts_with("[3:a]atrim=start=3.000000:duration=6.500000,"),
            "{line}"
        );
        // Remaining fallback length 6.5 - 3.0 = 3.5 s -> fade min(2, 1.75) = 1.75 from 1.75 s.
        assert!(line.contains("afade=t=out:st=1.750:d=1.750"), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_rejects_bad_settings_and_missing_music() {
        let dir = temp_dir("plan-errors");
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.bitrate_mbps = 4.0;
        assert!(
            build_render_plan(&job, Path::new("o.mp4"))
                .unwrap_err()
                .contains("between 5 and 50")
        );
        job.bitrate_mbps = 50.1;
        assert!(
            build_render_plan(&job, Path::new("o.mp4"))
                .unwrap_err()
                .contains("between 5 and 50")
        );
        job.bitrate_mbps = 50.0;
        assert!(build_render_plan(&job, Path::new("o.mp4")).is_ok());
        job.music = Some(MusicRef {
            path: dir.join("missing.mp3"),
            title: String::new(),
            duration: 0.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        assert!(
            build_render_plan(&job, Path::new("o.mp4"))
                .unwrap_err()
                .contains("Song file is missing")
        );
        // Discord: 2 MB target for 6.5 s is fine; a 5000 s montage is too long.
        let discord = job_for(
            &dir,
            OutputKind::Discord { target_mb: 19.0 },
            MontageMode::All,
            GameId::Apex,
        );
        let plan = build_render_plan(&discord, Path::new("o.mp4")).unwrap();
        assert_eq!(plan.cap_bytes, Some(19_000_000));
        let expected = calculate_video_bitrate(6.5, 17.5, 128);
        assert!((plan.video_kbps - expected).abs() < 0.01);
        assert_eq!(discord.kind.audio_kbps(), 128);
        let mut tiny = discord.clone();
        tiny.kind = OutputKind::Discord { target_mb: 2.0 };
        tiny.montage.shots[0].end = 5000.0;
        tiny.montage.shots[0].duration = 5000.0;
        let error = build_render_plan(&tiny, Path::new("o.mp4")).unwrap_err();
        assert!(error.contains("Too long for 2 MB"), "{error}");
        // Missing source clip is reported before FFmpeg starts.
        std::fs::remove_file(dir.join("Apex Legends 1.mp4")).unwrap();
        let error = build_render_plan(&discord, Path::new("o.mp4")).unwrap_err();
        assert!(error.contains("Source file is missing"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discord_target_constants_match_borncompress_at_19_mb() {
        assert_eq!(discord_cap_bytes(19.0), 19_000_000);
        assert!((discord_bitrate_target_mb(19.0) - 17.5).abs() < 1e-9);
        assert!(discord_bitrate_target_mb(2.0) > 1.8 && discord_bitrate_target_mb(2.0) < 2.0);
        assert_eq!(crate::DEFAULT_BITRATE_MBPS, 12.0);
        let _ = GameGroups::default();
    }

    #[test]
    fn planned_jobs_follow_export_settings() {
        let dir = temp_dir("planned");
        let mut project = demo_project(&dir);
        project.export.montage_mode = MontageMode::PerGame;
        project.export.youtube = true;
        project.export.set_platform_enabled(Platform::TikTok, false);
        project.export.discord = true;
        project.export.discord_mb = 19.0;
        let jobs = planned_jobs(
            Path::new("ffmpeg"),
            Encoder::X264,
            &project,
            &dir.join("out"),
            None,
        );
        let names: Vec<String> = jobs
            .iter()
            .map(|job| output_file_name(&job.base_name, &job.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                "borncut - YouTube.mp4",
                "borncut - Discord.mp4",
                "borncut - YouTube.mp4",
                "borncut - Discord.mp4",
            ]
        );
        // Unmuted jobs keep the stored export levels.
        assert!(
            jobs.iter()
                .all(|job| job.game_level == 100 && job.music_level == 80)
        );

        // Mute flags only zero the effective level in the jobs built from export settings.
        project.export.game_muted = true;
        let muted_game = planned_jobs(
            Path::new("ffmpeg"),
            Encoder::X264,
            &project,
            &dir.join("out"),
            None,
        );
        assert!(
            muted_game
                .iter()
                .all(|job| job.game_level == 0 && job.music_level == 80)
        );
        assert_eq!(
            (project.export.game_level, project.export.game_muted),
            (100, true)
        );

        project.export.music_muted = true;
        let both_muted = planned_jobs(
            Path::new("ffmpeg"),
            Encoder::X264,
            &project,
            &dir.join("out"),
            None,
        );
        assert!(
            both_muted
                .iter()
                .all(|job| job.game_level == 0 && job.music_level == 0)
        );

        // A music override uses the same muted music level.
        let override_song = MusicRef {
            path: dir.join("override.mp3"),
            title: "Override".into(),
            duration: 100.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        };
        let overridden = planned_jobs(
            Path::new("ffmpeg"),
            Encoder::X264,
            &project,
            &dir.join("out"),
            Some(override_song),
        );
        assert!(
            overridden
                .iter()
                .all(|job| job.music_level == 0 && job.music.is_some())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn muted_levels_render_zero_volume_with_the_same_mix_graph() {
        let dir = temp_dir("plan-muted");
        let song_path = dir.join("song.mp3");
        std::fs::write(&song_path, b"song").unwrap();
        let mut project = demo_project(&dir);
        project.music = Some(MusicRef {
            path: song_path,
            title: "Song".into(),
            duration: 200.0,
            offset: 2.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        project.export.montage_mode = MontageMode::All;
        project.export.youtube = true;
        project.export.set_platform_enabled(Platform::TikTok, false);
        project.export.discord = false;
        project.export.game_level = 90;
        project.export.music_level = 60;
        let plan_for = |project: &Project| {
            let jobs = planned_jobs(
                Path::new("ffmpeg"),
                Encoder::X264,
                project,
                &dir.join("out"),
                None,
            );
            assert_eq!(jobs.len(), 1);
            build_render_plan(&jobs[0], Path::new("out.mp4")).unwrap()
        };
        let song_line = |filter: &str| -> String {
            filter
                .lines()
                .find(|line| line.starts_with("[3:a]"))
                .unwrap_or_else(|| panic!("missing song band: {filter}"))
                .to_string()
        };

        // Unmuted: stored levels appear in the graph, song faded and mixed.
        let unmuted = plan_for(&project);
        let song = song_line(&unmuted.filter_script);
        assert!(
            song.starts_with("[3:a]atrim=start=2.000000:duration=6.500000,"),
            "{song}"
        );
        assert!(
            song.contains("volume=0.600,afade=t=out:st=4.500:d=2.000[mus];"),
            "{song}"
        );
        assert!(
            unmuted
                .filter_script
                .contains("[acat]volume=0.900[game];\n[game][mus]amix=")
        );

        // Muted game: game volume 0, song untouched and still mixed/faded.
        project.export.game_muted = true;
        let game_muted = plan_for(&project);
        let song = song_line(&game_muted.filter_script);
        assert!(
            game_muted
                .filter_script
                .contains("[acat]volume=0.000[game];\n[game][mus]amix=")
        );
        assert!(
            song.contains("volume=0.600,afade=t=out:st=4.500:d=2.000[mus];"),
            "{song}"
        );
        assert!(game_muted
            .filter_script
            .contains("amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=disabled:latency=1[aout];"));

        // Muted music: song volume 0 with trim/fade/mix intact, game level untouched.
        project.export.game_muted = false;
        project.export.music_muted = true;
        let music_muted = plan_for(&project);
        let song = song_line(&music_muted.filter_script);
        assert!(
            song.starts_with("[3:a]atrim=start=2.000000:duration=6.500000,"),
            "{song}"
        );
        assert!(
            song.contains("volume=0.000,afade=t=out:st=4.500:d=2.000[mus];"),
            "{song}"
        );
        assert!(
            music_muted
                .filter_script
                .contains("[acat]volume=0.900[game];\n[game][mus]amix=")
        );

        // Both muted: graph keeps both inputs, both volumes are zero.
        project.export.game_muted = true;
        let both = plan_for(&project);
        let song = song_line(&both.filter_script);
        assert!(
            both.filter_script
                .contains("[acat]volume=0.000[game];\n[game][mus]amix=")
        );
        assert!(
            song.contains("volume=0.000,afade=t=out:st=4.500:d=2.000[mus];"),
            "{song}"
        );

        // No song: muted game yields the same single-input graph with volume 0.
        let mut silent_project = project.clone();
        silent_project.music = None;
        silent_project.export.game_muted = true;
        let no_song = plan_for(&silent_project);
        assert_eq!(
            no_song
                .filter_script
                .lines()
                .filter(|line| line.contains("[aout]"))
                .count(),
            1
        );
        assert!(
            no_song.filter_script.contains("[acat]volume=0.000[aout];"),
            "{}",
            no_song.filter_script
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_skips_disabled_missing_and_keeps_detected_trim_extensions() {
        let dir = temp_dir("resolve");
        let mut project = demo_project(&dir);
        project.shots[0].set_range(0.0, 12.0, 30.0);
        let shots = resolved_included(&project);
        assert_eq!(shots.len(), 2);
        assert_eq!((shots[0].start, shots[0].end), (0.0, 12.0));
        assert_eq!(shots[0].clip_name(), "Knocked down - Apex Legends");
        assert!(!shots[1].has_audio);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_file_conversion_used_by_tests() {
        let file = MediaFile {
            id: "f1".into(),
            path: PathBuf::from("x"),
            name: "x".into(),
            duration: 1.0,
            size: 1,
            width: 1,
            height: 1,
            fps: 60.0,
            has_audio: false,
            game: GameId::Unknown,
            game_source: crate::GameSource::None,
            analyzed_by: None,
        };
        let _ = file;
    }

    fn can_spawn(program: &std::ffi::OsStr) -> bool {
        std::process::Command::new(program)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    /// Finds a real FFmpeg for media tests: `BORNCUT_TEST_FFMPEG` when set, else `ffmpeg` on PATH.
    fn find_real_ffmpeg() -> Option<PathBuf> {
        if let Some(configured) = std::env::var_os("BORNCUT_TEST_FFMPEG")
            && !configured.is_empty()
        {
            return can_spawn(&configured).then(|| PathBuf::from(configured));
        }
        ["ffmpeg", "ffmpeg.exe"]
            .into_iter()
            .find(|candidate| can_spawn(std::ffi::OsStr::new(candidate)))
            .map(PathBuf::from)
    }

    /// Finds ffprobe beside the chosen FFmpeg or on PATH (optional in media tests).
    fn find_real_ffprobe(ffmpeg: &Path) -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = ffmpeg.parent()
            && !dir.as_os_str().is_empty()
        {
            candidates.push(dir.join("ffprobe.exe"));
            candidates.push(dir.join("ffprobe"));
        }
        candidates.push(PathBuf::from("ffprobe"));
        candidates.push(PathBuf::from("ffprobe.exe"));
        candidates
            .into_iter()
            .find(|candidate| can_spawn(candidate.as_os_str()))
    }

    /// Synthetic MKV fixture with a +45 ms audio packet PTS gap inside a cut (DVR captures such as
    /// ShadowPlay can have such gaps):
    ///  - continuous 60 fps testsrc2 video (2.6 s) with a white flash at source t=1.40-1.41 s;
    ///  - continuous 48 kHz stereo PCM audio (0.15 440 Hz tone + 0.8 2 kHz beep at raw sample
    ///    time 1.00-1.06 s) whose packet PTS jumps +2160 samples (+45 ms) from the packet at
    ///    sample 24576 (source t=0.512 s). Matroska keeps per-packet timestamps, so the demuxed
    ///    audio really has a 45 ms PTS gap against the sample clock.
    fn make_synthetic_audio_gap_source(ffmpeg: &Path, dir: &Path) -> PathBuf {
        let src = dir.join("gap_src.mkv");
        let output = std::process::Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=60:duration=2.6",
                "-f",
                "lavfi",
                "-i",
                "aevalsrc=exprs='0.15*sin(2*PI*440*t)+if(between(t,1.00,1.06),0.8*sin(2*PI*2000*t),0)':s=48000:d=2.6:c=stereo",
                "-filter_complex",
                "[0:v]drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='between(t,1.40,1.41)',format=yuv420p[v];[1:a]aformat=sample_fmts=fltp:channel_layouts=stereo,aresample=48000,asetnsamples=n=1024:p=1,asetpts=PTS+'if(gte(N,24576),2160,0)'[a]",
                "-map",
                "[v]",
                "-map",
                "[a]",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "18",
                "-c:a",
                "pcm_s16le",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-f",
                "matroska",
            ])
            .arg(&src)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            output.status.success(),
            "synthetic audio-gap source generation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(src.is_file(), "synthetic audio-gap source was not created");
        src
    }

    /// Regression test for source audio packet PTS gaps (e.g. ShadowPlay DVR captures): the gap
    /// must be filled with silence at the same timeline position, not collapsed, so audio after
    /// the gap stays aligned with video. Uses real FFmpeg and skips cleanly when it is unavailable.
    #[test]
    fn audio_pts_gap_is_filled_and_keeps_av_sync() {
        let Some(ffmpeg) = find_real_ffmpeg() else {
            eprintln!(
                "SKIP audio_pts_gap_is_filled_and_keeps_av_sync: no real ffmpeg found (set BORNCUT_TEST_FFMPEG or put ffmpeg on PATH)"
            );
            return;
        };
        let ffprobe = find_real_ffprobe(&ffmpeg);
        let dir = temp_dir("audio-gap");
        let src = make_synthetic_audio_gap_source(&ffmpeg, &dir);

        // The fixture must really carry a >15 ms audio packet PTS gap so the test cannot pass
        // vacuously. Skipped when ffprobe is unavailable.
        if let Some(ffprobe) = &ffprobe {
            let output = std::process::Command::new(ffprobe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "packet=pts_time",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&src)
                .stdin(Stdio::null())
                .output()
                .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffprobe.display()));
            assert!(
                output.status.success(),
                "ffprobe fixture failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let pts: Vec<f64> = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.split(',').next()?.trim().parse::<f64>().ok())
                .collect();
            assert!(pts.len() > 20, "fixture audio packets: {}", pts.len());
            let max_delta = pts
                .windows(2)
                .map(|pair| pair[1] - pair[0])
                .fold(0.0_f64, f64::max);
            assert!(
                max_delta >= 0.06,
                "fixture must have a >15 ms PTS gap (max packet delta {max_delta:.3}s)"
            );
        }

        // One 96-frame shot (1.6 s) at source 0.30..1.90 s: frame range 18..114, N = 96.
        assert_eq!(shot_frame_range(0.30, 1.90), (18, 96));
        let montage = Montage {
            key: "borncut".into(),
            title: "BornCut montage".into(),
            shots: vec![ResolvedShot {
                audio: Default::default(),
                shot_id: "s1".into(),
                file_id: "f1".into(),
                path: src,
                start: 0.30,
                end: 1.90,
                duration: 1.60,
                has_audio: true,
                game: GameId::Apex,
                kind: ShotKind::KnockedDown,
                reason: "test".into(),
                name: "gap_src.mkv".into(),
                source_duration: 2.6,
                source_fps: 60.0,
                width: 320,
                height: 180,
                manual: false,
                rotated: false,
            }],
        };
        let job = RenderJob {
            ffmpeg: ffmpeg.clone(),
            encoder: Encoder::X264,
            montage,
            kind: OutputKind::Youtube,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: dir.join("out"),
            music: None,
            game_level: 100,
            music_level: 80,
        };
        let out_mp4 = match render_output(&job, &CancelFlag::new(), |_| {}) {
            RenderOutcome::Done { output, .. } => output,
            other => panic!("audio-gap render failed: {other:?}"),
        };

        // Video: exactly 96 frames, white flash unchanged at output frame 66
        // (source 1.40 s - 0.30 s = 1.10 s).
        if let Some(ffprobe) = &ffprobe {
            let output = std::process::Command::new(ffprobe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-count_frames",
                    "-show_entries",
                    "stream=nb_frames,nb_read_frames",
                    "-of",
                    "default=noprint_wrappers=1",
                ])
                .arg(&out_mp4)
                .stdin(Stdio::null())
                .output()
                .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffprobe.display()));
            assert!(
                output.status.success(),
                "ffprobe output failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let fields: std::collections::BTreeMap<String, String> =
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
                    .collect();
            assert_eq!(
                fields.get("nb_frames").map(String::as_str),
                Some("96"),
                "ffprobe output: {fields:?}"
            );
            assert_eq!(
                fields.get("nb_read_frames").map(String::as_str),
                Some("96"),
                "ffprobe output: {fields:?}"
            );
        }
        // Decode video to 160x90 gray frames and find the single white flash frame.
        let gray_width = 160usize;
        let gray_height = 90usize;
        let video = std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(&out_mp4)
            .args([
                "-an",
                "-vf",
                "scale=160:90:flags=area,format=gray",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            video.status.success(),
            "video decode failed: {}",
            String::from_utf8_lossy(&video.stderr)
        );
        let frame_bytes = gray_width * gray_height;
        assert_eq!(
            video.stdout.len() % frame_bytes,
            0,
            "decoded video bytes {} not a whole number of frames",
            video.stdout.len()
        );
        let frame_count = video.stdout.len() / frame_bytes;
        assert_eq!(frame_count, 96, "decoded video frames");
        let flash_frames: Vec<usize> = video
            .stdout
            .chunks_exact(frame_bytes)
            .enumerate()
            .filter(|(_, frame)| {
                let mean = frame.iter().map(|&v| f64::from(v)).sum::<f64>() / frame.len() as f64;
                mean > 200.0
            })
            .map(|(index, _)| index)
            .collect();
        assert_eq!(flash_frames, vec![66], "flash frame mapping changed");

        // Decode output audio as mono 48 kHz s16le.
        let audio = std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(&out_mp4)
            .args(["-vn", "-f", "s16le", "-ac", "1", "-ar", "48000", "pipe:1"])
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            audio.status.success(),
            "audio decode failed: {}",
            String::from_utf8_lossy(&audio.stderr)
        );
        assert_eq!(audio.stdout.len() % 2, 0, "odd s16le byte count");
        let samples: Vec<f32> = audio
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| f32::from(i16::from_le_bytes(*bytes)) / 32768.0)
            .collect();
        assert!(
            samples.len().abs_diff(76_800) <= 96,
            "decoded audio samples {}, expected ~76800 (1.6 s)",
            samples.len()
        );

        // The filled PTS gap sits at (0.512 s - 0.30 s) = 0.212 s -> sample 10176, ~45 ms
        // (2160 samples) of silence. It must be the longest near-zero run, not tail padding.
        let threshold = 0.01_f32;
        let mut best_start = 0usize;
        let mut best_len = 0usize;
        let mut run_start = 0usize;
        let mut in_run = false;
        for (index, &sample) in samples.iter().enumerate() {
            if sample.abs() < threshold {
                if !in_run {
                    in_run = true;
                    run_start = index;
                }
            } else if in_run {
                let len = index - run_start;
                if len > best_len {
                    best_len = len;
                    best_start = run_start;
                }
                in_run = false;
            }
        }
        if in_run {
            let len = samples.len() - run_start;
            if len > best_len {
                best_len = len;
                best_start = run_start;
            }
        }
        assert!(
            best_len >= 1900,
            "expected a ~45 ms silence gap, longest near-zero run is {best_len} samples at {best_start}"
        );
        assert!(
            best_start.abs_diff(10_176) <= 96,
            "gap start {best_start}, expected ~10176 (+/-2 ms)"
        );
        assert!(
            (best_len as f64 - 2160.0).abs() <= 96.0,
            "gap length {best_len} samples, expected ~2160 (45 ms)"
        );

        // The post-gap beep (raw 1.00 s + 45 ms PTS shift - 0.30 s cut start = 0.745 s) must not
        // be shifted earlier: a collapsed gap places it at ~0.700 s.
        let beep_index = samples
            .iter()
            .position(|&sample| sample.abs() > 0.30)
            .expect("beep not found in rendered audio");
        let beep_time = beep_index as f64 / 48_000.0;
        assert!(
            (beep_time - 0.745).abs() <= 0.02,
            "post-gap beep at {beep_time:.4}s, expected ~0.745s (collapsed output gives ~0.700s)"
        );
        eprintln!(
            "audio gap filled: start sample {best_start}, length {best_len}, beep at {beep_time:.4}s, decoded samples {}, frames {frame_count}",
            samples.len()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Synthetic 13 s 60 fps source for the many-cut audio regression: 320x180 testsrc2 video and
    /// a 48 kHz stereo PCM multi-tone (440/997/2380/3920 Hz under 1.7 Hz AM, aperiodic enough for
    /// unambiguous cross-correlation) whose 1024-sample packets carry PTS P[0] = 0 and
    /// P[n] = n*1024 + 510 for n >= 1: packet 1 starts 510 samples (10.625 ms, < 15 ms) after
    /// packet 0 ends and every later packet stays 510 samples ahead of its raw sample index.
    /// NUT keeps the 1/48000 stream time base; Matroska's 1 ms timecodes would round 1534 samples
    /// (31.958 ms) to 32 ms and lose the exact gap.
    fn make_synthetic_sub15ms_audio_gap_source(ffmpeg: &Path, dir: &Path) -> PathBuf {
        let src = dir.join("sub15_gap_src.nut");
        let audio = "aevalsrc=exprs='0.25*(0.6+0.4*sin(2*PI*1.7*t))*(sin(2*PI*440*t)+0.8*sin(2*PI*997*t)+0.6*sin(2*PI*2380*t)+0.5*sin(2*PI*3920*t))':s=48000:d=13:c=stereo";
        let graph = "[1:a]aformat=sample_fmts=fltp:channel_layouts=stereo,aresample=48000,asetnsamples=n=1024:p=1,asetpts=PTS+'if(gte(N,1),510,0)'[a]";
        let output = std::process::Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=60:duration=13",
                "-f",
                "lavfi",
                "-i",
                audio,
                "-filter_complex",
                graph,
                "-map",
                "0:v",
                "-map",
                "[a]",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "18",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "pcm_s16le",
                "-ar",
                "48000",
                "-ac",
                "2",
                "-f",
                "nut",
            ])
            .arg(&src)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            output.status.success(),
            "synthetic sub-15 ms audio-gap source generation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            src.is_file(),
            "synthetic sub-15 ms audio-gap source was not created"
        );
        src
    }

    /// First audio stream time base and packet PTS values (in that time base), read with ffprobe.
    fn probe_test_audio_packet_pts(ffprobe: &Path, path: &Path) -> (String, Vec<i64>) {
        let run = |entries: &str| -> String {
            let output = std::process::Command::new(ffprobe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    entries,
                    "-of",
                    "csv=p=0",
                ])
                .arg(path)
                .stdin(Stdio::null())
                .output()
                .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffprobe.display()));
            assert!(
                output.status.success(),
                "ffprobe {entries} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let time_base = run("stream=time_base").trim().to_string();
        let pts = run("packet=pts")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| {
                line.parse::<i64>()
                    .unwrap_or_else(|_| panic!("non-integer audio packet PTS: {line}"))
            })
            .collect();
        (time_base, pts)
    }

    /// Decodes a file's audio to mono 48 kHz s16le, returning samples normalised to [-1, 1).
    fn decode_test_audio_mono_48k(ffmpeg: &Path, path: &Path) -> Vec<f32> {
        let output = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args(["-vn", "-ac", "1", "-ar", "48000", "-f", "s16le", "pipe:1"])
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            output.status.success(),
            "PCM decode of {} failed: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.stdout.len() % 2,
            0,
            "odd s16le byte count from {}",
            path.display()
        );
        output
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| f32::from(i16::from_le_bytes(*bytes)) / 32768.0)
            .collect()
    }

    /// Finds the lag in `-max_lag..=max_lag` that best aligns `window` with `reference` around
    /// `center` using normalised cross-correlation. Returns `(lag, score)`.
    fn best_correlation_lag(
        window: &[f32],
        reference: &[f32],
        center: usize,
        max_lag: isize,
    ) -> (isize, f32) {
        let window_energy: f32 = window.iter().map(|&sample| sample * sample).sum();
        assert!(
            window_energy > 1e-4,
            "audio window is silent (energy {window_energy})"
        );
        let window_norm = window_energy.sqrt();
        let mut best_lag = 0isize;
        let mut best_score = f32::NEG_INFINITY;
        for lag in -max_lag..=max_lag {
            let Some(start) = center.checked_add_signed(lag) else {
                continue;
            };
            if start + window.len() > reference.len() {
                continue;
            }
            let candidate = &reference[start..start + window.len()];
            let mut dot = 0.0f32;
            let mut energy = 0.0f32;
            for (a, b) in window.iter().zip(candidate) {
                dot += a * b;
                energy += b * b;
            }
            let score = dot / (window_norm * energy.sqrt());
            if score > best_score {
                best_score = score;
                best_lag = lag;
            }
        }
        (best_lag, best_score)
    }

    /// Verifies a rendered montage's decoded audio against the raw source PCM for many short
    /// cuts: cut i is 24 frames starting at source frame 60 + 27*i. Because source packets n >= 1
    /// play 510 samples after their raw sample index, source PTS T = start_frame/60 corresponds
    /// to raw source sample r0 = start_frame*800 - 510. Returns per-cut max |lag|.
    fn verify_many_cut_montage_audio(
        label: &str,
        ffmpeg: &Path,
        output: &Path,
        source_pcm: &[f32],
        cut_count: usize,
        chunk_cuts: usize,
    ) -> Vec<isize> {
        const START_FRAME: i64 = 60;
        const FRAMES_PER_CUT: i64 = 24;
        const STRIDE_FRAMES: i64 = 27;
        const SAMPLES_PER_FRAME: i64 = 800;
        const INITIAL_GAP_SAMPLES: i64 = 510;
        const WINDOW: usize = 2400;
        const MAX_LAG: isize = 480;
        const WINDOW_OFFSETS: [usize; 2] = [2400, 14_400];
        let samples_per_cut = (FRAMES_PER_CUT * SAMPLES_PER_FRAME) as usize;
        let expected_samples = cut_count * samples_per_cut;
        let decoded = decode_test_audio_mono_48k(ffmpeg, output);
        assert!(
            decoded.len() >= expected_samples.saturating_sub(96)
                && decoded.len() <= expected_samples + 1023,
            "{label}: decoded {} audio samples, expected {expected_samples} (-96..+1023 AAC tail padding)",
            decoded.len()
        );
        let mut per_cut_lags = Vec::with_capacity(cut_count);
        let mut per_cut_details: Vec<Vec<(usize, isize, f32)>> = Vec::with_capacity(cut_count);
        for cut in 0..cut_count {
            let start_frame = START_FRAME + STRIDE_FRAMES * cut as i64;
            let source_start = (start_frame * SAMPLES_PER_FRAME - INITIAL_GAP_SAMPLES) as usize;
            let montage_start = cut * samples_per_cut;
            let mut max_abs_lag = 0isize;
            let mut details = Vec::with_capacity(WINDOW_OFFSETS.len());
            for offset in WINDOW_OFFSETS {
                let window = &decoded[montage_start + offset..montage_start + offset + WINDOW];
                let (lag, score) =
                    best_correlation_lag(window, source_pcm, source_start + offset, MAX_LAG);
                assert!(
                    lag.abs() <= 4,
                    "{label} cut {} (source frame {start_frame}, window +{offset} samples): best lag {lag} samples, expected 0 (+/-4); score {score:.4}",
                    cut + 1
                );
                assert!(
                    score >= 0.9,
                    "{label} cut {} (source frame {start_frame}, window +{offset} samples): peak correlation {score:.4} at lag {lag} too low",
                    cut + 1
                );
                max_abs_lag = max_abs_lag.max(lag.abs());
                details.push((offset, lag, score));
            }
            per_cut_lags.push(max_abs_lag);
            per_cut_details.push(details);
        }
        let worst_lag = per_cut_lags.iter().copied().max().unwrap_or(0);
        let lowest_score = per_cut_details
            .iter()
            .flatten()
            .map(|entry| entry.2)
            .fold(f32::INFINITY, f32::min);
        eprintln!(
            "{label}: {cut_count} cuts, decoded {} samples (expected {expected_samples}), worst |lag| {worst_lag} samples, lowest peak correlation {lowest_score:.4}",
            decoded.len()
        );
        eprintln!("{label}: per-cut max |lag| (samples): {per_cut_lags:?}");
        let describe = |cut: usize| -> String {
            per_cut_details[cut]
                .iter()
                .map(|(offset, lag, score)| format!("+{offset}: lag {lag} (r={score:.4})"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if chunk_cuts > 0 && chunk_cuts < cut_count {
            let mut boundary = chunk_cuts;
            while boundary < cut_count {
                eprintln!(
                    "{label}: chunk boundary cut {boundary}|{}: cut {boundary} [{}] | cut {} [{}]",
                    boundary + 1,
                    describe(boundary - 1),
                    boundary + 1,
                    describe(boundary)
                );
                boundary += chunk_cuts;
            }
        }
        per_cut_lags
    }

    /// Real-FFmpeg regression for many short cuts with an initial sub-15 ms source audio PTS gap
    /// (real DVR MP4s carry such AAC packet jitter). The per-shot chain must anchor each cut at
    /// source PTS T = start_frame/60, which in the raw source PCM (decoded without inserting the
    /// 510-sample gap) is raw sample r0 = start_frame*800 - 510, and must output frames*800
    /// samples per cut at 48 kHz in both the single-pass (<= RENDER_CHUNK_CUTS cuts with the
    /// chunk size set to RENDER_CHUNK_CUTS) and chunked paths, with no drift or accumulation
    /// across the 6|7, 12|13, 18|19 and 24|25 chunk joins. A full-source reference decode that
    /// fills the initial < 15 ms gap instead would make correct audio look ~10.6 ms late on every
    /// cut after the first packet.
    #[test]
    fn many_cut_montage_audio_starts_and_lengths_are_exact_single_pass_and_chunked() {
        let Some(ffmpeg) = find_real_ffmpeg() else {
            eprintln!(
                "SKIP many_cut_montage_audio_starts_and_lengths_are_exact_single_pass_and_chunked: no real ffmpeg found (set BORNCUT_TEST_FFMPEG or put ffmpeg on PATH)"
            );
            return;
        };
        let ffprobe = find_real_ffprobe(&ffmpeg);
        let started = std::time::Instant::now();
        let dir = temp_dir("many-cut-audio");
        let src = make_synthetic_sub15ms_audio_gap_source(&ffmpeg, &dir);

        // The fixture must really carry the exact initial PTS gap: P[0] = 0, P[1] = 1534
        // (1024 + 510 samples = 31.958 ms), then 1024-sample deltas. Without ffprobe the
        // correlation alignment below still fails if the gap is lost.
        if let Some(ffprobe) = &ffprobe {
            let (time_base, pts) = probe_test_audio_packet_pts(ffprobe, &src);
            assert_eq!(time_base, "1/48000", "fixture audio stream time base");
            assert!(pts.len() > 600, "fixture audio packets: {}", pts.len());
            assert_eq!(pts[0], 0, "first audio packet PTS: {pts:?}");
            assert_eq!(
                pts[1], 1534,
                "second audio packet PTS (1024 + 510 gap): {pts:?}"
            );
            for (index, pair) in pts[1..].windows(2).enumerate() {
                assert_eq!(
                    pair[1] - pair[0],
                    1024,
                    "audio packet PTS delta after packet {}: {} -> {}",
                    index + 1,
                    pair[0],
                    pair[1]
                );
            }
            eprintln!(
                "many-cut fixture: {} audio packets, P0={} P1={} (first delta {} samples = {:.6} s), then 1024-sample deltas",
                pts.len(),
                pts[0],
                pts[1],
                pts[1] - pts[0],
                (pts[1] - pts[0]) as f64 / 48_000.0
            );
        }

        // 25 cuts of 24 frames (0.4 s = 19,200 samples) starting at frame 60 + 27*i
        // (1.0 s + 0.45*i s; last cut 11.8..12.2 s inside the 13 s source).
        let mut shots = Vec::new();
        for index in 0..25usize {
            let start_frame = 60 + 27 * index as i64;
            let frames = 24i64;
            let start = start_frame as f64 / 60.0;
            let end = (start_frame + frames) as f64 / 60.0;
            assert_eq!(shot_frame_range(start, end), (start_frame, frames));
            shots.push(ResolvedShot {
                audio: Default::default(),
                shot_id: format!("s{index}"),
                file_id: format!("f{index}"),
                path: src.clone(),
                start,
                end,
                duration: end - start,
                has_audio: true,
                game: GameId::Apex,
                kind: ShotKind::KnockedDown,
                reason: "test".into(),
                name: "sub15_gap_src.nut".into(),
                source_duration: 13.0,
                source_fps: 60.0,
                width: 320,
                height: 180,
                manual: false,
                rotated: false,
            });
        }
        let source_pcm = decode_test_audio_mono_48k(&ffmpeg, &src);
        assert!(
            source_pcm.len() > 600_000,
            "raw source PCM has only {} samples",
            source_pcm.len()
        );

        let single_montage = Montage {
            key: "borncut".into(),
            title: "BornCut montage".into(),
            shots: shots[..RENDER_CHUNK_CUTS].to_vec(),
        };
        let chunked_montage = Montage {
            key: "borncut".into(),
            title: "BornCut montage".into(),
            shots: shots.clone(),
        };
        assert_eq!(RENDER_CHUNK_CUTS, 6);
        assert_eq!(single_montage.shots.len(), RENDER_CHUNK_CUTS);
        assert!(
            single_montage.shots.len() <= RENDER_CHUNK_CUTS,
            "6 cuts must use the single-pass path when the tuning chunk size is RENDER_CHUNK_CUTS"
        );
        assert!(chunked_montage.shots.len() > RENDER_CHUNK_CUTS);
        assert_eq!(
            chunk_ranges(chunked_montage.shots.len(), RENDER_CHUNK_CUTS),
            vec![(0, 6), (6, 12), (12, 18), (18, 24), (24, 25)]
        );
        assert_eq!(montage_frames(&single_montage), 6 * 24);
        assert_eq!(montage_frames(&chunked_montage), 25 * 24);

        let single_job = RenderJob {
            ffmpeg: ffmpeg.clone(),
            encoder: Encoder::X264,
            montage: single_montage,
            kind: OutputKind::Youtube,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: dir.join("out-single"),
            music: None,
            game_level: 100,
            music_level: 80,
        };
        let chunked_job = RenderJob {
            ffmpeg: ffmpeg.clone(),
            encoder: Encoder::X264,
            montage: chunked_montage,
            kind: OutputKind::Youtube,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: dir.join("out-chunked"),
            music: None,
            game_level: 100,
            music_level: 80,
        };
        // The 6-cut job's plan is one graph with all 6 cuts concatenated (single-pass plan).
        let single_plan = build_render_plan(&single_job, &dir.join("single-plan.mp4")).unwrap();
        assert_eq!(single_plan.frames, 6 * 24);
        assert!(
            single_plan
                .filter_script
                .contains("concat=n=6:v=1:a=1[vcat][acat];"),
            "{}",
            single_plan.filter_script
        );

        // Render with explicit software tuning whose chunk size is RENDER_CHUNK_CUTS (6), so the
        // 6-cut job takes the single-pass path and the 25-cut job chunks at 6-cut boundaries
        // regardless of whether the host FFmpeg has CUDA decode. Production x264 tunings use
        // smaller chunks (2 software / 3 CUDA; vertical 2); both paths are exercised here.
        let render_tuning = |encoder: Encoder| RenderTuning {
            chunk_cuts: RENDER_CHUNK_CUTS,
            ..RenderTuning::for_encoder(encoder, DecodeMode::Software, false)
        };
        let mut no_progress = |_: RenderProgress| {};
        let mut single_sink = ProgressSink {
            callback: &mut no_progress,
            last_percent: 0.0,
            attempt: 0,
            encoder: single_job.encoder,
            frames: 0,
            chunks: 1,
        };
        let single_output = match render_output_with_tuning(
            &single_job,
            &CancelFlag::new(),
            &mut single_sink,
            &render_tuning,
        ) {
            RenderOutcome::Done { output, .. } => output,
            other => panic!("6-cut single-pass render failed: {other:?}"),
        };
        let single_elapsed = started.elapsed();
        let mut no_chunk_progress = |_: RenderProgress| {};
        let mut chunked_sink = ProgressSink {
            callback: &mut no_chunk_progress,
            last_percent: 0.0,
            attempt: 0,
            encoder: chunked_job.encoder,
            frames: 0,
            chunks: 1,
        };
        let chunked_output = match render_output_with_tuning(
            &chunked_job,
            &CancelFlag::new(),
            &mut chunked_sink,
            &render_tuning,
        ) {
            RenderOutcome::Done { output, .. } => output,
            other => panic!("25-cut chunked render failed: {other:?}"),
        };
        let chunked_elapsed = started.elapsed();
        assert_ne!(single_job.out_dir, chunked_job.out_dir);
        assert_eq!(
            single_output,
            single_job.out_dir.join("borncut - YouTube.mp4")
        );
        assert_eq!(
            chunked_output,
            chunked_job.out_dir.join("borncut - YouTube.mp4")
        );
        assert!(single_output.is_file() && chunked_output.is_file());

        let single_lags = verify_many_cut_montage_audio(
            "single-pass 6 cuts",
            &ffmpeg,
            &single_output,
            &source_pcm,
            6,
            RENDER_CHUNK_CUTS,
        );
        let chunked_lags = verify_many_cut_montage_audio(
            "chunked 25 cuts",
            &ffmpeg,
            &chunked_output,
            &source_pcm,
            25,
            RENDER_CHUNK_CUTS,
        );
        assert_eq!(single_lags.len(), 6);
        assert_eq!(chunked_lags.len(), 25);
        eprintln!(
            "many-cut audio regression: single-pass render done at {:.2}s, chunked render at {:.2}s, total {:.2}s",
            single_elapsed.as_secs_f64(),
            chunked_elapsed.as_secs_f64(),
            started.elapsed().as_secs_f64()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn long_job(dir: &Path, count: usize) -> RenderJob {
        let mut job = job_for(dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        let base = job.montage.shots.clone();
        job.montage.shots = (0..count)
            .map(|index| base[index % base.len()].clone())
            .collect();
        job
    }

    fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2)
            .any(|pair| pair[0] == flag && pair[1] == value)
    }

    #[test]
    fn chunk_ranges_batch_large_montages_in_six_cut_chunks() {
        assert_eq!(RENDER_CHUNK_CUTS, 6);
        assert_eq!(
            chunk_ranges(25, RENDER_CHUNK_CUTS),
            vec![(0, 6), (6, 12), (12, 18), (18, 24), (24, 25)]
        );
        assert_eq!(chunk_ranges(6, RENDER_CHUNK_CUTS), vec![(0, 6)]);
        assert_eq!(chunk_ranges(7, RENDER_CHUNK_CUTS), vec![(0, 6), (6, 7)]);
        assert_eq!(chunk_ranges(1, RENDER_CHUNK_CUTS), vec![(0, 1)]);
        assert!(chunk_ranges(0, RENDER_CHUNK_CUTS).is_empty());
        assert_eq!(chunk_ranges(3, 0), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn render_tuning_matches_measured_chunk_and_thread_budgets() {
        assert_eq!(RENDER_CHUNK_CUTS, 6);

        let nvenc_cuda = RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Cuda, false);
        assert_eq!(nvenc_cuda.decode, DecodeMode::Cuda);
        assert_eq!(nvenc_cuda.decode_threads, CUDA_DECODE_THREADS);
        assert_eq!(nvenc_cuda.decode_threads, 4);
        assert_eq!(nvenc_cuda.chunk_cuts, 6);
        assert_eq!(nvenc_cuda.x264_output_threads, None);

        let nvenc_cuda_vertical = RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Cuda, true);
        assert_eq!(nvenc_cuda_vertical.decode, DecodeMode::Cuda);
        assert_eq!(nvenc_cuda_vertical.decode_threads, 4);
        assert_eq!(nvenc_cuda_vertical.chunk_cuts, 4);
        assert_eq!(nvenc_cuda_vertical.x264_output_threads, None);
        assert_ne!(
            nvenc_cuda_vertical.chunk_cuts, nvenc_cuda.chunk_cuts,
            "vertical NVENC+CUDA uses 4-cut chunks instead of 6"
        );

        let nvenc_software = RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Software, false);
        assert_eq!(nvenc_software.decode, DecodeMode::Software);
        assert_eq!(nvenc_software.decode_threads, SOFTWARE_DECODE_THREADS);
        assert_eq!(nvenc_software.decode_threads, 8);
        assert_eq!(nvenc_software.chunk_cuts, 4);
        assert_eq!(nvenc_software.x264_output_threads, None);

        let nvenc_software_vertical =
            RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Software, true);
        assert_eq!(nvenc_software_vertical.decode_threads, 8);
        assert_eq!(nvenc_software_vertical.chunk_cuts, 3);
        assert_eq!(nvenc_software_vertical.x264_output_threads, None);

        let cpus = available_parallelism();
        let x264_cuda = RenderTuning::for_encoder(Encoder::X264, DecodeMode::Cuda, false);
        assert_eq!(x264_cuda.decode, DecodeMode::Cuda);
        assert_eq!(x264_cuda.decode_threads, 4);
        assert_eq!(x264_cuda.chunk_cuts, X264_CUDA_CHUNK_CUTS);
        assert_eq!(x264_cuda.chunk_cuts, 3);
        assert_eq!(
            x264_cuda.x264_output_threads,
            Some(X264_CUDA_MAX_OUTPUT_THREADS.min(cpus).max(1))
        );

        let x264_cuda_vertical = RenderTuning::for_encoder(Encoder::X264, DecodeMode::Cuda, true);
        assert_eq!(x264_cuda_vertical.decode_threads, 4);
        assert_eq!(x264_cuda_vertical.chunk_cuts, 2);
        assert_eq!(
            x264_cuda_vertical.x264_output_threads,
            Some(X264_CUDA_MAX_OUTPUT_THREADS.min(cpus).max(1))
        );

        let x264_software = RenderTuning::for_encoder(Encoder::X264, DecodeMode::Software, false);
        assert_eq!(x264_software.decode, DecodeMode::Software);
        assert_eq!(x264_software.decode_threads, X264_SOFTWARE_DECODE_THREADS);
        assert_eq!(x264_software.decode_threads, 4);
        assert_eq!(x264_software.chunk_cuts, X264_SOFTWARE_CHUNK_CUTS);
        assert_eq!(x264_software.chunk_cuts, 2);
        assert_eq!(
            x264_software.x264_output_threads,
            Some(X264_SOFTWARE_MAX_OUTPUT_THREADS.min(cpus).max(1))
        );

        let x264_software_vertical =
            RenderTuning::for_encoder(Encoder::X264, DecodeMode::Software, true);
        assert_eq!(x264_software_vertical.decode_threads, 4);
        assert_eq!(x264_software_vertical.chunk_cuts, 2);
        assert_eq!(
            x264_software_vertical.x264_output_threads,
            Some(X264_SOFTWARE_MAX_OUTPUT_THREADS.min(cpus).max(1))
        );

        assert_eq!(chunk_ranges(7, nvenc_cuda.chunk_cuts), vec![(0, 6), (6, 7)]);
        assert_eq!(
            chunk_ranges(5, nvenc_cuda_vertical.chunk_cuts),
            vec![(0, 4), (4, 5)]
        );
        assert_eq!(
            chunk_ranges(5, nvenc_software.chunk_cuts),
            vec![(0, 4), (4, 5)]
        );
        assert_eq!(
            chunk_ranges(4, nvenc_software_vertical.chunk_cuts),
            vec![(0, 3), (3, 4)]
        );
        assert_eq!(chunk_ranges(4, x264_cuda.chunk_cuts), vec![(0, 3), (3, 4)]);
        assert_eq!(
            chunk_ranges(3, x264_cuda_vertical.chunk_cuts),
            vec![(0, 2), (2, 3)]
        );
        assert_eq!(
            chunk_ranges(3, x264_software.chunk_cuts),
            vec![(0, 2), (2, 3)]
        );
        assert_eq!(
            chunk_ranges(3, x264_software_vertical.chunk_cuts),
            vec![(0, 2), (2, 3)]
        );
    }

    #[test]
    fn x264_plans_add_bounded_output_threads_for_both_decode_modes() {
        let dir = temp_dir("plan-x264-threads");
        let job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        assert_eq!(job.encoder, Encoder::X264);
        for (decode, chunk_cuts, limit) in [
            (
                DecodeMode::Cuda,
                X264_CUDA_CHUNK_CUTS,
                X264_CUDA_MAX_OUTPUT_THREADS,
            ),
            (
                DecodeMode::Software,
                X264_SOFTWARE_CHUNK_CUTS,
                X264_SOFTWARE_MAX_OUTPUT_THREADS,
            ),
        ] {
            let tuning = RenderTuning::for_encoder(Encoder::X264, decode, false);
            assert_eq!(tuning.chunk_cuts, chunk_cuts);
            let plan = build_render_plan_with(&job, Path::new("out.mp4"), tuning).unwrap();
            let args = args_text(&plan);
            assert!(has_pair(&args, "-c:v", "libx264"));
            assert!(has_pair(&args, "-preset", "faster"));
            assert_eq!(
                last_arg_value(&args, "-threads"),
                expected_x264_threads(limit)
            );
            // Two cut clip inputs carry the tuning's decode threads (plus one output -threads).
            assert_eq!(
                args.iter().filter(|arg| *arg == "-threads").count(),
                3,
                "{args:?}"
            );
            assert_eq!(
                args.windows(2)
                    .filter(|pair| pair[0] == "-threads"
                        && pair[1] == tuning.decode_threads.to_string())
                    .count(),
                2,
                "every clip input gets the tuning decode threads: {args:?}"
            );
            // The chunk plan carries the same decode and x264 output threads.
            let chunk =
                build_chunk_plan_with(&job, 0..2, 12_000.0, Path::new("c.mov"), tuning).unwrap();
            let chunk_args = arg_texts(&chunk.args);
            assert_eq!(
                last_arg_value(&chunk_args, "-threads"),
                expected_x264_threads(limit)
            );
            let hw_before_ss = args
                .windows(2)
                .filter(|pair| pair[0] == "-hwaccel" && pair[1] == "cuda")
                .count();
            if decode == DecodeMode::Cuda {
                assert_eq!(hw_before_ss, 2, "{args:?}");
                assert!(
                    chunk
                        .filter_script
                        .contains("[0:v]hwdownload,format=nv12,fps=60")
                );
            } else {
                assert_eq!(hw_before_ss, 0, "{args:?}");
                assert!(!chunk.filter_script.contains("hwdownload"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cuda_plans_use_hwaccel_download_and_skip_only_matching_scale() {
        let dir = temp_dir("plan-cuda");
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.encoder = Encoder::Nvenc;
        let tuning = RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Cuda, false);
        let plan = build_render_plan_with(&job, Path::new("out.mp4"), tuning).unwrap();
        let args = args_text(&plan);

        // Each of the two clip inputs starts with the CUDA decode args before -ss.
        let hwaccel_positions: Vec<usize> = args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| (arg == "-hwaccel").then_some(index))
            .collect();
        assert_eq!(hwaccel_positions.len(), 2, "{args:?}");
        for &position in &hwaccel_positions {
            assert_eq!(
                &args[position..position + 7],
                [
                    "-hwaccel",
                    "cuda",
                    "-hwaccel_output_format",
                    "cuda",
                    "-threads",
                    "4",
                    "-ss"
                ],
                "CUDA input args must precede -ss: {args:?}"
            );
        }
        // NVENC adds no output encoder -threads: only the two clip inputs have -threads 4.
        assert_eq!(
            args.iter().filter(|arg| *arg == "-threads").count(),
            2,
            "{args:?}"
        );
        let bands = video_bands(&plan.filter_script);
        assert_eq!(bands.len(), 2);
        for (index, band) in bands.iter().enumerate() {
            assert!(
                band.starts_with(&format!(
                    "[{index}:v]hwdownload,format=nv12,fps=60:start_time=0,"
                )),
                "{band}"
            );
            assert!(
                !band.contains("scale="),
                "matching 1920x1080 source omits scale: {band}"
            );
            assert!(
                !band.contains(",pad="),
                "matching 1920x1080 source omits pad: {band}"
            );
            assert!(
                band.ends_with(&format!(
                    "setpts=PTS-STARTPTS,setsar=1,format=yuv420p[v{index}];"
                )),
                "{band}"
            );
        }
        // Chunk plans use the same CUDA decode args and download filter prefix.
        let chunk =
            build_chunk_plan_with(&job, 0..2, 12_000.0, Path::new("c.mov"), tuning).unwrap();
        let chunk_args = arg_texts(&chunk.args);
        assert_eq!(
            chunk_args
                .windows(2)
                .filter(|pair| pair[0] == "-hwaccel" && pair[1] == "cuda")
                .count(),
            2,
            "{chunk_args:?}"
        );
        assert!(
            chunk
                .filter_script
                .contains("[0:v]hwdownload,format=nv12,fps=60:start_time=0,"),
            "{}",
            chunk.filter_script
        );

        // Software decode: no hwaccel, no hwdownload, matching source still skips scale/pad,
        // and NVENC + software uses 8 decode threads.
        let software_tuning =
            RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Software, false);
        let software_plan =
            build_render_plan_with(&job, Path::new("out.mp4"), software_tuning).unwrap();
        let software_args = args_text(&software_plan);
        assert!(
            !software_args
                .iter()
                .any(|arg| arg == "-hwaccel" || arg == "-hwaccel_output_format"),
            "{software_args:?}"
        );
        assert_eq!(
            software_args
                .windows(2)
                .filter(|pair| pair[0] == "-threads" && pair[1] == "8")
                .count(),
            2,
            "NVENC + software uses 8 decode threads per clip: {software_args:?}"
        );
        assert_eq!(
            software_args
                .iter()
                .filter(|arg| *arg == "-threads")
                .count(),
            2,
            "NVENC adds no output encoder -threads: {software_args:?}"
        );
        let software_bands = video_bands(&software_plan.filter_script);
        assert_eq!(software_bands.len(), 2);
        for band in &software_bands {
            assert!(band.starts_with("[0:v]fps=60:") || band.starts_with("[1:v]fps=60:"));
            assert!(!band.contains("hwdownload"), "{band}");
            assert!(!band.contains("scale="), "{band}");
            assert!(!band.contains(",pad="), "{band}");
        }

        // Mismatched non-vertical source keeps scale + pad.
        let mut mismatched = job.clone();
        mismatched.montage.shots[0].width = 1280;
        mismatched.montage.shots[0].height = 720;
        let mismatched_plan =
            build_render_plan_with(&mismatched, Path::new("out.mp4"), tuning).unwrap();
        let mismatched_band = video_bands(&mismatched_plan.filter_script)[0];
        assert!(
            mismatched_band.starts_with("[0:v]hwdownload,format=nv12,fps=60:start_time=0,"),
            "{mismatched_band}"
        );
        assert!(
            mismatched_band.contains(
                "scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:(ow-iw)/2:(oh-ih)/2:color=black,setsar=1,format=yuv420p[v0];"
            ),
            "{mismatched_band}"
        );

        // Vertical output crops to the target aspect before scaling (no huge upscaled
        // intermediate) for the normal 1920x1080 source, and uses its own smaller chunk size.
        let vertical_tuning = RenderTuning::for_encoder(Encoder::Nvenc, DecodeMode::Cuda, true);
        assert_eq!(vertical_tuning.chunk_cuts, 4);
        assert_eq!(tuning.chunk_cuts, 6);
        assert_ne!(vertical_tuning.chunk_cuts, tuning.chunk_cuts);
        let mut vertical_job = job_for(&dir, OutputKind::TikTok, MontageMode::All, GameId::Apex);
        vertical_job.encoder = Encoder::Nvenc;
        let vertical_plan =
            build_render_plan_with(&vertical_job, Path::new("out.mp4"), vertical_tuning).unwrap();
        let vertical_band = video_bands(&vertical_plan.filter_script)[0];
        assert!(
            vertical_band.starts_with("[0:v]hwdownload,format=nv12,fps=60:start_time=0,"),
            "{vertical_band}"
        );
        let crop_at = vertical_band
            .find("crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1")
            .unwrap_or_else(|| panic!("vertical filter must crop first: {vertical_band}"));
        let scale_at = vertical_band
            .find("scale=1080:1920")
            .unwrap_or_else(|| panic!("vertical filter must scale after crop: {vertical_band}"));
        assert!(
            crop_at < scale_at,
            "vertical crop must precede scale: {vertical_band}"
        );
        assert!(
            vertical_band.contains(
                "crop=w='min(iw,ih*1080/1920)':h='min(ih,iw*1920/1080)':exact=1,scale=1080:1920,setsar=1,format=yuv420p[v0];"
            ),
            "{vertical_band}"
        );
        assert!(
            !vertical_band.contains("force_original_aspect_ratio=increase"),
            "vertical filter must not upscale before cropping: {vertical_band}"
        );

        // A source that already matches the vertical dimensions omits scale/crop too.
        let mut matching_vertical = vertical_job.clone();
        for shot in &mut matching_vertical.montage.shots {
            shot.width = 1080;
            shot.height = 1920;
        }
        let matching_vertical_plan =
            build_render_plan_with(&matching_vertical, Path::new("out.mp4"), vertical_tuning)
                .unwrap();
        let matching_band = video_bands(&matching_vertical_plan.filter_script)[0];
        assert!(!matching_band.contains("scale="), "{matching_band}");
        assert!(!matching_band.contains("crop="), "{matching_band}");
        assert!(
            matching_band.ends_with("setpts=PTS-STARTPTS,setsar=1,format=yuv420p[v0];"),
            "{matching_band}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cuda_decode_probe_falls_back_for_missing_and_failing_ffmpeg() {
        assert_eq!(parse_cuda_decode_override("1"), Some(true));
        assert_eq!(parse_cuda_decode_override("0"), Some(false));
        assert_eq!(parse_cuda_decode_override(" true "), Some(true));
        assert_eq!(parse_cuda_decode_override("auto"), None);

        // Overrides bypass the probe entirely, including for a missing FFmpeg path.
        let missing_override = Path::new("missing-ffmpeg-cuda-override");
        assert!(!detect_cuda_decode_with(missing_override, Some("0")));
        assert!(detect_cuda_decode_with(missing_override, Some("1")));

        let dir = temp_dir("cuda-probe");
        let missing = dir.join("missing-ffmpeg");
        let started = Instant::now();
        assert!(!detect_cuda_decode_with(&missing, None));
        assert!(!detect_cuda_decode(&missing));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "missing ffmpeg probe must fail fast"
        );

        // A fake ffmpeg script that exits 1 must return false without panic or timeout.
        #[cfg(windows)]
        let failing = {
            let path = dir.join("fake-ffmpeg.cmd");
            std::fs::write(&path, "@echo off\r\nexit /b 1\r\n").unwrap();
            path
        };
        #[cfg(not(windows))]
        let failing = {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("fake-ffmpeg.sh");
            std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let started = Instant::now();
        assert!(!detect_cuda_decode(&failing));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "failing ffmpeg script probe must fail fast"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cuda_decode_probe_smoke_with_real_ffmpeg_is_cached() {
        let Some(ffmpeg) = find_real_ffmpeg() else {
            eprintln!(
                "SKIP cuda_decode_probe_smoke_with_real_ffmpeg_is_cached: no real ffmpeg found (set BORNCUT_TEST_FFMPEG or put ffmpeg on PATH)"
            );
            return;
        };
        let available = detect_cuda_decode_with(&ffmpeg, None);
        let started = Instant::now();
        let cached = detect_cuda_decode_with(&ffmpeg, None);
        assert_eq!(available, cached);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cached CUDA probe must not re-run FFmpeg"
        );
        eprintln!(
            "real ffmpeg CUDA decode probe {}: {available}",
            ffmpeg.display()
        );
    }

    #[test]
    fn chunk_plan_bounds_inputs_and_keeps_gap_fill_and_rate_flags() {
        let dir = temp_dir("plan-chunk");
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let mut job = long_job(&dir, 25);
        job.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let chunk_out = dir.join("attempt-1-chunk-1.mov");
        let plan = build_chunk_plan(&job, 6..12, 12_000.0, &chunk_out).unwrap();
        let args = arg_texts(&plan.args);
        // 6 cuts alternating audio clip (1 input) and silent clip (clip + anullsrc) = 9 inputs.
        let input_positions: Vec<usize> = args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| (arg == "-i").then_some(index))
            .collect();
        assert_eq!(input_positions.len(), 9, "{args:?}");
        assert_eq!(X264_SOFTWARE_DECODE_THREADS, 4);
        assert_eq!(
            args.iter().filter(|arg| *arg == "-threads").count(),
            7,
            "6 cut clip inputs + x264 output threads: {args:?}"
        );
        let mut previous_end = 0usize;
        for &position in &input_positions {
            let segment = &args[previous_end..position];
            if args[position + 1].starts_with("anullsrc") {
                assert!(
                    !segment.iter().any(|arg| arg == "-threads"),
                    "silent lavfi input keeps default threading: {args:?}"
                );
            } else {
                let at = segment
                    .iter()
                    .position(|arg| arg == "-threads")
                    .unwrap_or_else(|| panic!("cut clip input lacks -threads 4: {args:?}"));
                assert_eq!(segment[at + 1], "4", "{args:?}");
                assert_eq!(
                    segment.get(at + 2).map(String::as_str),
                    Some("-ss"),
                    "decode -threads precedes -ss: {args:?}"
                );
            }
            previous_end = position + 1;
        }
        // x264 output encoder carries bounded output threads after the encoder flags.
        assert_eq!(
            last_arg_value(&args, "-threads"),
            expected_x264_threads(X264_SOFTWARE_MAX_OUTPUT_THREADS)
        );
        assert!(
            !args.iter().any(|arg| arg == "-hwaccel"),
            "software plan has no hwaccel args: {args:?}"
        );
        // Music is not an input and is never mixed into a chunk.
        assert!(
            !args.iter().any(|arg| arg.ends_with("song.mp3")),
            "{args:?}"
        );
        // Video encoder: same x264 choice and rate flags as the single-pass builder.
        assert!(has_pair(&args, "-c:v", "libx264"));
        assert!(has_pair(&args, "-preset", "faster"));
        assert!(has_pair(&args, "-profile:v", "high"));
        assert!(has_pair(&args, "-b:v", "12000k"));
        assert!(has_pair(&args, "-maxrate", "18000k"));
        assert!(has_pair(&args, "-bufsize", "24000k"));
        assert!(has_pair(&args, "-pix_fmt", "yuv420p"));
        assert!(has_pair(&args, "-r", "60"));
        assert!(has_pair(&args, "-fps_mode", "cfr"));
        // Audio is uncompressed PCM in MOV; AAC is encoded once in the final mux.
        assert!(has_pair(&args, "-video_track_timescale", "60000"));
        assert!(has_pair(&args, "-c:a", "pcm_s16le"));
        assert!(has_pair(&args, "-ar", "48000"));
        assert!(has_pair(&args, "-ac", "2"));
        assert!(has_pair(&args, "-f", "mov"));
        assert!(!args.iter().any(|arg| arg == "aac"), "{args:?}");
        assert_eq!(
            args.last().unwrap(),
            &chunk_out.to_string_lossy().into_owned()
        );
        // 3 audio shots x 180 frames + 3 silent shots x 210 frames = 1170 frames = 19.5 s.
        assert_eq!(plan.frames, 1170);
        assert_eq!(plan.duration, 19.5);
        assert_eq!(last_arg_value(&args, "-frames:v"), "1170");
        assert_eq!(last_arg_value(&args, "-t"), "19.500000");

        let filter = &plan.filter_script;
        assert_eq!(video_bands(filter).len(), 6, "{filter}");
        assert!(filter.contains("concat=n=6:v=1:a=1[vcat][acat];\n"));
        assert!(filter.contains("[vcat]format=yuv420p[vout];\n"));
        // Shot 0 of the chunk (global cut 6) is an audio clip: matching 1920x1080 source skips
        // scale/pad; frame grid + gap-fill stay unchanged.
        assert!(filter.contains(
            "[0:v]fps=60:start_time=0,tpad=stop_mode=clone:stop_duration=4.000000,trim=start_frame=60:end_frame=240,setpts=PTS-STARTPTS,setsar=1,format=yuv420p[v0];\n"
        ));
        assert!(filter.contains(
            "[0:a]atrim=start=1.000000:duration=3.000000,asetpts=PTS-STARTPTS,aresample=48000:async=1:min_hard_comp=0.015:max_soft_comp=0:first_pts=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=144000,asetpts=PTS-STARTPTS[a0];\n"
        ));
        // Shot 1 of the chunk (global cut 7) is silent: lavfi input 2 with the unchanged chain.
        assert!(filter.contains(
            "[2:a]atrim=duration=3.500000,asetpts=PTS-STARTPTS,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,apad,atrim=end_sample=168000,asetpts=PTS-STARTPTS[a1];\n"
        ));
        assert_eq!(
            filter.matches("min_hard_comp=0.015").count(),
            3,
            "each audio clip keeps the hard gap-fill resampler: {filter}"
        );
        assert_eq!(filter.matches("atrim=end_sample=").count(), 6);
        assert!(!filter.contains("scale="), "{filter}");
        assert!(!filter.contains(",pad="), "{filter}");
        for forbidden in ["amix", "alimiter", "[mus]", "volume=", "afade"] {
            assert!(
                !filter.contains(forbidden),
                "chunk filter must not mix levels/music ({forbidden}): {filter}"
            );
        }

        // Discord-adjusted bitrate reaches the chunk encoder (passed in as video_kbps).
        let nvenc_job = RenderJob {
            encoder: Encoder::Nvenc,
            ..job.clone()
        };
        let nvenc_plan = build_chunk_plan(&nvenc_job, 0..6, 1234.5, Path::new("c.mov")).unwrap();
        let nvenc_args = arg_texts(&nvenc_plan.args);
        assert!(has_pair(&nvenc_args, "-c:v", "h264_nvenc"));
        assert!(has_pair(&nvenc_args, "-preset", "p1"));
        assert!(has_pair(&nvenc_args, "-rc", "vbr"));
        assert!(has_pair(&nvenc_args, "-tune", "hq"));
        assert!(has_pair(&nvenc_args, "-multipass", "fullres"));
        assert!(has_pair(&nvenc_args, "-profile:v", "high"));
        assert!(has_pair(&nvenc_args, "-b:v", "1234k"));
        assert!(has_pair(&nvenc_args, "-maxrate", "1851k"));
        assert!(has_pair(&nvenc_args, "-bufsize", "2469k"));
        assert_eq!(nvenc_plan.frames, 1170);
        // Public builder defaults to software tuning: NVENC + software uses 8 decode threads
        // and no output x264 -threads.
        assert_eq!(SOFTWARE_DECODE_THREADS, 8);
        assert_eq!(
            nvenc_args
                .windows(2)
                .filter(|pair| pair[0] == "-threads" && pair[1] == "8")
                .count(),
            6,
            "{nvenc_args:?}"
        );
        assert_eq!(
            nvenc_args.iter().filter(|arg| *arg == "-threads").count(),
            6,
            "NVENC adds no encoder-side -threads: {nvenc_args:?}"
        );
        assert!(!nvenc_args.iter().any(|arg| arg == "-hwaccel"));

        let adjusted_plan = build_chunk_plan(&job, 0..6, 6543.21, Path::new("c.mov")).unwrap();
        let adjusted_args = arg_texts(&adjusted_plan.args);
        assert!(has_pair(&adjusted_args, "-b:v", "6543k"));
        assert!(has_pair(&adjusted_args, "-maxrate", "9814k"));
        assert!(has_pair(&adjusted_args, "-bufsize", "13086k"));

        // Last chunk: a single cut (global cut 24 is an audio clip, 180 frames = 3 s).
        let tail_plan = build_chunk_plan(&job, 24..25, 12_000.0, Path::new("tail.mov")).unwrap();
        assert_eq!(tail_plan.frames, 180);
        assert_eq!(tail_plan.duration, 3.0);
        assert!(
            tail_plan
                .filter_script
                .contains("concat=n=1:v=1:a=1[vcat][acat];")
        );
        let tail_args = arg_texts(&tail_plan.args);
        assert_eq!(last_arg_value(&tail_args, "-frames:v"), "180");
        assert_eq!(last_arg_value(&tail_args, "-t"), "3.000000");

        assert_eq!(
            build_chunk_plan(&job, 25..25, 12_000.0, Path::new("x.mov")).unwrap_err(),
            "No shots to export."
        );
        assert_eq!(
            build_chunk_plan(&job, 25..26, 12_000.0, Path::new("x.mov")).unwrap_err(),
            "No shots to export."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mux_plan_copies_video_and_mixes_audio_once() {
        let dir = temp_dir("plan-mux");
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.game_level = 90;
        job.music_level = 60;
        let list = dir.join("chunks.txt");
        let out = dir.join("attempt-1.mp4");
        let list_arg = list.to_string_lossy().into_owned();

        let plan = build_mux_plan(&job, &list, &out).unwrap();
        assert_eq!(plan.frames, 390);
        assert_eq!(plan.duration, 6.5);
        let args = arg_texts(&plan.args);
        let concat_at = args.iter().position(|arg| arg == "-f").unwrap();
        assert_eq!(
            &args[concat_at..concat_at + 6],
            ["-f", "concat", "-safe", "0", "-i", list_arg.as_str()]
        );
        assert_eq!(args.iter().filter(|arg| *arg == "-i").count(), 1);
        assert!(has_pair(&args, "-map", "0:v:0"));
        assert!(has_pair(&args, "-map", "[aout]"));
        assert!(has_pair(&args, "-c:v", "copy"));
        assert!(has_pair(&args, "-c:a", "aac"));
        assert!(has_pair(&args, "-b:a", "192k"));
        assert!(has_pair(&args, "-ar", "48000"));
        assert!(has_pair(&args, "-ac", "2"));
        assert!(has_pair(&args, "-video_track_timescale", "60000"));
        assert!(has_pair(&args, "-movflags", "+faststart"));
        assert_eq!(last_arg_value(&args, "-frames:v"), "390");
        assert_eq!(last_arg_value(&args, "-t"), "6.500000");
        assert_eq!(args.last().unwrap(), &out.to_string_lossy().into_owned());
        assert_eq!(plan.filter_script, "[0:a]volume=0.900[aout];\n");

        // With music: the existing music chain/fade/mix is applied once in the final mux.
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let song_path = song.clone();
        job.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let plan = build_mux_plan(&job, &list, &out).unwrap();
        let args = arg_texts(&plan.args);
        assert_eq!(args.iter().filter(|arg| *arg == "-i").count(), 2);
        let song_at = args
            .iter()
            .position(|arg| arg == &song_path.to_string_lossy().into_owned())
            .unwrap();
        assert_eq!(args[song_at - 1], "-i");
        assert_eq!(
            plan.filter_script,
            "[1:a]atrim=duration=6.500000,asetpts=PTS-STARTPTS,aresample=48000:async=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=0.600,afade=t=out:st=4.500:d=2.000[mus];\n[0:a]volume=0.900[game];\n[game][mus]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=disabled:latency=1[aout];\n"
        );

        // A song shorter than the montage fades at its own end.
        if let Some(music) = job.music.as_mut() {
            music.duration = 4.0;
        }
        let short = build_mux_plan(&job, &list, &out).unwrap();
        assert!(short.filter_script.contains("afade=t=out:st=2.000:d=2.000"));
        assert!(!short.filter_script.contains("aloop"));

        // Discord uses its own audio bitrate.
        let discord = RenderJob {
            kind: OutputKind::Discord { target_mb: 19.0 },
            ..job.clone()
        };
        let discord_plan = build_mux_plan(&discord, &list, &out).unwrap();
        assert!(has_pair(&arg_texts(&discord_plan.args), "-b:a", "128k"));

        // Missing song is reported before the mux starts.
        job.music = Some(MusicRef {
            path: dir.join("missing.mp3"),
            title: String::new(),
            duration: 0.0,
            offset: 0.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let error = build_mux_plan(&job, &list, &out).unwrap_err();
        assert!(error.contains("Song file is missing"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mux_plan_applies_song_offset_and_remaining_tail_fade_like_single_pass() {
        let dir = temp_dir("plan-mux-offset");
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"song").unwrap();
        let mut job = job_for(&dir, OutputKind::Youtube, MontageMode::All, GameId::Apex);
        job.game_level = 90;
        job.music_level = 60;
        job.music = Some(MusicRef {
            path: song,
            title: "Song".into(),
            duration: 200.0,
            offset: 2.0,
            end: None,
            beat_markers: Vec::new(),
            source_url: None,
        });
        let list = dir.join("chunks.txt");
        let out = dir.join("attempt-1.mp4");
        let mux = build_mux_plan(&job, &list, &out).unwrap();
        assert_eq!(
            mux.filter_script,
            "[1:a]atrim=start=2.000000:duration=6.500000,asetpts=PTS-STARTPTS,aresample=48000:async=0,aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=0.600,afade=t=out:st=4.500:d=2.000[mus];\n[0:a]volume=0.900[game];\n[game][mus]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=disabled:latency=1[aout];\n"
        );
        // The single-pass graph uses the exact same song chain for the same job.
        let single = build_render_plan(&job, &out).unwrap();
        let single_song = single
            .filter_script
            .lines()
            .find(|line| line.starts_with("[3:a]"))
            .unwrap();
        let mux_song = mux.filter_script.lines().next().unwrap();
        assert_eq!(single_song, mux_song.replace("[1:a]", "[3:a]"));

        // Shorter remaining song (10 s song, 8 s offset -> 2 s left): fade 1 s from 1 s.
        if let Some(music) = job.music.as_mut() {
            music.duration = 10.0;
            music.offset = 8.0;
        }
        let mux = build_mux_plan(&job, &list, &out).unwrap();
        assert!(
            mux.filter_script
                .starts_with("[1:a]atrim=start=8.000000:duration=6.500000,asetpts=PTS-STARTPTS,"),
            "{}",
            mux.filter_script
        );
        assert!(
            mux.filter_script
                .contains("afade=t=out:st=1.000:d=1.000[mus];"),
            "{}",
            mux.filter_script
        );

        // Offset past the song end (clamped to 10 s): silence, no fade.
        if let Some(music) = job.music.as_mut() {
            music.offset = 25.0;
        }
        let mux = build_mux_plan(&job, &list, &out).unwrap();
        assert!(
            mux.filter_script
                .starts_with("[1:a]atrim=start=10.000000:duration=6.500000,asetpts=PTS-STARTPTS,"),
            "{}",
            mux.filter_script
        );
        assert!(
            !mux.filter_script.contains("afade"),
            "{}",
            mux.filter_script
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ffconcat_quote_escapes_single_quotes_and_backslashes() {
        assert_eq!(
            ffconcat_quote("attempt-1-chunk-0.mov"),
            "attempt-1-chunk-0.mov"
        );
        assert_eq!(ffconcat_quote("it's\\a.mov"), "it'\\''s/a.mov");
    }

    /// Synthetic 60 fps 320x180 source clip for chunked-render regression tests.
    fn make_synthetic_chunk_source(
        ffmpeg: &Path,
        dir: &Path,
        name: &str,
        with_audio: bool,
        duration: f64,
    ) -> PathBuf {
        let path = dir.join(name);
        let video = format!("testsrc2=size=320x180:rate=60:duration={duration:.3}");
        let mut command = std::process::Command::new(ffmpeg);
        command
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(["-f", "lavfi", "-i", &video]);
        if with_audio {
            let audio = format!("sine=frequency=440:sample_rate=48000:duration={duration:.3}");
            command.args(["-f", "lavfi", "-i", &audio]);
        }
        command.args([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "30",
            "-pix_fmt",
            "yuv420p",
        ]);
        if with_audio {
            command.args(["-c:a", "aac", "-b:a", "128k", "-ar", "48000", "-ac", "2"]);
        }
        let output = command
            .arg(&path)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            output.status.success(),
            "synthetic chunk source generation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(path.is_file(), "synthetic chunk source was not created");
        path
    }

    /// 13 short shots (18 frames each = 234 frames, 3.9 s) from two 320x180 synthetic sources;
    /// shots 4 and 9 are silent so both the audio and `anullsrc` branches run in chunked mode.
    fn synthetic_chunked_montage(ffmpeg: &Path, dir: &Path) -> Montage {
        let with_audio = make_synthetic_chunk_source(ffmpeg, dir, "chunk_src_av.mp4", true, 2.5);
        let silent = make_synthetic_chunk_source(ffmpeg, dir, "chunk_src_silent.mp4", false, 2.5);
        let mut shots = Vec::new();
        for index in 0..13usize {
            let is_silent = index == 4 || index == 9;
            let start = 0.05 * index as f64;
            let end = start + 0.30;
            shots.push(ResolvedShot {
                audio: Default::default(),
                shot_id: format!("s{index}"),
                file_id: format!("f{index}"),
                path: if is_silent {
                    silent.clone()
                } else {
                    with_audio.clone()
                },
                start,
                end,
                duration: end - start,
                has_audio: !is_silent,
                game: GameId::Apex,
                kind: ShotKind::KnockedDown,
                reason: "test".into(),
                name: "chunk_src.mp4".into(),
                source_duration: 2.5,
                source_fps: 60.0,
                width: 320,
                height: 180,
                manual: false,
                rotated: false,
            });
        }
        Montage {
            key: "borncut".into(),
            title: "BornCut montage".into(),
            shots,
        }
    }

    fn assert_exact_video_frames(ffprobe: &Path, path: &Path, expected: &str) {
        let output = std::process::Command::new(ffprobe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-count_frames",
                "-show_entries",
                "stream=nb_frames,nb_read_frames",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(path)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffprobe.display()));
        assert!(
            output.status.success(),
            "ffprobe output failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let fields: std::collections::BTreeMap<String, String> =
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
                .collect();
        assert_eq!(
            fields.get("nb_frames").map(String::as_str),
            Some(expected),
            "ffprobe output: {fields:?}"
        );
        assert_eq!(
            fields.get("nb_read_frames").map(String::as_str),
            Some(expected),
            "ffprobe output: {fields:?}"
        );
    }

    fn output_dir_entries(out_dir: &Path) -> Vec<String> {
        let mut entries: Vec<String> = fs::read_dir(out_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        entries
    }

    /// Real-FFmpeg regression: a 13-shot (> `RENDER_CHUNK_CUTS`) montage renders through the
    /// chunked pipeline (2 chunks + concat/mux), publishes the final file, decodes cleanly
    /// (`verify_output`), has the exact frame count and leaves no temp folders or chunks behind.
    #[test]
    fn thirteen_shot_montage_renders_through_chunk_pipeline() {
        let Some(ffmpeg) = find_real_ffmpeg() else {
            eprintln!(
                "SKIP thirteen_shot_montage_renders_through_chunk_pipeline: no real ffmpeg found (set BORNCUT_TEST_FFMPEG or put ffmpeg on PATH)"
            );
            return;
        };
        let ffprobe = find_real_ffprobe(&ffmpeg);
        let dir = temp_dir("chunk-13");
        let montage = synthetic_chunked_montage(&ffmpeg, &dir);
        assert_eq!(montage.shots.len(), 13);
        assert!(montage.shots.len() > RENDER_CHUNK_CUTS);
        assert_eq!(montage_frames(&montage), 234);
        let out_dir = dir.join("out");
        let job = RenderJob {
            ffmpeg: ffmpeg.clone(),
            encoder: Encoder::X264,
            montage,
            kind: OutputKind::Youtube,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: out_dir.clone(),
            music: None,
            game_level: 100,
            music_level: 80,
        };
        let mut progress = Vec::new();
        let output = match render_output(&job, &CancelFlag::new(), |p| progress.push(p)) {
            RenderOutcome::Done {
                output,
                attempts,
                encoder,
                ..
            } => {
                assert_eq!(attempts, 1);
                assert_eq!(encoder, Encoder::X264);
                output
            }
            other => panic!("chunked render failed: {other:?}"),
        };
        assert_eq!(output, out_dir.join("borncut - YouTube.mp4"));
        assert!(output.is_file());
        // Progress aggregates chunks by frames, reaches 99 before publishing and ends at 100;
        // it never regresses.
        assert!(
            progress.windows(2).all(|pair| pair[0] <= pair[1]),
            "progress regressed: {progress:?}"
        );
        assert_eq!(progress.last().copied(), Some(100.0), "{progress:?}");
        assert!(
            progress.iter().any(|&p| p > 0.0 && p < 99.0),
            "chunk progress was not aggregated into intermediate values: {progress:?}"
        );
        assert!(
            progress[..progress.len() - 1].iter().all(|&p| p <= 99.0),
            "pre-publish progress above 99: {progress:?}"
        );
        assert_eq!(
            output_dir_entries(&out_dir),
            vec!["borncut - YouTube.mp4".to_string()]
        );
        if let Some(ffprobe) = &ffprobe {
            assert_exact_video_frames(ffprobe, &output, "234");
        }
        // Audio is concatenated from exact-sample PCM chunks: 234 frames * 800 samples = 187,200.
        let audio = std::process::Command::new(&ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(&output)
            .args(["-vn", "-f", "s16le", "-ac", "1", "-ar", "48000", "pipe:1"])
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            audio.status.success(),
            "audio decode failed: {}",
            String::from_utf8_lossy(&audio.stderr)
        );
        let decoded_samples = audio.stdout.len() / 2;
        assert!(
            decoded_samples.abs_diff(234 * 800) <= 2_400,
            "decoded audio samples {decoded_samples}, expected ~187200"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real-FFmpeg regression for the chunked final mux with music: 13 shots plus a 2 s song
    /// (shorter than the 3.9 s montage, so the song fade is applied at its own end).
    #[test]
    fn thirteen_shot_montage_with_music_mixes_audio_in_final_mux() {
        let Some(ffmpeg) = find_real_ffmpeg() else {
            eprintln!(
                "SKIP thirteen_shot_montage_with_music_mixes_audio_in_final_mux: no real ffmpeg found (set BORNCUT_TEST_FFMPEG or put ffmpeg on PATH)"
            );
            return;
        };
        let ffprobe = find_real_ffprobe(&ffmpeg);
        let dir = temp_dir("chunk-13-music");
        let montage = synthetic_chunked_montage(&ffmpeg, &dir);
        let music_path = dir.join("music.m4a");
        let music_output = std::process::Command::new(&ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=330:sample_rate=48000:duration=2.000",
                "-ac",
                "2",
                "-c:a",
                "aac",
                "-b:a",
                "128k",
            ])
            .arg(&music_path)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("failed to run {}: {error}", ffmpeg.display()));
        assert!(
            music_output.status.success() && music_path.is_file(),
            "synthetic music generation failed: {}",
            String::from_utf8_lossy(&music_output.stderr)
        );
        let out_dir = dir.join("out");
        let job = RenderJob {
            ffmpeg: ffmpeg.clone(),
            encoder: Encoder::X264,
            montage,
            kind: OutputKind::Youtube,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: out_dir.clone(),
            music: Some(MusicRef {
                path: music_path,
                title: "Music".into(),
                duration: 2.0,
                offset: 0.0,
                end: None,
                beat_markers: Vec::new(),
                source_url: None,
            }),
            game_level: 100,
            music_level: 80,
        };
        let mut progress = Vec::new();
        let output = match render_output(&job, &CancelFlag::new(), |p| progress.push(p)) {
            RenderOutcome::Done {
                output,
                attempts,
                encoder,
                info,
                ..
            } => {
                assert_eq!(attempts, 1);
                assert_eq!(encoder, Encoder::X264);
                assert!(info.has_audio);
                output
            }
            other => panic!("chunked render with music failed: {other:?}"),
        };
        assert_eq!(output, out_dir.join("borncut - YouTube.mp4"));
        assert!(
            progress.windows(2).all(|pair| pair[0] <= pair[1]),
            "progress regressed: {progress:?}"
        );
        assert_eq!(progress.last().copied(), Some(100.0), "{progress:?}");
        assert_eq!(
            output_dir_entries(&out_dir),
            vec!["borncut - YouTube.mp4".to_string()]
        );
        if let Some(ffprobe) = &ffprobe {
            assert_exact_video_frames(ffprobe, &output, "234");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_error_tail_is_cut_between_characters() {
        let mut tail = "ก".repeat(10);
        trim_tail(&mut tail, 8);
        assert_eq!(tail, "กก");
    }

    #[test]
    fn a_rotated_source_is_shown_upright() {
        let text = "Input #0\n  Duration: 00:00:02.00, start: 0.0\n  Stream #0:0: Video: h264, yuv420p, 320x180, 60 fps\n    Side data:\n      displaymatrix: rotation of -90.00 degrees\n  Stream #0:1: Audio: aac\n";
        assert_eq!(crate::parse_rotation(text), 270);
        let info = crate::parse_media_info(text).unwrap();
        assert_eq!((info.width, info.height), (180, 320));
        // FFmpeg 9 spells the side-data line with capitals and a space.
        let ffmpeg9 = "  Stream #0:0: Video: h264, yuv420p, 640x360, 60 fps\n    Side data:\n      Display Matrix: rotation of 90.00 degrees\n";
        assert_eq!(crate::parse_rotation(ffmpeg9), 90);
    }

    #[test]
    fn only_work_folders_of_dead_processes_are_removed() {
        let dir = temp_dir("stale-work");
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        let dead = child.id();
        child.wait().unwrap();
        // The open handle keeps the id from being reused until the check is done.
        let stale = dir.join(format!(".borncut-tmp-{dead}-0"));
        let foreign = dir.join(format!(".borncut-tmp-{dead}-1"));
        let unexpected = dir.join(format!(".borncut-tmp-{dead}-2"));
        let live = dir.join(format!(".borncut-tmp-{}-99", std::process::id()));
        for folder in [&stale, &foreign, &unexpected, &live] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("attempt-1.mp4"), b"x").unwrap();
        }
        for folder in [&stale, &unexpected, &live] {
            fs::write(
                folder.join(WORK_OWNER),
                folder.file_name().unwrap().as_encoded_bytes(),
            )
            .unwrap();
        }
        fs::write(unexpected.join("holiday.mp4"), b"x").unwrap();
        remove_dead_work_dirs(&dir);
        assert!(!stale.exists() && foreign.exists() && unexpected.exists() && live.exists());
        let _ = fs::remove_dir_all(dir);
    }

    /// A clip with a display rotation, scanned by an older build that stored it sideways, exports
    /// upright and pillarboxed.
    #[test]
    fn a_rotated_clip_exports_upright() {
        let Some(ffmpeg) = find_real_ffmpeg() else {
            return;
        };
        let dir = temp_dir("rotated");
        let run = |args: &[&str]| {
            let status = std::process::Command::new(&ffmpeg)
                .current_dir(&dir)
                .args(["-y", "-v", "error"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "{args:?}");
        };
        run(&[
            "-f",
            "lavfi",
            "-i",
            "color=red:s=320x360:r=60:d=2",
            "-f",
            "lavfi",
            "-i",
            "color=blue:s=320x360:r=60:d=2",
            "-filter_complex",
            "hstack",
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "flat.mp4",
        ]);
        run(&[
            "-display_rotation",
            "90",
            "-i",
            "flat.mp4",
            "-c",
            "copy",
            "rot.mp4",
        ]);
        let shot = ResolvedShot {
            audio: Default::default(),
            shot_id: "s1".to_string(),
            file_id: "f1".to_string(),
            path: dir.join("rot.mp4"),
            start: 0.0,
            end: 1.0,
            duration: 1.0,
            has_audio: false,
            game: GameId::Unknown,
            kind: ShotKind::Manual,
            reason: String::new(),
            name: "rot.mp4".to_string(),
            source_duration: 2.0,
            source_fps: 60.0,
            // What the older probe stored.
            width: 640,
            height: 360,
            manual: true,
            rotated: false,
        };
        let job = RenderJob {
            ffmpeg: ffmpeg.clone(),
            encoder: Encoder::X264,
            montage: Montage {
                key: "borncut".to_string(),
                title: "t".to_string(),
                shots: vec![shot],
            },
            kind: OutputKind::Youtube,
            bitrate_mbps: 12.0,
            base_name: "borncut".to_string(),
            aliases: Vec::new(),
            out_dir: dir.join("out"),
            music: None,
            game_level: 100,
            music_level: 80,
        };
        let outcome = render_output(&job, &CancelFlag::new(), |_| {});
        let RenderOutcome::Done { output, .. } = outcome else {
            panic!("{outcome:?}");
        };
        run(&[
            "-i",
            output.to_str().unwrap(),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "frame.rgb",
        ]);
        let frame = fs::read(dir.join("frame.rgb")).unwrap();
        let at = |x: usize, y: usize| {
            let i = (y * 1920 + x) * 3;
            [frame[i] > 180, frame[i + 2] > 180]
        };
        assert_eq!(at(960, 100), [false, true], "blue on top");
        assert_eq!(at(960, 980), [true, false], "red below");
        assert_eq!(at(100, 540), [false, false], "black at the side");
        // A cancel reaches the full decode of the final check.
        let cancelled = CancelFlag::new();
        cancelled.cancel();
        let checked = verify_output(&ffmpeg, &output, 1.0, 1920, 1080, None, &cancelled);
        assert!(checked.is_err(), "{checked:?}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn instagram_caps_maxrate_at_25_mbps_for_nvenc_x264_chunks_and_retry() {
        let dir = temp_dir("ig-cap");
        for encoder in [Encoder::Nvenc, Encoder::X264] {
            let mut job = job_for(&dir, OutputKind::Instagram, MontageMode::All, GameId::Apex);
            job.encoder = encoder;
            job.bitrate_mbps = 25.0;
            let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
            let args = args_text(&plan);
            assert!(
                args.windows(2).any(|p| p[0] == "-b:v" && p[1] == "25000k"),
                "{args:?}"
            );
            assert!(
                args.windows(2)
                    .any(|p| p[0] == "-maxrate" && p[1] == "25000k"),
                "{encoder:?}: {args:?}"
            );
            assert!(
                args.windows(2)
                    .any(|p| p[0] == "-bufsize" && p[1] == "50000k"),
                "{args:?}"
            );
            let chunk = build_chunk_plan(&job, 0..2, 25_000.0, Path::new("c.mp4")).unwrap();
            let chunk_args = arg_texts(&chunk.args);
            assert!(
                chunk_args
                    .windows(2)
                    .any(|p| p[0] == "-maxrate" && p[1] == "25000k"),
                "{encoder:?}: {chunk_args:?}"
            );
            // Below 25 Mbps the ordinary 1.5x peak is already under the cap.
            job.bitrate_mbps = 12.0;
            let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
            let args = args_text(&plan);
            assert!(
                args.windows(2)
                    .any(|p| p[0] == "-maxrate" && p[1] == "18000k"),
                "{args:?}"
            );
            // At 18 Mbps 1.5x (27) is over the cap, so it is held at 25.
            job.bitrate_mbps = 18.0;
            let plan = build_render_plan(&job, Path::new("out.mp4")).unwrap();
            let args = args_text(&plan);
            assert!(
                args.windows(2)
                    .any(|p| p[0] == "-maxrate" && p[1] == "25000k"),
                "{args:?}"
            );
        }
        // TikTok / Facebook keep the 1.5x peak at 25 Mbps.
        let mut tiktok = job_for(&dir, OutputKind::TikTok, MontageMode::All, GameId::Apex);
        tiktok.bitrate_mbps = 25.0;
        let args = args_text(&build_render_plan(&tiktok, Path::new("o.mp4")).unwrap());
        assert!(
            args.windows(2)
                .any(|p| p[0] == "-maxrate" && p[1] == "37500k"),
            "{args:?}"
        );
        // The retry path that rewrites the args uses the same cap.
        assert_eq!(
            rate_args(25_000.0, Some(25_000.0)),
            ("25000k".into(), "25000k".into(), "50000k".into())
        );
        assert_eq!(
            rate_args(25_000.0, None),
            ("25000k".into(), "37500k".into(), "50000k".into())
        );
        // Instagram accepts 25 Mbps and rejects more.
        assert!(validate_output_bitrate(&OutputKind::Instagram, 25.0).is_ok());
        assert!(validate_output_bitrate(&OutputKind::Instagram, 25.1).is_err());
        assert!(validate_output_bitrate(&OutputKind::TikTok, 50.0).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn planned_jobs_merge_and_split_vertical_platforms_by_encoder_settings() {
        let dir = temp_dir("group");
        let mut project = demo_project(&dir);
        let base = |project: &mut Project| {
            project.export = crate::ExportSettings::default();
            project
                .export
                .set_platform_enabled(Platform::YouTube, false);
            project.export.set_platform_enabled(Platform::TikTok, true);
            project
                .export
                .set_platform_enabled(Platform::Instagram, true);
            project
                .export
                .set_platform_enabled(Platform::Facebook, true);
            project.export.export_name = "Night".into();
        };
        base(&mut project);
        // Standard 12 Mbps on all three: identical encoder settings, one render + two copies.
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &project, &dir, None);
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0].kind, OutputKind::TikTok);
        assert_eq!(jobs[0].bitrate_mbps, 12.0);
        assert_eq!(
            jobs[0].aliases,
            vec![OutputKind::Instagram, OutputKind::Facebook]
        );
        assert_eq!(jobs[0].base_name, "Night");
        assert_eq!(
            output_file_name(&jobs[0].base_name, &jobs[0].kind),
            "Night - TikTok.mp4"
        );

        // High: TikTok and Facebook share 18 Mbps with a 27 Mbps peak; Instagram is capped at 25.
        for platform in [Platform::TikTok, Platform::Instagram, Platform::Facebook] {
            project
                .export
                .set_platform_quality(platform, crate::QualityLevel::High);
        }
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &project, &dir, None);
        assert_eq!(jobs.len(), 2, "{jobs:?}");
        assert_eq!(jobs[0].kind, OutputKind::TikTok);
        assert_eq!(jobs[0].aliases, vec![OutputKind::Facebook]);
        assert_eq!(jobs[1].kind, OutputKind::Instagram);
        assert!(jobs[1].aliases.is_empty());
        assert_eq!(jobs[1].bitrate_mbps, 18.0);

        // Each platform keeps its own choice: Facebook Highest (25) separates from TikTok High (18).
        project
            .export
            .set_platform_quality(Platform::Facebook, crate::QualityLevel::Highest);
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &project, &dir, None);
        assert_eq!(jobs.len(), 3, "{jobs:?}");
        assert_eq!(
            jobs.iter()
                .map(|j| (j.kind.clone(), j.bitrate_mbps))
                .collect::<Vec<_>>(),
            vec![
                (OutputKind::TikTok, 18.0),
                (OutputKind::Instagram, 18.0),
                (OutputKind::Facebook, 25.0),
            ]
        );

        // CLI-style numeric override: Instagram is capped at 25, TikTok takes the full value.
        project.export.bitrate_override = Some(40.0);
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &project, &dir, None);
        assert_eq!(
            jobs.iter()
                .map(|j| (j.kind.clone(), j.bitrate_mbps))
                .collect::<Vec<_>>(),
            vec![(OutputKind::TikTok, 40.0), (OutputKind::Instagram, 25.0),]
        );
        // TikTok and Facebook at 40 are still identical and merged.
        assert_eq!(jobs[0].aliases, vec![OutputKind::Facebook]);
        assert_eq!(jobs.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_names_follow_export_name_or_project_name_and_estimate_tracks_them() {
        let dir = temp_dir("names-estimate");
        let mut project = demo_project(&dir);
        project.name = "Apex Night".into();
        project.export = crate::ExportSettings::default();
        project
            .export
            .set_platform_enabled(Platform::Instagram, true);
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &project, &dir, None);
        let names: Vec<String> = jobs
            .iter()
            .map(|job| output_file_name(&job.base_name, &job.kind))
            .collect();
        assert_eq!(
            names,
            vec!["Apex Night - YouTube.mp4", "Apex Night - TikTok.mp4"]
        );
        assert_eq!(jobs[1].aliases, vec![OutputKind::Instagram]);
        assert_eq!(project.export.platform_mbps(Platform::YouTube), 12.0);
        // 2 outputs x (12 + 0.192) Mbps x 6.5 s + TikTok copy: 3 outputs in total.
        let expected = ((12_000.0 + 192.0) * 1000.0 / 8.0 * 6.5) as u64 * 3;
        assert_eq!(estimated_output_bytes(&project), expected);
        project
            .export
            .set_platform_quality(Platform::YouTube, crate::QualityLevel::Highest);
        assert_eq!(project.export.platform_mbps(Platform::YouTube), 50.0);
        let expected_high = ((50_000.0 + 192.0) * 1000.0 / 8.0 * 6.5) as u64
            + ((12_000.0 + 192.0) * 1000.0 / 8.0 * 6.5) as u64 * 2;
        assert_eq!(estimated_output_bytes(&project), expected_high);
        project.export.export_name = "Final".into();
        let jobs = planned_jobs(Path::new("ffmpeg"), Encoder::X264, &project, &dir, None);
        assert!(jobs.iter().all(|job| job.base_name == "Final"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
