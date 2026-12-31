//! Voice notes: Opus audio in an Ogg container.

use std::io::Cursor;

use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use crate::{Error, RATE};

const FRAME: usize = RATE as usize / 50;
/// Ogg Opus always counts time at 48 kHz.
const TICKS_PER_SAMPLE: u64 = 48_000 / RATE as u64;
/// Longest frame Opus allows: 120 ms.
const LONGEST_FRAME: usize = RATE as usize * 120 / 1000;
const BARS: usize = 64;

#[derive(Debug, Clone)]
pub struct VoiceNote {
    pub ogg: Vec<u8>,
    pub seconds: u32,
    /// 64 loudness values from 0 to 100, for drawing the waveform.
    pub waveform: Vec<u8>,
}

pub fn encode(samples: &[i16]) -> Result<VoiceNote, Error> {
    if samples.is_empty() {
        return Err("nothing was recorded".into());
    }
    let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
    encoder.set_bitrate(Bitrate::Bits(24_000))?;
    let skip = encoder.get_lookahead()? as u64 * TICKS_PER_SAMPLE;

    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend((skip as u16).to_le_bytes());
    head.extend(RATE.to_le_bytes());
    head.extend([0, 0, 0]);
    let mut tags = b"OpusTags".to_vec();
    tags.extend(7u32.to_le_bytes());
    tags.extend(b"whatsrust");
    tags.extend(0u32.to_le_bytes());

    const SERIAL: u32 = 1;
    let mut ogg = Vec::new();
    let mut writer = PacketWriter::new(&mut ogg);
    writer.write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
    writer.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)?;

    // Extra silence pushes the encoder's delayed samples out.
    let total = samples.len() as u64 * TICKS_PER_SAMPLE + skip;
    let frames = total.div_ceil(FRAME as u64 * TICKS_PER_SAMPLE);
    let mut frame = [0i16; FRAME];
    for index in 0..frames {
        let start = (index as usize * FRAME).min(samples.len());
        let part = &samples[start..(start + FRAME).min(samples.len())];
        frame.fill(0);
        frame[..part.len()].copy_from_slice(part);
        let packet = encoder.encode_vec(&frame, 1500)?;
        let end = ((index + 1) * FRAME as u64 * TICKS_PER_SAMPLE).min(total);
        let info = if index + 1 == frames {
            PacketWriteEndInfo::EndStream
        } else if index % 50 == 49 {
            PacketWriteEndInfo::EndPage
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        writer.write_packet(packet, SERIAL, info, end)?;
    }
    drop(writer);

    Ok(VoiceNote {
        ogg,
        seconds: (samples.len() as u32).div_ceil(RATE),
        waveform: waveform(samples),
    })
}

/// Decodes Ogg Opus to 16 kHz mono.
pub fn decode(ogg: &[u8]) -> Result<Vec<i16>, Error> {
    let mut reader = PacketReader::new(Cursor::new(ogg));
    let head = reader.read_packet()?.ok_or("empty audio file")?;
    if !head.data.starts_with(b"OpusHead") || head.data.len() < 12 {
        return Err("not an Opus voice note".into());
    }
    let skip = u64::from(u16::from_le_bytes([head.data[10], head.data[11]])) / TICKS_PER_SAMPLE;
    reader.read_packet()?.ok_or("missing audio header")?;

    let mut decoder = Decoder::new(RATE, Channels::Mono)?;
    let mut samples = Vec::new();
    let mut buffer = [0i16; LONGEST_FRAME];
    let mut end = 0;
    while let Some(packet) = reader.read_packet()? {
        let count = decoder.decode(&packet.data, &mut buffer, false)?;
        samples.extend_from_slice(&buffer[..count]);
        if packet.last_in_stream() {
            end = packet.absgp_page() / TICKS_PER_SAMPLE;
        }
    }
    if end > 0 {
        samples.truncate(end as usize);
    }
    samples.drain(..(skip as usize).min(samples.len()));
    Ok(samples)
}

fn waveform(samples: &[i16]) -> Vec<u8> {
    let bars: Vec<f64> = (0..BARS)
        .map(|bar| {
            let start = bar * samples.len() / BARS;
            let end = ((bar + 1) * samples.len() / BARS).max(start + 1).min(samples.len());
            let part = &samples[start.min(end)..end];
            let sum: f64 = part.iter().map(|&s| f64::from(s).abs()).sum();
            sum / part.len().max(1) as f64
        })
        .collect();
    let peak = bars.iter().copied().fold(0.0, f64::max);
    bars.iter().map(|bar| if peak > 0.0 { (bar / peak * 100.0) as u8 } else { 0 }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| ((i as f64 * 440.0 * std::f64::consts::TAU / 16_000.0).sin() * 9000.0) as i16)
            .collect()
    }

    #[test]
    fn voice_note_round_trip_keeps_length_and_sound() {
        let input = tone(RATE as usize * 3 / 2 + 123);
        let note = encode(&input).unwrap();
        assert_eq!((note.seconds, note.waveform.len()), (2, 64));
        assert!(note.ogg.len() < input.len() / 2, "should be compressed");

        let output = decode(&note.ogg).unwrap();
        assert_eq!(output.len(), input.len());
        let loudness = |s: &[i16]| s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>();
        let ratio = loudness(&output) / loudness(&input);
        assert!((0.7..1.3).contains(&ratio), "{ratio}");
    }

    #[test]
    fn damaged_or_empty_audio_is_an_error() {
        assert!(encode(&[]).is_err());
        assert!(decode(b"").is_err());
        assert!(decode(b"not audio at all").is_err());
    }

    #[test]
    fn waveform_of_silence_is_flat() {
        assert_eq!(waveform(&[0; 1000]), vec![0; 64]);
        assert_eq!(waveform(&[5]).len(), 64);
    }
}
