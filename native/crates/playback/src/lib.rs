//! Montage preview that plays the original files: hardware decode with the next clips decoded
//! ahead, one swap chain kept across cuts, and the audio device as the clock.

mod audio;
mod blank;
#[cfg(test)]
mod engine_tests;
mod mf;
mod pacing;
pub mod plan;
mod scrub;
#[cfg(test)]
mod song_preview_tests;
#[cfg(test)]
mod sync_measure;
mod surface;
mod trace;
mod video;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::System::Memory::{
    CreateMemoryResourceNotification, LowMemoryResourceNotification,
    QueryMemoryResourceNotification,
};
use windows::core::{Error, IUnknown, Interface, Result};

use audio::Audio;
pub use audio::AudioNotice;

/// Adds a line to the playback trace (see `BORNCUT_PLAYBACK_TRACE`), on the same clock as the
/// presents, so input can be measured against the pictures it produced.
pub fn mark(text: &str) {
    trace::event(format_args!("mark {text}"));
}

/// Refresh rate of the display the composition runs on, from DWM (`None` if DWM gives no timing).
pub fn display_refresh_hz() -> Option<f64> {
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(windows::Win32::Foundation::HWND::default(), &mut info) }
        .ok()?;
    let rate = info.rateRefresh;
    (rate.uiDenominator != 0).then(|| f64::from(rate.uiNumerator) / f64::from(rate.uiDenominator))
}
use pacing::Pacer;
pub use plan::{Clip, FPS, Levels, Plan, Song};
pub use scrub::ScrubTarget;
use plan::{RATE, SPF};
pub use surface::Capture;
use surface::Surface;
use video::{Gpu, Picture, Slot, lock};

/// Decoders: the clip on screen and the next two.
const SLOTS: usize = 3;
/// Frames a decoder may skip forward through instead of seeking.
const NEAR: i64 = 20;
/// Latency and delivery samples kept for the probe.
const STATS: usize = 60 * 60 * 10;

/// One presented picture.
#[derive(Clone, Copy, Debug)]
pub struct Presented {
    pub at: Instant,
    pub frame: i64,
    /// The decoder had not reached `frame`, so an older picture was shown.
    pub late: bool,
    /// Audio clock when presented, in seconds.
    pub audio: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub playing: bool,
    /// Timeline frame at the playhead.
    pub frame: i64,
    /// The picture for `frame` is on screen.
    pub shown: bool,
    pub ended: bool,
    pub error: Option<String>,
    /// Pictures presented since the engine started.
    pub presented: u64,
    /// Time from Play to the first moving frame.
    pub start_latency: Option<Duration>,
    /// Time from the last load or seek to its picture.
    pub seek_latency: Option<Duration>,
    pub underruns: u64,
    /// Set while audio cannot be heard as expected (no output, or the song cannot be read).
    pub audio_notice: Option<AudioNotice>,
    /// The graphics device is gone. This engine draws nothing more; build a new one.
    pub lost: bool,
}

enum Command {
    Load(Arc<Plan>, i64),
    Update(Arc<Plan>),
    Levels(Levels, bool),
    Volume(f32),
    Play,
    Pause,
    Seek(i64),
    Scrub(i64, Option<ScrubTarget>),
    EditPicture(Clip, i64, Option<ScrubTarget>, bool),
    ScrubWake,
    Release,
    Warm,
    Resize(f64, f64, f32, f32),
    Capture(Sender<Option<Capture>>),
    Wake,
    Quit,
}

#[derive(Default)]
struct Shared {
    status: Mutex<Status>,
    stats: Mutex<Vec<Presented>>,
    woken: AtomicBool,
    /// Frame position at the last vertical blank while playing, and when it was read.
    head: Arc<Mutex<Option<(f64, Instant)>>>,
}

/// Where playback is, for drawing a playhead on another thread. Cheap to clone and to read.
#[derive(Clone)]
pub struct PlayheadClock(Arc<Mutex<Option<(f64, Instant)>>>);

impl PlayheadClock {
    /// The timeline frame position now, from the audio clock; `None` unless playing.
    pub fn position(&self) -> Option<f64> {
        let (frame, at) = (*lock(&self.0))?;
        // Carried on from the last vertical blank, but never far past a stalled presenter.
        Some(frame + at.elapsed().as_secs_f64().min(0.05) * FPS as f64)
    }
}

/// Opens the decoders again after a release, ahead of Play. Cheap when nothing was released.
#[derive(Clone)]
pub struct Warmer(Sender<Command>);

impl Warmer {
    pub fn warm(&self) {
        let _ = self.0.send(Command::Warm);
    }
}

