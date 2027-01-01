//! Valorant shot detector: the player's own kills, read from the kill feed (see [`feed`]).
//!
//! A scan of four frames a second finds the rows; each new one is then looked up frame by frame
//! at 60 fps for the moment it arrived. Assists, deaths, teammates' kills and revives make no
//! shots. A kill is stored as the project's `KnockedDown` event, which is what ticks, Pick best
//! and Sync to beat read, and is titled a kill.

pub mod feed;
#[cfg(test)]
mod tests;

use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::CancelFlag;
use crate::apex::ScanDecode;
use crate::model::{EventKind, MediaFile, ShotKind};
use crate::proc::{CancelWatcher, JobGuard, hidden_command_below_normal};
use crate::profile::{DetectError, DetectOutput, NewEvent, NewShot};

use feed::{FEED_H, FEED_W, Track, Tracker, own_kill_rows};

/// Bump when detection changes: analysed files become pending and cached results are dropped.
pub const PROFILE_VERSION: &str = "feed1";

const SCAN_FPS: f64 = 4.0;
const RATE: f64 = 60.0;
/// A row must hold this many samples, unless the clip ends first.
const MIN_SAMPLES: usize = 3;
/// A row slides in and fades up: it is first on screen this many frames before it reads as one.
const ARRIVAL_FRAMES: usize = 4;
/// Kills no further apart than this are one shot.
const FIGHT_GAP: f64 = 3.0;
const PRE: f64 = 1.55;
const POST: f64 = 0.05;
const FIGHT_PRE: f64 = 1.4;
const FIGHT_POST: f64 = 0.7;
const MIN_SHOT: f64 = 0.8;

/// The top-right crop, whatever the frame height, brought to its 1080p size.
fn video_filter(rate: &str, decode: ScanDecode) -> String {
    let download = match decode {
        ScanDecode::Software => "",
        ScanDecode::Cuda => "hwdownload,format=nv12,",
    };
    format!(
        "{rate},{download}crop=w='min(iw,ih*8/15)':h=ih*2/5:x=iw-ow:y=ih/15,\
         scale={FEED_W}:{FEED_H}:flags=area,format=rgb24"
    )
}

/// Runs FFmpeg and gives every frame of the crop to `each`.
fn read_frames(
    mut command: Command,
    cancel: &CancelFlag,
    mut each: impl FnMut(&[u8]),
) -> Result<usize, DetectError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    let mut child = command.spawn().map_err(|error| {
        DetectError::new("Could not start FFmpeg for video scan", error.to_string())
    })?;
    let job = JobGuard::attach(&child).map(Arc::new);
    let stdout = child.stdout.take();
    let errors = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    });
    let child = Arc::new(Mutex::new(child));
    let watcher = CancelWatcher::spawn(&child, job, cancel.clone());
    let mut count = 0;
    if let Some(stdout) = stdout {
        let mut reader = BufReader::with_capacity(1 << 20, stdout);
        let mut frame = vec![0u8; FEED_W * FEED_H * 3];
        while !cancel.is_cancelled() && reader.read_exact(&mut frame).is_ok() {
            each(&frame);
            count += 1;
        }
    }
    let errors = errors.and_then(|t| t.join().ok()).unwrap_or_default();
    watcher.finish();
    let status = child.lock().unwrap_or_else(|e| e.into_inner()).wait();
    if cancel.is_cancelled() {
        return Err(DetectError::cancelled());
    }
    if !status.is_ok_and(|s| s.success()) {
        return Err(DetectError::new(
            "FFmpeg video scan failed",
            crate::tail_of(errors.trim(), 600),
        ));
    }
    Ok(count)
}

fn command(ffmpeg: &Path, path: &Path, seek: Option<f64>, decode: ScanDecode) -> Command {
    let mut command = hidden_command_below_normal(ffmpeg);
    command.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if decode == ScanDecode::Cuda {
        command.args([
            "-hwaccel",
            "cuda",
            "-hwaccel_output_format",
            "cuda",
            "-threads",
            "4",
        ]);
    }
    if let Some(seek) = seek {
        command.arg("-ss").arg(format!("{seek:.6}"));
    }
    command.arg("-i").arg(path).args(["-an", "-sn"]);
    command
}

