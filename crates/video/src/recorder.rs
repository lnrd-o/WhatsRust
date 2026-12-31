//! Writes a call to an MP4 file as it happens.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::*;
use windows::core::HSTRING;

use crate::{Error, Frame, media};

/// Samples in one block of call audio: 60 ms at 16 kHz.
pub const BLOCK: usize = 960;
const BLOCK_TIME: i64 = 600_000;
const RATE: u32 = 48_000;
const CANVAS: (usize, usize) = (1280, 720);
/// Most of the other side's audio kept waiting, so that the voices stay in step.
const WAITING: usize = BLOCK * 6;

enum Input {
    Mine(Vec<i16>),
    Theirs(Vec<i16>),
    MyPicture(Option<Frame>),
    TheirPicture(Option<Frame>),
}

/// Records until dropped. The file is complete shortly after that.
#[derive(Clone)]
pub struct Recorder {
    input: SyncSender<Input>,
    path: PathBuf,
}

static OPEN: Mutex<usize> = Mutex::new(0);
static CLOSED: Condvar = Condvar::new();

fn open_count() -> MutexGuard<'static, usize> {
    OPEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Waits for dropped recorders to finish their files. False if one did not.
pub fn finish_recordings(limit: Duration) -> bool {
    let waited = CLOSED.wait_timeout_while(open_count(), limit, |open| *open > 0);
    let (open, _) = waited.unwrap_or_else(|poisoned| poisoned.into_inner());
    *open == 0
}

