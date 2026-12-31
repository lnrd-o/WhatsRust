use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};

use crate::noise::{Cleaner, FINE_RATE};
use crate::{Error, NoiseControl, RATE, Resampler};

/// 60 ms, the block size the call engine expects.
const BLOCK: usize = RATE as usize * 60 / 1000;

/// What a call does with microphone sound before sending it.
pub struct Processing {
    pub noise: Arc<NoiseControl>,
    /// Sees every finished block, and whether the device gave any signal at all: a
    /// muted one gives only zeros. Runs on the audio thread, so it must not wait.
    pub heard: Box<dyn Fn(&[i16], bool) + Send>,
}

pub fn microphones() -> Result<Vec<String>, Error> {
    Ok(names(cpal::default_host().input_devices()?))
}

pub fn speakers() -> Result<Vec<String>, Error> {
    Ok(names(cpal::default_host().output_devices()?))
}

fn names(devices: impl Iterator<Item = cpal::Device>) -> Vec<String> {
    devices.filter_map(|device| name(&device)).collect()
}

fn name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|about| about.name().to_owned())
}

/// The named device, or `None` when it is unplugged or no name was given.
fn find(
    devices: Result<impl Iterator<Item = cpal::Device>, cpal::Error>,
    wanted: Option<&str>,
) -> Option<cpal::Device> {
    let wanted = wanted?;
    devices.ok()?.find(|device| name(device).as_deref() == Some(wanted))
}

/// Streams microphone audio until the receiver is dropped.
pub fn capture() -> Result<async_channel::Receiver<Vec<i16>>, Error> {
    start_capture(None, None)
}

/// Like [`capture`], from the named microphone and with noise control.
pub fn capture_call(
    device: Option<String>,
    processing: Processing,
) -> Result<async_channel::Receiver<Vec<i16>>, Error> {
    start_capture(device, Some(processing))
}

fn start_capture(
    device: Option<String>,
    processing: Option<Processing>,
) -> Result<async_channel::Receiver<Vec<i16>>, Error> {
    let (sender, receiver) = async_channel::bounded(64);
    let (ready_tx, ready_rx) = mpsc::channel();
    // Streams cannot move between threads, so one thread owns it throughout.
    thread::spawn(move || {
        let watcher = sender.clone();
        match open_input(device.as_deref(), processing, sender) {
            Ok(stream) => {
                let _ = ready_tx.send(Ok(()));
                while !watcher.is_closed() {
                    thread::sleep(Duration::from_millis(100));
                }
                drop(stream);
            }
            Err(error) => {
                let _ = ready_tx.send(Err(error));
            }
        }
    });
    ready_rx.recv()??;
    Ok(receiver)
}

fn open_input(
    wanted: Option<&str>,
    processing: Option<Processing>,
    sender: async_channel::Sender<Vec<i16>>,
) -> Result<Stream, Error> {
    let host = cpal::default_host();
    let device = find(host.input_devices(), wanted)
        .or_else(|| host.default_input_device())
        .ok_or("no microphone found")?;
    let supported = device.default_input_config()?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let stream = match format {
        SampleFormat::F32 => input_stream::<f32>(&device, config, processing, sender)?,
        SampleFormat::I16 => input_stream::<i16>(&device, config, processing, sender)?,
        SampleFormat::I32 => input_stream::<i32>(&device, config, processing, sender)?,
        SampleFormat::U8 => input_stream::<u8>(&device, config, processing, sender)?,
        other => return Err(format!("unsupported microphone format {other}").into()),
    };
    stream.play()?;
    Ok(stream)
}

