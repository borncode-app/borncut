//! FFmpeg pipelines for one Apex source: 4 fps half-res grayscale frames and
//! 8 kHz mono audio. Every FFmpeg call uses the caller-provided `ffmpeg` path,
//! runs hidden, and is killed promptly when the `CancelFlag` flips.

use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::proc::{CancelWatcher, JobGuard, hidden_command_below_normal};
use crate::{CancelFlag, DetectError};

use super::audio::audio_gunfire_bins;
use super::config::Profile;
use super::detect::{Detector, FrameScore, HALF_H, HALF_W};

/// Decoder threads requested by the NVDEC scan path.
const CUDA_DECODE_THREADS: &str = "4";
/// Prefix inserted before the CPU `fps`/`scale`/`format` chain so NVDEC frames are
/// downloaded as CPU nv12 first. The resulting gray frames are byte-identical to
/// software decode.
const CUDA_FILTER_PREFIX: &str = "hwdownload,format=nv12,";

/// H.264 decode backend for the Apex video scan. Both backends produce the same raw
/// 960x540 grayscale frames in the same order; only the decoder differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanDecode {
    /// CPU H.264 decode.
    #[default]
    Software,
    /// NVDEC hardware decode with CPU nv12 download before the fps/scale chain.
    Cuda,
}

fn video_filter(profile: &Profile, decode: ScanDecode) -> String {
    // `fps` only picks frames, so it runs first: with NVDEC the dropped ones are never copied
    // off the GPU. The frames that come out are byte for byte the same as software decode's.
    let download = match decode {
        ScanDecode::Software => "",
        ScanDecode::Cuda => CUDA_FILTER_PREFIX,
    };
    format!(
        "fps={},{download}scale={HALF_W}:{HALF_H}:flags=area,format=gray",
        profile.sample_fps
    )
}

fn video_scan_command(
    ffmpeg: &Path,
    path: &Path,
    profile: &Profile,
    decode: ScanDecode,
) -> Command {
    let mut command = hidden_command_below_normal(ffmpeg);
    command.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if decode == ScanDecode::Cuda {
        command.args([
            "-hwaccel",
            "cuda",
            "-hwaccel_output_format",
            "cuda",
            "-threads",
            CUDA_DECODE_THREADS,
        ]);
    }
    command
        .arg("-i")
        .arg(path)
        .args(["-an", "-sn", "-vf"])
        .arg(video_filter(profile, decode))
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]);
    command
}

fn spawn_piped(mut command: Command, what: &str) -> Result<Child, DetectError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.spawn().map_err(|error| {
        DetectError::new(
            format!("Could not start FFmpeg for {what}"),
            error.to_string(),
        )
    })
}

fn drain_stderr(pipe: Option<ChildStderr>) -> Option<thread::JoinHandle<Vec<u8>>> {
    pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    })
}

fn join_stderr(handle: Option<thread::JoinHandle<Vec<u8>>>) -> String {
    match handle.and_then(|handle| handle.join().ok()) {
        Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        None => String::new(),
    }
}

fn failure_details(stderr: &str, code: Option<i32>) -> String {
    let text = stderr.trim();
    let tail = crate::tail_of(text, 600);
    match (code, tail.is_empty()) {
        (Some(code), true) => format!("FFmpeg exited with code {code} and no error output."),
        (Some(code), false) => format!("exit code {code}: {tail}"),
        (None, true) => "FFmpeg terminated without an exit code.".to_string(),
        (None, false) => format!("FFmpeg terminated: {tail}"),
    }
}

fn read_frame<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool, String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(false);
                }
                return Err(format!(
                    "truncated raw video frame: got {filled} of {} bytes",
                    buf.len()
                ));
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading ffmpeg pipe failed: {e}")),
        }
    }
    Ok(true)
}

/// Stops a still-running child after an error or cancellation so pipe readers unblock.
fn stop_child(child: &Arc<Mutex<Child>>, job: &Option<Arc<JobGuard>>) {
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .kill();
}

