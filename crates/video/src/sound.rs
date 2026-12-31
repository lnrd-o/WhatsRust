//! Reads the sound of any file Windows can play, such as MP3, WAV or M4A.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::*;
use windows::core::HSTRING;

use crate::{Error, media};

pub struct Sound {
    /// Channels take turns.
    pub samples: Vec<i16>,
    pub rate: u32,
    pub channels: u32,
}

/// Reads at most the first `seconds`. Call it on a thread that does nothing else
/// with sound devices.
pub fn read_sound(path: &Path, seconds: u32) -> Result<Sound, Error> {
    media::begin()?;
    let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    // SAFETY: every reference outlives its call.
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None)?;
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        wanted.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(stream, true)?;
        reader.SetCurrentMediaType(stream, None, &wanted)?;
        let kind = reader.GetCurrentMediaType(stream)?;
        let rate = kind.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?.max(1);
        let channels = kind.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?.max(1);
        let most = rate as usize * channels as usize * seconds as usize;
        let mut samples = Vec::new();
        while samples.len() < most {
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if let Some(sample) = sample {
                media::with_bytes(&sample, |bytes| {
                    let pairs = bytes.chunks_exact(2);
                    samples.extend(pairs.map(|pair| i16::from_le_bytes([pair[0], pair[1]])));
                })?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        samples.truncate(most);
        if samples.is_empty() {
            return Err("the file has no sound".into());
        }
        Ok(Sound { samples, rate, channels })
    }
}
