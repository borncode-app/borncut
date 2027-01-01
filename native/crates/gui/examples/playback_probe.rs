//! Read-only playback probe for comparing continuous montage playback options.
//!
//! Modes:
//!   playback_probe proxy <mp4> [--seconds 12] [--trials 2] [--seeks 10] [--fps 60] [--json out.json]
//!   playback_probe list <project.json> [--max-shots 6] [--seconds 12] [--list-seeks 0] [--fps 60] [--json out.json]
//!
//! `proxy`: plays one pre-rendered file through `MediaPlayer` in video frame-server mode (same
//! surface/copy path as `src/player.rs`) and measures first-frame latency, frame cadence, and
//! `SetPosition` seek latency.
//!
//! `list`: builds a `MediaPlaybackList` from the project's enabled shots using
//! `MediaPlaybackItem::CreateWithStartTimeAndDurationLimit` on the original clip files and measures
//! the same things plus gaps at item changes.
//!
//! Nothing here writes to the project or source files. Raw results go to stdout and optionally to
//! the path passed with `--json`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use borncut_core::model::{Project, Shot};
use windows::Foundation::{Rect, TimeSpan, TypedEventHandler};
use windows::Graphics::DirectX::Direct3D11::IDirect3DSurface;
use windows::Media::Core::MediaSource;
use windows::Media::Playback::{
    CurrentMediaPlaybackItemChangedEventArgs, MediaPlaybackItem, MediaPlaybackItemFailedEventArgs,
    MediaPlaybackItemOpenedEventArgs, MediaPlaybackList, MediaPlaybackState, MediaPlayer,
    MediaPlayerFailedEventArgs,
};
use windows::Storage::StorageFile;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface;
use windows::core::{HSTRING, Interface, Ref, Result as WinResult, init_mta};

const TICKS_PER_SECOND: f64 = 10_000_000.0;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

struct Cli {
    positional: Vec<String>,
    flags: HashMap<String, String>,
}

impl Cli {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut positional = Vec::new();
        let mut flags = HashMap::new();
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if let Some(rest) = arg.strip_prefix("--") {
                if let Some((key, value)) = rest.split_once('=') {
                    flags.insert(key.to_string(), value.to_string());
                } else {
                    let value = args
                        .get(i + 1)
                        .ok_or_else(|| format!("missing value for --{rest}"))?;
                    flags.insert(rest.to_string(), value.clone());
                    i += 1;
                }
            } else {
                positional.push(arg.clone());
            }
            i += 1;
        }
        Ok(Self { positional, flags })
    }

    fn f64(&self, key: &str, default: f64) -> f64 {
        self.flags
            .get(key)
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite())
            .unwrap_or(default)
    }

    fn usize(&self, key: &str, default: usize) -> usize {
        self.flags
            .get(key)
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(default)
    }

    fn str(&self, key: &str) -> Option<&str> {
        self.flags.get(key).map(String::as_str)
    }
}

fn usage() {
    eprintln!("usage:");
    eprintln!(
        "  playback_probe proxy <mp4> [--seconds 12] [--trials 2] [--seeks 10] [--fps 60] [--json out.json]"
    );
    eprintln!(
        "  playback_probe list <project.json> [--max-shots 6] [--seconds 12] [--list-seeks 0] [--fps 60] [--json out.json]"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        std::process::exit(2);
    }
    init_mta().expect("COM MTA initialization failed");
    let result = match args[0].as_str() {
        "proxy" => run_proxy(&args[1..]),
        "list" => run_list(&args[1..]),
        other => {
            eprintln!("unknown mode: {other}");
            usage();
            std::process::exit(2);
        }
    };
    if let Err(error) = result {
        eprintln!("ERROR: {error}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// D3D11 composition swap chain + frame copy (copied from src/player.rs)
// ---------------------------------------------------------------------------

struct Surface {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    width: u32,
    height: u32,
    frames: u64,
}

// The device is created with multithread protection and every use goes through `Recording.surface`.
unsafe impl Send for Surface {}

impl Surface {
    fn new() -> WinResult<Self> {
        let (device, context) = create_device(
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        )
        .or_else(|_| create_device(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
        let (width, height) = (960, 540);
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        let swap_chain = unsafe {
            let _ = device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            factory.CreateSwapChainForComposition(&device, &desc, None)?
        };
        Ok(Self {
            device,
            context,
            swap_chain,
            width,
            height,
            frames: 0,
        })
    }

    fn draw(&mut self, player: &MediaPlayer) -> WinResult<()> {
        let session = player.PlaybackSession()?;
        let target = fit(
            f64::from(session.NaturalVideoWidth()?),
            f64::from(session.NaturalVideoHeight()?),
            f64::from(self.width),
            f64::from(self.height),
        );
        unsafe {
            let buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut view = None;
            self.device
                .CreateRenderTargetView(&buffer, None, Some(&mut view))?;
            if let Some(view) = &view {
                self.context.ClearRenderTargetView(view, &[0.0; 4]);
            }
            let surface: IDirect3DSurface =
                CreateDirect3D11SurfaceFromDXGISurface(&buffer.cast::<IDXGISurface>()?)?.cast()?;
            player.CopyFrameToVideoSurfaceWithTargetRectangle(&surface, target)?;
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        self.frames += 1;
        Ok(())
    }
}

fn create_device(
    driver: D3D_DRIVER_TYPE,
    flags: D3D11_CREATE_DEVICE_FLAG,
) -> WinResult<(ID3D11Device, ID3D11DeviceContext)> {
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
    device.zip(context).ok_or_else(|| {
        windows::core::Error::new(
            windows::Win32::Foundation::E_FAIL,
            "Direct3D returned no device.",
        )
    })
}

/// Largest centred rectangle with the video's aspect ratio inside the surface.
fn fit(video_width: f64, video_height: f64, width: f64, height: f64) -> Rect {
    if video_width <= 0.0 || video_height <= 0.0 {
        return Rect {
            X: 0.0,
            Y: 0.0,
            Width: width as f32,
            Height: height as f32,
        };
    }
    let scale = (width / video_width).min(height / video_height);
    let (fit_width, fit_height) = (video_width * scale, video_height * scale);
    Rect {
        X: ((width - fit_width) / 2.0) as f32,
        Y: ((height - fit_height) / 2.0) as f32,
        Width: fit_width as f32,
        Height: fit_height as f32,
    }
}

// ---------------------------------------------------------------------------
// Recording + MediaPlayer event plumbing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct FrameRec {
    t_ms: f64,
    pos_s: f64,
    item: u32,
    #[allow(dead_code)]
    copy_ok: bool,
}

#[derive(Clone, Debug)]
struct ChangeRec {
    t_ms: f64,
    idx: u32,
    reason: i32,
    pos_s: f64,
    item_start_s: f64,
}

#[derive(Clone, Debug)]
struct ItemOpenRec {
    t_ms: f64,
    idx: u32,
    pos_s: f64,
}

#[derive(Clone, Debug)]
struct SeekDone {
    t_ms: f64,
    pos_s: f64,
}

enum Signal {
    Opened,
    Failed(String),
    Ended,
}

struct Recording {
    base: Instant,
    surface: Mutex<Surface>,
    frames: Mutex<Vec<FrameRec>>,
    changes: Mutex<Vec<ChangeRec>>,
    items_opened: Mutex<Vec<ItemOpenRec>>,
    item_failed: Mutex<Vec<String>>,
    player_failed: Mutex<Vec<String>>,
    copy_failed: Mutex<Vec<f64>>,
    media_opened: Mutex<Vec<f64>>,
    media_ended: Mutex<Vec<f64>>,
    seek_done: Mutex<Vec<SeekDone>>,
}

impl Recording {
    fn new(surface: Surface) -> Self {
        Self {
            base: Instant::now(),
            surface: Mutex::new(surface),
            frames: Mutex::new(Vec::new()),
            changes: Mutex::new(Vec::new()),
            items_opened: Mutex::new(Vec::new()),
            item_failed: Mutex::new(Vec::new()),
            player_failed: Mutex::new(Vec::new()),
            copy_failed: Mutex::new(Vec::new()),
            media_opened: Mutex::new(Vec::new()),
            media_ended: Mutex::new(Vec::new()),
            seek_done: Mutex::new(Vec::new()),
        }
    }

    fn now_ms(&self) -> f64 {
        self.base.elapsed().as_secs_f64() * 1000.0
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

struct CloseOnDrop<'a>(&'a MediaPlayer);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.0.Pause();
        let _ = self.0.Close();
    }
}

fn describe_player_failed(args: Option<&MediaPlayerFailedEventArgs>) -> String {
    match args {
        Some(args) => {
            let message = args
                .ErrorMessage()
                .map(|text| text.to_string_lossy())
                .unwrap_or_default();
            let code = args.Error().map(|error| error.0).unwrap_or(0);
            let extended = args
                .ExtendedErrorCode()
                .map(|hr| format!("0x{:08X}", hr.0))
                .unwrap_or_else(|_| "?".to_string());
            format!("MediaFailed error={code} extended={extended} message={message}")
        }
        None => "MediaFailed (no args)".to_string(),
    }
}

fn build_player(
    rec: &Arc<Recording>,
    list: Option<Arc<MediaPlaybackList>>,
    tx: Sender<Signal>,
) -> WinResult<MediaPlayer> {
    let player = MediaPlayer::new()?;
    player.SetAutoPlay(false)?;
    player.SetIsVideoFrameServerEnabled(true)?;
    player.CommandManager()?.SetIsEnabled(false)?;

    let r = Arc::clone(rec);
    let t = tx.clone();
    player.MediaOpened(&TypedEventHandler::new(move |_, _| {
        r.media_opened.lock().unwrap().push(r.now_ms());
        let _ = t.send(Signal::Opened);
        Ok(())
    }))?;

    let r = Arc::clone(rec);
    let t = tx.clone();
    player.MediaFailed(&TypedEventHandler::new(
        move |_, args: Ref<MediaPlayerFailedEventArgs>| {
            let message = describe_player_failed(args.as_ref());
            r.player_failed.lock().unwrap().push(message.clone());
            let _ = t.send(Signal::Failed(message));
            Ok(())
        },
    ))?;

    let r = Arc::clone(rec);
    let t = tx.clone();
    player.MediaEnded(&TypedEventHandler::new(move |_, _| {
        r.media_ended.lock().unwrap().push(r.now_ms());
        let _ = t.send(Signal::Ended);
        Ok(())
    }))?;

    let r = Arc::clone(rec);
    let seek_player = player.clone();
    player.SeekCompleted(&TypedEventHandler::new(move |_, _| {
        let t_ms = r.now_ms();
        let pos_s = seek_player
            .PlaybackSession()
            .ok()
            .and_then(|session| session.Position().ok())
            .map(seconds)
            .unwrap_or(-1.0);
        r.seek_done.lock().unwrap().push(SeekDone { t_ms, pos_s });
        Ok(())
    }))?;

    let r = Arc::clone(rec);
    player.VideoFrameAvailable(&TypedEventHandler::new(
        move |sender: Ref<MediaPlayer>, _| {
            let t_ms = r.now_ms();
            let mut pos_s = -1.0;
            let mut item = 0u32;
            let mut copy_ok = false;
            if let Some(player) = sender.as_ref() {
                if let Ok(session) = player.PlaybackSession()
                    && let Ok(position) = session.Position()
                {
                    pos_s = seconds(position);
                }
                if let Some(list) = list.as_ref()
                    && let Ok(index) = list.CurrentItemIndex()
                {
                    item = index;
                }
                {
                    let mut surface = lock(&r.surface);
                    copy_ok = surface.draw(player).is_ok();
                }
                if !copy_ok {
                    r.copy_failed.lock().unwrap().push(t_ms);
                }
            }
            r.frames.lock().unwrap().push(FrameRec {
                t_ms,
                pos_s,
                item,
                copy_ok,
            });
            Ok(())
        },
    ))?;

    Ok(player)
}

fn attach_list_handlers(
    rec: &Arc<Recording>,
    list: &Arc<MediaPlaybackList>,
    player: &MediaPlayer,
) -> WinResult<()> {
    let r = Arc::clone(rec);
    let l = Arc::clone(list);
    let p = player.clone();
    list.CurrentItemChanged(&TypedEventHandler::new(
        move |sender: Ref<MediaPlaybackList>,
              args: Ref<CurrentMediaPlaybackItemChangedEventArgs>| {
            let t_ms = r.now_ms();
            let reason = args
                .as_ref()
                .and_then(|args| args.Reason().ok())
                .map(|reason| reason.0)
                .unwrap_or(-1);
            let idx = sender
                .as_ref()
                .and_then(|sender| sender.CurrentItemIndex().ok())
                .or_else(|| l.CurrentItemIndex().ok())
                .unwrap_or(0);
            let item_start_s = sender
                .as_ref()
                .and_then(|sender| sender.CurrentItem().ok())
                .or_else(|| l.CurrentItem().ok())
                .and_then(|item| item.StartTime().ok())
                .map(seconds)
                .unwrap_or(-1.0);
            let pos_s = p
                .PlaybackSession()
                .ok()
                .and_then(|session| session.Position().ok())
                .map(seconds)
                .unwrap_or(-1.0);
            r.changes.lock().unwrap().push(ChangeRec {
                t_ms,
                idx,
                reason,
                pos_s,
                item_start_s,
            });
            Ok(())
        },
    ))?;

    let r = Arc::clone(rec);
    let l = Arc::clone(list);
    let p = player.clone();
    list.ItemOpened(&TypedEventHandler::new(
        move |sender: Ref<MediaPlaybackList>, _args: Ref<MediaPlaybackItemOpenedEventArgs>| {
            let t_ms = r.now_ms();
            let idx = sender
                .as_ref()
                .and_then(|sender| sender.CurrentItemIndex().ok())
                .or_else(|| l.CurrentItemIndex().ok())
                .unwrap_or(0);
            let pos_s = p
                .PlaybackSession()
                .ok()
                .and_then(|session| session.Position().ok())
                .map(seconds)
                .unwrap_or(-1.0);
            r.items_opened
                .lock()
                .unwrap()
                .push(ItemOpenRec { t_ms, idx, pos_s });
            Ok(())
        },
    ))?;

    let r = Arc::clone(rec);
    let l = Arc::clone(list);
    list.ItemFailed(&TypedEventHandler::new(
        move |sender: Ref<MediaPlaybackList>, args: Ref<MediaPlaybackItemFailedEventArgs>| {
            let t_ms = r.now_ms();
            let idx = sender
                .as_ref()
                .and_then(|sender| sender.CurrentItemIndex().ok())
                .or_else(|| l.CurrentItemIndex().ok())
                .unwrap_or(0);
            let code = args
                .as_ref()
                .and_then(|args| args.Error().ok())
                .and_then(|error| error.ErrorCode().ok())
                .map(|code| code.0)
                .unwrap_or(-1);
            r.item_failed
                .lock()
                .unwrap()
                .push(format!("t_ms={t_ms:.1} idx={idx} error_code={code}"));
            Ok(())
        },
    ))?;

    Ok(())
}

fn ticks(seconds_value: f64) -> TimeSpan {
    TimeSpan {
        duration: (seconds_value.max(0.0) * TICKS_PER_SECOND).round() as i64,
    }
}

fn seconds(span: TimeSpan) -> f64 {
    span.duration as f64 / TICKS_PER_SECOND
}

fn wait_open(
    rx: &Receiver<Signal>,
    rec: &Arc<Recording>,
    t_set: f64,
    timeout: Duration,
) -> Result<f64, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("timeout after {timeout:?} waiting for MediaOpened"));
        }
        match rx.recv_timeout(left) {
            Ok(Signal::Opened) => {
                let opened = rec
                    .media_opened
                    .lock()
                    .unwrap()
                    .iter()
                    .copied()
                    .find(|t| *t >= t_set)
                    .unwrap_or_else(|| rec.now_ms());
                return Ok(opened - t_set);
            }
            Ok(Signal::Failed(message)) => {
                return Err(format!("MediaFailed while opening: {message}"));
            }
            Ok(Signal::Ended) => continue,
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!("timeout after {timeout:?} waiting for MediaOpened"));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("event channel closed before MediaOpened".to_string());
            }
        }
    }
}