/// Decodes the source at `profile.sample_fps` into 960x540 grayscale frames and
/// scores every frame. `progress` receives 0..=1 for this stage. Always uses
/// software H.264 decode; see [`scan_video_with`] to select the backend.
pub fn scan_video(
    ffmpeg: &Path,
    path: &Path,
    profile: &Profile,
    detector: &mut Detector,
    duration_sec: f64,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
) -> Result<Vec<FrameScore>, DetectError> {
    scan_video_with(
        ffmpeg,
        path,
        profile,
        detector,
        duration_sec,
        cancel,
        progress,
        ScanDecode::Software,
    )
}

/// Like [`scan_video`], with an explicit H.264 decode backend.
#[allow(clippy::too_many_arguments)]
pub fn scan_video_with(
    ffmpeg: &Path,
    path: &Path,
    profile: &Profile,
    detector: &mut Detector,
    duration_sec: f64,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
    decode: ScanDecode,
) -> Result<Vec<FrameScore>, DetectError> {
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    let command = video_scan_command(ffmpeg, path, profile, decode);
    let mut child = spawn_piped(command, "video scan")?;
    let job = JobGuard::attach(&child).map(Arc::new);
    let stdout = child.stdout.take();
    let stderr_thread = drain_stderr(child.stderr.take());
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, job.clone(), cancel.clone());

    let expected_frames = (duration_sec * profile.sample_fps).max(1.0);
    let mut samples: Vec<FrameScore> = Vec::new();
    let mut read_error: Option<String> = None;
    let mut last_progress = 0.0f64;
    match stdout {
        Some(stdout) => {
            let mut reader = BufReader::with_capacity(1 << 20, stdout);
            let mut frame = vec![0u8; HALF_W * HALF_H];
            while !cancel.is_cancelled() {
                match read_frame(&mut reader, &mut frame) {
                    Ok(true) => {
                        let t = samples.len() as f64 / profile.sample_fps;
                        match detector.score_frame(&frame, HALF_W, HALF_H, t) {
                            Ok(score) => samples.push(score),
                            Err(message) => {
                                read_error = Some(format!("frame scoring failed: {message}"));
                                break;
                            }
                        }
                        let fraction = (samples.len() as f64 / expected_frames).clamp(0.0, 1.0);
                        if fraction > last_progress {
                            last_progress = fraction;
                            progress(fraction);
                        }
                    }
                    Ok(false) => break,
                    Err(message) => {
                        if !cancel.is_cancelled() {
                            read_error = Some(message);
                        }
                        break;
                    }
                }
            }
        }
        None => read_error = Some("FFmpeg stdout was not captured.".to_string()),
    }

    if cancel.is_cancelled() || read_error.is_some() {
        stop_child(&child, &job);
    }
    let stderr_text = join_stderr(stderr_thread);
    watcher.finish();
    let status = child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .wait();
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    if let Some(message) = read_error {
        return Err(DetectError::new("FFmpeg video scan failed", message));
    }
    let status = status.map_err(|error| {
        DetectError::new("Could not wait for FFmpeg video scan", error.to_string())
    })?;
    if !status.success() {
        return Err(DetectError::new(
            "FFmpeg video scan failed",
            failure_details(&stderr_text, status.code()),
        ));
    }
    if samples.is_empty() {
        return Err(DetectError::new(
            "FFmpeg produced no video frames",
            format!("{} (duration {duration_sec:.3}s)", path.display()),
        ));
    }
    Ok(samples)
}

