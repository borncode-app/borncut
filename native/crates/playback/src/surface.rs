//! The persistent composition swap chain. NV12 pictures are converted and scaled onto it by the
//! GPU's video processor.

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, Result};

use crate::video::{Gpu, Picture};

pub struct Surface {
    gpu: Gpu,
    swap_chain: IDXGISwapChain1,
    width: u32,
    height: u32,
    processor: Option<Processor>,
}

struct Processor {
    size: (u32, u32, u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

fn video_processor(gpu: &Gpu, size: (u32, u32, u32, u32)) -> Result<Processor> {
    let video: ID3D11VideoDevice = gpu.device.cast()?;
    let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputWidth: size.0,
        InputHeight: size.1,
        OutputWidth: size.2,
        OutputHeight: size.3,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        ..Default::default()
    };
    unsafe {
        let enumerator = video.CreateVideoProcessorEnumerator(&desc)?;
        let processor = video.CreateVideoProcessor(&enumerator, 0)?;
        Ok(Processor {
            size,
            enumerator,
            processor,
        })
    }
}

/// A BGRA copy of the back buffer, for tests.
pub struct Capture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Surface {
    pub fn new(gpu: Gpu) -> Result<Self> {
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
            BufferCount: 3,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        // Without a video processor (the software renderer, a driver with no video support)
        // every picture would be black.
        video_processor(&gpu, (64, 64, 64, 64))?;
        let swap_chain = unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            factory.CreateSwapChainForComposition(&gpu.device, &desc, None)?
        };
        Ok(Self {
            gpu,
            swap_chain,
            width,
            height,
            processor: None,
        })
    }

    /// The graphics device was removed or reset; nothing can be drawn with it any more.
    pub fn lost(&self) -> bool {
        unsafe { self.gpu.device.GetDeviceRemovedReason() }.is_err()
    }

    pub fn swap_chain(&self) -> IDXGISwapChain1 {
        self.swap_chain.clone()
    }