fn wait_first_frame(rec: &Arc<Recording>, after_ms: f64, timeout: Duration) -> Option<f64> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(t) = rec
            .frames
            .lock()
            .unwrap()
            .iter()
            .find(|frame| frame.t_ms >= after_ms)
            .map(|frame| frame.t_ms)
        {
            return Some(t);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_seek_done(rec: &Arc<Recording>, after_ms: f64, timeout: Duration) -> Option<SeekDone> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(done) = rec
            .seek_done
            .lock()
            .unwrap()
            .iter()
            .find(|done| done.t_ms >= after_ms)
            .cloned()
        {
            return Some(done);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_frame_record_at_or_after(
    rec: &Arc<Recording>,
    after_ms: f64,
    timeout: Duration,
) -> Option<FrameRec> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(frame) = rec
            .frames
            .lock()
            .unwrap()
            .iter()
            .find(|frame| frame.t_ms >= after_ms)
            .cloned()
        {
            return Some(frame);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_frame_where(
    rec: &Arc<Recording>,
    after_ms: f64,
    item: Option<u32>,
    timeout: Duration,
) -> Option<FrameRec> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(frame) = rec
            .frames
            .lock()
            .unwrap()
            .iter()
            .find(|frame| frame.t_ms >= after_ms && item.is_none_or(|wanted| frame.item == wanted))
            .cloned()
        {
            return Some(frame);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_change(
    rec: &Arc<Recording>,
    after_ms: f64,
    idx: Option<u32>,
    timeout: Duration,
) -> Option<ChangeRec> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(change) = rec
            .changes
            .lock()
            .unwrap()
            .iter()
            .find(|change| change.t_ms >= after_ms && idx.is_none_or(|wanted| change.idx == wanted))
            .cloned()
        {
            return Some(change);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------------------
// Stats helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Dist {
    n: usize,
    min: f64,
    mean: f64,
    median: f64,
    p95: f64,
    max: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    let rank = ((p / 100.0) * n as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(n - 1);
    sorted[index]
}

impl Dist {
    fn from(mut values: Vec<f64>) -> Option<Self> {
        values.retain(|value| value.is_finite());
        if values.is_empty() {
            return None;
        }
        values.sort_by(|a, b| a.total_cmp(b));
        let n = values.len();
        let mean = values.iter().sum::<f64>() / n as f64;
        Some(Self {
            n,
            min: values[0],
            mean,
            median: percentile(&values, 50.0),
            p95: percentile(&values, 95.0),
            max: values[n - 1],
        })
    }

    fn format(&self) -> String {
        format!(
            "n={} min={:.2} med={:.2} p95={:.2} max={:.2} mean={:.2}",
            self.n, self.min, self.median, self.p95, self.max, self.mean
        )
    }
}

fn fmt_dist(dist: &Option<Dist>) -> String {
    match dist {
        Some(dist) => dist.format(),
        None => "-".to_string(),
    }
}

fn dist_json(dist: &Option<Dist>) -> String {
    match dist {
        None => "null".to_string(),
        Some(dist) => format!(
            "{{\"n\":{},\"min\":{:.3},\"mean\":{:.3},\"median\":{:.3},\"p95\":{:.3},\"max\":{:.3}}}",
            dist.n, dist.min, dist.mean, dist.median, dist.p95, dist.max
        ),
    }
}

fn opt_json(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => format!("{value:.3}"),
        _ => "null".to_string(),
    }
}

fn jstr(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Clone)]
struct GapSummary {
    intervals: Option<Dist>,
    gt20: usize,
    gt25: usize,
    gt34: usize,
    gt50: usize,
    gt100: usize,
}

fn gap_summary(frames: &[FrameRec]) -> GapSummary {
    let intervals: Vec<f64> = frames
        .windows(2)
        .map(|pair| pair[1].t_ms - pair[0].t_ms)
        .collect();
    let count_over = |limit: f64| intervals.iter().filter(|gap| **gap > limit).count();
    GapSummary {
        gt20: count_over(20.0),
        gt25: count_over(25.0),
        gt34: count_over(33.4),
        gt50: count_over(50.0),
        gt100: count_over(100.0),
        intervals: Dist::from(intervals),
    }
}

fn gaps_json(gaps: &GapSummary) -> String {
    format!(
        "{{\"gt_20ms\":{},\"gt_25ms\":{},\"gt_33_4ms\":{},\"gt_50ms\":{},\"gt_100ms\":{}}}",
        gaps.gt20, gaps.gt25, gaps.gt34, gaps.gt50, gaps.gt100
    )
}

fn seek_targets(duration_s: f64, count: usize) -> Vec<f64> {
    let lo = 0.25_f64.min((duration_s * 0.5).max(0.0));
    let hi = (duration_s - 0.5).max(lo + 0.1);
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let unit = ((state >> 11) as f64) / ((1u64 << 53) as f64);
            lo + unit * (hi - lo)
        })
        .collect()
}

fn reason_name(code: i32) -> &'static str {
    match code {
        0 => "InitialItem",
        1 => "EndOfStream",
        2 => "Error",
        3 => "AppRequested",
        _ => "Unknown",
    }
}

