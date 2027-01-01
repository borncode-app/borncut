//! Audio: a mixer thread decodes game and song audio ahead of the playhead, an output thread feeds
//! WASAPI and publishes the clock the video follows.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject,
};
use windows::core::{Result, w};

use borncut_core::find_ffmpeg;

use crate::mf;
use crate::plan::{Levels, Plan, RATE, SPF};
use crate::trace;
use crate::video::lock;

/// Samples mixed ahead of the device.
const AHEAD: usize = RATE as usize * 4 / 10;
/// Samples that must be mixed before playback may start.
const PRIMED: usize = RATE as usize / 10;
const BLOCK: i64 = 480;
/// Timestamp jitter the export ignores (`min_hard_comp=0.015`).
const JITTER: i64 = 720;
const READERS: usize = 4;
const CEILING: f32 = 0.95;
/// Frames per FFmpeg pipe read (0.1 s at 48 kHz).
const CHUNK_FRAMES: usize = 4800;
/// `CREATE_NO_WINDOW`: FFmpeg runs without a console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Why audio is not heard as expected. Shown once on the Shots page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioNotice {
    /// No audio output device could be opened; playback runs on the system timer.
    NoOutput,
    /// The song could be opened by neither Media Foundation nor FFmpeg; the song is silent.
    SongUnreadable,
}

/// A run of song frames and the time of its first frame.
type Chunk = (f64, Vec<[f32; 2]>);

/// Where a song's samples come from: Media Foundation, or FFmpeg when Media Foundation can't open
/// the file (Opus and some other containers).
enum Source {
    Mf(IMFSourceReader),
    Ffmpeg(FfmpegStream),
}

impl Source {
    fn seek(&mut self, seconds: f64) -> std::result::Result<(), String> {
        match self {
            Source::Mf(reader) => mf::seek(reader, seconds).map_err(|error| error.to_string()),
            Source::Ffmpeg(stream) => stream.seek(seconds),
        }
    }

    /// The next run of frames and the time of its first frame; `None` at the end of the file.
    fn read_chunk(&mut self) -> std::result::Result<Option<Chunk>, String> {
        match self {
            Source::Mf(reader) => match mf::read(reader, mf::AUDIO_STREAM) {
                Ok(Some((time, sample))) => {
                    Ok(Some((time, sample_frames(&sample).unwrap_or_default())))
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error.to_string()),
            },
            Source::Ffmpeg(stream) => stream.read_chunk(),
        }
    }

    fn is_fallback(&self) -> bool {
        matches!(self, Source::Ffmpeg(_))
    }
}

/// Decodes a song with the bundled FFmpeg into 48 kHz stereo float, read from a pipe. A seek starts
/// a new FFmpeg process at the target time.
struct FfmpegStream {
    ffmpeg: PathBuf,
    path: PathBuf,
    child: Option<Child>,
    /// Seconds of the next frame the pipe yields.
    at: f64,
}

