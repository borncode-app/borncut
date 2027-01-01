//! Decoder workers. Each owns one montage clip at a time and fills a short queue of frames on the
//! GPU, so the next clip is decoded before the current one ends.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, E_FAIL};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIDevice3, IDXGIKeyedMutex,
    IDXGIResource1,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, Interface, PCWSTR, Result};

use crate::mf;
use crate::plan::{Clip, FPS, due};
use crate::trace;

/// Frames a worker decodes ahead of the presenter.
const QUEUE: usize = 6;
/// Open source files each worker keeps.
const READERS: usize = 2;
/// Reading forward is cheaper than seeking within this distance.
const FORWARD_SECONDS: f64 = 0.75;
const EDIT_CACHE_BYTES: usize = 96 * 1024 * 1024;
const EDIT_CACHE_FRAMES: usize = 64;

#[cfg(test)]
mod edit_tests {
    use super::*;

    #[test]
    fn an_edit_window_keeps_exact_frames_for_reverse_motion() {
        let Some(ffmpeg) = borncut_core::find_ffmpeg() else { return };
        let folder = PathBuf::from(std::env::var_os("BORNCUT_DATA_DIR").expect("run isolated"));
        let path = folder.join("edit-window.mp4");
        assert!(std::process::Command::new(ffmpeg)
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=s=160x90:r=60:d=2", "-c:v", "libx264", "-g", "30"])
            .arg(&path).status().unwrap().success());
        let slot = Slot::new(Gpu {
            present: Some(crate::create_present_gpu().unwrap().device),
            ..crate::create_gpu(true).unwrap()
        }, || {});
        let clip = Clip { path, start: 0, frames: 120, source_in: 0, has_audio: false, audio: Default::default() };
        slot.start_edit(clip, 25, 45);
        let until = Instant::now() + std::time::Duration::from_secs(3);
        while slot.busy() && Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        for local in (25..45).rev() {
            let frame = slot.take_edit(local).expect("exact frame retained");
            assert_eq!(frame.local, local);
            assert!(((frame.picture.tag as u32) as f64 - local as f64 * 1000.0 / 60.0).abs() < 1.0);
        }
        assert!(slot.take_edit(24).is_none());
        assert!(slot.take_edit(45).is_none());
        slot.release();
        assert!(slot.take_edit(35).is_none());
    }
}

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// `None` forces software decoding.
    pub manager: Option<IMFDXGIDeviceManager>,
    /// The device that draws the pictures. Decoded pictures are shared with it, so decoding and
    /// drawing never wait on the same device lock.
    pub present: Option<ID3D11Device>,
}

// The device is multithread protected; Media Foundation requires the same.
unsafe impl Send for Gpu {}

/// A pool entry: one NV12 texture shared between the decode device and the presenter device,
/// guarded by a keyed mutex (key 0 = free for the next writer or reader).
pub struct Pooled {
    width: u32,
    height: u32,
    decode: ID3D11Texture2D,
    decode_key: IDXGIKeyedMutex,
    texture: ID3D11Texture2D,
    key: IDXGIKeyedMutex,
}

unsafe impl Send for Pooled {}

type Free = Arc<Mutex<Vec<Pooled>>>;

/// A decoded NV12 picture, returned to its pool when dropped.
pub struct Picture {
    /// The picture as the presenter reads it.
    pub texture: ID3D11Texture2D,
    /// Keyed mutex of `texture`; the presenter takes key 0 while it draws from it.
    pub key: IDXGIKeyedMutex,
    pub width: u32,
    pub height: u32,
    /// BT.601 instead of BT.709.
    pub bt601: bool,
    pub full_range: bool,
    /// Degrees the picture has to be turned clockwise to be shown: 0, 90, 180 or 270.
    pub rotation: u32,
    /// Which source picture this is: a hash of the file in the high half, its time in ms below.
    pub tag: u64,
    pooled: Option<Pooled>,
    free: Free,
}