fn state_name(code: i32) -> &'static str {
    match code {
        0 => "None",
        1 => "Opening",
        2 => "Buffering",
        3 => "Playing",
        4 => "Paused",
        _ => "Unknown",
    }
}

// ---------------------------------------------------------------------------
// Proxy mode
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SteadyStats {
    trial_index: usize,
    open_ms: f64,
    width: u32,
    height: u32,
    duration_s: f64,
    start_latency_ms: f64,
    run_s: f64,
    frames: usize,
    span_s: f64,
    expected_frames_time: f64,
    expected_frames_pos: f64,
    missing_frames_by_time: f64,
    dropped_est: f64,
    pos_advance_s: f64,
    speed_ratio: f64,
    observed_fps: f64,
    intervals: Option<Dist>,
    gaps: GapSummary,
    copy_failures: usize,
    media_ended: bool,
    player_failed: Vec<String>,
}

#[derive(Clone, Default)]
struct SeekItem {
    trial_index: usize,
    target_s: f64,
    seek_completed_ms: Option<f64>,
    frame_ms: Option<f64>,
    frame_after_done_ms: Option<f64>,
    landing_error_ms: Option<f64>,
    frame_pos_error_ms: Option<f64>,
    frame_pos_s: Option<f64>,
    ok: bool,
    note: String,
}

struct ProxyTrial {
    stats: SteadyStats,
    seeks: Vec<SeekItem>,
}