impl Recorder {
    /// `ended` hears about every finished file, and about a failure.
    pub fn start(
        path: PathBuf,
        ended: impl Fn(Result<PathBuf, Error>) + Send + 'static,
    ) -> Result<Self, Error> {
        let (input, inputs) = sync_channel(128);
        let (ready, started) = sync_channel(1);
        let first = path.clone();
        *open_count() += 1;
        thread::spawn(move || {
            match File::create(&first, false) {
                Ok(file) => {
                    let _ = ready.send(Ok(()));
                    if let Err(error) = record(file, first, &inputs, &ended) {
                        ended(Err(error));
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
            *open_count() -= 1;
            CLOSED.notify_all();
        });
        started.recv()??;
        Ok(Self { input, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    // Losing a block beats holding up the call.
    pub fn mine(&self, samples: &[i16]) {
        let _ = self.input.try_send(Input::Mine(samples.to_vec()));
    }

    pub fn theirs(&self, samples: &[i16]) {
        let _ = self.input.try_send(Input::Theirs(samples.to_vec()));
    }

    /// `None` once the camera is off.
    pub fn my_picture(&self, frame: Option<Frame>) {
        let _ = self.input.try_send(Input::MyPicture(frame));
    }

    pub fn their_picture(&self, frame: Option<Frame>) {
        let _ = self.input.try_send(Input::TheirPicture(frame));
    }
}

fn record(
    mut file: File,
    mut path: PathBuf,
    inputs: &Receiver<Input>,
    ended: &impl Fn(Result<PathBuf, Error>),
) -> Result<(), Error> {
    let (mut mine, mut theirs) = (VecDeque::<i16>::new(), VecDeque::<i16>::new());
    let (mut my_picture, mut their_picture) = (None, None);
    let mut started = Instant::now();
    let mut part = 1;
    loop {
        let input = match inputs.recv_timeout(Duration::from_millis(100)) {
            Ok(input) => Some(input),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match input {
            Some(Input::Mine(samples)) => mine.extend(samples),
            Some(Input::Theirs(samples)) => {
                theirs.extend(samples);
                let extra = theirs.len().saturating_sub(WAITING);
                theirs.drain(..extra);
            }
            Some(Input::MyPicture(frame)) => my_picture = frame,
            Some(Input::TheirPicture(frame)) => their_picture = frame,
            None => {}
        }
        // A file's streams are fixed when it is made, so video needs a new one.
        if !file.has_video && (my_picture.is_some() || their_picture.is_some()) {
            part += 1;
            let next = numbered(&path, part);
            file.finish()?;
            ended(Ok(std::mem::replace(&mut path, next)));
            file = File::create(&path, true)?;
            started = Instant::now();
        }
        // The microphone sets the pace. If it goes quiet, the clock takes over.
        loop {
            let late = started.elapsed().as_nanos() as i64 / 100 - file.time;
            if mine.len() < BLOCK && late < 5 * BLOCK_TIME {
                break;
            }
            let take = |from: &mut VecDeque<i16>| from.pop_front().unwrap_or(0);
            let mixed: Vec<i16> =
                (0..BLOCK).map(|_| take(&mut mine).saturating_add(take(&mut theirs))).collect();
            file.write(&mixed, my_picture.as_ref(), their_picture.as_ref())?;
        }
    }
    file.finish()?;
    ended(Ok(path));
    Ok(())
}

fn numbered(path: &Path, part: u32) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let stem = stem.split(" part ").next().unwrap_or_default().to_owned();
    path.with_file_name(format!("{stem} part {part}.mp4"))
}

struct File {
    writer: IMFSinkWriter,
    audio: u32,
    video: u32,
    has_video: bool,
    time: i64,
    last: i16,
}

impl File {
    fn create(path: &Path, has_video: bool) -> Result<Self, Error> {
        media::begin()?;
        // SAFETY: every reference outlives its call.
        unsafe {
            let mut options = None;
            MFCreateAttributes(&mut options, 2)?;
            let options = options.ok_or("no attribute list")?;
            options.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let writer =
                MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &options)?;

            let sound = |format, bytes_per_second| -> Result<IMFMediaType, Error> {
                let kind = MFCreateMediaType()?;
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                kind.SetGUID(&MF_MT_SUBTYPE, format)?;
                kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
                kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1)?;
                kind.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)?;
                Ok(kind)
            };
            let audio = writer.AddStream(&sound(&MFAudioFormat_AAC, 12_000)?)?;
            let plain = sound(&MFAudioFormat_PCM, RATE * 2)?;
            plain.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2)?;
            writer.SetInputMediaType(audio, &plain, None)?;

            let mut video = 0;
            if has_video {
                let output = media::video_type(&MFVideoFormat_H264, CANVAS, 17)?;
                output.SetUINT32(&MF_MT_AVG_BITRATE, 1_500_000)?;
                video = writer.AddStream(&output)?;
                let input = media::video_type(&MFVideoFormat_NV12, CANVAS, 17)?;
                writer.SetInputMediaType(video, &input, None)?;
            }
            writer.BeginWriting()?;
            Ok(Self { writer, audio, video, has_video, time: 0, last: 0 })
        }
    }

    /// Adds 60 ms of sound, and one picture if this file has video.
    fn write(
        &mut self,
        sound: &[i16],
        mine: Option<&Frame>,
        theirs: Option<&Frame>,
    ) -> Result<(), Error> {
        let mut bytes = Vec::with_capacity(sound.len() * 6);
        for &sample in sound {
            // Three steps up to 48 kHz.
            for step in 1..=3 {
                let change = i32::from(sample) - i32::from(self.last);
                let value = i32::from(self.last) + change * step / 3;
                bytes.extend_from_slice(&(value as i16).to_le_bytes());
            }
            self.last = sample;
        }
        let audio = media::sample(&bytes, self.time, BLOCK_TIME)?;
        // SAFETY: the samples outlive their calls.
        unsafe { self.writer.WriteSample(self.audio, &audio)? };
        if self.has_video {
            let (width, height) = CANVAS;
            let mut canvas = Frame::black(width, height);
            match (theirs, mine) {
                (Some(theirs), mine) => {
                    canvas.draw(theirs, (0, 0, width, height));
                    if let Some(mine) = mine {
                        canvas.draw(mine, (width - 272, height - 212, 256, 196));
                    }
                }
                (None, Some(mine)) => canvas.draw(mine, (0, 0, width, height)),
                (None, None) => {}
            }
            let picture = media::sample(&canvas.data, self.time, BLOCK_TIME)?;
            // SAFETY: as above.
            unsafe { self.writer.WriteSample(self.video, &picture)? };
        }
        self.time += BLOCK_TIME;
        Ok(())
    }

    fn finish(mut self) -> Result<(), Error> {
        // An MP4 with nothing in it cannot be closed.
        if self.time == 0 {
            self.write(&[0; BLOCK], None, None)?;
        }
        // SAFETY: no pointers are passed.
        unsafe { Ok(self.writer.Finalize()?) }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    /// Reads a file back: seconds of sound, its loudest sample, and pictures.
    fn read_back(path: &Path) -> (f64, i16, Vec<Frame>) {
        media::begin().unwrap();
        // SAFETY: every reference outlives its call.
        unsafe {
            let mut options = None;
            MFCreateAttributes(&mut options, 1).unwrap();
            let options = options.unwrap();
            options.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).unwrap();
            let reader =
                MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &options).unwrap();
            let read = |stream: i32, major, format| {
                let stream = stream as u32;
                let kind = MFCreateMediaType().unwrap();
                kind.SetGUID(&MF_MT_MAJOR_TYPE, major).unwrap();
                kind.SetGUID(&MF_MT_SUBTYPE, format).unwrap();
                let mut parts = Vec::new();
                if reader.SetCurrentMediaType(stream, None, &kind).is_err() {
                    return parts;
                }
                loop {
                    let (mut flags, mut sample) = (0, None);
                    reader
                        .ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
                        .unwrap();
                    if let Some(sample) = sample {
                        parts.push(media::with_bytes(&sample, <[u8]>::to_vec).unwrap());
                    }
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        return parts;
                    }
                }
            };
            let first_audio = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0;
            let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0;
            let sound = read(first_audio, &MFMediaType_Audio, &MFAudioFormat_PCM).concat();
            // The first block may still hold the end of the part before.
            let peak = sound
                .chunks_exact(2)
                .skip(RATE as usize / 4)
                .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]).saturating_abs())
                .max();
            let pictures = read(first_video, &MFMediaType_Video, &MFVideoFormat_NV12);
            let pictures = pictures
                .iter()
                .map(|bytes| {
                    let rows = bytes.len() * 2 / 3 / CANVAS.0;
                    Frame::from_padded(bytes, (CANVAS.0, rows), CANVAS).unwrap()
                })
                .collect();
            (sound.len() as f64 / f64::from(RATE * 2), peak.unwrap_or(0), pictures)
        }
    }

    #[test]
    fn a_call_that_turns_to_video_is_recorded_in_two_parts() {
        let folder = std::env::temp_dir().join(format!("whatsrust-rec-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (finished, files) = channel();
        let recorder = Recorder::start(folder.join("Call.mp4"), move |result| {
            finished.send(result).unwrap();
        })
        .unwrap();
        let tone: Vec<i16> =
            (0..BLOCK).map(|i| ((i as f32 * 0.2).sin() * 8000.0) as i16).collect();
        let pace = Duration::from_millis(20);
        for _ in 0..25 {
            recorder.mine(&tone);
            recorder.theirs(&tone);
            thread::sleep(pace);
        }
        let mut bright = Frame::black(480, 640);
        bright.data[..480 * 640].fill(200);
        for _ in 0..25 {
            recorder.their_picture(Some(bright.clone()));
            recorder.mine(&[0; BLOCK]);
            thread::sleep(pace);
        }
        drop(recorder);
        assert!(finish_recordings(Duration::from_secs(20)));
        let files: Vec<PathBuf> = files.iter().map(Result::unwrap).collect();
        assert_eq!(files, [folder.join("Call.mp4"), folder.join("Call part 2.mp4")]);

        let (seconds, peak, pictures) = read_back(&files[0]);
        assert!((1.4..1.8).contains(&seconds), "{seconds}");
        assert!((14_000..19_000).contains(&peak), "both voices, mixed: {peak}");
        assert!(pictures.is_empty());

        let (seconds, peak, pictures) = read_back(&files[1]);
        assert!((1.4..1.8).contains(&seconds), "{seconds}");
        assert!(peak < 200, "silence stays silent: {peak}");
        assert!((23..=27).contains(&pictures.len()), "{}", pictures.len());
        let last = pictures.last().unwrap();
        let middle = last.data[360 * CANVAS.0 + 640];
        let edge = last.data[360 * CANVAS.0 + 20];
        assert!(middle > 180 && edge < 30, "a tall picture between bars: {middle} {edge}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