impl FfmpegStream {
    fn new(ffmpeg: PathBuf, path: &Path) -> Self {
        Self {
            ffmpeg,
            path: path.to_path_buf(),
            child: None,
            at: 0.0,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn seek(&mut self, seconds: f64) -> std::result::Result<(), String> {
        self.stop();
        let seconds = seconds.max(0.0);
        let child = Command::new(&self.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-ss"])
            .arg(format!("{seconds:.6}"))
            .arg("-i")
            .arg(&self.path)
            .args([
                "-vn", "-map", "0:a:0", "-ac", "2", "-ar", "48000", "-f", "f32le", "-",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("ffmpeg didn't start: {error}"))?;
        self.child = Some(child);
        self.at = seconds;
        Ok(())
    }

    fn read_chunk(&mut self) -> std::result::Result<Option<Chunk>, String> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        let Some(out) = child.stdout.as_mut() else {
            return Ok(None);
        };
        let mut bytes = vec![0u8; CHUNK_FRAMES * 8];
        let mut filled = 0;
        while filled < bytes.len() {
            match out.read(&mut bytes[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(error) => return Err(format!("ffmpeg read failed: {error}")),
            }
        }
        if filled < 8 {
            // End of the pipe: only a non-zero exit is an error (a seek past the end is not).
            let status = child.wait().map_err(|error| error.to_string())?;
            return if status.success() {
                Ok(None)
            } else {
                Err(format!("ffmpeg exited with {status}"))
            };
        }
        let frames: Vec<[f32; 2]> = bytes[..filled / 8 * 8]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|pair| {
                [
                    f32::from_le_bytes([pair[0], pair[1], pair[2], pair[3]]),
                    f32::from_le_bytes([pair[4], pair[5], pair[6], pair[7]]),
                ]
            })
            .collect();
        let time = self.at;
        self.at += frames.len() as f64 / RATE as f64;
        Ok(Some((time, frames)))
    }
}

impl Drop for FfmpegStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Channel count the file itself declares for its first audio stream (before MF converts it).
fn native_channels(reader: &IMFSourceReader) -> Option<u32> {
    unsafe {
        let media = reader.GetNativeMediaType(mf::AUDIO_STREAM, 0).ok()?;
        media.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok()
    }
}

/// Copies the stereo float frames out of a Media Foundation sample.
fn sample_frames(sample: &IMFSample) -> Option<Vec<[f32; 2]>> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
    if unsafe { buffer.Lock(&mut data, None, Some(&mut length)) }.is_err() {
        return None;
    }
    let frames =
        unsafe { std::slice::from_raw_parts(data.cast::<[f32; 2]>(), length as usize / 8) }
            .to_vec();
    unsafe {
        let _ = buffer.Unlock();
    }
    Some(frames)
}

struct Pcm {
    path: PathBuf,
    source: Option<Source>,
    /// Sample index of `data[0]` on the source's own time line.
    base: i64,
    data: VecDeque<[f32; 2]>,
    ended: bool,
    /// No decoder could open the file, so the song is silent.
    failed: bool,
    /// Level applied to every frame read (1/sqrt(2) for a Media Foundation mono song).
    gain: f32,
}

impl Pcm {
    fn open(path: &Path) -> Self {
        let opened = (|| -> Result<IMFSourceReader> {
            let attributes = mf::attributes(1)?;
            let source = mf::open_reader(path, &attributes)?;
            mf::select_only(&source, mf::AUDIO_STREAM)?;
            unsafe {
                let wanted = MFCreateMediaType()?;
                wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
                wanted.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
                wanted.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                wanted.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32)?;
                source.SetCurrentMediaType(mf::AUDIO_STREAM, None, &wanted)?;
            }
            Ok(source)
        })();
        let (source, gain) = match opened {
            Ok(reader) => {
                // Media Foundation copies a mono song to both channels at full level. The export
                // (FFmpeg's stereo mix) is 3 dB lower, so mono gets the same 1/sqrt(2).
                let gain = if native_channels(&reader) == Some(1) {
                    std::f32::consts::FRAC_1_SQRT_2
                } else {
                    1.0
                };
                trace::event(format_args!(
                    "pcm opened path={} gain={gain:.3}",
                    path.display()
                ));
                (Some(Source::Mf(reader)), gain)
            }
            Err(error) => {
                trace::event(format_args!(
                    "pcm open FAILED path={} error={error}",
                    path.display()
                ));
                let source = find_ffmpeg().map(|ffmpeg| {
                    trace::event(format_args!("pcm fallback ffmpeg path={}", path.display()));
                    Source::Ffmpeg(FfmpegStream::new(ffmpeg, path))
                });
                // FFmpeg's own stereo mix already matches the export.
                (source, 1.0)
            }
        };
        Self {
            path: path.to_path_buf(),
            failed: source.is_none(),
            source,
            gain,
            base: 0,
            data: VecDeque::new(),
            ended: true,
        }
    }

    /// Calls `put` with the `count` samples starting at `from`; silence where the file has none.
    fn read(&mut self, from: i64, count: usize, mut put: impl FnMut(usize, [f32; 2])) {
        // Taken out so the decoder can be used while the frames are appended.
        let Some(mut source) = self.source.take() else {
            return;
        };
        let end = self.base + self.data.len() as i64;
        if (self.data.is_empty() && self.ended) || from < self.base || from > end + RATE {
            self.data.clear();
            // The emptied buffer holds nothing; without this the old position would make the
            // fill loop below think enough samples were already buffered and output silence.
            self.base = 0;
            // Land early so the decoder has settled by `from`.
            let seeked = source.seek((from - RATE / 10) as f64 / RATE as f64);
            trace::event(format_args!(
                "pcm seek path={} from={from} ok={}",
                self.path.display(),
                seeked.is_ok()
            ));
            if let Err(error) = &seeked {
                trace::event(format_args!(
                    "pcm seek FAILED path={} error={error}",
                    self.path.display()
                ));
                self.failed |= source.is_fallback();
            }
            self.ended = seeked.is_err();
        }
        while !self.ended && self.base + (self.data.len() as i64) < from + count as i64 {
            match source.read_chunk() {
                Ok(Some((time, frames))) => self.append(time, &frames),
                Ok(None) => self.ended = true,
                Err(error) => {
                    trace::event(format_args!(
                        "pcm read FAILED path={} error={error}",
                        self.path.display()
                    ));
                    self.ended = true;
                    self.failed |= source.is_fallback();
                }
            }
        }
        self.source = Some(source);
        let skip = (from - self.base).clamp(0, self.data.len() as i64) as usize;
        self.data.drain(..skip);
        self.base += skip as i64;
        let gain = self.gain;
        for index in 0..count {
            let at = from + index as i64 - self.base;
            if let Some(&value) = usize::try_from(at).ok().and_then(|at| self.data.get(at)) {
                put(index, [value[0] * gain, value[1] * gain]);
            }
        }
    }

    fn append(&mut self, time: f64, samples: &[[f32; 2]]) {
        if samples.is_empty() {
            return;
        }
        let stamp = (time * RATE as f64).round() as i64;
        let mut skip = 0;
        if self.data.is_empty() {
            self.base = stamp;
        } else {
            let expected = self.base + self.data.len() as i64;
            if stamp - expected > JITTER {
                let gap = (stamp - expected).min(RATE * 30) as usize;
                self.data.extend(std::iter::repeat_n([0.0; 2], gap));
            } else if expected - stamp > JITTER {
                skip = ((expected - stamp) as usize).min(samples.len());
            }
        }
        self.data.extend(&samples[skip..]);
    }
}

#[derive(Default)]
struct Ring {
    /// Game left/right, song left/right.
    data: VecDeque<[f32; 4]>,
    /// Timeline sample of `data[0]`.
    start: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub epoch: u64,
    /// Timeline sample at the speaker when measured.
    pub sample: i64,
    pub at: Instant,
    pub running: bool,
    pub primed: bool,
}

/// Measurement only: each `IAudioClock::GetPosition` result, for comparing the shown picture
/// with the device position and for the QPC timestamp the clock reports.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub struct ClockSample {
    pub at: Instant,
    pub query_started: Instant,
    pub sample: i64,
    pub position: u64,
    pub qpc_age_us: f64,
    pub running: bool,
}

#[cfg(test)]
static CLOCK_SAMPLES: Mutex<Vec<ClockSample>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn take_clock_samples() -> Vec<ClockSample> {
    std::mem::take(&mut *lock(&CLOCK_SAMPLES))
}

#[cfg(test)]
fn qpc_now() -> i64 {
    unsafe {
        let mut value = 0i64;
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut value);
        value
    }
}

#[cfg(test)]
fn qpc_frequency() -> i64 {
    unsafe {
        let mut value = 0i64;
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut value);
        value
    }
}

/// Measurement only: what Windows reports for the current default output endpoint.
#[cfg(test)]
pub(crate) fn device_latency_report() -> String {
    unsafe {
        let Ok(device) = Device::open() else {
            return "no output device".into();
        };
        let latency = device.client.GetStreamLatency().unwrap_or(-1);
        let (mut default_period, mut minimum_period) = (0i64, 0i64);
        let _ = device
            .client
            .GetDevicePeriod(Some(&mut default_period), Some(&mut minimum_period));
        format!(
            "id={} buffer_frames={} ({:.2} ms) stream_latency={} ({:.2} ms) device_period={} ({:.2} ms) minimum_period={} ({:.2} ms)",
            device.id,
            device.size,
            device.size as f64 / RATE as f64 * 1000.0,
            latency,
            latency.max(0) as f64 / 10_000.0,
            default_period,
            default_period.max(0) as f64 / 10_000.0,
            minimum_period,
            minimum_period.max(0) as f64 / 10_000.0,
        )
    }
}