fn run_proxy_trial(
    path: &Path,
    seconds_to_run: f64,
    fps: f64,
    seek_count: usize,
    trial_index: usize,
) -> Result<ProxyTrial, String> {
    let surface = Surface::new().map_err(|error| format!("D3D surface: {error}"))?;
    let rec = Arc::new(Recording::new(surface));
    let (tx, rx) = mpsc::channel::<Signal>();
    let player = build_player(&rec, None, tx).map_err(|error| format!("build_player: {error}"))?;
    let _close = CloseOnDrop(&player);

    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
        .map_err(|error| format!("GetFileFromPathAsync: {error}"))?
        .join()
        .map_err(|error| format!("GetFileFromPathAsync join: {error}"))?;
    let source = MediaSource::CreateFromStorageFile(&file)
        .map_err(|error| format!("CreateFromStorageFile: {error}"))?;

    let t_set = rec.now_ms();
    player
        .SetSource(&source)
        .map_err(|error| format!("SetSource: {error}"))?;
    let open_ms = wait_open(&rx, &rec, t_set, Duration::from_secs(15))?;

    let session = player
        .PlaybackSession()
        .map_err(|error| format!("PlaybackSession: {error}"))?;
    let width = session
        .NaturalVideoWidth()
        .map_err(|error| format!("NaturalVideoWidth: {error}"))?;
    let height = session
        .NaturalVideoHeight()
        .map_err(|error| format!("NaturalVideoHeight: {error}"))?;
    let duration_s = session
        .NaturalDuration()
        .map(seconds)
        .unwrap_or(0.0);

    // Let the pipeline settle after MediaOpened before issuing Play().
    std::thread::sleep(Duration::from_millis(250));

    let t_play = rec.now_ms();
    player.Play().map_err(|error| format!("Play: {error}"))?;
    let first_t = wait_first_frame(&rec, t_play, Duration::from_secs(10))
        .ok_or_else(|| "no VideoFrameAvailable within 10 s of Play()".to_string())?;
    let start_latency_ms = first_t - t_play;

    let run_until = Instant::now() + Duration::from_secs_f64(seconds_to_run);
    let mut ended = false;
    loop {
        if rec.media_ended.lock().unwrap().iter().any(|t| *t >= t_play) {
            ended = true;
            break;
        }
        if Instant::now() >= run_until {
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let t_stop = rec.now_ms();
    let _ = player.Pause();
    // Let any in-flight callbacks settle; frames after t_stop are ignored below.
    std::thread::sleep(Duration::from_millis(60));

    let frames: Vec<FrameRec> = rec
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame.t_ms >= t_play && frame.t_ms <= t_stop)
        .cloned()
        .collect();
    if frames.len() < 2 {
        return Err(format!(
            "too few frames recorded in trial: {} (play_t={t_play:.1}, stop_t={t_stop:.1})",
            frames.len()
        ));
    }

    let first = &frames[0];
    let last = &frames[frames.len() - 1];
    let span_ms = last.t_ms - first.t_ms;
    let span_s = span_ms / 1000.0;
    let expected_frames_time = span_s * fps + 1.0;
    let missing_frames_by_time = expected_frames_time - frames.len() as f64;
    let pos_advance_s = if first.pos_s >= 0.0 && last.pos_s >= 0.0 {
        last.pos_s - first.pos_s
    } else {
        0.0
    };
    let expected_frames_pos = if pos_advance_s > 0.0 {
        pos_advance_s * fps + 1.0
    } else {
        0.0
    };
    let speed_ratio = if span_s > 0.0 {
        pos_advance_s / span_s
    } else {
        0.0
    };
    let observed_fps = if span_s > 0.0 {
        (frames.len() as f64 - 1.0) / span_s
    } else {
        0.0
    };
    let gaps = gap_summary(&frames);
    let copy_failures = rec.copy_failed.lock().unwrap().len();

    let stats = SteadyStats {
        trial_index,
        open_ms,
        width,
        height,
        duration_s,
        start_latency_ms,
        run_s: (t_stop - t_play) / 1000.0,
        frames: frames.len(),
        span_s,
        expected_frames_time,
        expected_frames_pos,
        missing_frames_by_time,
        dropped_est: missing_frames_by_time.max(0.0),
        pos_advance_s,
        speed_ratio,
        observed_fps,
        intervals: gaps.intervals.clone(),
        gaps,
        copy_failures,
        media_ended: ended,
        player_failed: rec.player_failed.lock().unwrap().clone(),
    };

    let seeks = if seek_count > 0 {
        run_seeks(&player, &rec, duration_s, seek_count, trial_index)?
    } else {
        Vec::new()
    };

    Ok(ProxyTrial { stats, seeks })
}

fn run_seeks(
    player: &MediaPlayer,
    rec: &Arc<Recording>,
    duration_s: f64,
    count: usize,
    trial_index: usize,
) -> Result<Vec<SeekItem>, String> {
    let session = player
        .PlaybackSession()
        .map_err(|error| format!("PlaybackSession: {error}"))?;
    let state = session.PlaybackState().map(|s| s.0).unwrap_or(-1);
    if state != MediaPlaybackState::Playing.0 {
        player.Play().map_err(|error| format!("Play: {error}"))?;
    }
    // Resume from the paused steady-state position and let playback settle.
    std::thread::sleep(Duration::from_millis(300));

    let targets = seek_targets(duration_s, count);
    let mut items = Vec::new();
    for target_s in targets {
        let mut item = SeekItem {
            trial_index,
            target_s,
            ..Default::default()
        };
        let t_req = rec.now_ms();
        if let Err(error) = session.SetPosition(ticks(target_s)) {
            item.note = format!("SetPosition: {error}");
            items.push(item);
            continue;
        }
        match wait_seek_done(rec, t_req, Duration::from_millis(2500)) {
            Some(done) => {
                item.seek_completed_ms = Some(done.t_ms - t_req);
                item.landing_error_ms = Some((done.pos_s - target_s) * 1000.0);
                match wait_frame_record_at_or_after(rec, done.t_ms, Duration::from_millis(2500)) {
                    Some(frame) => {
                        item.frame_ms = Some(frame.t_ms - t_req);
                        item.frame_after_done_ms = Some(frame.t_ms - done.t_ms);
                        item.frame_pos_s = Some(frame.pos_s);
                        item.frame_pos_error_ms = Some((frame.pos_s - target_s) * 1000.0);
                        item.ok = true;
                    }
                    None => {
                        item.note = "no frame within 2.5 s after SeekCompleted".to_string();
                    }
                }
            }
            None => {
                item.note = "timeout after 2.5 s waiting for SeekCompleted".to_string();
            }
        }
        items.push(item);
        std::thread::sleep(Duration::from_millis(80));
    }
    Ok(items)
}

fn print_steady(prefix: &str, stats: &SteadyStats) {
    println!(
        "{prefix} open={:.1} ms, video={}x{}, duration={:.2} s",
        stats.open_ms, stats.width, stats.height, stats.duration_s
    );
    println!(
        "{prefix} start latency (Play -> first VideoFrameAvailable) = {:.2} ms",
        stats.start_latency_ms
    );
    println!(
        "{prefix} run={:.2} s, frames={}, span={:.3} s, observed={:.2} fps, pos_advance={:.3} s, speed_ratio={:.4}",
        stats.run_s,
        stats.frames,
        stats.span_s,
        stats.observed_fps,
        stats.pos_advance_s,
        stats.speed_ratio
    );
    println!(
        "{prefix} expected_by_time={:.1}, expected_by_pos={:.1}, missing_by_time={:.1}, dropped_est={:.1}, copy_failures={}, ended={}, player_failed={:?}",
        stats.expected_frames_time,
        stats.expected_frames_pos,
        stats.missing_frames_by_time,
        stats.dropped_est,
        stats.copy_failures,
        stats.media_ended,
        stats.player_failed
    );
    println!(
        "{prefix} frame intervals (ms): {}",
        fmt_dist(&stats.intervals)
    );
    println!(
        "{prefix} gaps: >20ms={} >25ms={} >33.4ms={} >50ms={} >100ms={}",
        stats.gaps.gt20, stats.gaps.gt25, stats.gaps.gt34, stats.gaps.gt50, stats.gaps.gt100
    );
}

fn print_seeks(prefix: &str, seeks: &[SeekItem]) {
    for (i, item) in seeks.iter().enumerate() {
        println!(
            "{prefix} seek[{i}] target={:.2}s -> SeekCompleted={} ms, nextFrame={} ms (+{} after done), landing_err={} ms, frame_pos_err={} ms, ok={} {}",
            item.target_s,
            item.seek_completed_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.frame_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.frame_after_done_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.landing_error_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.frame_pos_error_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.ok,
            item.note
        );
    }
}

fn seek_summary_json(seeks: &[SeekItem]) -> String {
    let completed: Vec<f64> = seeks.iter().filter_map(|s| s.seek_completed_ms).collect();
    let frame: Vec<f64> = seeks.iter().filter_map(|s| s.frame_ms).collect();
    let after_done: Vec<f64> = seeks.iter().filter_map(|s| s.frame_after_done_ms).collect();
    let abs_landing: Vec<f64> = seeks
        .iter()
        .filter_map(|s| s.landing_error_ms.map(f64::abs))
        .collect();
    let abs_frame: Vec<f64> = seeks
        .iter()
        .filter_map(|s| s.frame_pos_error_ms.map(f64::abs))
        .collect();
    let failures = seeks.iter().filter(|s| !s.ok).count();
    format!(
        "{{\"count\":{},\"failures\":{},\"seek_completed_ms\":{},\"frame_ms\":{},\"frame_after_done_ms\":{},\"abs_landing_error_ms\":{},\"abs_frame_pos_error_ms\":{}}}",
        seeks.len(),
        failures,
        dist_json(&Dist::from(completed)),
        dist_json(&Dist::from(frame)),
        dist_json(&Dist::from(after_done)),
        dist_json(&Dist::from(abs_landing)),
        dist_json(&Dist::from(abs_frame)),
    )
}

fn seek_item_json(item: &SeekItem) -> String {
    format!(
        "{{\"trial\":{},\"target_s\":{:.3},\"seek_completed_ms\":{},\"frame_ms\":{},\"frame_after_done_ms\":{},\"landing_error_ms\":{},\"frame_pos_error_ms\":{},\"frame_pos_s\":{},\"ok\":{},\"note\":{}}}",
        item.trial_index,
        item.target_s,
        opt_json(item.seek_completed_ms),
        opt_json(item.frame_ms),
        opt_json(item.frame_after_done_ms),
        opt_json(item.landing_error_ms),
        opt_json(item.frame_pos_error_ms),
        opt_json(item.frame_pos_s),
        item.ok,
        jstr(&item.note),
    )
}

fn run_proxy(args: &[String]) -> Result<(), String> {
    let cli = Cli::parse(args)?;
    let path = cli
        .positional
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "proxy: missing <mp4>".to_string())?;
    if !path.is_file() {
        return Err(format!("file not found: {}", path.display()));
    }
    // WinRT StorageFile requires an absolute path (without the \\?\ prefix).
    let path = std::path::absolute(&path).unwrap_or(path);
    let seconds_to_run = cli.f64("seconds", 12.0);
    let trials = cli.usize("trials", 2).max(1);
    let seeks_per_trial = cli.usize("seeks", 10);
    let fps = cli.f64("fps", 60.0);

    println!("== playback_probe proxy ==");
    println!("file: {}", path.display());
    println!(
        "seconds/trial: {seconds_to_run}, trials: {trials}, seeks/trial: {seeks_per_trial}, nominal fps: {fps}"
    );

    let mut stats_all: Vec<SteadyStats> = Vec::new();
    let mut seeks_all: Vec<SeekItem> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut duration_s = 0.0;

    for trial in 0..trials {
        match run_proxy_trial(&path, seconds_to_run, fps, seeks_per_trial, trial) {
            Ok(result) => {
                duration_s = result.stats.duration_s;
                println!("-- trial {trial} --");
                print_steady("  ", &result.stats);
                if !result.seeks.is_empty() {
                    println!("-- trial {trial} seeks (while playing) --");
                    print_seeks("  ", &result.seeks);
                    seeks_all.extend(result.seeks);
                }
                stats_all.push(result.stats);
            }
            Err(error) => {
                eprintln!("trial {trial} failed: {error}");
                failures.push(format!("trial {trial}: {error}"));
            }
        }
    }

    if stats_all.is_empty() {
        return Err(format!("all proxy trials failed: {}", failures.join(" | ")));
    }

    let start_lat: Vec<f64> = stats_all.iter().map(|s| s.start_latency_ms).collect();
    let opens: Vec<f64> = stats_all.iter().map(|s| s.open_ms).collect();
    let obs_fps: Vec<f64> = stats_all.iter().map(|s| s.observed_fps).collect();

    println!("== proxy summary ==");
    println!("trials ok: {}/{}", stats_all.len(), trials);
    if !failures.is_empty() {
        println!("failures: {:?}", failures);
    }
    println!(
        "open latency (ms): {}",
        fmt_dist(&Dist::from(opens.clone()))
    );
    println!(
        "start latency (ms): {}",
        fmt_dist(&Dist::from(start_lat.clone()))
    );
    println!("observed fps: {}", fmt_dist(&Dist::from(obs_fps.clone())));
    for stats in &stats_all {
        println!(
            "trial {}: frames={} span={:.3}s missing_by_time={:.1} dropped_est={:.1} speed_ratio={:.4} intervals=[{}] gaps>25ms={} >50ms={} >100ms={} max={:.2}",
            stats.trial_index,
            stats.frames,
            stats.span_s,
            stats.missing_frames_by_time,
            stats.dropped_est,
            stats.speed_ratio,
            fmt_dist(&stats.intervals),
            stats.gaps.gt25,
            stats.gaps.gt50,
            stats.gaps.gt100,
            stats.intervals.as_ref().map(|d| d.max).unwrap_or(f64::NAN),
        );
    }
    if !seeks_all.is_empty() {
        let completed: Vec<f64> = seeks_all
            .iter()
            .filter_map(|s| s.seek_completed_ms)
            .collect();
        let frame: Vec<f64> = seeks_all.iter().filter_map(|s| s.frame_ms).collect();
        let after_done: Vec<f64> = seeks_all
            .iter()
            .filter_map(|s| s.frame_after_done_ms)
            .collect();
        let abs_landing: Vec<f64> = seeks_all
            .iter()
            .filter_map(|s| s.landing_error_ms.map(f64::abs))
            .collect();
        let abs_frame: Vec<f64> = seeks_all
            .iter()
            .filter_map(|s| s.frame_pos_error_ms.map(f64::abs))
            .collect();
        println!(
            "seeks: count={} failures={}",
            seeks_all.len(),
            seeks_all.iter().filter(|s| !s.ok).count()
        );
        println!(
            "  SetPosition -> SeekCompleted (ms): {}",
            fmt_dist(&Dist::from(completed))
        );
        println!(
            "  SetPosition -> next frame (ms):    {}",
            fmt_dist(&Dist::from(frame))
        );
        println!(
            "  SeekCompleted -> next frame (ms):  {}",
            fmt_dist(&Dist::from(after_done))
        );
        println!(
            "  abs landing error (ms):            {}",
            fmt_dist(&Dist::from(abs_landing))
        );
        println!(
            "  abs frame position error (ms):     {}",
            fmt_dist(&Dist::from(abs_frame))
        );
    }

    // JSON (pretty enough for a probe).
    let mut json = String::new();
    json.push_str("{\n");
    json.push_str("  \"mode\": \"proxy\",\n");
    json.push_str(&format!(
        "  \"input\": {},\n",
        jstr(&path.display().to_string())
    ));
    json.push_str(&format!("  \"started_unix\": {:.0},\n", unix_now()));
    json.push_str(&format!("  \"nominal_fps\": {fps},\n"));
    json.push_str(&format!("  \"seconds_per_trial\": {seconds_to_run},\n"));
    json.push_str(&format!("  \"duration_s\": {:.3},\n", duration_s));
    json.push_str("  \"audio_enabled\": true,\n");
    json.push_str(&format!(
        "  \"failures\": [{}],\n",
        failures
            .iter()
            .map(|f| jstr(f))
            .collect::<Vec<_>>()
            .join(",")
    ));
    json.push_str(&format!(
        "  \"summary\": {{\"start_latency_ms\":{},\"open_ms\":{},\"observed_fps\":{},\"seeks\":{}}},\n",
        dist_json(&Dist::from(start_lat)),
        dist_json(&Dist::from(opens)),
        dist_json(&Dist::from(obs_fps)),
        seek_summary_json(&seeks_all),
    ));
    json.push_str("  \"trials\": [\n");
    for (i, stats) in stats_all.iter().enumerate() {
        let comma = if i + 1 < stats_all.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"trial\":{},\"open_ms\":{:.3},\"width\":{},\"height\":{},\"duration_s\":{:.3},\"start_latency_ms\":{:.3},\"run_s\":{:.3},\"frames\":{},\"span_s\":{:.4},\"expected_frames_time\":{:.3},\"expected_frames_pos\":{:.3},\"missing_frames_by_time\":{:.3},\"dropped_est\":{:.3},\"pos_advance_s\":{:.4},\"speed_ratio\":{:.5},\"observed_fps\":{:.3},\"interval_ms\":{},\"gaps\":{},\"copy_failures\":{},\"media_ended\":{},\"player_failed\":[{}]}}{comma}\n",
            stats.trial_index,
            stats.open_ms,
            stats.width,
            stats.height,
            stats.duration_s,
            stats.start_latency_ms,
            stats.run_s,
            stats.frames,
            stats.span_s,
            stats.expected_frames_time,
            stats.expected_frames_pos,
            stats.missing_frames_by_time,
            stats.dropped_est,
            stats.pos_advance_s,
            stats.speed_ratio,
            stats.observed_fps,
            dist_json(&stats.intervals),
            gaps_json(&stats.gaps),
            stats.copy_failures,
            stats.media_ended,
            stats.player_failed.iter().map(|f| jstr(f)).collect::<Vec<_>>().join(","),
        ));
    }
    json.push_str("  ],\n");
    json.push_str(&format!(
        "  \"seeks\": {{\"summary\":{},\"items\":[{}]}}\n",
        seek_summary_json(&seeks_all),
        seeks_all
            .iter()
            .map(seek_item_json)
            .collect::<Vec<_>>()
            .join(",")
    ));
    json.push_str("}\n");

    if let Some(out) = cli.str("json") {
        if let Some(parent) = Path::new(out).parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(out, &json).map_err(|error| format!("write {out}: {error}"))?;
        println!("wrote {out}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// List mode (direct multi-cut playback with MediaPlaybackList)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ListItemInfo {
    idx: usize,
    shot_id: String,
    source: String,
    path: String,
    start_s: f64,
    dur_s: f64,
}

fn build_list(
    project: &Project,
    shots: &[&Shot],
) -> Result<(MediaPlaybackList, Vec<ListItemInfo>, f64), String> {
    let t0 = Instant::now();
    let list =
        MediaPlaybackList::new().map_err(|error| format!("MediaPlaybackList::new: {error}"))?;
    let _ = list.SetAutoRepeatEnabled(false);
    let _ = list.SetShuffleEnabled(false);
    let mut infos = Vec::new();
    for (idx, shot) in shots.iter().enumerate() {
        let file = project
            .files
            .iter()
            .find(|file| file.id == shot.source)
            .ok_or_else(|| {
                format!(
                    "shot {} references missing file id {}",
                    shot.id, shot.source
                )
            })?;
        let path = std::path::absolute(&file.path).unwrap_or_else(|_| file.path.clone());
        if !path.is_file() {
            return Err(format!("source file missing: {}", path.display()));
        }
        let storage = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
            .map_err(|error| format!("GetFileFromPathAsync({}): {error}", path.display()))?
            .join()
            .map_err(|error| format!("GetFileFromPathAsync join({}): {error}", path.display()))?;
        let source = MediaSource::CreateFromStorageFile(&storage)
            .map_err(|error| format!("CreateFromStorageFile({}): {error}", path.display()))?;
        let duration = (shot.end - shot.start).max(0.0);
        let item = MediaPlaybackItem::CreateWithStartTimeAndDurationLimit(
            &source,
            ticks(shot.start),
            ticks(duration),
        )
        .map_err(|error| {
            format!(
                "CreateWithStartTimeAndDurationLimit(shot={}, start={}, dur={}): {error}",
                shot.id, shot.start, duration
            )
        })?;
        let items = list
            .Items()
            .map_err(|error| format!("list.Items: {error}"))?;
        items
            .Append(&item)
            .map_err(|error| format!("items.Append: {error}"))?;
        let api_start = item.StartTime().map(seconds).unwrap_or(f64::NAN);
        let api_limit = item
            .DurationLimit()
            .ok()
            .and_then(|limit| limit.Value().ok())
            .map(seconds)
            .unwrap_or(f64::NAN);
        println!(
            "  built item[{idx}] shot={} requested_start={:.3}s requested_limit={:.3}s api_StartTime={:.3}s api_DurationLimit={:.3}s",
            shot.id, shot.start, duration, api_start, api_limit
        );
        infos.push(ListItemInfo {
            idx,
            shot_id: shot.id.clone(),
            source: shot.source.clone(),
            path: path.display().to_string(),
            start_s: shot.start,
            dur_s: duration,
        });
    }
    let setup_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok((list, infos, setup_ms))
}

#[derive(Clone, Default)]
struct ItemRun {
    idx: usize,
    shot_id: String,
    requested_dur_s: f64,
    expected_frames: f64,
    frames: usize,
    first_t_ms: Option<f64>,
    last_t_ms: Option<f64>,
    span_ms: Option<f64>,
    first_pos_s: Option<f64>,
    last_pos_s: Option<f64>,
    gap_from_prev_ms: Option<f64>,
    extra_gap_ms: Option<f64>,
}

impl ItemRun {
    fn missing_frames(&self) -> f64 {
        self.expected_frames - self.frames as f64
    }
}

#[allow(dead_code)]
struct ChangeAnalysis {
    t_ms: f64,
    idx: u32,
    reason: i32,
    pos_s: f64,
    item_start_s: f64,
    last_before_ms: Option<f64>,
    first_after_ms: Option<f64>,
    gap_ms: Option<f64>,
    last_before_item: Option<u32>,
    first_after_item: Option<u32>,
}

struct ListRun {
    items: Vec<ListItemInfo>,
    setup_ms: f64,
    open_ms: f64,
    width: u32,
    height: u32,
    natural_duration_s: f64,
    start_latency_ms: f64,
    run_s: f64,
    ended: bool,
    ended_after_play_ms: Option<f64>,
    frames: usize,
    span_s: f64,
    expected_frames_sum: f64,
    expected_frames_time: f64,
    pos_advance_s: f64,
    observed_fps: f64,
    gaps: GapSummary,
    copy_failures: usize,
    per_item: Vec<ItemRun>,
    changes: Vec<ChangeRec>,
    change_analysis: Vec<ChangeAnalysis>,
    items_opened: Vec<ItemOpenRec>,
    item_failed: Vec<String>,
    player_failed: Vec<String>,
    startup_changes_before_play: usize,
    list_seeks: ListSeekResult,
    first_frame_t_ms: f64,
    last_frame_t_ms: f64,
    t_play_ms: f64,
    t_stop_ms: f64,
}

fn analyze_list(
    frames: &[FrameRec],
    changes: &[ChangeRec],
    infos: &[ListItemInfo],
    fps: f64,
) -> (Vec<ItemRun>, Vec<ChangeAnalysis>) {
    let mut runs: Vec<ItemRun> = infos
        .iter()
        .map(|info| ItemRun {
            idx: info.idx,
            shot_id: info.shot_id.clone(),
            requested_dur_s: info.dur_s,
            expected_frames: info.dur_s * fps,
            ..Default::default()
        })
        .collect();
    for frame in frames {
        let i = frame.item as usize;
        if i < runs.len() {
            let run = &mut runs[i];
            run.frames += 1;
            if run.first_t_ms.is_none() {
                run.first_t_ms = Some(frame.t_ms);
                run.first_pos_s = Some(frame.pos_s);
            }
            run.last_t_ms = Some(frame.t_ms);
            run.last_pos_s = Some(frame.pos_s);
        }
    }
    let mut prev_played: Option<usize> = None;
    let nominal = 1000.0 / fps;
    for i in 0..runs.len() {
        if runs[i].frames >= 1 {
            let first = runs[i].first_t_ms.unwrap_or(f64::NAN);
            if let Some(prev) = prev_played {
                let last = runs[prev].last_t_ms.unwrap_or(f64::NAN);
                let gap = first - last;
                runs[i].gap_from_prev_ms = Some(gap);
                runs[i].extra_gap_ms = Some(gap - nominal);
            }
            prev_played = Some(i);
        }
    }
    for run in &mut runs {
        if let (Some(first), Some(last)) = (run.first_t_ms, run.last_t_ms) {
            run.span_ms = Some(last - first);
        }
    }

    let mut analysis = Vec::new();
    for change in changes {
        let last_before = frames.iter().rev().find(|frame| frame.t_ms < change.t_ms);
        let first_after = frames.iter().find(|frame| frame.t_ms >= change.t_ms);
        let gap_ms = match (last_before, first_after) {
            (Some(before), Some(after)) => Some(after.t_ms - before.t_ms),
            _ => None,
        };
        analysis.push(ChangeAnalysis {
            t_ms: change.t_ms,
            idx: change.idx,
            reason: change.reason,
            pos_s: change.pos_s,
            item_start_s: change.item_start_s,
            last_before_ms: last_before.map(|frame| frame.t_ms),
            first_after_ms: first_after.map(|frame| frame.t_ms),
            gap_ms,
            last_before_item: last_before.map(|frame| frame.item),
            first_after_item: first_after.map(|frame| frame.item),
        });
    }
    (runs, analysis)
}

fn run_list_once(
    project: &Project,
    shots: &[&Shot],
    seconds_cap: f64,
    fps: f64,
    list_seek_count: usize,
    dump_prefix: Option<&str>,
) -> Result<ListRun, String> {
    let (list, infos, setup_ms) = build_list(project, shots)?;
    let list = Arc::new(list);

    let surface = Surface::new().map_err(|error| format!("D3D surface: {error}"))?;
    let rec = Arc::new(Recording::new(surface));
    let (tx, rx) = mpsc::channel::<Signal>();
    let player = build_player(&rec, Some(Arc::clone(&list)), tx)
        .map_err(|error| format!("build_player: {error}"))?;
    let _close = CloseOnDrop(&player);
    attach_list_handlers(&rec, &list, &player)
        .map_err(|error| format!("attach list handlers: {error}"))?;

    let t_set = rec.now_ms();
    player
        .SetSource(list.as_ref())
        .map_err(|error| format!("SetSource(list): {error}"))?;
    let open_ms = wait_open(&rx, &rec, t_set, Duration::from_secs(20)).map_err(|error| {
        format!(
            "{error} | item_failed={:?} player_failed={:?}",
            rec.item_failed.lock().unwrap(),
            rec.player_failed.lock().unwrap()
        )
    })?;

    let session = player
        .PlaybackSession()
        .map_err(|error| format!("PlaybackSession: {error}"))?;
    let width = session.NaturalVideoWidth().unwrap_or(0);
    let height = session.NaturalVideoHeight().unwrap_or(0);
    let natural_duration_s = session.NaturalDuration().map(seconds).unwrap_or(0.0);

    std::thread::sleep(Duration::from_millis(200));

    let t_play = rec.now_ms();
    player.Play().map_err(|error| format!("Play: {error}"))?;
    let first_t = wait_first_frame(&rec, t_play, Duration::from_secs(15)).ok_or_else(|| {
        format!(
            "no VideoFrameAvailable within 15 s of Play() | state={} item_failed={:?} player_failed={:?} changes={:?}",
            session.PlaybackState().map(|s| state_name(s.0)).unwrap_or("?"),
            rec.item_failed.lock().unwrap(),
            rec.player_failed.lock().unwrap(),
            rec.changes.lock().unwrap().iter().map(|c| (c.t_ms - t_play, c.idx, c.reason)).collect::<Vec<_>>(),
        )
    })?;
    let start_latency_ms = first_t - t_play;

    let run_until = Instant::now() + Duration::from_secs_f64(seconds_cap);
    let mut ended = false;
    loop {
        if rec.media_ended.lock().unwrap().iter().any(|t| *t >= t_play) {
            ended = true;
            break;
        }
        if Instant::now() >= run_until {
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let t_stop = rec.now_ms();
    let _ = player.Pause();
    std::thread::sleep(Duration::from_millis(80));

    let ended_after_play_ms = rec
        .media_ended
        .lock()
        .unwrap()
        .iter()
        .copied()
        .find(|t| *t >= t_play)
        .map(|t| t - t_play);

    let frames: Vec<FrameRec> = rec
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame.t_ms >= t_play && frame.t_ms <= t_stop)
        .cloned()
        .collect();
    let all_changes = rec.changes.lock().unwrap().clone();
    let startup_changes_before_play = all_changes.iter().filter(|c| c.t_ms < t_play).count();
    let changes: Vec<ChangeRec> = all_changes
        .iter()
        .filter(|c| c.t_ms >= t_play && c.t_ms <= t_stop)
        .cloned()
        .collect();

    if frames.len() < 2 {
        return Err(format!(
            "too few frames in list run: {} (ended={ended}, changes={}, item_failed={:?}, player_failed={:?})",
            frames.len(),
            changes.len(),
            rec.item_failed.lock().unwrap(),
            rec.player_failed.lock().unwrap()
        ));
    }

    let first = &frames[0];
    let last = &frames[frames.len() - 1];
    let span_s = (last.t_ms - first.t_ms) / 1000.0;
    let expected_frames_time = span_s * fps + 1.0;
    let pos_advance_s = if first.pos_s >= 0.0 && last.pos_s >= 0.0 {
        last.pos_s - first.pos_s
    } else {
        0.0
    };
    let observed_fps = if span_s > 0.0 {
        (frames.len() as f64 - 1.0) / span_s
    } else {
        0.0
    };
    let gaps = gap_summary(&frames);
    let (per_item, change_analysis) = analyze_list(&frames, &changes, &infos, fps);
    let expected_frames_sum: f64 = infos.iter().map(|info| info.dur_s * fps).sum();

    if let Some(prefix) = dump_prefix {
        let mut frames_csv = String::from("t_ms,pos_s,item\n");
        for frame in &frames {
            frames_csv.push_str(&format!(
                "{:.3},{:.4},{}\n",
                frame.t_ms, frame.pos_s, frame.item
            ));
        }
        let _ = fs::write(format!("{prefix}-frames.csv"), frames_csv);
        let mut changes_csv = String::from("t_ms,idx,reason,pos_s,item_start_s\n");
        for change in &all_changes {
            changes_csv.push_str(&format!(
                "{:.3},{},{},{:.4},{:.4}\n",
                change.t_ms,
                change.idx,
                reason_name(change.reason),
                change.pos_s,
                change.item_start_s
            ));
        }
        let _ = fs::write(format!("{prefix}-changes.csv"), changes_csv);
        let mut opens_csv = String::from("t_ms,idx,pos_s\n");
        for opened in rec.items_opened.lock().unwrap().iter() {
            opens_csv.push_str(&format!(
                "{:.3},{},{:.4}\n",
                opened.t_ms, opened.idx, opened.pos_s
            ));
        }
        let _ = fs::write(format!("{prefix}-opened.csv"), opens_csv);
    }

    // Optional list seek experiment on a fresh list/player (after the steady run).
    let list_seeks = if list_seek_count > 0 {
        run_list_seeks(project, shots, fps, list_seek_count)
    } else {
        ListSeekResult::default()
    };

    Ok(ListRun {
        items: infos,
        setup_ms,
        open_ms,
        width,
        height,
        natural_duration_s,
        start_latency_ms,
        run_s: (t_stop - t_play) / 1000.0,
        ended,
        ended_after_play_ms,
        frames: frames.len(),
        span_s,
        expected_frames_sum,
        expected_frames_time,
        pos_advance_s,
        observed_fps,
        gaps,
        copy_failures: rec.copy_failed.lock().unwrap().len(),
        per_item,
        changes,
        change_analysis,
        items_opened: rec.items_opened.lock().unwrap().clone(),
        item_failed: rec.item_failed.lock().unwrap().clone(),
        player_failed: rec.player_failed.lock().unwrap().clone(),
        startup_changes_before_play,
        list_seeks,
        first_frame_t_ms: first.t_ms,
        last_frame_t_ms: last.t_ms,
        t_play_ms: t_play,
        t_stop_ms: t_stop,
    })
}

fn print_list_run(label: &str, run: &ListRun) {
    println!("== {label} ==");
    println!(
        "items={} setup={:.1} ms, open={:.1} ms, video={}x{}, natural_duration={:.2} s",
        run.items.len(),
        run.setup_ms,
        run.open_ms,
        run.width,
        run.height,
        run.natural_duration_s
    );
    for item in &run.items {
        println!(
            "  item[{}] {} source={} file={} start={:.3}s dur={:.3}s",
            item.idx, item.shot_id, item.source, item.path, item.start_s, item.dur_s
        );
    }
    println!(
        "start latency (Play -> first VideoFrameAvailable) = {:.2} ms",
        run.start_latency_ms
    );
    println!(
        "run={:.2} s, frames={}, span={:.3} s, observed={:.2} fps, ended={} ended_after_play={:?} ms",
        run.run_s,
        run.frames,
        run.span_s,
        run.observed_fps,
        run.ended,
        run.ended_after_play_ms.map(|v| format!("{v:.1}"))
    );
    println!(
        "expected_frames_sum={:.1} (sum dur*fps), expected_by_time={:.1}, pos_advance={:.3} s, copy_failures={}",
        run.expected_frames_sum, run.expected_frames_time, run.pos_advance_s, run.copy_failures
    );
    println!("frame intervals (ms): {}", fmt_dist(&run.gaps.intervals));
    println!(
        "gaps: >20ms={} >25ms={} >33.4ms={} >50ms={} >100ms={}",
        run.gaps.gt20, run.gaps.gt25, run.gaps.gt34, run.gaps.gt50, run.gaps.gt100
    );
    println!("per item (frames vs expected = dur*60; gap_from_prev includes nominal interval):");
    for item in &run.per_item {
        println!(
            "  item[{}] {} dur={:.3}s expected={:.1} frames={} missing={:+.1} first_t={} last_t={} span={} gap_from_prev={} extra_gap={} pos=[{}, {}]",
            item.idx,
            item.shot_id,
            item.requested_dur_s,
            item.expected_frames,
            item.frames,
            item.missing_frames(),
            item.first_t_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.last_t_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.span_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.gap_from_prev_ms
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "-".into()),
            item.extra_gap_ms
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "-".into()),
            item.first_pos_s
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into()),
            item.last_pos_s
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into()),
        );
    }
    println!(
        "current-item changes ({} during play, {} before play):",
        run.changes.len(),
        run.startup_changes_before_play
    );
    for change in &run.changes {
        let analysis = run
            .change_analysis
            .iter()
            .find(|analysis| analysis.t_ms == change.t_ms);
        println!(
            "  change idx={} reason={} t_play+{:.1}ms pos={:.3}s item_start={:.3}s | last_before={} first_after={} gap={}ms",
            change.idx,
            reason_name(change.reason),
            change.t_ms - run.t_play_ms,
            change.pos_s,
            change.item_start_s,
            analysis
                .and_then(|a| a.last_before_ms.map(|v| format!("{v:.1}")))
                .unwrap_or_else(|| "-".into()),
            analysis
                .and_then(|a| a.first_after_ms.map(|v| format!("{v:.1}")))
                .unwrap_or_else(|| "-".into()),
            analysis
                .and_then(|a| a.gap_ms.map(|v| format!("{v:.1}")))
                .unwrap_or_else(|| "-".into()),
        );
    }
    println!(
        "items_opened={} item_failed={:?} player_failed={:?}",
        run.items_opened.len(),
        run.item_failed,
        run.player_failed
    );
    print_list_seeks(&run.list_seeks);
}