unsafe impl Send for Picture {}
unsafe impl Sync for Picture {}

impl Drop for Picture {
    fn drop(&mut self) {
        let mut free = lock(&self.free);
        if let Some(pooled) = self.pooled.take()
            && free.len() < QUEUE + 2
        {
            free.push(pooled);
        }
    }
}

#[derive(Clone)]
pub struct Frame {
    /// Frame index inside the clip.
    pub local: i64,
    pub picture: Arc<Picture>,
}

#[derive(Default)]
struct State {
    job: Option<(u64, Clip, i64, Option<i64>)>,
    /// The worker is inside a job (decoding, waiting for queue room or reading a sample).
    working: bool,
    queue: VecDeque<Frame>,
    edit_cache: VecDeque<Frame>,
    edit_path: Option<PathBuf>,
    /// Last clip frame the decoder has produced.
    decoded: i64,
    error: Option<String>,
    quit: bool,
    /// Asked to close every reader and to drop the pooled textures.
    release: bool,
    /// Asked to close the inactive reader, keeping the job and its queued frames.
    shrink: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    generation: AtomicU64,
    /// Windows reports low memory: keep only the reader in use.
    low: AtomicBool,
}

pub struct Slot {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Slot {
    /// `ready` is called (from the worker) whenever a new frame or an error is queued.
    pub fn new(gpu: Gpu, ready: impl Fn() + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let thread = thread::spawn(move || run(&gpu, &worker, &ready));
        Self {
            shared,
            thread: Some(thread),
        }
    }

    /// Starts decoding `clip` at `from` frames into it, discarding earlier work.
    pub fn start(&self, clip: Clip, from: i64) {
        self.start_job(clip, from, None);
    }

    /// Decode a bounded interval into a cache that does not consume earlier frames when read.
    pub fn start_edit(&self, clip: Clip, from: i64, until: i64) {
        self.start_job(clip, from, Some(until));
    }

    fn start_job(&self, clip: Clip, from: i64, until: Option<i64>) {
        let mut state = lock(&self.shared.state);
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if until.is_none() || state.edit_path.as_ref() != Some(&clip.path) {
            state.edit_cache.clear();
        }
        state.edit_path = until.map(|_| clip.path.clone());
        state.job = Some((generation, clip, from, until));
        state.queue.clear();
        state.decoded = from - 1;
        state.error = None;
        self.shared.wake.notify_all();
    }

    pub fn take_edit(&self, local: i64) -> Option<Frame> {
        let state = lock(&self.shared.state);
        state.edit_cache.iter().rev().find(|frame| frame.local == local).cloned()
    }

    /// End the edit without tearing down the already open reader.
    pub fn end_edit(&self) {
        let mut state = lock(&self.shared.state);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        state.job = None;
        state.edit_cache.clear();
        state.edit_path = None;
        self.shared.wake.notify_all();
    }

    /// Drops the job, its queued frames, every reader and the pooled textures. The next `start`
    /// works as usual.
    pub fn release(&self) {
        let mut state = lock(&self.shared.state);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        state.job = None;
        state.queue.clear();
        state.edit_cache.clear();
        state.edit_path = None;
        state.error = None;
        state.release = true;
        self.shared.wake.notify_all();
    }

    /// Closes all but the reader in use. The job and its queued frames stay, so Play from here
    /// does not decode again.
    pub fn shrink(&self) {
        lock(&self.shared.state).shrink = true;
        self.shared.wake.notify_all();
    }

    /// Under low memory a worker keeps one reader, from its next job on.
    pub fn set_low_memory(&self, low: bool) {
        self.shared.low.store(low, Ordering::Relaxed);
    }