struct State {
    plan: Arc<Plan>,
    /// Bumped to restart at `from`.
    epoch: u64,
    /// Bumped when mixed samples ahead are dropped without a restart.
    remixed: u64,
    from: i64,
    run: bool,
    levels: Levels,
    /// Preview volume: how loud the device is fed, after the montage's own mix.
    volume: f32,
    ring: Ring,
    clock: Clock,
    /// Times the device ran out of mixed audio.
    underruns: u64,
    device_notice: bool,
    song_notice: bool,
    quit: bool,
    /// Bumped to close the mixer's decoders; they reopen when it next has to mix.
    released: u64,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

pub struct Audio {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Audio {
    pub fn new(silent_device: bool) -> Self {
        let plan = Arc::new(Plan {
            limit_game: false,
            clips: Vec::new(),
            total: 0,
            song: None,
            levels: Levels {
                game: 1.0,
                music: 1.0,
            },
        });
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                levels: plan.levels,
                volume: 1.0,
                plan,
                epoch: 0,
                remixed: 0,
                from: 0,
                run: false,
                ring: Ring::default(),
                clock: Clock {
                    epoch: 0,
                    sample: 0,
                    at: Instant::now(),
                    running: false,
                    primed: false,
                },
                underruns: 0,
                device_notice: false,
                song_notice: false,
                quit: false,
                released: 0,
            }),
            wake: Condvar::new(),
        });
        let mixer = Arc::clone(&shared);
        let output = Arc::clone(&shared);
        Self {
            shared,
            threads: vec![
                thread::spawn(move || mix(&mixer)),
                thread::spawn(move || play(&output, silent_device)),
            ],
        }
    }

    /// Stops and prepares playback from timeline `frame`; returns the epoch its clock will carry.
    pub fn prepare(&self, plan: Arc<Plan>, frame: i64) -> u64 {
        let mut state = lock(&self.shared.state);
        state.epoch += 1;
        state.levels = plan.levels;
        state.plan = plan;
        state.from = frame * SPF;
        state.run = false;
        state.ring.data.clear();
        state.ring.start = state.from;
        state.clock = Clock {
            epoch: state.epoch,
            sample: state.from,
            at: Instant::now(),
            running: false,
            primed: false,
        };
        self.shared.wake.notify_all();
        state.epoch
    }

    /// Swaps in a plan that sounds the same before timeline sample `from`, without touching the
    /// device or its clock. Anything already mixed past `from` is mixed again.
    pub fn update(&self, plan: Arc<Plan>, from: i64) {
        let mut state = lock(&self.shared.state);
        let keep = from.saturating_sub(state.ring.start).max(0) as usize;
        if keep < state.ring.data.len() {
            state.ring.data.truncate(keep);
            state.remixed += 1;
        }
        state.levels = plan.levels;
        state.plan = plan;
        self.shared.wake.notify_all();
    }

    pub fn run(&self, run: bool) {
        lock(&self.shared.state).run = run;
    }

    /// Closes the game and song decoders. The mixed samples already buffered stay, so Play does
    /// not wait for a reopen.
    pub fn release(&self) {
        lock(&self.shared.state).released += 1;
        self.shared.wake.notify_all();
    }

    pub fn set_levels(&self, levels: Levels) {
        lock(&self.shared.state).levels = levels;
    }

    /// The volume this app plays at. Heard within the device buffer, ramped, and nothing else
    /// changes: not the plan, the position or what is mixed.
    pub fn set_volume(&self, volume: f32) {
        lock(&self.shared.state).volume = volume.clamp(0.0, 1.0);
    }

    pub fn clock(&self) -> Clock {
        lock(&self.shared.state).clock
    }

    /// Measurement only: consumes the ring up to timeline `frame` as playback would, so the
    /// mixer keeps producing the following blocks without an audio device or a seek.
    #[cfg(test)]
    pub(crate) fn advance_to(&self, frame: i64) {
        let target = frame * SPF;
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut state = lock(&self.shared.state);
        assert!(
            state.ring.start <= target,
            "advance_to({frame}) behind ring start {}",
            state.ring.start
        );
        while state.ring.start < target {
            let drop = ((target - state.ring.start) as usize).min(state.ring.data.len());
            if drop > 0 {
                state.ring.data.drain(..drop);
                state.ring.start += drop as i64;
                self.shared.wake.notify_all();
            }
            if state.ring.start >= target {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the mixer did not reach frame {frame} (ring start {})",
                state.ring.start
            );
            state = self
                .shared
                .wake
                .wait_timeout(state, Duration::from_millis(10))
                .unwrap()
                .0;
        }
    }

    #[cfg(test)]
    pub(crate) fn mixed_samples(&self, frame: i64, count: usize) -> Vec<[f32; 2]> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = lock(&self.shared.state);
        assert_eq!(
            state.ring.start,
            frame * SPF,
            "buffer starts at the wrong frame"
        );
        while state.ring.data.len() < count {
            assert!(
                Instant::now() < deadline,
                "the mixer did not fill the buffer"
            );
            state = self
                .shared
                .wake
                .wait_timeout(state, Duration::from_millis(10))
                .unwrap()
                .0;
        }
        let mut master = Master {
            gain: 1.0,
            levels: None,
        };
        state
            .ring
            .data
            .iter()
            .take(count)
            .enumerate()
            .map(|(i, &value)| {
                let mixed = master.sample(
                    &state.plan,
                    state.levels,
                    state.ring.start + i as i64,
                    value,
                );
                monitor(mixed, &mut { state.volume }, state.volume)
            })
            .collect()
    }

    /// Audio underruns and the notice to show. A song problem takes precedence over a missing
    /// output device since it is the one that names a file.
    pub fn diagnostics(&self) -> (u64, Option<AudioNotice>) {
        let state = lock(&self.shared.state);
        let notice = if state.song_notice {
            Some(AudioNotice::SongUnreadable)
        } else if state.device_notice {
            Some(AudioNotice::NoOutput)
        } else {
            None
        };
        (state.underruns, notice)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        lock(&self.shared.state).quit = true;
        self.shared.wake.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn mix(shared: &Shared) {
    if mf::init_thread().is_err() {
        return;
    }
    let mut readers: Vec<Pcm> = Vec::new();
    let mut song: Option<Pcm> = None;
    let mut song_epoch = None;
    let mut block = Vec::new();
    let mut released = 0;
    #[cfg(test)]
    let slow_ms: u64 = std::env::var("BORNCUT_CLOCK_SLOW_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    #[cfg(test)]
    let stall_frame: Option<i64> = std::env::var("BORNCUT_CLOCK_STALL_FRAME")
        .ok()
        .and_then(|value| value.parse().ok());
    #[cfg(test)]
    let stall_ms: u64 = std::env::var("BORNCUT_CLOCK_STALL_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    #[cfg(test)]
    let mut stalled = false;
    loop {
        let (plan, epoch, remixed, at) = {
            let mut state = lock(&shared.state);
            loop {
                if state.quit {
                    return;
                }
                if released != state.released {
                    released = state.released;
                    readers.clear();
                    song = None;
                }
                let at = state.ring.start + state.ring.data.len() as i64;
                if state.ring.data.len() < AHEAD && at < state.plan.total * SPF {
                    break (Arc::clone(&state.plan), state.epoch, state.remixed, at);
                }
                state = shared
                    .wake
                    .wait_timeout(state, Duration::from_millis(20))
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
            }
        };
        #[cfg(test)]
        {
            if let Some(frame) = stall_frame
                && !stalled
                && at / SPF >= frame
            {
                stalled = true;
                thread::sleep(Duration::from_millis(stall_ms));
            }
            if slow_ms > 0 {
                thread::sleep(Duration::from_millis(slow_ms));
            }
        }
        let Some(index) = plan.clip_at(at / SPF) else {
            // Past the end of a shorter plan.
            continue;
        };
        let clip = &plan.clips[index];
        let count = BLOCK.min((clip.start + clip.frames) * SPF - at) as usize;
        block.clear();
        block.resize(count, [0.0f32; 4]);
        let reading = Instant::now();
        if clip.has_audio {
            let reader = cached(&mut readers, &clip.path);
            let gain = clip.audio.gain(100) as f32;
            let ramp = borncut_core::model::SHOT_GAIN_RAMP.min(clip.frames * SPF / 2);
            let fade_in = index > 0 && plan.clips[index - 1].audio.gain(100) as f32 != gain;
            let fade_out = plan.clips.get(index + 1).is_some_and(|next| next.audio.gain(100) as f32 != gain);
            reader.read(
                (clip.source_in - clip.start) * SPF + at,
                count,
                |i, value| {
                    let sample = at + i as i64 - clip.start * SPF;
                    let envelope = if fade_in && sample < ramp {
                        sample as f32 / ramp as f32
                    } else if fade_out && clip.frames * SPF - sample <= ramp {
                        (clip.frames * SPF - sample) as f32 / ramp as f32
                    } else {
                        1.0
                    };
                    block[i][0] = value[0] * gain * envelope;
                    block[i][1] = value[1] * gain * envelope;
                },
            );
        }
        let game_us = reading.elapsed().as_micros();
        let mut song_failed = false;
        if song_epoch != Some((epoch, remixed)) {
            // A reused Media Foundation reader can return no samples after a successful
            // backward seek. Start each song playback position with a fresh reader.
            song = None;
            song_epoch = Some((epoch, remixed));
        }
        if let Some(music) = &plan.song {
            if song.as_ref().is_none_or(|pcm| pcm.path != music.path) {
                let opening = Instant::now();
                song = Some(Pcm::open(&music.path));
                trace::event(format_args!(
                    "song open_us={}",
                    opening.elapsed().as_micros()
                ));
            }
            if let Some(pcm) = song.as_mut() {
                let from = (music.offset * RATE as f64).round() as i64 + at;
                pcm.read(from, count, |i, value| {
                    block[i][2] = value[0];
                    block[i][3] = value[1];
                });
                song_failed = pcm.failed;
            }
        }
        trace::event(format_args!(
            "mix at={at} count={count} game_read_us={game_us} total_read_us={}",
            reading.elapsed().as_micros()
        ));
        let mut state = lock(&shared.state);
        // A block mixed from a plan that has since been swapped is mixed again.
        if state.epoch == epoch && Arc::ptr_eq(&state.plan, &plan) {
            state.song_notice = song_failed;
            state.ring.data.extend(&block);
        }
    }
}

fn cached<'a>(readers: &'a mut Vec<Pcm>, path: &Path) -> &'a mut Pcm {
    let reader = match readers.iter().position(|reader| reader.path == path) {
        Some(index) => readers.remove(index),
        None => {
            readers.truncate(READERS - 1);
            Pcm::open(path)
        }
    };
    readers.insert(0, reader);
    &mut readers[0]
}

/// Length of the glide to a new level: a hard step in the middle of a wave is heard as a click.
const LEVEL_RAMP: usize = RATE as usize / 100;

/// The preview volume on one mixed sample, gliding from `heard` to `target` so that a change in
/// the middle of a wave does not click.
fn monitor(sample: [f32; 2], heard: &mut f32, target: f32) -> [f32; 2] {
    let step = 1.0 / LEVEL_RAMP as f32;
    *heard += (target - *heard).clamp(-step, step);
    [sample[0] * *heard, sample[1] * *heard]
}

/// Applies levels, the song's out-fade and a peak limiter, as the export's mix does.
struct Master {
    gain: f32,
    /// The levels in use; `None` until the first sample, which takes its levels at once.
    levels: Option<Levels>,
}

impl Master {
    fn sample(&mut self, plan: &Plan, target: Levels, at: i64, value: [f32; 4]) -> [f32; 2] {
        let step = 1.0 / LEVEL_RAMP as f32;
        let levels = self.levels.get_or_insert(target);
        levels.game += (target.game - levels.game).clamp(-step, step);
        levels.music += (target.music - levels.music).clamp(-step, step);
        let levels = *levels;
        if plan.song.is_none() && !plan.limit_game {
            return [value[0] * levels.game, value[1] * levels.game];
        }
        let music = levels.music * plan.fade_gain(at as f64 / RATE as f64);
        let left = value[0] * levels.game + value[2] * music;
        let right = value[1] * levels.game + value[3] * music;
        let peak = left.abs().max(right.abs());
        let target = if peak > CEILING { CEILING / peak } else { 1.0 };
        // Instant attack, about 50 ms release.
        self.gain = if target < self.gain {
            target
        } else {
            self.gain + (target - self.gain) / (RATE as f32 * 0.05)
        };
        [left * self.gain, right * self.gain]
    }
}

/// How often a missing output, or a changed default one, is looked for.
const DEVICE_CHECK: Duration = Duration::from_secs(1);

/// Whether the output has to be (re)opened: there is none and it is time to look again or Play
/// was just pressed, or Windows now has another default.
fn should_reopen(
    open: Option<&str>,
    default: Option<&str>,
    since_check: Duration,
    pressed_play: bool,
) -> bool {
    match open {
        None => pressed_play || since_check >= DEVICE_CHECK,
        Some(open) => {
            since_check >= DEVICE_CHECK && default.is_some_and(|default| default != open)
        }
    }
}

/// The id of the output Windows plays on now.
fn default_output() -> Option<String> {
    unsafe {
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        endpoint_id(&devices.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?)
    }
}

unsafe fn endpoint_id(device: &IMMDevice) -> Option<String> {
    unsafe {
        let raw = device.GetId().ok()?;
        let id = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        id
    }
}

struct Device {
    id: String,
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    frequency: f64,
    size: u32,
    event: windows::Win32::Foundation::HANDLE,
}

impl Device {
    fn open() -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let id = endpoint_id(&device).unwrap_or_default();
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: 3, // IEEE float
                nChannels: 2,
                nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: RATE as u32 * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                600_000, // 60 ms
                0,
                &format,
                None,
            )?;
            let event = CreateEventW(None, false, false, None)?;
            client.SetEventHandle(event)?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let frequency = clock.GetFrequency()? as f64;
            let size = client.GetBufferSize()?;
            Ok(Self {
                id,
                client,
                render,
                clock,
                frequency,
                size,
                event,
            })
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = windows::Win32::Foundation::CloseHandle(self.event);
        }
    }
}