/// When the row of `track` arrived, on the 60 fps grid. `None` means it was already
/// up when the clip began, so the kill is not in the footage.
fn arrival(
    ffmpeg: &Path,
    path: &Path,
    track: &Track,
    cancel: &CancelFlag,
) -> Result<Option<f64>, DetectError> {
    let sampled = track.first;
    let first = ((sampled - 0.6).max(0.0) * RATE).floor() / RATE;
    let count = ((sampled + 0.2 - first) * RATE).ceil() as usize;
    // Seeking half a frame early must not round past the wanted frame.
    let mut command = command(
        ffmpeg,
        path,
        Some((first - 0.5 / RATE).max(0.0)),
        ScanDecode::Software,
    );
    command
        .arg("-vf")
        .arg(video_filter("fps=60:start_time=0", ScanDecode::Software))
        .args(["-frames:v", &count.to_string()])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]);
    let mut there = Vec::with_capacity(count);
    read_frames(command, cancel, |frame| {
        there.push(own_kill_rows(frame).iter().any(|found| {
            found.y.abs_diff(track.first_y) <= 6 && found.x.abs_diff(track.row.x) <= 3
        }));
    })?;
    // The unbroken run of frames with the row that reaches the sample.
    let at = (((sampled - first) * RATE).round() as usize).min(there.len().saturating_sub(1));
    let shown = (at..there.len()).find(|&i| there[i]).map(|mut i| {
        while i > 0 && there[i - 1] {
            i -= 1;
        }
        i
    });
    Ok(match shown {
        Some(0) if first <= 0.0 => None,
        Some(at) => Some((first + (at as f64 - ARRIVAL_FRAMES as f64) / RATE).max(0.0)),
        None => Some(sampled),
    })
}

/// Detects the player's kills in one file.
pub fn detect(
    ffmpeg: &Path,
    file: &MediaFile,
    cancel: &CancelFlag,
    progress: &mut dyn FnMut(f64),
    decode: ScanDecode,
) -> Result<DetectOutput, DetectError> {
    let duration = file.duration;
    if !(duration.is_finite() && duration > 0.0) {
        return Err(DetectError::new("File has no duration", ""));
    }
    progress(0.0);
    let mut scan = command(ffmpeg, &file.path, None, decode);
    scan.arg("-vf")
        .arg(video_filter("fps=4", decode))
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]);
    let mut tracker = Tracker::default();
    let mut index = 0usize;
    let frames = read_frames(scan, cancel, |frame| {
        tracker.push(index as f64 / SCAN_FPS, own_kill_rows(frame));
        index += 1;
        progress((index as f64 / (duration * SCAN_FPS)).min(1.0) * 0.9);
    })?;
    if frames == 0 {
        return Err(DetectError::new("FFmpeg produced no video frames", ""));
    }
    let mut kills = Vec::new();
    for track in &tracker.tracks {
        let cut_off = duration - track.first < MIN_SAMPLES as f64 / SCAN_FPS;
        if track.samples < MIN_SAMPLES && !cut_off {
            continue;
        }
        if let Some(time) = arrival(ffmpeg, &file.path, track, cancel)? {
            kills.push(time.min(duration));
        }
    }
    progress(1.0);
    Ok(build(&kills, duration))
}

/// The events and shots for kills at these times.
pub fn build(kills: &[f64], duration: f64) -> DetectOutput {
    let mut kills = kills.to_vec();
    kills.sort_by(f64::total_cmp);
    let mut output = DetectOutput::default();
    for &time in &kills {
        output.events.push(NewEvent {
            kind: EventKind::KnockedDown,
            start: time,
            end: (time + 0.75).min(duration),
            label: "Kill".into(),
            score: 1.0,
        });
    }
    for fight in kills.chunk_by(|a, b| b - a <= FIGHT_GAP) {
        let (first, last) = (fight[0], fight[fight.len() - 1]);
        let many = fight.len() > 1;
        let (pre, post) = if many {
            (FIGHT_PRE, FIGHT_POST)
        } else {
            (PRE, POST)
        };
        let mut start = (first - pre).max(0.0);
        let end = (last + post).max(start + MIN_SHOT).min(duration);
        start = start.min((end - MIN_SHOT).max(0.0));
        output.shots.push(NewShot {
            start,
            end,
            kind: if many {
                ShotKind::Fight
            } else {
                ShotKind::KnockedDown
            },
            reason: if many {
                format!("Fight ({} kills)", fight.len())
            } else {
                "Kill".into()
            },
            score: 1.0 + 0.5 * (fight.len() - 1) as f32,
            enabled: true,
        });
    }
    output
}