    /// Matches the buffers to a panel given in DIPs and its scale.
    pub fn resize(&mut self, width: f64, height: f64, scale_x: f32, scale_y: f32) -> Result<()> {
        if width < 1.0 || height < 1.0 || scale_x <= 0.0 || scale_y <= 0.0 {
            return Ok(());
        }
        let pixel_width = (width * f64::from(scale_x)).round().max(2.0) as u32;
        let pixel_height = (height * f64::from(scale_y)).round().max(2.0) as u32;
        unsafe {
            if (pixel_width, pixel_height) != (self.width, self.height) {
                self.processor = None;
                self.gpu.context.Flush();
                self.swap_chain.ResizeBuffers(
                    3,
                    pixel_width,
                    pixel_height,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.width = pixel_width;
                self.height = pixel_height;
            }
            // The panel lays the swap chain out in DIPs; undo the scale so pixels map 1:1.
            self.swap_chain
                .cast::<IDXGISwapChain2>()?
                .SetMatrixTransform(&DXGI_MATRIX_3X2_F {
                    _11: 1.0 / scale_x,
                    _22: 1.0 / scale_y,
                    ..Default::default()
                })
        }
    }

    /// Draws `picture` letterboxed (or black without one) and presents it.
    pub fn present(&mut self, picture: Option<&Picture>, capture: bool) -> Result<Option<Capture>> {
        unsafe {
            let buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            match picture {
                Some(picture) => {
                    let color = match (picture.bt601, picture.full_range) {
                        (false, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                        (false, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                        (true, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
                        (true, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
                    };
                    self.draw(&picture.texture, (picture.width, picture.height), picture.rotation, color, Some(&picture.key), &buffer)?
                }
                None => {
                    let mut view = None;
                    self.gpu
                        .device
                        .CreateRenderTargetView(&buffer, None, Some(&mut view))?;
                    if let Some(view) = &view {
                        self.gpu
                            .context
                            .ClearRenderTargetView(view, &[0.0, 0.0, 0.0, 1.0]);
                    }
                }
            }
            let captured = if capture {
                Some(self.read_back(&buffer)?)
            } else {
                None
            };
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
            self.trace_stats();
            Ok(captured)
        }
    }

    pub fn present_scrub(&mut self, still: &crate::scrub::Still) -> Result<()> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: still.width,
            Height: still.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: still.pixels.as_ptr().cast(),
            SysMemPitch: still.width * 4,
            ..Default::default()
        };
        unsafe {
            let mut input = None;
            self.gpu.device.CreateTexture2D(&desc, Some(&data), Some(&mut input))?;
            let input = input.ok_or_else(windows::core::Error::empty)?;
            let buffer = self.swap_chain.GetBuffer(0)?;
            self.draw(&input, (still.width, still.height), 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, None, &buffer)?;
            self.swap_chain.Present(0, DXGI_PRESENT(0)).ok()?;
            self.trace_stats();
        }
        Ok(())
    }

    /// Tracing only: which present DXGI last saw on the screen, and at which refresh. `id` is the
    /// newest present made.
    pub fn trace_stats(&self) {
        if !crate::trace::enabled() {
            return;
        }
        let mut stats = DXGI_FRAME_STATISTICS::default();
        unsafe {
            match self.swap_chain.GetFrameStatistics(&mut stats) {
                Ok(()) => crate::trace::event(format_args!(
                    "dxgi_stats ok=1 present={} present_refresh={} sync_refresh={} sync_qpc={} id={}",
                    stats.PresentCount,
                    stats.PresentRefreshCount,
                    stats.SyncRefreshCount,
                    stats.SyncQPCTime,
                    self.swap_chain.GetLastPresentCount().unwrap_or(0)
                )),
                Err(error) => {
                    crate::trace::event(format_args!("dxgi_stats ok=0 error={error}"))
                }
            }
        }
    }

    unsafe fn draw(
        &mut self,
        texture: &ID3D11Texture2D,
        (width, height): (u32, u32),
        rotation: u32,
        color: DXGI_COLOR_SPACE_TYPE,
        key: Option<&IDXGIKeyedMutex>,
        buffer: &ID3D11Texture2D,
    ) -> Result<()> {
        let video: ID3D11VideoDevice = self.gpu.device.cast()?;
        let context: ID3D11VideoContext1 = self.gpu.context.cast()?;
        let size = (width, height, self.width, self.height);
        if self.processor.as_ref().is_none_or(|p| p.size != size) {
            self.processor = Some(video_processor(&self.gpu, size)?);
        }
        let p = self.processor.as_ref().expect("created above");
        unsafe {
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            video.CreateVideoProcessorInputView(
                texture,
                &p.enumerator,
                &input_desc,
                Some(&mut input),
            )?;
            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut output = None;
            video.CreateVideoProcessorOutputView(
                buffer,
                &p.enumerator,
                &output_desc,
                Some(&mut output),
            )?;
            let output = output.ok_or_else(windows::core::Error::empty)?;

            // The sides as they are shown.
            let (width, height) = if rotation % 180 == 90 {
                (height, width)
            } else {
                (width, height)
            };
            let scale = (self.width as f64 / f64::from(width))
                .min(self.height as f64 / f64::from(height));
            let w = (f64::from(width) * scale).round() as i32;
            let h = (f64::from(height) * scale).round() as i32;
            let x = (self.width as i32 - w) / 2;
            let y = (self.height as i32 - h) / 2;
            let target = RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        R: 0.0,
                        G: 0.0,
                        B: 0.0,
                        A: 1.0,
                    },
                },
            };
            context.VideoProcessorSetOutputBackgroundColor(&p.processor, false, &black);
            context.VideoProcessorSetStreamAutoProcessingMode(&p.processor, 0, false);
            context.VideoProcessorSetStreamDestRect(&p.processor, 0, true, Some(&target));
            let turn = match rotation {
                90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
                180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
                270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
                _ => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
            };
            context.VideoProcessorSetStreamRotation(&p.processor, 0, rotation != 0, turn);
            context.VideoProcessorSetStreamColorSpace1(&p.processor, 0, color);
            context.VideoProcessorSetOutputColorSpace1(
                &p.processor,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            let mut stream = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            }];
            // The decode device may not write this picture while it is drawn from.
            if let Some(key) = key {
                key.AcquireSync(0, u32::MAX)?;
            }
            let result = context.VideoProcessorBlt(&p.processor, &output, 0, &stream);
            self.gpu.context.Flush();
            let released = key.map_or(Ok(()), |key| key.ReleaseSync(0));
            ManuallyDrop::drop(&mut stream[0].pInputSurface);
            result.and(released)
        }
    }

    unsafe fn read_back(&self, buffer: &ID3D11Texture2D) -> Result<Capture> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            buffer.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            self.gpu
                .device
                .CreateTexture2D(&desc, None, Some(&mut staging))?;
            let staging = staging.ok_or_else(windows::core::Error::empty)?;
            self.gpu.context.CopyResource(&staging, buffer);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let row = desc.Width as usize * 4;
            let mut bgra = vec![0; row * desc.Height as usize];
            for (y, out) in bgra.chunks_exact_mut(row).enumerate() {
                let source = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
                out.copy_from_slice(std::slice::from_raw_parts(source, row));
            }
            self.gpu.context.Unmap(&staging, 0);
            Ok(Capture {
                width: desc.Width,
                height: desc.Height,
                bgra,
            })
        }
    }
}
