//! The app's own notification sounds, made from scratch by the code below.

use std::f32::consts::TAU;

use crate::{RATE, Resampler};

pub const MESSAGE_SOUNDS: [&str; 5] = ["Drop", "Chime", "Knock", "Glass", "Hop"];
pub const RINGTONES: [&str; 4] = ["Meadow", "Pulse", "Bell", "Marimba"];

/// Loudest sample of every sound.
const PEAK: f32 = 16_000.0;

struct Sketch(Vec<f32>);

impl Sketch {
    fn new(seconds: f32) -> Self {
        Self(vec![0.0; (seconds * RATE as f32) as usize])
    }

    /// One struck note that slides from `from` to `to` hertz and fades away.
    /// `overtones` lists multiples of the pitch with their strength.
    fn strike(mut self, at: f32, from: f32, to: f32, fade: f32, overtones: &[(f32, f32)]) -> Self {
        let start = (at * RATE as f32) as usize;
        let length = (fade * 5.0 * RATE as f32) as usize;
        let mut turns = 0.0;
        for (index, out) in self.0.iter_mut().skip(start).take(length).enumerate() {
            let time = index as f32 / RATE as f32;
            turns += (from + (to - from) * (time / 0.09).min(1.0)) / RATE as f32;
            let attack = (time / 0.004).min(1.0);
            // Reaches exactly zero, so that no note ends in a click.
            let release = 1.0 - index as f32 / length as f32;
            let level = attack * release * (-time / fade).exp();
            *out += level * (TAU * turns).sin();
            for &(multiple, strength) in overtones {
                *out += level * strength * (TAU * turns * multiple).sin();
            }
        }
        self
    }

    fn finish(mut self) -> Vec<i16> {
        // A note cut off by the end must still end softly.
        let tail = RATE as usize / 100;
        let length = self.0.len();
        for (index, sample) in self.0[length - tail..].iter_mut().enumerate() {
            *sample *= 1.0 - (index + 1) as f32 / tail as f32;
        }
        let peak = self.0.iter().fold(f32::EPSILON, |peak, sample| peak.max(sample.abs()));
        self.0.iter().map(|sample| (sample / peak * PEAK) as i16).collect()
    }
}

/// `index` counts through [`MESSAGE_SOUNDS`].
pub fn message_sound(index: usize) -> Vec<i16> {
    let sketch = match index {
        0 => Sketch::new(0.4).strike(0.0, 620.0, 1240.0, 0.06, &[(2.0, 0.15)]),
        1 => Sketch::new(0.9)
            .strike(0.0, 1319.0, 1319.0, 0.12, &[(2.0, 0.3), (3.0, 0.1)])
            .strike(0.11, 1976.0, 1976.0, 0.16, &[(2.0, 0.2)]),
        2 => Sketch::new(0.4)
            .strike(0.0, 330.0, 180.0, 0.025, &[(2.7, 0.5)])
            .strike(0.13, 390.0, 210.0, 0.03, &[(2.7, 0.5)]),
        3 => Sketch::new(1.1).strike(0.0, 2093.0, 2093.0, 0.2, &[(1.5, 0.35), (2.76, 0.3)]),
        _ => Sketch::new(0.6)
            .strike(0.0, 784.0, 784.0, 0.05, &[(2.0, 0.25)])
            .strike(0.08, 988.0, 988.0, 0.05, &[(2.0, 0.25)])
            .strike(0.16, 1175.0, 1175.0, 0.08, &[(2.0, 0.25)]),
    };
    sketch.finish()
}

/// `index` counts through [`RINGTONES`]. Made to be repeated.
pub fn ringtone(index: usize) -> Vec<i16> {
    let sketch = match index {
        0 => {
            let notes = [784.0, 988.0, 1175.0, 988.0, 1319.0, 1175.0, 988.0, 880.0];
            notes.iter().enumerate().fold(Sketch::new(3.6), |sketch, (step, &note)| {
                sketch.strike(step as f32 * 0.24, note, note, 0.2, &[(2.0, 0.3), (3.0, 0.08)])
            })
        }
        1 => (0..6).fold(Sketch::new(2.8), |sketch, step| {
            let at = step as f32 * 0.14 + if step >= 3 { 0.35 } else { 0.0 };
            sketch.strike(at, 900.0, 1350.0, 0.05, &[(2.0, 0.2)])
        }),
        2 => (0..40).fold(Sketch::new(3.4), |sketch, step| {
            let at = step as f32 * 0.045 + if step >= 20 { 0.25 } else { 0.0 };
            let note = if step % 2 == 0 { 1050.0 } else { 1320.0 };
            sketch.strike(at, note, note, 0.09, &[(2.76, 0.3)])
        }),
        _ => {
            let notes = [523.0, 659.0, 784.0, 659.0, 1047.0, 784.0];
            notes.iter().enumerate().fold(Sketch::new(3.0), |sketch, (step, &note)| {
                sketch.strike(step as f32 * 0.2, note, note, 0.09, &[(4.0, 0.35), (9.2, 0.05)])
            })
        }
    };
    sketch.finish()
}

/// Heard while waiting for the other side to answer. Made to be repeated.
pub fn dialing() -> Vec<i16> {
    let edge = RATE as usize / 50;
    let on = RATE as usize;
    (0..RATE as usize * 4)
        .map(|index| {
            if index >= on {
                return 0;
            }
            let level = (index.min(on - index) as f32 / edge as f32).min(1.0);
            (level * 3_500.0 * (TAU * 425.0 * index as f32 / RATE as f32).sin()) as i16
        })
        .collect()
}

/// Brings any sound to one channel at [`RATE`].
pub fn convert(samples: &[i16], rate: u32, channels: u32) -> Vec<i16> {
    let channels = channels.max(1) as usize;
    let mono: Vec<i16> = samples
        .chunks_exact(channels)
        .map(|all| (all.iter().map(|&one| i32::from(one)).sum::<i32>() / channels as i32) as i16)
        .collect();
    // Average neighbours first, or high notes would come back as false low ones.
    let width = (rate / RATE).max(1) as usize;
    let smooth: Vec<i16> = mono
        .windows(width)
        .map(|near| (near.iter().map(|&one| i32::from(one)).sum::<i32>() / width as i32) as i16)
        .collect();
    let mut output = Vec::new();
    Resampler::new(rate, RATE).push(&smooth, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_audible_and_ends_softly() {
        let messages = (0..MESSAGE_SOUNDS.len()).map(message_sound);
        let all: Vec<_> = messages.chain((0..RINGTONES.len()).map(ringtone)).collect();
        for (index, sound) in all.iter().enumerate() {
            let peak = sound.iter().map(|sample| sample.saturating_abs()).max().unwrap();
            assert!((15_900..=16_000).contains(&peak), "{index}: {peak}");
            assert!(sound[0].abs() < 500 && sound.last().unwrap().abs() < 100, "{index} clicks");
            assert!(all.iter().skip(index + 1).all(|other| other != sound), "{index} is a copy");
        }
        assert_eq!(dialing().len(), RATE as usize * 4);
    }

    #[test]
    fn stereo_files_become_one_channel_at_the_right_length() {
        let stereo: Vec<i16> = (0..44_100).flat_map(|_| [1000, 3000]).collect();
        let sound = convert(&stereo, 44_100, 2);
        assert!(sound.len().abs_diff(RATE as usize) <= 2, "{}", sound.len());
        assert!(sound.iter().all(|&sample| sample == 2000));
    }
}