    /// The newest queued frame at or before `local`, dropping older ones. The frame stays queued
    /// until a later one is asked for. The flag reports that the decoder has reached `local`.
    pub fn take(&self, local: i64) -> Option<(Frame, bool)> {
        let mut state = lock(&self.shared.state);
        while state.queue.len() > 1 && state.queue[1].local <= local {
            state.queue.pop_front();
        }
        let decoded = state.decoded >= local;
        let frame = state.queue.front().filter(|f| f.local <= local).cloned();
        self.shared.wake.notify_all();
        frame.map(|frame| (frame, decoded))
    }

    pub fn error(&self) -> Option<String> {
        lock(&self.shared.state).error.clone()
    }

    /// Frames waiting in the queue.
    pub fn queued(&self) -> usize {
        lock(&self.shared.state).queue.len()
    }

    /// The worker is inside a job; a new job waits for it to leave the job's read first.
    pub fn busy(&self) -> bool {
        let state = lock(&self.shared.state);
        state.working || state.job.is_some()
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = lock(&self.shared.state);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        state.quit = true;
        drop(state);
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Reader {
    path: PathBuf,
    source: IMFSourceReader,
    width: u32,
    height: u32,
    bt601: bool,
    full_range: bool,
    rotation: u32,
    /// The last sample at or before the current slot, and the first one after it.
    held: Option<(f64, IMFSample, Option<Arc<Picture>>)>,
    next: Option<(f64, IMFSample)>,
    ended: bool,
}

impl Reader {
    fn open(gpu: &Gpu, path: &Path) -> Result<Self> {
        let attributes = mf::attributes(3)?;
        unsafe {
            attributes.SetUINT32(&MF_LOW_LATENCY, 0)?;
            if let Some(manager) = &gpu.manager {
                attributes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager)?;
                attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            }
        }
        let source = mf::open_reader(path, &attributes)?;
        mf::select_only(&source, mf::VIDEO_STREAM)?;
        let native = unsafe { source.GetNativeMediaType(mf::VIDEO_STREAM, 0)? };
        // The turn that shows the picture upright, clockwise.
        let rotation = unsafe { native.GetUINT32(&MF_MT_VIDEO_ROTATION) }
            .map_or(0, |turned| turned % 360);
        let missing = unsafe { native.GetGUID(&MF_MT_SUBTYPE) }
            .ok()
            .and_then(|subtype| optional_codec(&subtype));
        let (mut width, mut height, bt601, full_range);
        unsafe {
            let wanted = MFCreateMediaType()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            source
                .SetCurrentMediaType(mf::VIDEO_STREAM, None, &wanted)
                .map_err(|error| match missing {
                    Some(codec) => windows::core::Error::new(
                        E_FAIL,
                        format!("The {codec} codec is not installed."),
                    ),
                    None => error,
                })?;
            let current = source.GetCurrentMediaType(mf::VIDEO_STREAM)?;
            let size = current.GetUINT64(&MF_MT_FRAME_SIZE)?;
            width = (size >> 32) as u32;
            height = size as u32;
            let mut area = MFVideoArea::default();
            let bytes = std::slice::from_raw_parts_mut(
                (&raw mut area).cast::<u8>(),
                size_of::<MFVideoArea>(),
            );
            if current
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None)
                .is_ok()
                && area.Area.cx > 0
                && area.Area.cy > 0
            {
                width = width.min(area.Area.cx as u32);
                height = height.min(area.Area.cy as u32);
            }
            bt601 = match current.GetUINT32(&MF_MT_YUV_MATRIX) {
                Ok(matrix) => matrix == MFVideoTransferMatrix_BT601.0 as u32,
                Err(_) => height < 720,
            };
            full_range = current
                .GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)
                .is_ok_and(|range| range == MFNominalRange_0_255.0 as u32);
        }
        Ok(Self {
            path: path.to_path_buf(),
            source,
            width,
            height,
            bt601,
            full_range,
            rotation,
            held: None,
            next: None,
            ended: false,
        })
    }