fn input_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    processing: Option<Processing>,
    sender: async_channel::Sender<Vec<i16>>,
) -> Result<Stream, Error>
where
    T: SizedSample + 'static,
    i16: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let rate = if processing.is_some() { FINE_RATE } else { RATE };
    let mut resampler = Resampler::new(config.sample_rate, rate);
    let mut cleaning = processing.map(|processing| (Cleaner::new(), processing));
    let (mut mono, mut fine, mut pending) = (Vec::<i16>::new(), Vec::new(), Vec::new());
    let mut signal = false;
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            mono.clear();
            mono.extend(data.chunks_exact(channels).map(|frame| {
                let sum: i32 = frame.iter().map(|&s| i32::from(i16::from_sample(s))).sum();
                (sum / channels as i32) as i16
            }));
            signal |= mono.iter().any(|&sample| sample != 0);
            if let Some((cleaner, processing)) = &mut cleaning {
                fine.clear();
                resampler.push(&mono, &mut fine);
                cleaner.push(&fine, processing.noise.get(), &mut pending);
            } else {
                resampler.push(&mono, &mut pending);
            }
            while pending.len() >= BLOCK {
                let block: Vec<i16> = pending.drain(..BLOCK).collect();
                if let Some((_, processing)) = &cleaning {
                    (processing.heard)(&block, signal);
                }
                signal = false;
                // Never wait here: dropping a block beats stalling the device.
                let _ = sender.try_send(block);
            }
        },
        |error| log::error!("microphone: {error}"),
        None,
    )?)
}

/// Stops the sound when dropped.
pub struct Playback {
    stopped: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

impl Playback {
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Relaxed)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

/// Plays 16 kHz mono blocks until the channel closes and drains. Used for both
/// voice notes and calls.
pub fn play(source: async_channel::Receiver<Vec<i16>>) -> Result<Playback, Error> {
    play_on(None, source)
}

/// Like [`play`], on the named speaker.
pub fn play_on(
    device: Option<String>,
    source: async_channel::Receiver<Vec<i16>>,
) -> Result<Playback, Error> {
    let playback = Playback { stopped: Arc::default(), finished: Arc::default() };
    let (stopped, finished) = (playback.stopped.clone(), playback.finished.clone());
    let (ready_tx, ready_rx) = mpsc::channel();
    thread::spawn(move || {
        match open_output(device.as_deref(), source, finished.clone()) {
            Ok(stream) => {
                let _ = ready_tx.send(Ok(()));
                while !stopped.load(Ordering::Relaxed) && !finished.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }
                drop(stream);
            }
            Err(error) => {
                let _ = ready_tx.send(Err(error));
            }
        }
    });
    ready_rx.recv()??;
    Ok(playback)
}

fn open_output(
    wanted: Option<&str>,
    source: async_channel::Receiver<Vec<i16>>,
    finished: Arc<AtomicBool>,
) -> Result<Stream, Error> {
    let host = cpal::default_host();
    let device = find(host.output_devices(), wanted)
        .or_else(|| host.default_output_device())
        .ok_or("no speaker found")?;
    let supported = device.default_output_config()?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let stream = match format {
        SampleFormat::F32 => output_stream::<f32>(&device, config, source, finished)?,
        SampleFormat::I16 => output_stream::<i16>(&device, config, source, finished)?,
        SampleFormat::I32 => output_stream::<i32>(&device, config, source, finished)?,
        SampleFormat::U8 => output_stream::<u8>(&device, config, source, finished)?,
        other => return Err(format!("unsupported speaker format {other}").into()),
    };
    stream.play()?;
    Ok(stream)
}

fn output_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    source: async_channel::Receiver<Vec<i16>>,
    finished: Arc<AtomicBool>,
) -> Result<Stream, Error>
where
    T: SizedSample + FromSample<i16> + 'static,
{
    let channels = usize::from(config.channels);
    let mut resampler = Resampler::new(RATE, config.sample_rate);
    let (mut ready, mut next) = (Vec::<i16>::new(), 0);
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(channels) {
                while next == ready.len() {
                    ready.clear();
                    next = 0;
                    match source.try_recv() {
                        Ok(block) => resampler.push(&block, &mut ready),
                        Err(async_channel::TryRecvError::Closed) => {
                            finished.store(true, Ordering::Relaxed);
                            break;
                        }
                        Err(async_channel::TryRecvError::Empty) => break,
                    }
                }
                let sample = ready.get(next).copied().unwrap_or(0);
                next = (next + 1).min(ready.len());
                frame.fill(T::from_sample(sample));
            }
        },
        |error| log::error!("speaker: {error}"),
        None,
    )?)
}
