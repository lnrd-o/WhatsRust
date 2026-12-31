//! Microphone, speaker and voice-note files. Devices are opened only while in
//! use, so an idle app holds no audio resources.

mod device;
mod noise;
mod tones;
mod voice;

pub use device::{
    Playback, Processing, capture, capture_call, microphones, play, play_on, speakers,
};
pub use noise::{Noise, NoiseControl};
pub use tones::{MESSAGE_SOUNDS, RINGTONES, convert, dialing, message_sound, ringtone};
pub use voice::{VoiceNote, decode, encode};

/// Rate used for calls and voice notes, always mono.
pub const RATE: u32 = 16_000;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Linear resampler that keeps its position between blocks, so that block
/// boundaries stay continuous.
pub(crate) struct Resampler {
    step: f64,
    /// Position of the next output, relative to `last`.
    position: f64,
    last: Option<i16>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { step: f64::from(from) / f64::from(to), position: 0.0, last: None }
    }

    pub fn push(&mut self, input: &[i16], output: &mut Vec<i16>) {
        for &sample in input {
            let Some(last) = self.last.replace(sample) else { continue };
            while self.position < 1.0 {
                let value = f64::from(last) + (f64::from(sample) - f64::from(last)) * self.position;
                output.push(value.round() as i16);
                self.position += self.step;
            }
            self.position -= 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_does_not_depend_on_block_size() {
        let input: Vec<i16> = (0..4800).map(|i| ((i % 200) * 100) as i16).collect();
        let (mut whole, mut pieces) = (Vec::new(), Vec::new());
        Resampler::new(48_000, RATE).push(&input, &mut whole);
        let mut resampler = Resampler::new(48_000, RATE);
        for block in input.chunks(37) {
            resampler.push(block, &mut pieces);
        }
        assert_eq!(whole, pieces);
        assert!(whole.len().abs_diff(1600) <= 1);
    }

    #[test]
    fn upsampling_produces_the_expected_length() {
        let mut output = Vec::new();
        Resampler::new(RATE, 48_000).push(&[0; 1600], &mut output);
        assert!(output.len().abs_diff(4800) <= 3, "{}", output.len());
    }
}
