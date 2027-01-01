//! Background reads and WIC decoding of prepared keyframes.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use borncut_core::media_prep::{read_scrub_frame, scrub_frame};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::Result;

use crate::Command;

pub struct ScrubTarget {
    pub directory: Option<PathBuf>,
    pub thumbnail: Option<PathBuf>,
    pub path: PathBuf,
    pub time: f64,
    pub start: f64,
    pub end: f64,
}

pub(crate) struct Still {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub tag: u64,
}

type ReadyStill = Arc<Mutex<Option<(u64, Arc<Still>)>>>;

pub(crate) struct Worker {
    sender: Option<Sender<(u64, ScrubTarget)>>,
    ready: ReadyStill,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn new(out: Sender<Command>) -> Self {
        let (sender, inbox) = mpsc::channel::<(u64, ScrubTarget)>();
        let ready = Arc::new(Mutex::new(None));
        let publish = Arc::clone(&ready);
        let thread = thread::spawn(move || {
            if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                return;
            }
            if let Ok(factory) = unsafe {
                CoCreateInstance::<_, IWICImagingFactory>(
                    &CLSID_WICImagingFactory,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
            } {
                let mut cache = VecDeque::<(PathBuf, u64, Arc<Still>)>::new();
                while let Ok(first) = inbox.recv() {
                    let (request, target) = inbox.try_iter().last().unwrap_or(first);
                    let packed = target.directory.as_ref().and_then(|dir| {
                        scrub_frame(dir, target.time, target.start, target.end).map(|frame| (dir, frame))
                    });
                    let Some(key) = packed.as_ref().map(|(dir, _)| *dir).or(target.thumbnail.as_ref()) else {
                        continue;
                    };
                    // Filmstrip file names identify a stable tile, but do not record its source PTS.
                    let stamp = packed.as_ref().map_or(0x8000_0000 | (crate::video::file_tag(key) & 0x7fff_ffff), |(_, frame)| {
                        (frame.time * 1000.0).round().max(0.0) as u64
                    });
                    let tag = crate::video::file_tag(&target.path) << 32
                        | stamp;
                    let hit = cache
                        .iter()
                        .position(|(dir, id, _)| *id == tag && dir == key);
                    let entry = if let Some(entry) = hit.and_then(|pos| cache.remove(pos)) {
                        entry
                    } else {
                        let jpeg = if let Some((dir, frame)) = packed {
                            read_scrub_frame(dir, frame)
                        } else {
                            std::fs::read(key)
                        };
                        let Some(still) = jpeg
                            .ok()
                            .and_then(|bytes| decode(&factory, &bytes, tag).ok())
                        else {
                            continue;
                        };
                        // 56 * 480 * 270 * 4 < 30 MB, including one transient new picture.
                        if cache.len() >= 56 {
                            cache.pop_back();
                        }
                        (key.clone(), tag, Arc::new(still))
                    };
                    if crate::lock(&publish)
                        .replace((request, Arc::clone(&entry.2)))
                        .is_none()
                    {
                        let _ = out.send(Command::ScrubWake);
                    }
                    cache.push_front(entry);
                }
            }
            unsafe { CoUninitialize() };
        });
        Self {
            sender: Some(sender),
            ready,
            thread: Some(thread),
        }
    }

    pub fn request(&self, generation: u64, target: ScrubTarget) {
        if let Some(sender) = &self.sender {
            let _ = sender.send((generation, target));
        }
    }

    pub fn take(&self) -> Option<(u64, Arc<Still>)> {
        crate::lock(&self.ready).take()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn decode(factory: &IWICImagingFactory, bytes: &[u8], tag: u64) -> Result<Still> {
    unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let (mut width, mut height) = (0, 0);
        converter.GetSize(&mut width, &mut height)?;
        if width == 0 || height == 0 || width > 480 || height > 270 {
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_INVALIDARG,
            ));
        }
        let mut pixels = vec![0; (width * height * 4) as usize];
        converter.CopyPixels(std::ptr::null(), width * 4, &mut pixels)?;
        Ok(Still {
            width,
            height,
            pixels,
            tag,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use borncut_core::media_prep::{PrepCache, prepare_clip};
    use std::time::{Duration, Instant};

    #[test]
    fn prepared_vertical_and_four_by_three_match_exact_colour_and_shape() {
        let Some(ffmpeg) = borncut_core::find_ffmpeg() else {
            return;
        };
        let dir = PathBuf::from(std::env::var_os("BORNCUT_DATA_DIR").expect("run isolated"))
            .join("scrub-geometry");
        std::fs::create_dir_all(&dir).unwrap();
        let cache = PrepCache::new(dir.join("grid"), 150_000_000);
        let engine = crate::Engine::new(crate::Options {
            silent: true,
            software: true,
        })
        .unwrap();
        engine.resize(640.0, 360.0, 1.0, 1.0);
        let factory: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        for (size, expected) in [("360x640", (152, 270)), ("320x240", (360, 270))] {
            let source = dir.join(format!("{size}.mp4"));
            let status = std::process::Command::new(&ffmpeg)
                .args([
                    "-y",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("color=0xb85028:s={size}:r=30:d=2"),
                    "-vf",
                    "scale=in_color_matrix=bt601:out_color_matrix=bt709",
                    "-colorspace",
                    "bt709",
                    "-color_range",
                    "tv",
                    "-c:v",
                    "libx264",
                    "-g",
                    "15",
                    "-sc_threshold",
                    "0",
                ])
                .arg(&source)
                .status()
                .unwrap();
            assert!(status.success());
            let prepared = prepare_clip(
                &cache,
                &ffmpeg,
                &source,
                2.0,
                &[(0.0, 1.0)],
                &borncut_core::CancelFlag::new(),
            )
            .unwrap();
            let key = scrub_frame(&prepared.dir, 0.0, 0.0, 1.0).unwrap();
            let still =
                decode(&factory, &read_scrub_frame(&prepared.dir, key).unwrap(), 0).unwrap();
            assert_eq!((still.width, still.height), expected);
            let frame = crate::Clip {
                audio: Default::default(),
                path: source,
                start: 0,
                frames: 60,
                source_in: 0,
                has_audio: false,
            };
            engine.load(
                crate::Plan {
                    limit_game: false,
                    clips: vec![frame],
                    total: 60,
                    song: None,
                    levels: crate::Levels {
                        game: 0.0,
                        music: 0.0,
                    },
                },
                0,
            );
            let until = Instant::now() + Duration::from_secs(3);
            while !engine.status().shown && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(engine.status().shown);
            let exact = engine.capture().unwrap();
            let a = ((exact.height / 2 * exact.width + exact.width / 2) * 4) as usize;
            let b = ((still.height / 2 * still.width + still.width / 2) * 4) as usize;
            for (&x, &y) in exact.bgra[a..a + 3].iter().zip(&still.pixels[b..b + 3]) {
                assert!(
                    x.abs_diff(y) <= 8,
                    "{size}: exact {:?}, prepared {:?}",
                    &exact.bgra[a..a + 3],
                    &still.pixels[b..b + 3]
                );
            }
        }
    }
}
