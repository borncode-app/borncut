//! Small Media Foundation helpers shared by the video and audio readers.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, HSTRING, Result};

pub const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
pub const AUDIO_STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
pub const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
pub const TICKS: f64 = 10_000_000.0;

/// Joins the multithreaded apartment and starts Media Foundation on the calling thread.
pub fn init_thread() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE)
    }
}

pub fn open_reader(path: &Path, attributes: &IMFAttributes) -> Result<IMFSourceReader> {
    unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), attributes) }
}

pub fn attributes(size: u32) -> Result<IMFAttributes> {
    let mut attributes = None;
    unsafe { MFCreateAttributes(&mut attributes, size)? };
    attributes.ok_or_else(windows::core::Error::empty)
}

/// Selects only `stream`.
pub fn select_only(reader: &IMFSourceReader, stream: u32) -> Result<()> {
    unsafe {
        reader.SetStreamSelection(ALL_STREAMS, false)?;
        reader.SetStreamSelection(stream, true)
    }
}

pub fn seek(reader: &IMFSourceReader, seconds: f64) -> Result<()> {
    let position = PROPVARIANT::from((seconds.max(0.0) * TICKS) as i64);
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &position) }
}

/// Next sample of `stream` with its time in seconds; `None` at the end of the stream.
pub fn read(reader: &IMFSourceReader, stream: u32) -> Result<Option<(f64, IMFSample)>> {
    loop {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        unsafe {
            reader.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut time),
                Some(&mut sample),
            )?;
        }
        if let Some(sample) = sample {
            return Ok(Some((time as f64 / TICKS, sample)));
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
    }
}
