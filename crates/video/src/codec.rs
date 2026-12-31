use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface as _;

use crate::media::{self, Output};
use crate::{Error, Frame};

/// One compressed picture, in Annex B form.
#[derive(Debug, Clone)]
pub struct Encoded {
    pub data: Vec<u8>,
    /// Can be decoded without any earlier picture.
    pub keyframe: bool,
}

pub struct Encoder {
    codec: IMFTransform,
    controls: ICodecAPI,
    size: (usize, usize),
    fps: u32,
    frames: i64,
}

impl Encoder {
    pub fn new(size: (usize, usize), fps: u32, bits_per_second: u32) -> Result<Self, Error> {
        media::begin()?;
        // SAFETY: every reference outlives its call.
        unsafe {
            let codec: IMFTransform =
                CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)?;
            let controls: ICodecAPI = codec.cast()?;
            controls.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true))?;
            let steady = eAVEncCommonRateControlMode_CBR.0 as u32;
            controls.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(steady))?;
            controls.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bits_per_second))?;
            // Keyframes are large, so send them rarely; the other side asks when it needs one.
            controls.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 10))?;

            let output = media::video_type(&MFVideoFormat_H264, size, fps)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bits_per_second)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            codec.SetOutputType(0, &output, 0)?;
            codec.SetInputType(0, &media::video_type(&MFVideoFormat_NV12, size, fps)?, 0)?;
            codec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            codec.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { codec, controls, size, fps, frames: 0 })
        }
    }

    /// Makes the next picture a keyframe.
    pub fn request_keyframe(&self) -> Result<(), Error> {
        // SAFETY: the references outlive the call.
        unsafe {
            Ok(self.controls.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1_u32))?)
        }
    }

    pub fn encode(&mut self, frame: &Frame) -> Result<Vec<Encoded>, Error> {
        if (frame.width, frame.height) != self.size {
            return Err("the picture size changed".into());
        }
        let duration = 10_000_000 / i64::from(self.fps);
        let input = media::sample(&frame.data, self.frames * duration, duration)?;
        self.frames += 1;
        // SAFETY: the sample outlives the call.
        unsafe { self.codec.ProcessInput(0, &input, 0)? };
        let mut finished = Vec::new();
        loop {
            match media::take_output(&self.codec)? {
                Output::Sample(sample) => {
                    let data = media::with_bytes(&sample, <[u8]>::to_vec)?;
                    finished.push(self.complete(data)?);
                }
                Output::NeedsInput => return Ok(finished),
                Output::FormatChanged => return Err("the encoder changed its format".into()),
            }
        }
    }

    /// Makes sure a keyframe carries the settings a decoder needs to start.
    fn complete(&self, mut data: Vec<u8>) -> Result<Encoded, Error> {
        let units = nal_types(&data);
        let keyframe = units.contains(&5);
        if keyframe && !units.contains(&7) {
            // SAFETY: no pointers are passed.
            let kind = unsafe { self.codec.GetOutputCurrentType(0)? };
            let mut header = media::blob(&media::attributes(&kind)?, &MF_MT_MPEG_SEQUENCE_HEADER)
                .ok_or("the encoder gave no stream header")?;
            header.append(&mut data);
            data = header;
        }
        Ok(Encoded { data, keyframe })
    }
}

/// The types of the NAL units in an Annex B stream: 5 is a keyframe, 7 its settings.
fn nal_types(data: &[u8]) -> Vec<u8> {
    data.windows(4).filter(|bytes| bytes[..3] == [0, 0, 1]).map(|bytes| bytes[3] & 31).collect()
}

pub struct Decoder {
    codec: IMFTransform,
    layout: Option<Layout>,
    time: i64,
}

#[derive(Clone, Copy)]
struct Layout {
    stride: usize,
    rows: usize,
    visible: (usize, usize),
}

