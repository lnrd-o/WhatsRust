//! Background noise removal for calls. RNNoise does the listening.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};

use nnnoiseless::DenoiseState;

/// The rate RNNoise works at.
pub(crate) const FINE_RATE: u32 = 48_000;
const FRAME: usize = DenoiseState::FRAME_SIZE;
/// How long speech keeps the gate open, in 10 ms frames.
const HOLD: u32 = 25;
const TAPS: usize = 47;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Noise {
    Off = 0,
    /// Removes steady and sudden noise from under your voice.
    Normal = 1,
    /// Also turns the microphone right down while you are not speaking.
    Strong = 2,
}

/// Can be changed while a call is running.
#[derive(Debug)]
pub struct NoiseControl(AtomicU8);

impl NoiseControl {
    pub const fn new(noise: Noise) -> Self {
        Self(AtomicU8::new(noise as u8))
    }

    pub fn set(&self, noise: Noise) {
        self.0.store(noise as u8, Ordering::Relaxed);
    }

    pub fn get(&self) -> Noise {
        match self.0.load(Ordering::Relaxed) {
            0 => Noise::Off,
            1 => Noise::Normal,
            _ => Noise::Strong,
        }
    }
}

/// Takes 48 kHz sound and returns it cleaned, at 16 kHz.
pub(crate) struct Cleaner {
    model: Box<DenoiseState<'static>>,
    waiting: Vec<f32>,
    gain: f32,
    open_for: u32,
    recent: VecDeque<f32>,
    filter: [f32; TAPS],
    phase: usize,
}

impl Cleaner {
    pub fn new() -> Self {
        Self {
            model: DenoiseState::new(),
            waiting: Vec::new(),
            gain: 1.0,
            open_for: 0,
            recent: VecDeque::from(vec![0.0; TAPS]),
            filter: low_pass(),
            phase: 0,
        }
    }

    pub fn push(&mut self, input: &[i16], noise: Noise, output: &mut Vec<i16>) {
        self.waiting.extend(input.iter().map(|&sample| f32::from(sample)));
        let whole = self.waiting.len() / FRAME * FRAME;
        let mut cleaned = [0.0; FRAME];
        for start in (0..whole).step_by(FRAME) {
            // Always run the model, so that switching it on mid-call has no warm-up.
            let speech = self.model.process_frame(&mut cleaned, &self.waiting[start..][..FRAME]);
            self.open_for = if speech > 0.8 { HOLD } else { self.open_for.saturating_sub(1) };
            let target = if noise == Noise::Strong && self.open_for == 0 { 0.03 } else { 1.0 };
            for (index, &clean) in cleaned.iter().enumerate() {
                // Opens in a few milliseconds and closes gently.
                let speed = if target > self.gain { 0.01 } else { 0.0005 };
                self.gain += (target - self.gain) * speed;
                let raw = self.waiting[start + index];
                let sample = if noise == Noise::Off { raw } else { clean * self.gain };
                self.recent.pop_front();
                self.recent.push_back(sample);
                self.phase += 1;
                if self.phase == 3 {
                    self.phase = 0;
                    let sum: f32 = self.recent.iter().zip(&self.filter).map(|(a, b)| a * b).sum();
                    output.push(sum as i16);
                }
            }
        }
        self.waiting.drain(..whole);
    }
}

/// Removes what 16 kHz sound cannot hold, which would turn into hiss.
fn low_pass() -> [f32; TAPS] {
    let cutoff = 7_200.0 / FINE_RATE as f32;
    let mut taps = std::array::from_fn(|index| {
        let x = index as f32 - (TAPS / 2) as f32;
        let wave = std::f32::consts::TAU * cutoff * x;
        let sinc = if x == 0.0 { 1.0 } else { wave.sin() / wave };
        let turn = std::f32::consts::TAU * index as f32 / (TAPS - 1) as f32;
        sinc * (0.54 - 0.46 * turn.cos())
    });
    let total: f32 = taps.iter().sum();
    taps.iter_mut().for_each(|tap| *tap /= total);
    taps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness(samples: &[i16]) -> f64 {
        let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        (sum / samples.len() as f64).sqrt()
    }

    fn clean(input: &[i16], noise: Noise) -> Vec<i16> {
        let (mut cleaner, mut output) = (Cleaner::new(), Vec::new());
        // An odd block size, as devices deliver.
        for block in input.chunks(441) {
            cleaner.push(block, noise, &mut output);
        }
        output
    }

    fn tone(hertz: f32) -> Vec<i16> {
        let step = std::f32::consts::TAU * hertz / FINE_RATE as f32;
        (0..48_000).map(|i| ((i as f32 * step).sin() * 10_000.0) as i16).collect()
    }

    /// Low rumble, like a fan or an engine.
    fn fan(length: usize) -> Vec<i16> {
        let (mut state, mut level) = (88_172_645_463_325_252_u64, 0.0_f32);
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                level = level * 0.98 + f32::from((state >> 48) as u16 as i16) * 0.018;
                level as i16
            })
            .collect()
    }

    #[test]
    fn off_keeps_the_sound_and_its_length() {
        let output = clean(&tone(1_000.0), Noise::Off);
        assert!(output.len().abs_diff(16_000) <= 160, "{}", output.len());
        let level = loudness(&output[1_000..]);
        assert!((6_900.0..7_200.0).contains(&level), "{level}");
    }

    #[test]
    fn sound_too_high_for_a_call_does_not_fold_back() {
        assert!(loudness(&clean(&tone(12_000.0), Noise::Off)[1_000..]) < 100.0);
    }

    #[test]
    fn steady_noise_is_removed_and_strong_removes_more() {
        let second_half = |noise| {
            let output = clean(&fan(FINE_RATE as usize * 3), noise);
            loudness(&output[output.len() / 2..])
        };
        let (off, normal, strong) =
            (second_half(Noise::Off), second_half(Noise::Normal), second_half(Noise::Strong));
        assert!(off > 200.0, "{off}");
        assert!(normal < off / 5.0, "{off} became {normal}");
        assert!(strong <= normal, "{normal} became {strong}");
    }

    /// Set SPEECH to a 48 kHz mono 16-bit WAV file.
    #[test]
    #[ignore = "needs a speech recording"]
    fn speech_survives_and_the_noise_under_it_does_not() {
        let file = std::fs::read(std::env::var("SPEECH").unwrap()).unwrap();
        let speech: Vec<i16> =
            file[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let noisy: Vec<i16> =
            speech.iter().zip(fan(speech.len())).map(|(a, b)| a.saturating_add(b)).collect();
        let reference = clean(&speech, Noise::Off);
        let block = 320;
        let loud: Vec<bool> = reference.chunks(block).map(|b| loudness(b) > 800.0).collect();
        // Skip the first second, while the model learns the noise.
        let part = |sound: &[i16], want: bool| {
            let picked: Vec<i16> = sound
                .chunks(block)
                .zip(&loud)
                .skip(50)
                .filter(|(_, is_loud)| **is_loud == want)
                .flat_map(|(b, _)| b.to_vec())
                .collect();
            loudness(&picked)
        };
        for noise in [Noise::Off, Noise::Normal, Noise::Strong] {
            let output = clean(&noisy, noise);
            let (voice, pauses) = (part(&output, true), part(&output, false));
            println!("{noise:?}: voice {voice:.0}, pauses {pauses:.0}");
            if noise != Noise::Off {
                let kept = voice / part(&reference, true);
                assert!((0.75..1.15).contains(&kept), "{noise:?} kept {kept}");
            }
        }
    }
}