// --- list-mode seeking (MoveTo + SetPosition) ---

#[derive(Clone, Default)]
struct ListSeekItem {
    target_idx: usize,
    target_shot: String,
    ok: bool,
    move_to_ms: Option<f64>,
    move_frame_ms: Option<f64>,
    pos_at_change_s: Option<f64>,
    position_relative: String,
    set_pos_target_s: Option<f64>,
    set_pos_done_ms: Option<f64>,
    set_pos_frame_ms: Option<f64>,
    set_pos_landing_error_ms: Option<f64>,
    note: String,
}

#[derive(Clone, Default)]
struct ListSeekResult {
    error: Option<String>,
    setup_ms: f64,
    open_ms: f64,
    start_latency_ms: f64,
    items: Vec<ListSeekItem>,
}

fn print_list_seeks(seeks: &ListSeekResult) {
    if seeks.items.is_empty() && seeks.error.is_none() {
        return;
    }
    println!("list seeks:");
    if let Some(error) = &seeks.error {
        println!("  error: {error}");
    }
    for (i, item) in seeks.items.iter().enumerate() {
        println!(
            "  seek[{i}] -> item[{}] {}: move_to={} ms, move_frame={} ms, pos_at_change={} s, rel={} | SetPosition({}) -> done={} ms frame={} ms err={} ms ok={} {}",
            item.target_idx,
            item.target_shot,
            item.move_to_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.move_frame_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.pos_at_change_s
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into()),
            item.position_relative,
            item.set_pos_target_s
                .map(|v| format!("{v:.3}"))
                .unwrap_or_else(|| "-".into()),
            item.set_pos_done_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.set_pos_frame_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.set_pos_landing_error_ms
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "-".into()),
            item.ok,
            item.note
        );
    }
}

