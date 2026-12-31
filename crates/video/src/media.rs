//! Shared Media Foundation plumbing.

use std::sync::OnceLock;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, Interface as _};

use crate::Error;

/// Readies the calling thread. Every type in this crate stays on the thread
/// that made it. The thread's COM state lasts until the thread ends.
pub fn begin() -> Result<(), Error> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    // SAFETY: no pointers are passed.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        STARTED
            .get_or_init(|| MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|error| error.to_string()))
            .clone()?;
    }
    Ok(())
}

/// Two 32-bit numbers packed the way Media Foundation stores sizes and rates.
pub const fn pair(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

pub fn video_type(format: &GUID, size: (usize, usize), fps: u32) -> Result<IMFMediaType, Error> {
    // SAFETY: every reference outlives its call.
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, format)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0 as u32, size.1 as u32))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(kind)
    }
}

pub fn frame_size(kind: &IMFMediaType) -> Result<(usize, usize), Error> {
    // SAFETY: the reference outlives the call.
    let packed = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE)? };
    Ok(((packed >> 32) as usize, packed as u32 as usize))
}

/// Times are in units of 100 ns.
pub fn sample(bytes: &[u8], time: i64, duration: i64) -> Result<IMFSample, Error> {
    // SAFETY: the buffer is at least as long as `bytes`, and is unlocked after the copy.
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut start = std::ptr::null_mut();
        buffer.Lock(&mut start, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), start, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

/// Hands the sample's bytes to `read`.
pub fn with_bytes<T>(sample: &IMFSample, read: impl FnOnce(&[u8]) -> T) -> Result<T, Error> {
    // SAFETY: the slice covers exactly the locked bytes and ends before the unlock.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        let result = if start.is_null() {
            read(&[])
        } else {
            read(std::slice::from_raw_parts(start, length as usize))
        };
        buffer.Unlock()?;
        Ok(result)
    }
}

pub enum Output {
    Sample(IMFSample),
    NeedsInput,
    FormatChanged,
}

/// Takes one finished sample out of a codec.
pub fn take_output(codec: &IMFTransform) -> Result<Output, Error> {
    // SAFETY: the output array has one entry, and its sample is taken back
    // exactly once below, whether or not the call succeeds.
    unsafe {
        let info = codec.GetOutputStreamInfo(0)?;
        let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let room = if provides {
            None
        } else {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1))?)?;
            Some(sample)
        };
        let mut output = [MFT_OUTPUT_DATA_BUFFER {
            pSample: std::mem::ManuallyDrop::new(room),
            ..Default::default()
        }];
        let mut status = 0;
        let result = codec.ProcessOutput(0, &mut output, &mut status);
        let [mut output] = output;
        let sample = std::mem::ManuallyDrop::take(&mut output.pSample);
        drop(std::mem::ManuallyDrop::take(&mut output.pEvents));
        match result {
            Ok(()) => Ok(Output::Sample(sample.ok_or("the codec returned nothing")?)),
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::NeedsInput),
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::FormatChanged),
            Err(error) => Err(error.into()),
        }
    }
}

pub fn blob(kind: &IMFAttributes, key: &GUID) -> Option<Vec<u8>> {
    // SAFETY: the buffer is as long as the size just reported.
    unsafe {
        let length = kind.GetBlobSize(key).ok()?;
        let mut bytes = vec![0; length as usize];
        kind.GetBlob(key, &mut bytes, None).ok()?;
        Some(bytes)
    }
}

pub fn attributes(kind: &IMFMediaType) -> Result<IMFAttributes, Error> {
    Ok(kind.cast()?)
}
