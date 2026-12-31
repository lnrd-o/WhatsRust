use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};

use crate::{Error, RATE, Resampler};

/// 60 ms, the block size the call engine expects.
const BLOCK: usize = RATE as usize * 60 / 1000;

/// Streams microphone audio until the receiver is dropped.
pub fn capture() -> Result<async_channel::Receiver<Vec<i16>>, Error> {
    let (sender, receiver) = async_channel::bounded(64);
    let (ready_tx, ready_rx) = mpsc::channel();
    // Streams cannot move between threads, so one thread owns it throughout.
    thread::spawn(move || {
        let watcher = sender.clone();
        match open_input(sender) {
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

fn open_input(sender: async_channel::Sender<Vec<i16>>) -> Result<Stream, Error> {
    let device = cpal::default_host().default_input_device().ok_or("no microphone found")?;
    let supported = device.default_input_config()?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let stream = match format {
        SampleFormat::F32 => input_stream::<f32>(&device, config, sender)?,
        SampleFormat::I16 => input_stream::<i16>(&device, config, sender)?,
        SampleFormat::I32 => input_stream::<i32>(&device, config, sender)?,
        SampleFormat::U8 => input_stream::<u8>(&device, config, sender)?,
        other => return Err(format!("unsupported microphone format {other}").into()),
    };
    stream.play()?;
    Ok(stream)
}

fn input_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    sender: async_channel::Sender<Vec<i16>>,
) -> Result<Stream, Error>
where
    T: SizedSample + 'static,
    i16: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let mut resampler = Resampler::new(config.sample_rate, RATE);
    let (mut mono, mut pending) = (Vec::new(), Vec::new());
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            mono.clear();
            mono.extend(data.chunks_exact(channels).map(|frame| {
                let sum: i32 = frame.iter().map(|&s| i32::from(i16::from_sample(s))).sum();
                (sum / channels as i32) as i16
            }));
            resampler.push(&mono, &mut pending);
            while pending.len() >= BLOCK {
                // Never wait here: dropping a block beats stalling the device.
                let _ = sender.try_send(pending.drain(..BLOCK).collect());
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
    let playback = Playback { stopped: Arc::default(), finished: Arc::default() };
    let (stopped, finished) = (playback.stopped.clone(), playback.finished.clone());
    let (ready_tx, ready_rx) = mpsc::channel();
    thread::spawn(move || {
        match open_output(source, finished.clone()) {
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
    source: async_channel::Receiver<Vec<i16>>,
    finished: Arc<AtomicBool>,
) -> Result<Stream, Error> {
    let device = cpal::default_host().default_output_device().ok_or("no speaker found")?;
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