fn run_list_seeks(project: &Project, shots: &[&Shot], _fps: f64, count: usize) -> ListSeekResult {
    let mut res = ListSeekResult::default();
    if count == 0 || shots.is_empty() {
        return res;
    }
    let (list, infos, setup_ms) = match build_list(project, shots) {
        Ok(value) => value,
        Err(error) => {
            res.error = Some(error);
            return res;
        }
    };
    res.setup_ms = setup_ms;
    let list = Arc::new(list);
    let surface = match Surface::new() {
        Ok(surface) => surface,
        Err(error) => {
            res.error = Some(format!("D3D surface: {error}"));
            return res;
        }
    };
    let rec = Arc::new(Recording::new(surface));
    let (tx, rx) = mpsc::channel::<Signal>();
    let player = match build_player(&rec, Some(Arc::clone(&list)), tx) {
        Ok(player) => player,
        Err(error) => {
            res.error = Some(format!("build_player: {error}"));
            return res;
        }
    };
    let _close = CloseOnDrop(&player);
    if let Err(error) = attach_list_handlers(&rec, &list, &player) {
        res.error = Some(format!("attach list handlers: {error}"));
        return res;
    }
    let t_set = rec.now_ms();
    if let Err(error) = player.SetSource(list.as_ref()) {
        res.error = Some(format!("SetSource: {error}"));
        return res;
    }
    res.open_ms = match wait_open(&rx, &rec, t_set, Duration::from_secs(20)) {
        Ok(value) => value,
        Err(error) => {
            res.error = Some(error);
            return res;
        }
    };
    std::thread::sleep(Duration::from_millis(200));
    let t_play = rec.now_ms();
    if let Err(error) = player.Play() {
        res.error = Some(format!("Play: {error}"));
        return res;
    }
    match wait_first_frame(&rec, t_play, Duration::from_secs(15)) {
        Some(t) => res.start_latency_ms = t - t_play,
        None => {
            res.error = Some("no first frame within 15 s".to_string());
            return res;
        }
    }
    let session = match player.PlaybackSession() {
        Ok(session) => session,
        Err(error) => {
            res.error = Some(format!("PlaybackSession: {error}"));
            return res;
        }
    };
    let n = infos.len();
    if n < 2 {
        res.error = Some("need at least 2 items to test MoveTo".to_string());
        return res;
    }

    // Deterministic pseudo-random targets, never the same as the current item.
    let mut targets = Vec::new();
    let mut prev = 0usize;
    let mut state: u64 = 0xD1B5_4A32_D192_ED03;
    let mut attempts = 0;
    while targets.len() < count && attempts < 10_000 {
        attempts += 1;
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let idx = ((state >> 33) as usize) % n;
        if idx == prev {
            continue;
        }
        prev = idx;
        targets.push(idx);
    }

    for target in targets {
        let info = &infos[target];
        let mut item = ListSeekItem {
            target_idx: target,
            target_shot: info.shot_id.clone(),
            ..Default::default()
        };
        // Ensure playback is running before moving.
        let state = session.PlaybackState().map(|s| s.0).unwrap_or(-1);
        if state != MediaPlaybackState::Playing.0 {
            let _ = player.Play();
            std::thread::sleep(Duration::from_millis(120));
        }
        let t_req = rec.now_ms();
        if let Err(error) = list.MoveTo(target as u32) {
            item.note = format!("MoveTo: {error}");
            res.items.push(item);
            continue;
        }
        let change = match wait_change(
            &rec,
            t_req,
            Some(target as u32),
            Duration::from_millis(4000),
        ) {
            Some(change) => change,
            None => {
                item.note = "no CurrentItemChanged to target within 4 s".to_string();
                res.items.push(item);
                continue;
            }
        };
        item.move_to_ms = Some(change.t_ms - t_req);
        item.pos_at_change_s = Some(change.pos_s);
        let frame = match wait_frame_where(
            &rec,
            change.t_ms,
            Some(target as u32),
            Duration::from_millis(4000),
        ) {
            Some(frame) => frame,
            None => {
                item.note = "no frame for target item within 4 s after change".to_string();
                res.items.push(item);
                continue;
            }
        };
        item.move_frame_ms = Some(frame.t_ms - t_req);

        // SetPosition inside the target item: figure out whether session.Position() is
        // item-relative or list-relative from the observed value at the item change.
        let cum_before: f64 = infos[..target].iter().map(|i| i.dur_s).sum();
        let pos_at_change = change.pos_s;
        let rel = if target == 0 {
            "ambiguous(item0)".to_string()
        } else if cum_before > 0.75 && (pos_at_change - cum_before).abs() < 0.75 {
            "list".to_string()
        } else {
            "item".to_string()
        };
        item.position_relative = rel.clone();
        let offset = (info.dur_s * 0.4).clamp(0.05, 0.8);
        let target_pos = if rel == "list" {
            cum_before + offset
        } else {
            offset
        };
        item.set_pos_target_s = Some(target_pos);
        let t_sp = rec.now_ms();
        match session.SetPosition(ticks(target_pos)) {
            Ok(()) => match wait_seek_done(&rec, t_sp, Duration::from_millis(2500)) {
                Some(done) => {
                    item.set_pos_done_ms = Some(done.t_ms - t_sp);
                    item.set_pos_landing_error_ms = Some((done.pos_s - target_pos) * 1000.0);
                    if let Some(frame) = wait_frame_where(
                        &rec,
                        done.t_ms,
                        Some(target as u32),
                        Duration::from_millis(2500),
                    ) {
                        item.set_pos_frame_ms = Some(frame.t_ms - t_sp);
                    }
                    item.ok = true;
                }
                None => {
                    item.note = "SetPosition: timeout waiting for SeekCompleted".to_string();
                }
            },
            Err(error) => {
                item.note = format!("SetPosition: {error}");
            }
        }
        res.items.push(item);
        std::thread::sleep(Duration::from_millis(120));
    }
    res
}

