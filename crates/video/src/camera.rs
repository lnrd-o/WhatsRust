use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, PWSTR};

use crate::{Error, Frame, media};

const FIRST: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// Enough for a call, and light on the network.
const WANTED: (usize, usize) = (640, 480);

/// Names of the cameras Windows knows, without turning any on.
pub fn cameras() -> Result<Vec<String>, Error> {
    media::begin()?;
    Ok(devices()?.iter().map(name).collect())
}

fn devices() -> Result<Vec<IMFActivate>, Error> {
    // SAFETY: Windows returns `count` entries, each taken once before the list is freed.
    unsafe {
        let mut wanted = None;
        MFCreateAttributes(&mut wanted, 1)?;
        let wanted = wanted.ok_or("no attribute list")?;
        wanted.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let (mut list, mut count) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0);
        MFEnumDeviceSources(&wanted, &mut list, &mut count)?;
        let found = (0..count as usize).filter_map(|index| (*list.add(index)).take()).collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

fn name(device: &IMFActivate) -> String {
    let key: &GUID = &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME;
    // SAFETY: the text is copied before it is freed.
    unsafe {
        let (mut text, mut length) = (PWSTR::null(), 0);
        if device.GetAllocatedString(key, &mut text, &mut length).is_err() {
            return "Camera".into();
        }
        let copy = text.to_string().unwrap_or_else(|_| "Camera".into());
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// On from `open` until dropped.
pub struct Camera {
    reader: IMFSourceReader,
    source: IMFMediaSource,
    size: (usize, usize),
}

impl Camera {
    /// Opens the named camera, or the first one if it is not there.
    pub fn open(wanted: Option<&str>) -> Result<Self, Error> {
        media::begin()?;
        let mut devices = devices()?;
        if devices.is_empty() {
            return Err("no camera found".into());
        }
        let index = devices.iter().position(|device| Some(name(device).as_str()) == wanted);
        let device = devices.swap_remove(index.unwrap_or(0));
        // SAFETY: every reference outlives its call.
        unsafe {
            let source: IMFMediaSource = device.ActivateObject()?;
            let opened = Self::start(source.clone());
            if opened.is_err() {
                // Otherwise the camera could stay on.
                let _ = source.Shutdown();
            }
            opened
        }
    }

    unsafe fn start(source: IMFMediaSource) -> Result<Self, Error> {
        // SAFETY: every reference outlives its call.
        unsafe {
            let mut options = None;
            MFCreateAttributes(&mut options, 1)?;
            let options = options.ok_or("no attribute list")?;
            // Lets the reader unpack MJPG and similar formats to NV12.
            options.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, &options)?;
            let mut best: Option<(usize, IMFMediaType)> = None;
            for index in 0.. {
                let Ok(kind) = reader.GetNativeMediaType(FIRST, index) else { break };
                let Ok((width, height)) = media::frame_size(&kind) else { continue };
                let rate = kind.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                let too_slow = (rate >> 32) < 14 * (rate & 0xffff_ffff).max(1);
                let distance = width.abs_diff(WANTED.0) + height.abs_diff(WANTED.1);
                let score = distance + if too_slow { 100_000 } else { 0 };
                if best.as_ref().is_none_or(|(least, _)| score < *least) {
                    best = Some((score, kind));
                }
            }
            let (_, native) = best.ok_or("the camera offers no usable format")?;
            reader.SetCurrentMediaType(FIRST, None, &native)?;
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(FIRST, None, &output)?;
            let size = media::frame_size(&reader.GetCurrentMediaType(FIRST)?)?;
            Ok(Self { reader, source, size: (size.0 & !1, size.1 & !1) })
        }
    }

    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// Waits for the next picture.
    pub fn read(&mut self) -> Result<Frame, Error> {
        loop {
            let (mut flags, mut sample) = (0, None);
            // SAFETY: every reference outlives its call.
            unsafe {
                self.reader.ReadSample(FIRST, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            }
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
                return Err("the camera stopped".into());
            }
            // Cameras skip a beat now and then.
            let Some(sample) = sample else { continue };
            let (width, height) = self.size;
            let frame = media::with_bytes(&sample, |bytes| {
                Frame::from_padded(bytes, (width, bytes.len() * 2 / 3 / width), (width, height))
            })?;
            return frame.ok_or_else(|| "the camera returned a short picture".into());
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: no pointers are passed.
        if let Err(error) = unsafe { self.source.Shutdown() } {
            log::warn!("could not turn the camera off: {error}");
        }
    }
}