/// Endpoint activation can block; the caller must not hold the playback state mutex.
fn reopen(device: &mut Option<Device>) {
    *device = None;
    *device = Device::open().ok();
}

fn reset_output_clock(state: &mut State, missing: bool) {
    state.device_notice = missing;
    state.from = state.clock.sample;
    state.clock.running = false;
    state.clock.primed = false;
    state.ring.data.clear();
    state.ring.start = state.from;
}

fn play(shared: &Shared, silent: bool) {
    if mf::init_thread().is_err() {
        return;
    }
    let mut task = 0;
    unsafe {
        let _ = AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task);
    }
    let mut device = if silent {
        None
    } else {
        match Device::open() {
            Ok(device) => Some(device),
            Err(error) => {
                trace::event(format_args!("audio device FAILED error={error}"));
                lock(&shared.state).device_notice = true;
                None
            }
        }
    };
    let mut master = Master {
        gain: 1.0,
        levels: None,
    };
    // The volume in use; `None` until the first sample, which takes it at once.
    let mut heard: Option<f32> = None;
    // Measurement only: set BORNCUT_PLAYBACK_AUDIO_DUMP to a file to capture the device output.
    let mut dump = std::env::var_os("BORNCUT_PLAYBACK_AUDIO_DUMP")
        .and_then(|path| std::fs::File::create(path).ok())
        .map(std::io::BufWriter::new);
    let mut epoch = 0;
    let mut started = false;
    // Without a device the clock runs on the system timer.
    let mut timer: Option<(Instant, i64)> = None;
    let mut checked = Instant::now();
    let mut was_running = false;
    #[cfg(test)]
    let mut play_started: Option<Instant> = None;
    #[cfg(test)]
    let mut injected_change = false;
    loop {
        match &device {
            Some(device) if started => unsafe {
                WaitForSingleObject(device.event, 20);
            },
            _ => thread::sleep(Duration::from_millis(2)),
        }
        let due = !silent && checked.elapsed() >= DEVICE_CHECK;
        let default = if due && device.is_some() {
            default_output()
        } else {
            None
        };
        #[cfg(test)]
        let default = {
            let mut default = default;
            if due
                && device.is_some()
                && !injected_change
                && let Ok(seconds) = std::env::var("BORNCUT_CLOCK_DEVICE_CHANGE_SECS")
                    .ok()
                    .and_then(|value| value.parse::<f64>().ok())
                    .ok_or(())
                && play_started.is_some_and(|started| started.elapsed().as_secs_f64() >= seconds)
            {
                // Simulated default-endpoint change: the next should_reopen sees another id.
                default = Some("simulated-other-output".into());
                injected_change = true;
            }
            default
        };
        let mut state = lock(&shared.state);
        if state.quit {
            return;
        }
        if state.epoch != epoch {
            epoch = state.epoch;
            started = false;
            timer = None;
            master.gain = 1.0;
            master.levels = None;
            heard = None;
            if let Some(device) = &device {
                trace::event(format_args!("audio reset epoch={epoch}"));
                unsafe {
                    let _ = device.client.Stop();
                    let _ = device.client.Reset();
                }
            }
        }
        let pressed_play = state.run && !was_running;
        was_running = state.run;
        #[cfg(test)]
        if pressed_play && play_started.is_none() {
            play_started = Some(Instant::now());
        }
        if !silent {
            let open = device.as_ref().map(|device| device.id.as_str());
            if should_reopen(open, default.as_deref(), checked.elapsed(), pressed_play) {
                let had_device = device.is_some();
                drop(state);
                reopen(&mut device);
                // An unsuccessful retry on an already missing endpoint must not interrupt
                // playback on the fallback timer.
                if had_device || device.is_some() {
                    reset_output_clock(&mut lock(&shared.state), device.is_none());
                    shared.wake.notify_one();
                    started = false;
                    timer = None;
                }
                checked = Instant::now();
                continue;
            } else if due {
                checked = Instant::now();
            }
        }
        let total = state.plan.total * SPF;
        let buffered = state.ring.data.len();
        let primed = buffered >= PRIMED || state.ring.start + buffered as i64 >= total;
        state.clock.primed = primed;
        let mut failed = false;
        if let Some(device) = &device {
            unsafe {
                // Keep the device buffer full whether or not it is running, so Play is immediate.
                let fill = (|| -> Result<()> {
                    if !primed {
                        return Ok(());
                    }
                    let room = device.size - device.client.GetCurrentPadding()?;
                    let count = (room as usize).min(state.ring.data.len());
                    trace::event(format_args!(
                        "audio room={room} count={count} ring={} started={started}",
                        state.ring.data.len()
                    ));
                    if count > 0 {
                        let out = device.render.GetBuffer(count as u32)?;
                        let out = std::slice::from_raw_parts_mut(out.cast::<[f32; 2]>(), count);
                        let plan = Arc::clone(&state.plan);
                        let levels = state.levels;
                        let at = state.ring.start;
                        let volume = state.volume;
                        let heard = heard.get_or_insert(volume);
                        for (i, (out, value)) in out
                            .iter_mut()
                            .zip(state.ring.data.drain(..count))
                            .enumerate()
                        {
                            let mixed = master.sample(&plan, levels, at + i as i64, value);
                            *out = monitor(mixed, heard, volume);
                        }
                        if let Some(dump) = dump.as_mut() {
                            // Measurement only: the mixed output as f32 stereo, as the device gets it.
                            for frame in out.iter() {
                                let _ = dump.write_all(&frame[0].to_le_bytes());
                                let _ = dump.write_all(&frame[1].to_le_bytes());
                            }
                        }
                        device.render.ReleaseBuffer(count as u32, 0)?;
                        state.ring.start += count as i64;
                        shared.wake.notify_all();
                    } else if room == device.size && started && state.ring.start < total {
                        state.underruns += 1;
                        crate::trace::event(format_args!("underrun"));
                    }
                    Ok(())
                })();
                failed = fill.is_err();
                if !failed && state.run && !started && primed {
                    started = device.client.Start().is_ok();
                    trace::event(format_args!("audio start ok={started}"));
                } else if !state.run && started {
                    trace::event(format_args!("audio stop"));
                    let _ = device.client.Stop();
                    started = false;
                }
                let (mut position, mut counter) = (0u64, 0u64);
                #[cfg(test)]
                let (query_started, qpc_freq) = (Instant::now(), qpc_frequency());
                if device
                    .clock
                    .GetPosition(&mut position, Some(&mut counter))
                    .is_ok()
                {
                    let played = (position as f64 / device.frequency * RATE as f64) as i64;
                    state.clock.sample = state.from + played;
                    state.clock.at = Instant::now();
                    state.clock.running = started && position > 0;
                    #[cfg(test)]
                    {
                        let qpc_after = qpc_now();
                        let counter_counts =
                            (counter as i128 * qpc_freq as i128 / 10_000_000) as i64;
                        let qpc_age_us = (qpc_after as f64 - counter_counts as f64)
                            / qpc_freq.max(1) as f64
                            * 1_000_000.0;
                        lock(&CLOCK_SAMPLES).push(ClockSample {
                            at: state.clock.at,
                            query_started,
                            sample: state.clock.sample,
                            position,
                            qpc_age_us,
                            running: state.clock.running,
                        });
                    }
                }
            }
        } else {
            if state.run && primed {
                let (since, base) = *timer.get_or_insert((Instant::now(), state.clock.sample));
                let now = (base + (since.elapsed().as_secs_f64() * RATE as f64) as i64).min(total);
                state.clock.sample = now;
                state.clock.at = Instant::now();
                state.clock.running = true;
            } else {
                timer = None;
                state.clock.running = false;
            }
            let used = (state.clock.sample - state.ring.start).clamp(0, buffered as i64) as usize;
            state.ring.data.drain(..used);
            state.ring.start += used as i64;
        }
        if failed {
            // The output device went away: reopen the current default and resume from here.
            drop(state);
            reopen(&mut device);
            reset_output_clock(&mut lock(&shared.state), device.is_none());
            shared.wake.notify_one();
            started = false;
            timer = None;
            checked = Instant::now();
        }
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn a_missing_or_replaced_output_is_reopened() {
        let (soon, later) = (Duration::from_millis(100), DEVICE_CHECK);
        assert!(!should_reopen(None, None, soon, false));
        assert!(should_reopen(None, None, later, false));
        assert!(should_reopen(None, None, soon, true), "Play looks at once");
        assert!(!should_reopen(Some("speakers"), Some("speakers"), later, true));
        assert!(should_reopen(Some("speakers"), Some("headset"), later, false));
        assert!(!should_reopen(Some("speakers"), None, later, false));
    }

    #[test]
    fn a_failed_output_change_resumes_from_the_clock_without_old_samples() {
        let audio = Audio::new(true);
        let mut state = lock(&audio.shared.state);
        state.clock.sample = 48_000;
        state.clock.running = true;
        state.ring.start = 48_800;
        state.ring.data.push_back([0.5; 4]);
        reset_output_clock(&mut state, true);
        assert!(!state.clock.running && state.device_notice);
        assert_eq!(state.from, 48_000);
        assert_eq!(state.ring.start, 48_000);
        assert!(state.ring.data.is_empty());
        reset_output_clock(&mut state, false);
        assert!(!state.device_notice);
    }
}