fn list_run_json(
    label: &str,
    cli: &Cli,
    max_shots: usize,
    seconds_cap: f64,
    fps: f64,
    run: &ListRun,
) -> String {
    let mut json = String::new();
    json.push_str("{\n");
    json.push_str("  \"mode\": \"list\",\n");
    json.push_str("  \"ok\": true,\n");
    json.push_str(&format!("  \"label\": {},\n", jstr(label)));
    json.push_str(&format!(
        "  \"project\": {},\n",
        jstr(cli.positional.first().map(String::as_str).unwrap_or(""))
    ));
    json.push_str(&format!("  \"started_unix\": {:.0},\n", unix_now()));
    json.push_str(&format!("  \"max_shots\": {max_shots},\n"));
    json.push_str(&format!("  \"seconds_cap\": {seconds_cap},\n"));
    json.push_str(&format!("  \"nominal_fps\": {fps},\n"));
    json.push_str(&format!("  \"setup_ms\": {:.3},\n", run.setup_ms));
    json.push_str(&format!("  \"open_ms\": {:.3},\n", run.open_ms));
    json.push_str(&format!(
        "  \"natural_duration_s\": {:.4},\n",
        run.natural_duration_s
    ));
    json.push_str(&format!(
        "  \"video\": {{\"width\":{},\"height\":{}}},\n",
        run.width, run.height
    ));
    json.push_str(&format!(
        "  \"start_latency_ms\": {:.3},\n",
        run.start_latency_ms
    ));
    json.push_str(&format!("  \"run_s\": {:.4},\n", run.run_s));
    json.push_str(&format!("  \"ended\": {},\n", run.ended));
    json.push_str(&format!(
        "  \"ended_after_play_ms\": {},\n",
        opt_json(run.ended_after_play_ms)
    ));
    json.push_str(&format!("  \"t_play_ms\": {:.3},\n", run.t_play_ms));
    json.push_str(&format!(
        "  \"first_frame_t_ms\": {:.3},\n",
        run.first_frame_t_ms
    ));
    json.push_str(&format!(
        "  \"last_frame_t_ms\": {:.3},\n",
        run.last_frame_t_ms
    ));
    json.push_str(&format!("  \"t_stop_ms\": {:.3},\n", run.t_stop_ms));
    json.push_str(&format!("  \"frames\": {},\n", run.frames));
    json.push_str(&format!("  \"span_s\": {:.4},\n", run.span_s));
    json.push_str(&format!(
        "  \"expected_frames_sum\": {:.3},\n",
        run.expected_frames_sum
    ));
    json.push_str(&format!(
        "  \"expected_frames_by_time\": {:.3},\n",
        run.expected_frames_time
    ));
    json.push_str(&format!("  \"pos_advance_s\": {:.4},\n", run.pos_advance_s));
    json.push_str(&format!("  \"observed_fps\": {:.3},\n", run.observed_fps));
    json.push_str(&format!(
        "  \"interval_ms\": {},\n",
        dist_json(&run.gaps.intervals)
    ));
    json.push_str(&format!("  \"gaps\": {},\n", gaps_json(&run.gaps)));
    json.push_str(&format!("  \"copy_failures\": {},\n", run.copy_failures));

    json.push_str("  \"items\": [\n");
    for (i, item) in run.items.iter().enumerate() {
        let comma = if i + 1 < run.items.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"idx\":{},\"shot_id\":{},\"source\":{},\"path\":{},\"start_s\":{:.3},\"dur_s\":{:.3}}}{comma}\n",
            item.idx,
            jstr(&item.shot_id),
            jstr(&item.source),
            jstr(&item.path),
            item.start_s,
            item.dur_s
        ));
    }
    json.push_str("  ],\n");

    json.push_str("  \"per_item\": [\n");
    for (i, item) in run.per_item.iter().enumerate() {
        let comma = if i + 1 < run.per_item.len() { "," } else { "" };
        json.push_str(&format!(
            "    {{\"idx\":{},\"shot_id\":{},\"requested_dur_s\":{:.4},\"expected_frames\":{:.3},\"frames\":{},\"missing_frames\":{:.3},\"first_t_ms\":{},\"last_t_ms\":{},\"span_ms\":{},\"first_pos_s\":{},\"last_pos_s\":{},\"gap_from_prev_ms\":{},\"extra_gap_ms\":{}}}{comma}\n",
            item.idx,
            jstr(&item.shot_id),
            item.requested_dur_s,
            item.expected_frames,
            item.frames,
            item.missing_frames(),
            opt_json(item.first_t_ms),
            opt_json(item.last_t_ms),
            opt_json(item.span_ms),
            opt_json(item.first_pos_s),
            opt_json(item.last_pos_s),
            opt_json(item.gap_from_prev_ms),
            opt_json(item.extra_gap_ms),
        ));
    }
    json.push_str("  ],\n");

    json.push_str("  \"changes\": [\n");
    for (i, change) in run.changes.iter().enumerate() {
        let comma = if i + 1 < run.changes.len() { "," } else { "" };
        let analysis = run
            .change_analysis
            .iter()
            .find(|analysis| analysis.t_ms == change.t_ms);
        json.push_str(&format!(
            "    {{\"t_ms\":{:.3},\"idx\":{},\"reason\":{},\"reason_code\":{},\"pos_s\":{:.4},\"item_start_s\":{:.4},\"last_before_ms\":{},\"first_after_ms\":{},\"gap_ms\":{},\"last_before_item\":{},\"first_after_item\":{}}}{comma}\n",
            change.t_ms,
            change.idx,
            jstr(reason_name(change.reason)),
            change.reason,
            change.pos_s,
            change.item_start_s,
            opt_json(analysis.and_then(|a| a.last_before_ms)),
            opt_json(analysis.and_then(|a| a.first_after_ms)),
            opt_json(analysis.and_then(|a| a.gap_ms)),
            analysis.and_then(|a| a.last_before_item).map(|v| v.to_string()).unwrap_or_else(|| "null".into()),
            analysis.and_then(|a| a.first_after_item).map(|v| v.to_string()).unwrap_or_else(|| "null".into()),
        ));
    }
    json.push_str("  ],\n");

    json.push_str("  \"items_opened\": [");
    for (i, opened) in run.items_opened.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"t_ms\":{:.3},\"idx\":{},\"pos_s\":{:.4}}}",
            opened.t_ms, opened.idx, opened.pos_s
        ));
    }
    json.push_str("],\n");
    json.push_str(&format!(
        "  \"startup_changes_before_play\": {},\n",
        run.startup_changes_before_play
    ));
    json.push_str(&format!(
        "  \"item_failed\": [{}],\n",
        run.item_failed
            .iter()
            .map(|s| jstr(s))
            .collect::<Vec<_>>()
            .join(",")
    ));
    json.push_str(&format!(
        "  \"player_failed\": [{}],\n",
        run.player_failed
            .iter()
            .map(|s| jstr(s))
            .collect::<Vec<_>>()
            .join(",")
    ));

    // list seeks
    json.push_str("  \"list_seeks\": {");
    json.push_str(&format!(
        "\"error\":{},\"setup_ms\":{:.3},\"open_ms\":{:.3},\"start_latency_ms\":{:.3},\"items\":[",
        run.list_seeks
            .error
            .as_deref()
            .map(jstr)
            .unwrap_or_else(|| "null".into()),
        run.list_seeks.setup_ms,
        run.list_seeks.open_ms,
        run.list_seeks.start_latency_ms
    ));
    for (i, item) in run.list_seeks.items.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!(
            "{{\"target_idx\":{},\"target_shot\":{},\"ok\":{},\"move_to_ms\":{},\"move_frame_ms\":{},\"pos_at_change_s\":{},\"position_relative\":{},\"set_pos_target_s\":{},\"set_pos_done_ms\":{},\"set_pos_frame_ms\":{},\"set_pos_landing_error_ms\":{},\"note\":{}}}",
            item.target_idx,
            jstr(&item.target_shot),
            item.ok,
            opt_json(item.move_to_ms),
            opt_json(item.move_frame_ms),
            opt_json(item.pos_at_change_s),
            jstr(&item.position_relative),
            opt_json(item.set_pos_target_s),
            opt_json(item.set_pos_done_ms),
            opt_json(item.set_pos_frame_ms),
            opt_json(item.set_pos_landing_error_ms),
            jstr(&item.note),
        ));
    }
    json.push_str("]}\n");
    json.push_str("}\n");
    json
}