    /// Positions the reader so `slot` can be produced, reading forward when it is near.
    fn position(&mut self, slot: i64) -> Result<()> {
        let target = slot as f64 / FPS as f64;
        let forward = self
            .held
            .as_ref()
            .is_some_and(|(pts, ..)| due(*pts, slot) && target - pts < FORWARD_SECONDS);
        if !forward {
            self.held = None;
            self.next = None;
            self.ended = false;
            mf::seek(&self.source, target)?;
        }
        Ok(())
    }

    /// Makes `held` the source frame the export would show at `slot`.
    fn advance(&mut self, slot: i64, cancelled: impl Fn() -> bool) -> Result<()> {
        loop {
            if cancelled() {
                return Ok(());
            }
            if self.next.is_none() && !self.ended {
                self.next = mf::read(&self.source, mf::VIDEO_STREAM)?;
                self.ended = self.next.is_none();
            }
            match &self.next {
                // The first sample also covers any slot before it.
                Some((pts, _)) if due(*pts, slot) || self.held.is_none() => {
                    let (pts, sample) = self.next.take().expect("checked");
                    self.held = Some((pts, sample, None));
                }
                _ => return Ok(()),
            }
        }
    }

    /// The held sample as a GPU picture, copied once. The copy runs on the decode device and
    /// waits only for the presenter to release this pool entry.
    fn picture(&mut self, gpu: &Gpu, free: &Free) -> Result<Option<Arc<Picture>>> {
        let (width, height, bt601, full_range) =
            (self.width, self.height, self.bt601, self.full_range);
        let rotation = self.rotation;
        let file = file_tag(&self.path);
        let Some((pts, sample, cached)) = self.held.as_mut() else {
            return Ok(None);
        };
        if cached.is_none() {
            let reused = {
                let mut free = lock(free);
                free.retain(|pooled| (pooled.width, pooled.height) == (width & !1, height & !1));
                free.pop()
            };
            let pooled = match reused {
                Some(pooled) => pooled,
                None => shared_entry(gpu, width & !1, height & !1)?,
            };
            unsafe { pooled.decode_key.AcquireSync(0, INFINITE)? };
            copy_sample(gpu, sample, &pooled.decode, width & !1, height & !1)?;
            unsafe { pooled.decode_key.ReleaseSync(0)? };
            *cached = Some(Arc::new(Picture {
                texture: pooled.texture.clone(),
                key: pooled.key.clone(),
                width: width & !1,
                height: height & !1,
                bt601,
                full_range,
                rotation,
                tag: file << 32 | (*pts * 1000.0).round().max(0.0) as u64,
                pooled: Some(pooled),
                free: Arc::clone(free),
            }));
        }
        Ok(cached.clone())
    }
}

/// The codecs Windows only decodes with an add-on.
fn optional_codec(subtype: &GUID) -> Option<&'static str> {
    [
        (MFVideoFormat_HEVC, "HEVC"),
        (MFVideoFormat_HEVC_ES, "HEVC"),
        (MFVideoFormat_AV1, "AV1"),
        (MFVideoFormat_VP90, "VP9"),
    ]
    .iter()
    .find(|(format, _)| format == subtype)
    .map(|(_, name)| *name)
}

pub fn file_tag(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish() & 0xffff_ffff
}

/// `INFINITE` for keyed-mutex waits.
const INFINITE: u32 = u32::MAX;

/// Creates an NV12 texture on the decode device, shared with the presenter device through an NT
/// handle, and returns both views with their keyed mutexes.
fn shared_entry(gpu: &Gpu, width: u32, height: u32) -> Result<Pooled> {
    let present = gpu
        .present
        .as_ref()
        .ok_or_else(|| windows::core::Error::new(E_FAIL, "no presenter device"))?;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0)
            as u32,
        ..Default::default()
    };
    let mut decode = None;
    unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut decode))? };
    let decode = decode.ok_or_else(windows::core::Error::empty)?;
    let decode_key: IDXGIKeyedMutex = decode.cast()?;
    let handle = unsafe {
        let resource: IDXGIResource1 = decode.cast()?;
        resource.CreateSharedHandle(
            None,
            DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
            PCWSTR::null(),
        )?
    };
    let opened: Result<ID3D11Texture2D> = unsafe {
        let device: ID3D11Device1 = present.cast()?;
        let opened = device.OpenSharedResource1(handle);
        let _ = CloseHandle(handle);
        opened
    };
    let texture = opened?;
    let key: IDXGIKeyedMutex = texture.cast()?;
    Ok(Pooled {
        width,
        height,
        decode,
        decode_key,
        texture,
        key,
    })
}