/// Extracts the whole audio track as 8 kHz mono s16le PCM and converts it into
/// per-sample gunfire counts. Any decode failure is returned as `Err`; the
/// caller treats that as zero gunfire (only cancellation is fatal).
pub fn scan_audio(
    ffmpeg: &Path,
    path: &Path,
    sample_fps: f64,
    diff_db_threshold: f64,
    duration_sec: f64,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
) -> Result<Vec<u16>, DetectError> {
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    let mut command = hidden_command_below_normal(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(path)
        .args([
            "-vn", "-sn", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1",
        ]);
    let mut child = spawn_piped(command, "audio scan")?;
    let job = JobGuard::attach(&child).map(Arc::new);
    let stdout = child.stdout.take();
    let stderr_thread = drain_stderr(child.stderr.take());
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, job.clone(), cancel.clone());

    let expected_bytes = (duration_sec * 8000.0 * 2.0).max(1.0);
    let mut pcm: Vec<u8> = Vec::new();
    let mut read_error: Option<String> = None;
    let mut last_progress = 0.0f64;
    match stdout {
        Some(mut stdout) => {
            let mut buffer = [0u8; 64 * 1024];
            while !cancel.is_cancelled() {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        pcm.extend_from_slice(&buffer[..n]);
                        let fraction = (pcm.len() as f64 / expected_bytes).clamp(0.0, 1.0);
                        if fraction > last_progress {
                            last_progress = fraction;
                            progress(fraction);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        if !cancel.is_cancelled() {
                            read_error = Some(format!("reading ffmpeg audio pipe failed: {error}"));
                        }
                        break;
                    }
                }
            }
        }
        None => read_error = Some("FFmpeg stdout was not captured.".to_string()),
    }

    if cancel.is_cancelled() || read_error.is_some() {
        stop_child(&child, &job);
    }
    let stderr_text = join_stderr(stderr_thread);
    watcher.finish();
    let status = child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .wait();
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    if let Some(message) = read_error {
        return Err(DetectError::new("FFmpeg audio scan failed", message));
    }
    let status = status.map_err(|error| {
        DetectError::new("Could not wait for FFmpeg audio scan", error.to_string())
    })?;
    if !status.success() {
        return Err(DetectError::new(
            "FFmpeg audio scan failed",
            failure_details(&stderr_text, status.code()),
        ));
    }
    if pcm.is_empty() {
        return Err(DetectError::new(
            "FFmpeg audio scan produced no samples",
            "",
        ));
    }
    Ok(audio_gunfire_bins(&pcm, sample_fps, diff_db_threshold))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apex::config::Profile;

    fn command_args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn software_video_scan_command_omits_cuda_flags() {
        assert_eq!(ScanDecode::default(), ScanDecode::Software);
        let profile = Profile::embedded().unwrap();
        let args = command_args(&video_scan_command(
            Path::new("ffmpeg"),
            Path::new("C:/clips/match.mp4"),
            &profile,
            ScanDecode::Software,
        ));
        assert_eq!(
            args,
            [
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-i",
                "C:/clips/match.mp4",
                "-an",
                "-sn",
                "-vf",
                "fps=4,scale=960:540:flags=area,format=gray",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "pipe:1",
            ]
        );
        assert!(!args.iter().any(|arg| arg == "-hwaccel"));
        assert_eq!(
            video_filter(&profile, ScanDecode::Software),
            "fps=4,scale=960:540:flags=area,format=gray"
        );
    }

    #[test]
    fn cuda_video_scan_command_adds_hwaccel_before_input_and_filter_prefix() {
        let profile = Profile::embedded().unwrap();
        let cuda = command_args(&video_scan_command(
            Path::new("ffmpeg"),
            Path::new("C:/clips/match.mp4"),
            &profile,
            ScanDecode::Cuda,
        ));
        assert_eq!(
            cuda,
            [
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-hwaccel",
                "cuda",
                "-hwaccel_output_format",
                "cuda",
                "-threads",
                "4",
                "-i",
                "C:/clips/match.mp4",
                "-an",
                "-sn",
                "-vf",
                "fps=4,hwdownload,format=nv12,scale=960:540:flags=area,format=gray",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "pipe:1",
            ]
        );
        let input_pos = cuda.iter().position(|arg| arg == "-i").unwrap();
        let hwaccel_pos = cuda.iter().position(|arg| arg == "-hwaccel").unwrap();
        assert!(hwaccel_pos < input_pos, "hwaccel args must precede -i");
        let filter_pos = cuda.iter().position(|arg| arg == "-vf").unwrap();
        assert!(
            cuda[filter_pos + 1].starts_with("fps=4,hwdownload,format=nv12,"),
            "CUDA filter must pick frames, then download them for the CPU chain: {}",
            cuda[filter_pos + 1]
        );
        assert_eq!(
            video_filter(&profile, ScanDecode::Cuda),
            "fps=4,hwdownload,format=nv12,scale=960:540:flags=area,format=gray"
        );
    }
}