fn run_list(args: &[String]) -> Result<(), String> {
    let cli = Cli::parse(args)?;
    let project_path = cli
        .positional
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "list: missing <project.json>".to_string())?;
    if !project_path.is_file() {
        return Err(format!("project not found: {}", project_path.display()));
    }
    let max_shots = cli.usize("max-shots", 6).max(1);
    let seconds_cap = cli.f64("seconds", 12.0);
    let fps = cli.f64("fps", 60.0);
    let list_seek_count = cli.usize("list-seeks", 0);
    let label = cli.str("label").unwrap_or("list").to_string();
    let json_path = cli.str("json").map(|value| value.to_string());
    let dump_prefix = cli.str("dump-frames").map(|value| value.to_string());

    println!("== playback_probe list ==");
    println!("project: {}", project_path.display());
    println!(
        "max-shots: {max_shots}, seconds cap: {seconds_cap}, nominal fps: {fps}, list-seeks: {list_seek_count}"
    );

    let project = Project::load(&project_path).map_err(|error| format!("load project: {error}"))?;
    let included = project.included_shots();
    println!("project enabled shots: {}", included.len());
    let selected: Vec<&Shot> = included.into_iter().take(max_shots).collect();

    match run_list_once(
        &project,
        &selected,
        seconds_cap,
        fps,
        list_seek_count,
        dump_prefix.as_deref(),
    ) {
        Ok(run) => {
            print_list_run(&label, &run);
            if let Some(out) = &json_path {
                let json = list_run_json(&label, &cli, max_shots, seconds_cap, fps, &run);
                if let Some(parent) = Path::new(out).parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(out, json).map_err(|error| format!("write {out}: {error}"))?;
                println!("wrote {out}");
            }
            Ok(())
        }
        Err(error) => {
            eprintln!("list run failed: {error}");
            if let Some(out) = &json_path {
                let json = format!(
                    "{{\n  \"mode\": \"list\",\n  \"ok\": false,\n  \"label\": {},\n  \"project\": {},\n  \"max_shots\": {max_shots},\n  \"seconds_cap\": {seconds_cap},\n  \"error\": {}\n}}\n",
                    jstr(&label),
                    jstr(&project_path.display().to_string()),
                    jstr(&error)
                );
                let _ = fs::write(out, json);
            }
            Err(error)
        }
    }
}