impl Decoder {
    pub fn new() -> Result<Self, Error> {
        media::begin()?;
        // SAFETY: every reference outlives its call.
        unsafe {
            let codec: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            codec.GetAttributes()?.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            codec.SetInputType(0, &input, 0)?;
            let mut decoder = Self { codec, layout: None, time: 0 };
            decoder.choose_output()?;
            decoder.codec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder.codec.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    fn choose_output(&mut self) -> Result<(), Error> {
        for index in 0.. {
            // SAFETY: every reference outlives its call. Running out of types is an error.
            unsafe {
                let kind = self.codec.GetOutputAvailableType(0, index)?;
                if kind.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.codec.SetOutputType(0, &kind, 0)?;
                let (width, rows) = media::frame_size(&kind)?;
                let stride = kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(width, |s| s as usize);
                // An MFVideoArea: two 4-byte offsets, then the width and height.
                let area = media::blob(&media::attributes(&kind)?, &MF_MT_MINIMUM_DISPLAY_APERTURE);
                let visible = area.filter(|area| area.len() >= 16).map_or((width, rows), |area| {
                    let number = |at: usize| {
                        u32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]])
                    };
                    (number(8) as usize, number(12) as usize)
                });
                self.layout = Some(Layout { stride, rows, visible });
                return Ok(());
            }
        }
        unreachable!("the list of types ends with an error")
    }

    /// Decodes one compressed picture. After an error, continue at a keyframe.
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<Frame>, Error> {
        let input = media::sample(data, self.time, 333_333)?;
        self.time += 333_333;
        // SAFETY: the sample outlives the call.
        unsafe { self.codec.ProcessInput(0, &input, 0)? };
        let mut frames = Vec::new();
        loop {
            match media::take_output(&self.codec)? {
                Output::Sample(sample) => {
                    let layout = self.layout.ok_or("no picture format yet")?;
                    let frame = media::with_bytes(&sample, |bytes| {
                        Frame::from_padded(bytes, (layout.stride, layout.rows), layout.visible)
                    })?;
                    frames.push(frame.ok_or("the decoder returned a short picture")?);
                }
                Output::NeedsInput => return Ok(frames),
                Output::FormatChanged => self.choose_output()?,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bright square that moves to the right over a grey background.
    pub fn moving(size: (usize, usize), step: usize) -> Frame {
        let mut frame = Frame::black(size.0, size.1);
        frame.data[..size.0 * size.1].fill(90);
        for y in 40..100 {
            let row = y * size.0 + 20 + step * 4;
            frame.data[row..row + 60].fill(210);
        }
        frame
    }

    fn difference(a: &Frame, b: &Frame) -> f64 {
        let total: u64 = a.data.iter().zip(&b.data).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        total as f64 / a.data.len() as f64
    }

    #[test]
    fn pictures_survive_encoding_and_decoding() {
        // 360 is not a multiple of 16, so this also checks cropping.
        for size in [(640, 360), (480, 640)] {
            let (mut encoder, mut decoder) =
                (Encoder::new(size, 15, 800_000).unwrap(), Decoder::new().unwrap());
            let mut shown = Vec::new();
            for step in 0..30 {
                for unit in encoder.encode(&moving(size, step)).unwrap() {
                    assert!(step > 0 || unit.keyframe, "the first picture must stand alone");
                    shown.extend(decoder.decode(&unit.data).unwrap());
                }
                assert!(shown.len() + 1 > step, "no more than one picture of delay");
            }
            let last = shown.last().unwrap();
            assert_eq!((last.width, last.height), size);
            let error = difference(last, &moving(size, shown.len() - 1));
            assert!(error < 4.0, "average error {error}");
        }
    }

    #[test]
    fn a_requested_keyframe_starts_a_new_decoder() {
        let size = (640, 480);
        let mut encoder = Encoder::new(size, 15, 800_000).unwrap();
        for step in 0..5 {
            encoder.encode(&moving(size, step)).unwrap();
        }
        encoder.request_keyframe().unwrap();
        let mut units = Vec::new();
        for step in 5..10 {
            units.extend(encoder.encode(&moving(size, step)).unwrap());
        }
        let first = units.iter().position(|unit| unit.keyframe).expect("a keyframe");
        assert!(first <= 1, "it took {first} pictures");
        let mut decoder = Decoder::new().unwrap();
        let shown: Vec<_> =
            units[first..].iter().flat_map(|unit| decoder.decode(&unit.data).unwrap()).collect();
        assert!(!shown.is_empty());
    }
}
