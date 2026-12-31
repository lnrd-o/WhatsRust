//! Writes a call to an MP4 file as it happens.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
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
/// Nothing is written this long, to see whether there is video from the start.
const GRACE: Duration = Duration::from_millis(300);
/// Most of the other side's audio kept waiting, so that the voices stay in step.
const WAITING: usize = BLOCK * 6;

enum Input {
    Mine(Vec<i16>),
    Theirs(Vec<i16>),
}

/// Only the newest pictures matter, so they never queue up in front of the sound.
#[derive(Clone, Default)]
struct Pictures {
    mine: Option<Arc<Frame>>,
    theirs: Option<Arc<Frame>>,
}

impl Pictures {
    fn any(&self) -> bool {
        self.mine.is_some() || self.theirs.is_some()
    }
}

fn lock(pictures: &Mutex<Pictures>) -> MutexGuard<'_, Pictures> {
    pictures.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Records until dropped. The file is complete shortly after that.
#[derive(Clone)]
pub struct Recorder {
    input: SyncSender<Input>,
    pictures: Arc<Mutex<Pictures>>,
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
        let (input, inputs) = sync_channel(1024);
        let (ready, started) = sync_channel(1);
        let first = path.clone();
        let pictures = Arc::<Mutex<Pictures>>::default();
        let shown = pictures.clone();
        *open_count() += 1;
        thread::spawn(move || {
            match File::create(&first, false) {
                Ok(file) => {
                    let _ = ready.send(Ok(()));
                    if let Err(error) = record(file, first, &inputs, &shown, &ended) {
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
        Ok(Self { input, pictures, path })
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
        lock(&self.pictures).mine = frame.map(Arc::new);
    }

    pub fn their_picture(&self, frame: Option<Frame>) {
        lock(&self.pictures).theirs = frame.map(Arc::new);
    }
}

fn record(
    mut file: File,
    mut path: PathBuf,
    inputs: &Receiver<Input>,
    pictures: &Mutex<Pictures>,
    ended: &impl Fn(Result<PathBuf, Error>),
) -> Result<(), Error> {
    let (mut mine, mut theirs) = (VecDeque::<i16>::new(), VecDeque::<i16>::new());
    let mut started = Instant::now();
    let mut part = 1;
    let mut open = true;
    while open {
        // Take in everything that waits first. When the computer is busy, sound that
        // is merely late must not be mistaken for silence.
        let mut next = match inputs.recv_timeout(Duration::from_millis(100)) {
            Ok(input) => Some(input),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let mut microphone_works = false;
        while let Some(input) = next.take() {
            match input {
                Input::Mine(samples) => {
                    mine.extend(samples);
                    microphone_works = true;
                }
                Input::Theirs(samples) => theirs.extend(samples),
            }
            match inputs.try_recv() {
                Ok(input) => next = Some(input),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => open = false,
            }
        }
        let extra = theirs.len().saturating_sub(mine.len() + WAITING);
        theirs.drain(..extra);

        // A file's streams are fixed when it is made, so video needs a new one.
        if !file.has_video && lock(pictures).any() {
            if file.time == 0 {
                // Nothing is in it yet, so start the same file again.
                drop(file);
            } else {
                part += 1;
                let next = numbered(&path, part);
                file.finish()?;
                ended(Ok(std::mem::replace(&mut path, next)));
            }
            file = File::create(&path, true)?;
            started = Instant::now();
        }
        if open && !file.has_video && file.time == 0 && started.elapsed() < GRACE {
            continue;
        }
        let mut write = |file: &mut File, mine: &mut VecDeque<i16>, with_picture: bool| {
            let take = |from: &mut VecDeque<i16>| from.pop_front().unwrap_or(0);
            let mixed: Vec<i16> =
                (0..BLOCK).map(|_| take(mine).saturating_add(take(&mut theirs))).collect();
            let shown = if with_picture { Some(lock(pictures).clone()) } else { None };
            file.write(&mixed, shown.as_ref())
        };
        // The microphone sets the pace.
        while mine.len() >= BLOCK {
            // Sound comes first: a computer that falls behind skips pictures.
            let behind = mine.len() >= BLOCK * 4;
            write(&mut file, &mut mine, !behind)?;
        }
        // If the microphone goes quiet, the clock takes over, a block at a time.
        let late = started.elapsed().as_nanos() as i64 / 100 - file.time;
        if !microphone_works && late >= 5 * BLOCK_TIME {
            write(&mut file, &mut mine, true)?;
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

    /// Adds 60 ms of sound, and one picture if given and this file has video.
    fn write(&mut self, sound: &[i16], pictures: Option<&Pictures>) -> Result<(), Error> {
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
        if let Some(pictures) = pictures.filter(|_| self.has_video) {
            let (width, height) = CANVAS;
            let mut canvas = Frame::black(width, height);
            match (pictures.theirs.as_deref(), pictures.mine.as_deref()) {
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
            self.write(&[0; BLOCK], Some(&Pictures::default()))?;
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
    #[test]
    #[ignore = "set RECORDING to an MP4 file to hear about its sound"]
    fn measures_a_recording() {
        let sound = crate::read_sound(Path::new(&std::env::var("RECORDING").unwrap()), 600).unwrap();
        let second = (sound.rate * sound.channels) as usize;
        let loudest = |part: &[i16]| part.iter().map(|s| s.saturating_abs()).max().unwrap_or(0);
        let peaks: Vec<i16> = sound.samples.chunks(second).map(loudest).collect();
        println!("loudest sample of each second: {peaks:?}");
        let (_, _, pictures) = read_back(Path::new(&std::env::var("RECORDING").unwrap()));
        let moved = |pair: &[Frame]| {
            let bytes = pair[0].data.iter().zip(&pair[1].data).step_by(97);
            bytes.filter(|(a, b)| a.abs_diff(**b) > 6).count()
        };
        let moves: Vec<usize> = pictures.windows(2).map(moved).collect();
        println!("{} pictures, change between them: {moves:?}", pictures.len());
    }

    /// A computer that is too busy may lose pictures, never voices.
    #[test]
    fn a_busy_computer_does_not_lose_sound() {
        let folder = std::env::temp_dir().join(format!("whatsrust-late-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("Call.mp4");
        let recorder = Recorder::start(path.clone(), |file| drop(file.unwrap())).unwrap();
        recorder.their_picture(Some(Frame::black(640, 480)));
        recorder.mine(&[8_000; BLOCK]);
        // Everything after a stall arrives at once.
        thread::sleep(Duration::from_millis(150));
        for _ in 0..99 {
            recorder.mine(&[8_000; BLOCK]);
            recorder.theirs(&[4_000; BLOCK]);
        }
        drop(recorder);
        assert!(finish_recordings(Duration::from_secs(60)));
        let sound = crate::read_sound(&path, 60).unwrap();
        let blocks = sound.samples.len() / (BLOCK * 3) / sound.channels as usize;
        assert!((99..=103).contains(&blocks), "{blocks}");
        let quiet = sound.samples.iter().skip(BLOCK * 12).filter(|s| **s < 10_000).count();
        assert!(quiet < BLOCK * 6, "{quiet} samples are missing a voice");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Like a real video call: both cameras and both voices at full pace.
    #[test]
    fn both_voices_are_heard_in_a_video_call() {
        let folder = std::env::temp_dir().join(format!("whatsrust-busy-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("Call.mp4");
        let recorder = Recorder::start(path.clone(), |file| drop(file.unwrap())).unwrap();
        let mut picture = Frame::black(640, 480);
        for (index, byte) in picture.data.iter_mut().enumerate() {
            *byte = (index * 7919 % 251) as u8;
        }
        let started = Instant::now();
        // One second of my voice, one of theirs, then one of both.
        for step in 0..50_u32 {
            let (mine, theirs) = match step / 17 {
                0 => (8_000, 0),
                1 => (0, 4_000),
                _ => (8_000, 4_000),
            };
            recorder.my_picture(Some(picture.clone()));
            recorder.their_picture(Some(picture.clone()));
            recorder.mine(&[mine; BLOCK]);
            recorder.theirs(&[theirs; BLOCK]);
            let next = started + Duration::from_millis(60) * (step + 1);
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        drop(recorder);
        assert!(finish_recordings(Duration::from_secs(30)));
        let sound = crate::read_sound(&path, 60).unwrap();
        let half = (sound.rate * sound.channels / 2) as usize;
        let middle: Vec<i16> = sound.samples.chunks_exact(half).map(|part| part[half / 2]).collect();
        println!("took {:?}, levels {middle:?}", started.elapsed());
        assert!((7_000..9_000).contains(&middle[0]), "{middle:?}");
        assert!((3_000..5_000).contains(&middle[2]), "{middle:?}");
        assert!((11_000..13_000).contains(&middle[4]), "{middle:?}");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn video_from_the_start_makes_one_file() {
        let folder = std::env::temp_dir().join(format!("whatsrust-one-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (ended, files) = channel();
        let path = folder.join("Call.mp4");
        let recorder = Recorder::start(path.clone(), move |file| ended.send(file).unwrap()).unwrap();
        recorder.mine(&[8_000; BLOCK]);
        thread::sleep(Duration::from_millis(80));
        for _ in 0..12 {
            recorder.their_picture(Some(Frame::black(320, 240)));
            recorder.mine(&[8_000; BLOCK]);
            thread::sleep(Duration::from_millis(60));
        }
        drop(recorder);
        let files: Vec<PathBuf> = files.iter().map(Result::unwrap).collect();
        assert_eq!(files, [path]);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let (seconds, peak, pictures) = read_back(&files[0]);
        assert!(seconds > 0.6 && peak > 7_000 && pictures.len() >= 5, "{seconds} {peak} {}", pictures.len());
        std::fs::remove_dir_all(&folder).unwrap();
    }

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
            // Real pace, because a recorder that falls behind skips pictures.
            thread::sleep(Duration::from_millis(60));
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
        assert!((15..=27).contains(&pictures.len()), "{}", pictures.len());
        let last = pictures.last().unwrap();
        let middle = last.data[360 * CANVAS.0 + 640];
        let edge = last.data[360 * CANVAS.0 + 20];
        assert!(middle > 180 && edge < 30, "a tall picture between bars: {middle} {edge}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