fn copy_sample(
    gpu: &Gpu,
    sample: &IMFSample,
    target: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Result<()> {
    unsafe {
        let buffer = sample.GetBufferByIndex(0)?;
        if let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() {
            let mut source: Option<ID3D11Texture2D> = None;
            dxgi.GetResource(&ID3D11Texture2D::IID, (&raw mut source).cast())?;
            let source = source.ok_or_else(windows::core::Error::empty)?;
            let area = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: width,
                bottom: height,
                back: 1,
            };
            gpu.context.CopySubresourceRegion(
                target,
                0,
                0,
                0,
                0,
                &source,
                dxgi.GetSubresourceIndex()?,
                Some(&area),
            );
        } else {
            // Software decode: tightly packed NV12 in system memory.
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let rows = length as usize / width as usize * 2 / 3;
            if rows == height as usize {
                gpu.context
                    .UpdateSubresource(target, 0, None, data.cast(), width, 0);
            } else if rows > height as usize {
                // Coded height padding between the planes.
                let mut packed = Vec::with_capacity((width * height * 3 / 2) as usize);
                let data = std::slice::from_raw_parts(data, length as usize);
                let width = width as usize;
                packed.extend_from_slice(&data[..width * height as usize]);
                packed.extend_from_slice(&data[width * rows..][..width * height as usize / 2]);
                gpu.context.UpdateSubresource(
                    target,
                    0,
                    None,
                    packed.as_ptr().cast(),
                    width as u32,
                    0,
                );
            }
            buffer.Unlock()?;
        }
        gpu.context.Flush();
    }
    Ok(())
}