#[cfg(test)]
mod song_tests {
    use super::*;

    #[test]
    fn a_level_change_glides_instead_of_stepping() {
        let plan = Plan {
            limit_game: false,
            clips: Vec::new(),
            total: 0,
            song: None,
            levels: Levels {
                game: 1.0,
                music: 1.0,
            },
        };
        let mut master = Master {
            gain: 1.0,
            levels: None,
        };
        let (on, muted) = (
            plan.levels,
            Levels {
                game: 0.0,
                music: 0.0,
            },
        );
        let value = [0.5, 0.5, 0.0, 0.0];
        // The first sample takes its levels at once: Play does not fade in.
        assert_eq!(master.sample(&plan, on, 0, value)[0], 0.5);
        let out: Vec<f32> = (1..=LEVEL_RAMP as i64 + 1)
            .map(|at| master.sample(&plan, muted, at, value)[0])
            .collect();
        let mut previous = 0.5;
        for sample in &out {
            assert!(previous - sample <= 0.5 / LEVEL_RAMP as f32 + 1e-6);
            previous = *sample;
        }
        assert!(out[0] > 0.49);
        assert!(previous.abs() < 1e-3);
    }
    use std::process::Command;

    /// One test file: codec arguments, extension, sample rate, channels, and whether it carries
    /// cover art.
    struct Case {
        name: &'static str,
        codec: &'static [&'static str],
        ext: &'static str,
        rate: u32,
        channels: u32,
        cover: bool,
    }

    const CASES: &[Case] = &[
        Case {
            name: "mp3-44k-stereo",
            codec: &["-c:a", "libmp3lame"],
            ext: "mp3",
            rate: 44_100,
            channels: 2,
            cover: false,
        },
        Case {
            name: "mp3-48k-mono",
            codec: &["-c:a", "libmp3lame"],
            ext: "mp3",
            rate: 48_000,
            channels: 1,
            cover: false,
        },
        Case {
            name: "mp3-cover",
            codec: &["-c:a", "libmp3lame"],
            ext: "mp3",
            rate: 44_100,
            channels: 2,
            cover: true,
        },
        Case {
            name: "m4a-44k-stereo",
            codec: &["-c:a", "aac"],
            ext: "m4a",
            rate: 44_100,
            channels: 2,
            cover: false,
        },
        Case {
            name: "m4a-48k-mono",
            codec: &["-c:a", "aac"],
            ext: "m4a",
            rate: 48_000,
            channels: 1,
            cover: false,
        },
        Case {
            name: "wav-44k-stereo",
            codec: &["-c:a", "pcm_s16le"],
            ext: "wav",
            rate: 44_100,
            channels: 2,
            cover: false,
        },
        Case {
            name: "wav-48k-mono",
            codec: &["-c:a", "pcm_s16le"],
            ext: "wav",
            rate: 48_000,
            channels: 1,
            cover: false,
        },
        Case {
            name: "flac-48k-stereo",
            codec: &["-c:a", "flac"],
            ext: "flac",
            rate: 48_000,
            channels: 2,
            cover: false,
        },
        Case {
            name: "ogg-44k-stereo",
            codec: &["-c:a", "libvorbis"],
            ext: "ogg",
            rate: 44_100,
            channels: 2,
            cover: false,
        },
        Case {
            name: "ogg-48k-mono",
            codec: &["-c:a", "libvorbis"],
            ext: "ogg",
            rate: 48_000,
            channels: 1,
            cover: false,
        },
        Case {
            name: "opus-48k-stereo",
            codec: &["-c:a", "libopus"],
            ext: "opus",
            rate: 48_000,
            channels: 2,
            cover: false,
        },
        Case {
            name: "opus-44k-mono",
            codec: &["-c:a", "libopus"],
            ext: "opus",
            rate: 44_100,
            channels: 1,
            cover: false,
        },
    ];

    /// Writes a 2 s 440 Hz tone in the case's format with the bundled FFmpeg. `None` when FFmpeg
    /// or the codec is unavailable, so the test skips that case with a message.
    fn make(ffmpeg: &Path, dir: &Path, case: &Case) -> Option<PathBuf> {
        let out = dir.join(format!("{}.{}", case.name, case.ext));
        let mut command = Command::new(ffmpeg);
        command.args(["-y", "-hide_banner", "-loglevel", "error"]);
        command.args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:sample_rate={}:duration=2", case.rate),
        ]);
        if case.cover {
            let cover = dir.join("cover.jpg");
            let made = Command::new(ffmpeg)
                .args([
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=red:s=64x64",
                    "-frames:v",
                    "1",
                ])
                .arg(&cover)
                .status()
                .ok()?;
            if !made.success() {
                return None;
            }
            command.arg("-i").arg(&cover);
            command.args([
                "-map",
                "0:a",
                "-map",
                "1:v",
                "-c:v",
                "mjpeg",
                "-disposition:v",
                "attached_pic",
                "-id3v2_version",
                "3",
            ]);
        }
        command.args(["-ac", &case.channels.to_string()]);
        command.args(case.codec);
        command.arg(&out);
        let made = command.status().ok()?;
        (made.success() && out.exists()).then_some(out)
    }

    /// Peak absolute sample of one second taken from the middle of the file.
    fn peak_of(path: &Path) -> (f32, bool) {
        let mut pcm = Pcm::open(path);
        let mut peak = 0.0f32;
        pcm.read(RATE / 2, RATE as usize, |_, value| {
            peak = peak.max(value[0].abs()).max(value[1].abs());
        });
        (peak, pcm.failed)
    }

    #[test]
    fn every_listed_format_reads_audible_samples() {
        let Some(ffmpeg) = find_ffmpeg() else {
            eprintln!("skipped: ffmpeg not found beside the test or on PATH");
            return;
        };
        // The mixer thread starts Media Foundation; a test thread has to do the same.
        mf::init_thread().unwrap();
        let dir = std::env::temp_dir().join(format!("borncut-song-formats-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut checked = 0;
        for case in CASES {
            let Some(path) = make(&ffmpeg, &dir, case) else {
                eprintln!("skipped {}: FFmpeg could not write it", case.name);
                continue;
            };
            let mut pcm = Pcm::open(&path);
            let decoder = if pcm.source.as_ref().is_some_and(Source::is_fallback) {
                "ffmpeg"
            } else {
                "media-foundation"
            };
            let mut peak = 0.0f32;
            pcm.read(RATE / 2, RATE as usize, |_, value| {
                peak = peak.max(value[0].abs()).max(value[1].abs());
            });
            eprintln!(
                "{:<18} decoder={decoder:<17} peak={peak:.3} failed={}",
                case.name, pcm.failed
            );
            assert!(!pcm.failed, "{}: the song was marked unreadable", case.name);
            assert!(peak > 0.05, "{}: expected a tone, peak {peak}", case.name);

            // The same file through the FFmpeg fallback, which the Media Foundation pass never uses.
            let mut forced = Pcm {
                path: path.clone(),
                source: Some(Source::Ffmpeg(FfmpegStream::new(ffmpeg.clone(), &path))),
                base: 0,
                data: VecDeque::new(),
                ended: true,
                failed: false,
                gain: 1.0,
            };
            let mut fallback_peak = 0.0f32;
            forced.read(RATE / 2, RATE as usize, |_, value| {
                fallback_peak = fallback_peak.max(value[0].abs()).max(value[1].abs());
            });
            eprintln!(
                "{:<18} ffmpeg-fallback peak={fallback_peak:.3} failed={}",
                case.name, forced.failed
            );
            assert!(!forced.failed, "{}: the FFmpeg fallback failed", case.name);
            assert!(
                fallback_peak > 0.05,
                "{}: fallback expected a tone, peak {fallback_peak}",
                case.name
            );
            // Playback and export must agree in level, whichever decoder reads the song.
            assert!(
                (peak - fallback_peak).abs() < 0.01,
                "{}: Media Foundation peak {peak:.3} vs FFmpeg {fallback_peak:.3}",
                case.name
            );
            checked += 1;
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            checked > 0,
            "no format could be written, so nothing was checked"
        );
    }

    #[test]
    fn missing_song_is_reported_as_unreadable() {
        let Some(_) = find_ffmpeg() else {
            eprintln!("skipped: ffmpeg not found");
            return;
        };
        mf::init_thread().unwrap();
        let missing = std::env::temp_dir().join("borncut-no-such-song.mp3");
        let (peak, failed) = peak_of(&missing);
        assert_eq!(peak, 0.0);
        assert!(
            failed,
            "a song neither decoder can open must set the notice"
        );
    }
}

#[cfg(test)]
mod volume_tests {
    use super::*;

    #[test]
    fn the_preview_volume_glides_and_scales() {
        let mut heard = 1.0;
        let out: Vec<f32> = (0..600)
            .map(|_| monitor([0.8, -0.8], &mut heard, 0.0)[0])
            .collect();
        let step = 0.8 / LEVEL_RAMP as f32;
        assert!(out.windows(2).all(|w| (w[0] - w[1]).abs() <= step * 1.01));
        assert!(out[LEVEL_RAMP / 2] > 0.3 && out[LEVEL_RAMP + 1].abs() < 1e-4);
        let mut heard = 0.4;
        assert_eq!(monitor([0.5, -0.25], &mut heard, 0.4), [0.2, -0.1]);
    }

    fn plan_of(dir: &Path, source: &str, frames: i64) -> Option<Arc<Plan>> {
        let ffmpeg = borncut_core::find_ffmpeg()?;
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("sound.wav");
        let made = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", source])
            .args(["-t", "10", "-ac", "2", "-ar", "48000"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        Some(Arc::new(Plan {
            limit_game: false,
            clips: vec![crate::Clip {
                audio: Default::default(),
                path,
                start: 0,
                frames,
                source_in: 0,
                has_audio: true,
            }],
            total: frames,
            song: None,
            levels: Levels {
                game: 1.0,
                music: 1.0,
            },
        }))
    }

    #[test]
    fn the_engine_output_follows_the_volume() {
        let dir = std::env::temp_dir().join(format!("borncut-volume-{}", std::process::id()));
        let Some(plan) = plan_of(&dir, "sine=frequency=440", 300) else {
            return;
        };
        let audio = Audio::new(true);
        audio.prepare(plan, 0);
        let level = |volume: f32| {
            audio.set_volume(volume);
            let heard = audio.mixed_samples(0, 9600);
            (heard.iter().map(|s| s[0] * s[0]).sum::<f32>() / heard.len() as f32).sqrt()
        };
        let full = level(1.0);
        assert!(full > 0.05, "{full}");
        let half = level(0.5);
        assert!((half / full - 0.5).abs() < 1e-3, "{half} of {full}");
        assert_eq!(level(0.0), 0.0);
        println!("output rms: 100 % {full:.4}, 50 % {half:.4}, 0 % 0");
        drop(audio);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dragging_the_volume_while_playing_never_starves_the_device() {
        let dir = std::env::temp_dir().join(format!("borncut-drag-{}", std::process::id()));
        // Silent content, on the real output device.
        let Some(plan) = plan_of(&dir, "anullsrc=r=48000:cl=stereo", 300) else {
            return;
        };
        let audio = Audio::new(false);
        audio.prepare(plan, 0);
        audio.run(true);
        for i in 0..1500 {
            audio.set_volume((i % 100) as f32 / 100.0);
            thread::sleep(Duration::from_millis(1));
        }
        let (underruns, notice) = audio.diagnostics();
        let clock = audio.clock();
        println!("underruns {underruns}, played {} samples", clock.sample);
        assert_eq!(underruns, 0);
        assert!(notice.is_some() || clock.sample > 48_000);
        drop(audio);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod reader_reuse_tests {
    use super::*;

    fn rms(samples: &[[f32; 2]]) -> f32 {
        (samples.iter().map(|s| s[0] * s[0] + s[1] * s[1]).sum::<f32>() / (samples.len() * 2) as f32).sqrt()
    }

    fn read(pcm: &mut Pcm, from: i64, count: usize) -> Vec<[f32; 2]> {
        let mut out = vec![[0.0f32; 2]; count];
        pcm.read(from, count, |i, value| out[i] = value);
        out
    }

    /// Media Foundation can report end of stream after seeking a reader that was already used.
    /// The game reader is cached across shots, so a shot after a seek must still have sound.
    #[test]
    fn a_reused_reader_keeps_game_audio_after_a_backward_seek() {
        let Some(ffmpeg) = borncut_core::find_ffmpeg() else {
            return;
        };
        let _ = mf::init_thread();
        let dir = PathBuf::from(
            std::env::var_os("BORNCUT_DATA_DIR").unwrap_or_else(|| std::env::temp_dir().into()),
        )
        .join(format!("reader-reuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.m4a");
        let status = Command::new(&ffmpeg)
            .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=110")
            .args(["-c:a", "aac", "-b:a", "192k"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let mut pcm = Pcm::open(&path);
        assert!(!pcm.failed);
        let first = read(&mut pcm, 7 * RATE, 4800);
        let far = read(&mut pcm, 100 * RATE, 4800);
        let again = read(&mut pcm, 7 * RATE, 4800);
        let ahead = read(&mut pcm, 7 * RATE + 4800, 4800);
        assert!(rms(&first) > 0.02, "first read silent");
        assert!(rms(&far) > 0.02, "forward seek silent");
        assert!(rms(&again) > 0.02, "backward seek silent");
        assert!(rms(&ahead) > 0.02, "read after backward seek silent");
        for (a, b) in first.iter().zip(&again) {
            assert!((a[0] - b[0]).abs() < 0.01, "content changed after backward seek");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