pub struct Engine {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    swap_chain: IDXGISwapChain1,
    thread: Option<JoinHandle<()>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Skip hardware decoding.
    pub software: bool,
    /// Run without an audio device; the system timer is the clock.
    pub silent: bool,
}

impl Engine {
    pub fn new(options: Options) -> Result<Self> {
        mf::init_thread()?;
        // Decoding and drawing run on separate devices (see `video::shared_entry`).
        let present = create_present_gpu()?;
        let gpu = Gpu {
            present: Some(present.device.clone()),
            ..create_gpu(options.software)?
        };
        let surface = Surface::new(present)?;
        let swap_chain = surface.swap_chain();
        log_display("engine");
        let shared = Arc::new(Shared::default());
        let (commands, inbox) = mpsc::channel();
        let worker = Arc::clone(&shared);
        let waker = commands.clone();
        let thread = thread::spawn(move || {
            Presenter::new(gpu, surface, worker, inbox, waker, options).run();
        });
        Ok(Self {
            commands,
            shared,
            swap_chain,
            thread: Some(thread),
        })
    }

    pub fn swap_chain(&self) -> Option<IUnknown> {
        self.swap_chain.cast().ok()
    }

    pub fn playhead_clock(&self) -> PlayheadClock {
        PlayheadClock(Arc::clone(&self.shared.head))
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Replaces the montage and shows `frame`. Keeps playing if it was playing.
    pub fn load(&self, plan: Plan, frame: i64) {
        self.send(Command::Load(Arc::new(plan), frame));
    }

    /// Replaces the montage without moving the playhead. While playing, a change that only lies
    /// ahead (clips appended by an import) leaves the picture, the sound and the decoders alone.
    pub fn update(&self, plan: Plan) {
        self.send(Command::Update(Arc::new(plan)));
    }

    /// Changes the mix gains. A mute toggle also discards already queued device samples.
    pub fn set_levels(&self, levels: Levels, flush: bool) {
        self.send(Command::Levels(levels, flush));
    }

    /// The preview volume, 0 to 1: what this app plays, never what it exports.
    pub fn set_volume(&self, volume: f32) {
        self.send(Command::Volume(volume));
    }

    pub fn play(&self) {
        {
            let mut status = lock(&self.shared.status);
            status.playing = true;
            status.ended = false;
            status.error = None;
            status.start_latency = None;
        }
        self.send(Command::Play);
    }

    pub fn pause(&self) {
        lock(&self.shared.status).playing = false;
        self.send(Command::Pause);
    }

    /// Closes the decoders of a montage that is not on screen (another page). The next seek,
    /// Play or warm opens them again.
    pub fn release(&self) {
        self.send(Command::Release);
    }

    /// A handle that reports signs of use, for a pointer handler.
    pub fn warmer(&self) -> Warmer {
        Warmer(self.commands.clone())
    }

    pub fn seek(&self, frame: i64) {
        {
            let mut status = lock(&self.shared.status);
            status.frame = frame;
            status.shown = false;
            status.ended = false;
            status.error = None;
            status.seek_latency = None;
        }
        self.send(Command::Seek(frame));
    }

    pub fn scrub(&self, frame: i64, prepared: Option<ScrubTarget>) {
        self.send(Command::Scrub(frame, prepared));
    }

    /// Preview a source frame without changing the montage or touching the audio plan.
    pub fn edit_picture(&self, clip: Clip, frame: i64, prepared: Option<ScrubTarget>, nearby: bool) {
        self.send(Command::EditPicture(clip, frame, prepared, nearby));
    }

    pub fn resize(&self, width: f64, height: f64, scale_x: f32, scale_y: f32) {
        self.send(Command::Resize(width, height, scale_x, scale_y));
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    pub fn take_stats(&self) -> Vec<Presented> {
        std::mem::take(&mut lock(&self.shared.stats))
    }

    /// The picture on screen, read back from the GPU.
    pub fn capture(&self) -> Option<Capture> {
        let (sender, receiver) = mpsc::channel();
        self.send(Command::Capture(sender));
        receiver.recv_timeout(Duration::from_secs(5)).ok().flatten()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// /// Writes the composition refresh period to the trace, so the pacing can be read against it.
fn log_display(when: &str) {
    if !trace::enabled() {
        return;
    }
    match display_refresh_hz().map(f64::recip) {
        Some(period) => trace::event(format_args!(
            "display at={when} refresh_hz={:.3} period_us={:.1}",
            1.0 / period,
            period * 1_000_000.0
        )),
        None => trace::event(format_args!("display at={when} refresh unknown")),
    }
}

fn create_gpu(software: bool) -> Result<Gpu> {
    let create = |driver, flags| -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        device
            .zip(context)
            .ok_or_else(|| Error::new(E_FAIL, "Direct3D returned no device."))
    };
    let (device, context) = create(
        D3D_DRIVER_TYPE_HARDWARE,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    )
    .or_else(|_| create(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
    unsafe {
        let _ = device
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
    }
    let manager = (!software)
        .then(|| -> Result<IMFDXGIDeviceManager> {
            let (mut token, mut manager) = (0, None);
            unsafe {
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager: IMFDXGIDeviceManager = manager.ok_or_else(Error::empty)?;
                manager.ResetDevice(&device, token)?;
                Ok(manager)
            }
        })
        .and_then(Result::ok);
    Ok(Gpu {
        device,
        context,
        manager,
        present: None,
    })
}

/// A device for drawing only. It never runs Media Foundation, so its lock is never held by a
/// decode.
fn create_present_gpu() -> Result<Gpu> {
    let create = |driver, flags| -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        device
            .zip(context)
            .ok_or_else(|| Error::new(E_FAIL, "Direct3D returned no device."))
    };
    let (device, context) = create(
        D3D_DRIVER_TYPE_HARDWARE,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    )
    .or_else(|_| create(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
    Ok(Gpu {
        device,
        context,
        manager: None,
        present: None,
    })
}

struct Decoder {
    slot: Slot,
    /// Clip being decoded and the clip frame the job started at.
    job: Option<(Clip, i64)>,
    /// Last clip frame the presenter consumed from this job.
    at: i64,
    /// The job was released; `job` still names the file the worker may have kept open.
    released: bool,
}

struct Presenter {
    surface: Surface,
    decode_device: ID3D11Device,
    shared: Arc<Shared>,
    inbox: Receiver<Command>,
    decoders: Vec<Decoder>,
    audio: Audio,
    plan: Arc<Plan>,
    playing: bool,
    /// Audio epoch of the current restart.
    epoch: u64,
    /// The audio device has been asked to run for this epoch.
    running: bool,
    /// Timeline frame to show.
    frame: i64,
    start_frame: i64,
    picture: Option<Arc<Picture>>,
    /// Timeline frame currently on screen, when its picture is current.
    drawn: Option<i64>,
    redraw: bool,
    play_requested: Option<Instant>,
    seek_requested: Option<Instant>,
    /// An explicit paused seek needs only its target, not speculative decoding of later cuts.
    paused_seek: bool,
    live_levels_changed: bool,
    /// Decoders are closed; nothing is reopened until there is a sign of use.
    released: bool,
    /// Open the following clips too once the sought frame is on screen.
    warm_after: bool,
    scrub_worker: scrub::Worker,
    scrub_generation: u64,
    scrub_picture: Option<Arc<scrub::Still>>,
    edit_picture: Option<(Clip, i64)>,
    edit_decoder: Option<usize>,
    edit_step: i64,
    edit_nearby: bool,
    audio_dirty: bool,
    /// The last sign of use.
    used: Instant,
    memory: LowMemory,
    idle_release: Duration,
    pacer: Pacer,
    blank: blank::Blank,
    started: Instant,
}

impl Presenter {
    fn new(
        gpu: Gpu,
        surface: Surface,
        shared: Arc<Shared>,
        inbox: Receiver<Command>,
        waker: Sender<Command>,
        options: Options,
    ) -> Self {
        let decoders = (0..SLOTS)
            .map(|_| {
                let waker = waker.clone();
                let flag = Arc::clone(&shared);
                Decoder {
                    slot: Slot::new(gpu.clone(), move || {
                        if !flag.woken.swap(true, Ordering::SeqCst) {
                            let _ = waker.send(Command::Wake);
                        }
                    }),
                    job: None,
                    at: 0,
                    released: false,
                }
            })
            .collect();
        Self {
            surface,
            decode_device: gpu.device.clone(),
            shared,
            inbox,
            decoders,
            audio: Audio::new(options.silent),
            plan: Arc::new(Plan {
                limit_game: false,
                clips: Vec::new(),
                total: 0,
                song: None,
                levels: Levels {
                    game: 1.0,
                    music: 1.0,
                },
            }),
            playing: false,
            epoch: 0,
            running: false,
            frame: 0,
            start_frame: 0,
            picture: None,
            drawn: None,
            redraw: false,
            play_requested: None,
            seek_requested: None,
            paused_seek: false,
            live_levels_changed: false,
            released: false,
            warm_after: false,
            scrub_worker: scrub::Worker::new(waker.clone()),
            scrub_generation: 0,
            scrub_picture: None,
            edit_picture: None,
            edit_decoder: None,
            edit_step: 0,
            edit_nearby: false,
            audio_dirty: false,
            used: Instant::now(),
            memory: LowMemory::new(),
            // The override is for measurements.
            idle_release: std::env::var("BORNCUT_IDLE_RELEASE_MS")
                .ok()
                .and_then(|value| value.parse().ok())
                .map_or(IDLE_RELEASE, Duration::from_millis),
            pacer: Pacer::default(),
            blank: blank::Blank::new(),
            started: Instant::now(),
        }
    }

    fn run(mut self) {
        loop {
            let first = if self.playing && self.running {
                // One presentation per vertical blank while the sound is running.
                let waiting = Instant::now();
                self.blank.wait();
                trace::event(format_args!(
                    "vblank at_us={} waited_us={}",
                    trace::micros(Instant::now()),
                    waiting.elapsed().as_micros()
                ));
                self.surface.trace_stats();
                self.inbox.try_recv().ok()
            } else {
                let wait = if self.playing { 2 } else { 50 };
                match self.inbox.recv_timeout(Duration::from_millis(wait)) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            let mut commands: Vec<Command> = first.into_iter().collect();
            commands.extend(self.inbox.try_iter());
            self.shared.woken.store(false, Ordering::SeqCst);
            for command in commands {
                match command {
                    Command::Quit => return,
                    Command::Wake => {}
                    Command::Load(plan, frame) => self.load(plan, frame),
                    Command::Update(plan) => self.update(plan),
                    Command::Levels(levels, flush) => self.set_levels(levels, flush),
                    Command::Volume(volume) => self.audio.set_volume(volume),
                    Command::Play => self.play(),
                    Command::Pause => self.pause(),
                    Command::Seek(frame) => self.seek(frame),
                    Command::Scrub(frame, still) => {
                        self.seek_to(frame, true);
                        self.request_scrub(still);
                    }
                    Command::EditPicture(clip, frame, still, nearby) => {
                        trace::event(format_args!("edit wanted source_frame={} file={}", clip.source_in + frame, video::file_tag(&clip.path)));
                        if let Some((previous, at)) = &self.edit_picture {
                            if previous.path != clip.path {
                                self.end_edit();
                            } else if frame != *at {
                                self.edit_step = frame - at;
                            }
                        }
                        self.edit_picture = Some((clip, frame));
                        self.edit_nearby = nearby;
                        self.drawn = None;
                        self.paused_seek = true;
                        self.warm_after = false;
                        self.released = false;
                        self.used = Instant::now();
                        self.request_scrub(still);
                    }
                    Command::ScrubWake => {}
                    Command::Release => self.release(false),
                    Command::Warm => self.warm(),
                    Command::Resize(w, h, sx, sy) => {
                        if self.surface.resize(w, h, sx, sy).is_ok() {
                            self.redraw = true;
                        }
                    }
                    Command::Capture(reply) => {
                        let captured = self
                            .surface
                            .present(self.picture.as_deref(), true)
                            .ok()
                            .flatten();
                        let _ = reply.send(captured);
                    }
                }
            }
            self.accept_scrub_picture();
            self.tick();
        }
    }

    fn clamp(&self, frame: i64) -> i64 {
        frame.clamp(0, (self.plan.total - 1).max(0))
    }

    fn request_scrub(&mut self, still: Option<ScrubTarget>) {
        self.scrub_generation = self.scrub_generation.wrapping_add(1);
        if let Some(still) = still
            && !self.playing
        {
            self.scrub_worker.request(self.scrub_generation, still);
        }
    }

    fn accept_scrub_picture(&mut self) {
        if let Some((generation, still)) = self.scrub_worker.take()
            && generation == self.scrub_generation
            && !self.playing
            && self.drawn != Some(self.frame)
            && self.scrub_picture.as_ref().is_none_or(|shown| shown.tag != still.tag)
            && (self.scrub_picture.is_some() || self.picture.as_ref().is_none_or(|shown| shown.tag != still.tag))
            && self.surface.present_scrub(&still).is_ok()
        {
            trace::event(format_args!("present frame={} local=0 decoded=false pic={}", self.frame, still.tag));
            self.scrub_picture = Some(still);
            self.redraw = false;
        }
    }

    fn load(&mut self, plan: Arc<Plan>, frame: i64) {
        let frame = frame.clamp(0, (plan.total - 1).max(0));
        self.request_scrub(None);
        if self.plan == plan && self.frame == frame && self.edit_picture.is_none() {
            return;
        }
        self.end_edit();
        trace::event(format_args!(
            "load frame={frame} at={} playing={} clips={}->{}",
            self.frame,
            self.playing,
            self.plan.clips.len(),
            plan.clips.len()
        ));
        self.plan = plan;
        self.frame = frame;
        // While stopped this is an edit (a trim drag sends one per move): decode its frame
        // first, and open the following clips once it has settled.
        self.paused_seek = !self.playing;
        self.warm_after = !self.playing;
        self.released = false;
        self.used = Instant::now();
        if self.plan.clips.is_empty() {
            self.live_levels_changed = false;
            self.pause();
            self.picture = None;
        }
        {
            let mut status = lock(&self.shared.status);
            status.frame = frame;
            status.shown = false;
            status.ended = false;
            status.error = None;
            status.seek_latency = None;
        }
        self.restart();
    }

    fn update(&mut self, plan: Arc<Plan>) {
        let differs = self.plan.differs_from(&plan);
        if !self.playing || differs <= self.frame {
            self.load(plan, self.frame);
            return;
        }
        trace::event(format_args!(
            "update at={} differs={differs} clips={}->{}",
            self.frame,
            self.plan.clips.len(),
            plan.clips.len()
        ));
        self.audio
            .update(Arc::clone(&plan), differs.saturating_mul(SPF));
        self.plan = plan;
    }

    fn set_levels(&mut self, levels: Levels, flush: bool) {
        if self.plan.levels == levels {
            return;
        }
        Arc::make_mut(&mut self.plan).levels = levels;
        if flush || !self.playing {
            self.restart();
        } else {
            // Live gain changes apply as samples enter the device buffer; preserve its clock.
            self.audio.set_levels(levels);
            self.live_levels_changed = true;
        }
    }

    fn seek(&mut self, frame: i64) {
        self.seek_to(frame, false);
    }

    /// Forgets decoders that stopped on an error, so the next tick opens their clips again.
    fn retry_failed(&mut self) {
        for decoder in &mut self.decoders {
            if decoder.slot.error().is_some() {
                decoder.slot.release();
                decoder.job = None;
            }
        }
    }

    fn seek_to(&mut self, frame: i64, defer_audio: bool) {
        self.retry_failed();
        self.request_scrub(None);
        self.end_edit();
        self.frame = self.clamp(frame);
        self.paused_seek = !self.playing;
        self.warm_after |= self.released;
        self.released = false;
        self.used = Instant::now();
        trace::event(format_args!("seek cmd frame={}", self.frame));
        if trace::enabled()
            && let Some(index) = self.plan.clip_at(self.frame)
        {
            let clip = &self.plan.clips[index];
            trace::event(format_args!("seek wanted source_frame={} file={}", clip.source_in + self.frame - clip.start, video::file_tag(&clip.path)));
        }
        if self.playing || !defer_audio {
            self.restart();
        } else {
            self.audio_dirty = true;
            self.restart_picture();
        }
    }

    /// Prepares audio at `self.frame`; decoders follow on the next tick.
    fn restart(&mut self) {
        self.prepare_audio();
        self.restart_picture();
    }

    fn restart_picture(&mut self) {
        self.live_levels_changed = false;
        self.running = false;
        self.start_frame = self.frame;
        *lock(&self.shared.head) = None;
        self.drawn = None;
        self.redraw = true;
        self.seek_requested = Some(Instant::now());
    }

    fn prepare_audio(&mut self) {
        self.epoch = self.audio.prepare(Arc::clone(&self.plan), self.frame);
        self.audio_dirty = false;
    }

    fn play(&mut self) {
        if self.plan.clips.is_empty() || self.playing {
            return;
        }
        self.retry_failed();
        if self.frame >= self.plan.total - 1 {
            self.frame = 0;
            self.restart();
        }
        self.end_edit();
        if self.audio_dirty {
            self.prepare_audio();
        }
        self.playing = true;
        self.paused_seek = false;
        self.released = false;
        self.warm_after = false;
        self.start_frame = self.frame;
        self.play_requested = Some(Instant::now());
        lock(&self.shared.status).start_latency = None;
    }

    /// Closes what a stopped montage does not need. With `keep_near`, the decoders of the clip
    /// under the playhead and of the one after it keep their reader and queued frames: Play
    /// starts at once and reaches the first cut without opening a file. The picture on screen
    /// always stays.
    fn release(&mut self, keep_near: bool) {
        if self.playing {
            return;
        }
        let mut keep = [false; SLOTS];
        if keep_near && let Some(current) = self.plan.clip_at(self.frame) {
            for clip in self.plan.clips[current..].iter().take(KEPT) {
                let found = (0..SLOTS).find(|&i| {
                    let decoder = &self.decoders[i];
                    let job = decoder.job.as_ref();
                    !keep[i]
                        && !decoder.released
                        && job.is_some_and(|(job, _)| same_source(job, clip))
                });
                if let Some(i) = found {
                    keep[i] = true;
                }
            }
        }
        for (decoder, keep) in self.decoders.iter_mut().zip(keep) {
            if keep {
                decoder.slot.shrink();
            } else {
                decoder.slot.release();
                decoder.released = true;
            }
        }
        self.audio.release();
        self.released = true;
        self.warm_after = false;
        trace::event(format_args!("release keep_near={keep_near}"));
    }

    fn warm(&mut self) {
        self.used = Instant::now();
        if self.memory.low() {
            return;
        }
        if self.released || self.paused_seek {
            trace::event(format_args!("warm released={}", self.released));
        }
        self.released = false;
        self.paused_seek = false;
    }

    fn pause(&mut self) {
        self.used = Instant::now();
        if self.running {
            log_display("end");
        }
        self.playing = false;
        self.running = false;
        self.play_requested = None;
        *lock(&self.shared.head) = None;
        self.audio.run(false);
        if self.live_levels_changed {
            // The device may still hold old-gain samples when a drag is followed by Pause.
            self.restart();
        }
    }

    /// Whether decoder `i` already produces the frames `clip` needs. The current clip needs
    /// its job to start at or before `local` and to be close behind it; the next clips need a
    /// job that still has its first frame.
    fn serves(&self, i: usize, current: bool, clip: &Clip, local: i64) -> bool {
        let decoder = &self.decoders[i];
        let Some((job, from)) = &decoder.job else {
            return false;
        };
        if decoder.released || !same_source(job, clip) {
            return false;
        }
        if current {
            *from <= local && local >= decoder.at && local - decoder.at <= NEAR
        } else {
            *from == 0 && decoder.at == 0
        }
    }

    /// Gives decoders to the clip at the playhead and the ones after it. Returns the decoder
    /// for the current clip and the clip frame at the playhead.
    fn assign(&mut self) -> Option<(usize, i64)> {
        if self.edit_picture.is_some() && self.edit_nearby {
            return self.assign_edit();
        }
        let (wanted, local) = if let Some((clip, local)) = &self.edit_picture {
            (std::slice::from_ref(clip), *local)
        } else {
            let current = self.plan.clip_at(self.frame)?;
            let local = self.frame - self.plan.clips[current].start;
            let count = if self.paused_seek { 1 } else { SLOTS };
            let end = (current + count).min(self.plan.clips.len());
            (&self.plan.clips[current..end], local)
        };
        let wanted = wanted.to_vec();
        let mut taken = [false; SLOTS];
        let mut own = None;
        let mut missing = Vec::new();
        for (order, clip) in wanted.iter().enumerate() {
            let current = order == 0;
            match (0..SLOTS).find(|&i| !taken[i] && self.serves(i, current, clip, local)) {
                Some(i) => {
                    taken[i] = true;
                    if current {
                        own = Some(i);
                    }
                }
                None => missing.push((current, clip)),
            }
        }
        for (current, clip) in missing {
            // Prefer the decoder that already has this file open, then an idle one.
            // Idle decoders first: a busy one must finish its current read before it can start.
            // Among those, prefer the one that already has this file open.
            let Some(i) = (0..SLOTS).filter(|&i| !taken[i]).max_by_key(|&i| {
                let decoder = &self.decoders[i];
                (
                    !decoder.slot.busy(),
                    decoder
                        .job
                        .as_ref()
                        .is_some_and(|(job, _)| job.path == clip.path),
                )
            }) else {
                break;
            };
            taken[i] = true;
            let from = if current { local } else { 0 };
            trace::event(format_args!(
                "job queued slot={i} from={from} busy={} current={current}",
                self.decoders[i].job.is_some()
            ));
            let decoder = &mut self.decoders[i];
            decoder.slot.start(clip.clone(), from);
            decoder.job = Some((clip.clone(), from));
            decoder.released = false;
            decoder.at = from;
            if current {
                own = Some(i);
            }
        }
        own.map(|i| (i, local))
    }

    fn end_edit(&mut self) {
        self.edit_picture = None;
        self.edit_step = 0;
        if let Some(i) = self.edit_decoder.take() {
            let decoder = &mut self.decoders[i];
            decoder.slot.end_edit();
            // Leave the job's source identity available when choosing a reader.
            decoder.released = true;
        }
    }

    fn assign_edit(&mut self) -> Option<(usize, i64)> {
        let (clip, local) = self.edit_picture.as_ref()?;
        let local = *local;
        let first = self.edit_decoder.is_none();
        let i = *self.edit_decoder.get_or_insert_with(|| {
            (0..SLOTS).max_by_key(|&i| {
                let decoder = &self.decoders[i];
                (decoder.job.as_ref().is_some_and(|(job, _)| job.path == clip.path), !decoder.slot.busy())
            }).expect("at least one decoder")
        });
        let decoder = &mut self.decoders[i];
        if first || (!decoder.slot.busy() && decoder.slot.take_edit(local).is_none()) {
            // Read a span ahead of the cursor in its direction of travel. Backward movement
            // therefore consumes cached exact frames instead of seeking on each move.
            let before = if !first && self.edit_step < 0 {
                (8 + self.edit_step.abs() * 4).min(38)
            } else {
                0
            };
            let from = (local - before).max(0);
            let until = local + if self.edit_step < 0 { 2 } else { 13 };
            trace::event(format_args!("edit window slot={i} wanted={local} from={from} until={until}"));
            decoder.slot.start_edit(clip.clone(), from, until);
            decoder.job = Some((clip.clone(), from));
            decoder.released = false;
        }
        Some((i, local))
    }

    /// Releases after a sustained pause or on low memory, and finishes a rewarm.
    fn manage_memory(&mut self) {
        let low = self.memory.low();
        for decoder in &self.decoders {
            decoder.slot.set_low_memory(low);
        }
        if self.playing {
            self.used = Instant::now();
            return;
        }
        let idle = self.used.elapsed();
        let shown = self.drawn == Some(self.frame);
        if release_due(self.released, idle, low, self.idle_release) && (shown || low) {
            self.release(!low);
        } else if self.warm_after && shown && !low && idle >= WARM_SETTLE {
            self.warm_after = false;
            self.paused_seek = false;
        }
    }

    fn tick(&mut self) {
        self.manage_memory();
        if self.plan.clips.is_empty() {
            if self.redraw {
                let _ = self.surface.present(None, false);
                self.redraw = false;
            }
            return;
        }
        if self.audio_dirty && !self.playing && self.edit_picture.is_none()
            && self.drawn == Some(self.frame) && self.used.elapsed() >= Duration::from_millis(45)
        {
            self.prepare_audio();
        }
        let total = self.plan.total;
        let clock = self.audio.clock();
        let mut audio_seconds = self.frame as f64 / FPS as f64;
        let mut ended = false;
        if self.playing && self.running && clock.epoch == self.epoch && clock.running {
            // Extrapolate from the last device report to the moment of this presentation.
            let elapsed = clock.at.elapsed().as_secs_f64().min(0.1);
            let sample = clock.sample as f64 + elapsed * RATE as f64;
            audio_seconds = sample / RATE as f64;
            let position = sample / SPF as f64;
            if position >= total as f64 {
                ended = true;
            }
            let target = self
                .pacer
                .frame(self.started.elapsed().as_secs_f64(), position);
            self.frame = self.frame.max(target.min(total - 1));
            let head = self.pacer.position().min(total as f64);
            *lock(&self.shared.head) = Some((head, Instant::now()));
        }
        let mut ready = false;
        let mut error = None;
        let mut presented = false;
        if !self.released
            && let Some((i, local)) = self.assign()
        {
            let decoder = &mut self.decoders[i];
            decoder.at = local;
            error = decoder.slot.error();
            let taken = if self.edit_picture.is_some() && self.edit_nearby {
                decoder.slot.take_edit(local).map(|frame| (frame, true))
            } else {
                decoder.slot.take(local)
            };
            if let Some((frame, decoded)) = taken
                && (decoded || !self.paused_seek)
            {
                ready = decoded;
                let changed = self
                    .picture
                    .as_ref()
                    .is_none_or(|p| !Arc::ptr_eq(p, &frame.picture));
                let due = decoded && self.drawn != Some(self.frame);
                if changed || due || self.redraw {
                    self.picture = Some(frame.picture);
                    let call = Instant::now();
                    let shown = self.surface.present(self.picture.as_deref(), false).is_ok();
                    if shown {
                        self.scrub_picture = None;
                        trace::event(format_args!(
                            "present frame={} local={local} decoded={decoded} call_us={} at_us={} queued={} audio={audio_seconds:.4} pic={}",
                            self.frame,
                            call.elapsed().as_micros(),
                            trace::micros(call),
                            self.decoders[i].slot.queued(),
                            self.picture.as_ref().map_or(0, |p| p.tag),
                        ));
                        self.drawn = decoded.then_some(self.frame);
                        self.redraw = false;
                        presented = true;
                        self.record(!decoded, audio_seconds);
                    }
                }
                if !presented && self.playing && self.running && !decoded {
                    trace::event(format_args!(
                        "wait frame={} local={local} queued={}",
                        self.frame,
                        self.decoders[i].slot.queued()
                    ));
                }
            }
        }
        // A clip that cannot be decoded is black, not the clip before it.
        if error.is_some() && (self.picture.is_some() || self.drawn != Some(self.frame)) {
            self.picture = None;
            self.scrub_picture = None;
            presented = self.surface.present(None, false).is_ok();
            self.drawn = Some(self.frame);
            self.redraw = false;
        }
        if self.redraw && !presented {
            if let Some(still) = &self.scrub_picture {
                let _ = self.surface.present_scrub(still);
            } else {
                let _ = self.surface.present(self.picture.as_deref(), false);
            }
            self.redraw = false;
        }
        // Start the device once the picture for the playhead is ready and the audio is primed.
        if self.playing
            && !self.running
            && clock.epoch == self.epoch
            && clock.primed
            && (ready || error.is_some())
        {
            self.audio.run(true);
            self.running = true;
            self.pacer.start(display_refresh_hz().map(f64::recip));
            log_display("start");
        }
        if ended {
            self.pause();
            self.frame = total - 1;
        }
        // WASAPI calls take the audio mutex. Do not make UI status readers wait on that lock.
        let (underruns, audio_notice) = self.audio.diagnostics();
        let mut status = lock(&self.shared.status);
        status.playing = self.playing;
        status.frame = self.frame;
        status.shown = self.drawn == Some(self.frame);
        status.ended |= ended;
        status.underruns = underruns;
        status.audio_notice = audio_notice;
        status.lost = self.surface.lost()
            || unsafe { self.decode_device.GetDeviceRemovedReason() }.is_err();
        // Only the clip under the playhead: the others keep playing.
        status.error = error;
    }

    fn record(&mut self, late: bool, audio: f64) {
        let now = Instant::now();
        let mut status = lock(&self.shared.status);
        status.presented += 1;
        if !late {
            if let Some(at) = self.seek_requested.take() {
                status.seek_latency = Some(now - at);
            }
            if self.playing
                && self.running
                && self.frame > self.start_frame
                && let Some(at) = self.play_requested.take()
            {
                status.start_latency = Some(now - at);
            }
        }
        drop(status);
        let mut stats = lock(&self.shared.stats);
        if stats.len() < STATS {
            stats.push(Presented {
                at: now,
                frame: self.frame,
                late,
                audio,
            });
        }
    }
}

/// How long playback has to be stopped before decoders are closed.
const IDLE_RELEASE: Duration = Duration::from_secs(10);
/// Clips from the playhead whose decoders survive an idle release.
const KEPT: usize = 2;
/// Under low memory, time for a scrub step to finish before closing again.
const LOW_SETTLE: Duration = Duration::from_millis(500);
/// Pause after a seek before the following clips are opened again, so a scrub opens only its
/// targets.
const WARM_SETTLE: Duration = Duration::from_millis(150);

fn release_due(released: bool, idle: Duration, low: bool, after: Duration) -> bool {
    !released && (idle >= after || (low && idle >= LOW_SETTLE))
}

/// Windows' low-memory signal. For tests, `BORNCUT_INJECT_LOW_MEMORY` names a file whose
/// presence raises the same signal.
struct LowMemory {
    handle: Option<HANDLE>,
    injected: Option<std::path::PathBuf>,
}

impl LowMemory {
    fn new() -> Self {
        Self {
            handle: unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }.ok(),
            injected: std::env::var_os("BORNCUT_INJECT_LOW_MEMORY").map(Into::into),
        }
    }

    fn low(&self) -> bool {
        let mut low = windows::core::BOOL(0);
        let reported = self.handle.is_some_and(|handle| {
            unsafe { QueryMemoryResourceNotification(handle, &mut low) }.is_ok() && low.as_bool()
        });
        reported || self.injected.as_ref().is_some_and(|path| path.exists())
    }
}

impl Drop for LowMemory {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        }
    }
}

/// The same source frames, wherever the clip sits on the timeline.
fn same_source(a: &Clip, b: &Clip) -> bool {
    a.path == b.path && a.source_in == b.source_in && a.frames == b.frames
}

#[cfg(test)]
mod release_tests {
    use super::*;

    #[test]
    fn release_waits_for_a_sustained_pause_unless_memory_is_low() {
        let after = Duration::from_secs(10);
        let seconds = Duration::from_secs;
        assert!(!release_due(false, seconds(9), false, after));
        assert!(release_due(false, seconds(10), false, after));
        assert!(!release_due(true, seconds(60), true, after));
        assert!(!release_due(false, Duration::from_millis(100), true, after));
        assert!(release_due(false, seconds(1), true, after));
    }

    #[test]
    fn an_injected_signal_reads_as_low_memory() {
        let path = std::env::temp_dir().join(format!("borncut-low-{}", std::process::id()));
        let memory = LowMemory {
            handle: None,
            injected: Some(path.clone()),
        };
        assert!(!memory.low());
        std::fs::write(&path, b"").expect("signal");
        assert!(memory.low());
        std::fs::remove_file(&path).expect("remove");
        assert!(!memory.low());
    }
}