fn run(gpu: &Gpu, shared: &Shared, ready: &dyn Fn()) {
    if let Err(error) = mf::init_thread() {
        lock(&shared.state).error = Some(error.to_string());
        return;
    }
    let free: Free = Default::default();
    // Most recently used first.
    let mut readers: Vec<Reader> = Vec::new();
    loop {
        let (generation, clip, from, until) = {
            let mut state = lock(&shared.state);
            loop {
                if state.quit {
                    return;
                }
                if std::mem::take(&mut state.release) {
                    // Closing a reader can take a while; the presenter must not wait for it.
                    drop(state);
                    readers.clear();
                    lock(&free).clear();
                    trim(gpu);
                    trace::event(format_args!("released"));
                    state = lock(&shared.state);
                    continue;
                }
                if std::mem::take(&mut state.shrink) {
                    drop(state);
                    close_inactive(gpu, &mut readers, &free);
                    state = lock(&shared.state);
                    continue;
                }
                if let Some(job) = state.job.take() {
                    state.working = true;
                    break job;
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner());
            }
        };
        let cancelled = || shared.generation.load(Ordering::SeqCst) != generation;
        let outcome = decode(
            gpu,
            shared,
            ready,
            &free,
            &mut readers,
            &clip,
            from,
            until,
            &cancelled,
        );
        lock(&shared.state).working = false;
        if until.is_some() {
            ready();
        }
        if let Err(error) = outcome {
            readers.retain(|reader| reader.path != clip.path);
            let mut state = lock(&shared.state);
            if shared.generation.load(Ordering::SeqCst) == generation {
                let name = clip.path.file_name().unwrap_or(clip.path.as_os_str());
                state.error = Some(format!("{}: {}", name.to_string_lossy(), error.message()));
                drop(state);
                ready();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode(
    gpu: &Gpu,
    shared: &Shared,
    ready: &dyn Fn(),
    free: &Free,
    readers: &mut Vec<Reader>,
    clip: &Clip,
    from: i64,
    until: Option<i64>,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let found = readers.iter().position(|reader| reader.path == clip.path);
    let reader = match found {
        Some(index) => readers.remove(index),
        None => {
            let limit = if shared.low.load(Ordering::Relaxed) {
                1
            } else {
                READERS
            };
            readers.truncate(limit - 1);
            let opening = Instant::now();
            let reader = Reader::open(gpu, &clip.path)?;
            trace::event(format_args!(
                "reader open_us={} path={}",
                opening.elapsed().as_micros(),
                clip.path.display()
            ));
            reader
        }
    };
    readers.insert(0, reader);
    trace::event(format_args!(
        "job start source_in={} from={from} frames={} reused_reader={}",
        clip.source_in,
        clip.frames,
        found.is_some()
    ));
    let positioning = Instant::now();
    readers[0].position(clip.source_in + from)?;
    trace::event(format_args!(
        "positioned seek_us={}",
        positioning.elapsed().as_micros()
    ));
    for local in from..until.unwrap_or(clip.frames).min(clip.frames) {
        let began = Instant::now();
        readers[0].advance(clip.source_in + local, cancelled)?;
        let read_us = began.elapsed().as_micros();
        if cancelled() {
            return Ok(());
        }
        let copying = Instant::now();
        let Some(picture) = readers[0].picture(gpu, free)? else {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "no video frames",
            ));
        };
        let copy_us = copying.elapsed().as_micros();
        let mut state = lock(&shared.state);
        if until.is_some() {
            if cancelled() {
                return Ok(());
            }
            let bytes = (picture.width as usize * picture.height as usize * 3 / 2).max(1);
            let capacity = (EDIT_CACHE_BYTES / bytes).clamp(1, EDIT_CACHE_FRAMES);
            if let Some(index) = state.edit_cache.iter().position(|frame| frame.local == local) {
                state.edit_cache.remove(index);
            }
            while state.edit_cache.len() >= capacity {
                state.edit_cache.pop_front();
            }
            state.edit_cache.push_back(Frame { local, picture });
            drop(state);
            trace::event(format_args!("edit decoded local={local} read_us={read_us} copy_us={copy_us}"));
            ready();
            continue;
        }
        let waiting = Instant::now();
        while state.queue.len() >= QUEUE && !cancelled() {
            if std::mem::take(&mut state.shrink) {
                drop(state);
                close_inactive(gpu, readers, free);
                state = lock(&shared.state);
                continue;
            }
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        trace::event(format_args!(
            "decoded local={local} read_us={read_us} copy_us={copy_us} queue_wait_us={} queue={}",
            waiting.elapsed().as_micros(),
            state.queue.len()
        ));
        if cancelled() {
            return Ok(());
        }
        // Repeated source frames need no new queue entry.
        let repeated = state
            .queue
            .back()
            .is_some_and(|last| Arc::ptr_eq(&last.picture, &picture));
        if !repeated {
            state.queue.push_back(Frame { local, picture });
        }
        state.decoded = local;
        drop(state);
        ready();
    }
    Ok(())
}

/// Closes every reader but the one in use, with the textures no frame holds.
fn close_inactive(gpu: &Gpu, readers: &mut Vec<Reader>, free: &Free) {
    readers.truncate(1);
    lock(free).clear();
    trim(gpu);
    trace::event(format_args!("shrunk readers_left={}", readers.len()));
}

/// Hands memory the driver only caches back to Windows.
fn trim(gpu: &Gpu) {
    unsafe { gpu.context.Flush() };
    if let Ok(device) = gpu.device.cast::<IDXGIDevice3>() {
        unsafe { device.Trim() };
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}
