//! Carries pictures between a call, the camera, the screen and a recording.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use whatsapp_rust::voip::{TimedVideoFrame, VideoFrame, VideoSink, VideoSource};
use whatsrust_video::{Camera, Decoder, Encoder, Recorder, Rgb};

use crate::AnyError;

const FPS: u32 = 15;
const BITS_PER_SECOND: u32 = 700_000;
/// Blocks of 60 ms without any signal before the microphone counts as silent.
const SILENT_BLOCKS: u32 = 50;
/// Longest side of the pictures given to the window.
const PEER_SIDE: usize = 960;
const OWN_SIDE: usize = 320;

/// The newest picture from each side. `None` inside means that camera is off.
#[derive(Debug, Default)]
pub struct Screen(Mutex<Pictures>);

#[derive(Debug, Default)]
pub struct Pictures {
    /// Absent when nothing changed since the last look.
    pub peer: Option<Option<Rgb>>,
    pub mine: Option<Option<Rgb>>,
}

impl Screen {
    fn lock(&self) -> MutexGuard<'_, Pictures> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn take(&self) -> Pictures {
        std::mem::take(&mut *self.lock())
    }

    /// True when the window should be told; it already knows otherwise.
    fn put(&self, change: impl FnOnce(&mut Pictures)) -> bool {
        let mut pictures = self.lock();
        let quiet = pictures.peer.is_none() && pictures.mine.is_none();
        change(&mut pictures);
        quiet
    }
}

/// Where one call's sound and pictures also go.
pub struct Tap {
    pub muted: AtomicBool,
    recorder: Mutex<Option<Recorder>>,
    screen: Arc<Screen>,
    announce: Box<dyn Fn(News) + Send + Sync>,
    without_signal: AtomicU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    Pictures,
    /// Whether the microphone gives nothing at all, as when Windows mutes it.
    MicrophoneSilent(bool),
}

impl Tap {
    pub fn new(screen: Arc<Screen>, announce: impl Fn(News) + Send + Sync + 'static) -> Self {
        Self {
            muted: AtomicBool::new(false),
            recorder: Mutex::default(),
            screen,
            announce: Box::new(announce),
            without_signal: AtomicU32::new(0),
        }
    }

    fn recorder(&self) -> MutexGuard<'_, Option<Recorder>> {
        self.recorder.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn record(&self, recorder: Option<Recorder>) {
        *self.recorder() = recorder;
    }

    pub fn is_recording(&self) -> bool {
        self.recorder().is_some()
    }

    /// What nobody hears while muted is not recorded either.
    pub fn mine(&self, samples: &[i16], signal: bool) {
        if signal {
            if self.without_signal.swap(0, Ordering::Relaxed) >= SILENT_BLOCKS {
                (self.announce)(News::MicrophoneSilent(false));
            }
        } else if self.without_signal.fetch_add(1, Ordering::Relaxed) + 1 == SILENT_BLOCKS {
            (self.announce)(News::MicrophoneSilent(true));
        }
        if let Some(recorder) = &*self.recorder() {
            if self.muted.load(Ordering::Relaxed) {
                recorder.mine(&vec![0; samples.len()]);
            } else {
                recorder.mine(samples);
            }
        }
    }

    pub fn theirs(&self, samples: &[i16]) {
        if let Some(recorder) = &*self.recorder() {
            recorder.theirs(samples);
        }
    }

    fn my_picture(&self, frame: Option<whatsrust_video::Frame>) {
        let small = frame.as_ref().map(|frame| frame.to_rgb(OWN_SIDE));
        if self.screen.put(|pictures| pictures.mine = Some(small)) {
            (self.announce)(News::Pictures);
        }
        if let Some(recorder) = &*self.recorder() {
            recorder.my_picture(frame);
        }
    }

    pub fn their_picture(&self, frame: Option<whatsrust_video::Frame>) {
        let small = frame.as_ref().map(|frame| frame.to_rgb(PEER_SIDE));
        if self.screen.put(|pictures| pictures.peer = Some(small)) {
            (self.announce)(News::Pictures);
        }
        if let Some(recorder) = &*self.recorder() {
            recorder.their_picture(frame);
        }
    }
}

/// Our camera, on until dropped.
pub struct CameraRun {
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
}

impl CameraRun {
    pub fn send_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }
}

impl Drop for CameraRun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The compressed camera pictures, as the call engine wants them.
pub struct CameraFeed {
    timed: async_channel::Receiver<TimedVideoFrame>,
    /// The engine asks for an untimed channel too. Nothing is ever sent on it.
    untimed: (async_channel::Sender<Vec<u8>>, async_channel::Receiver<Vec<u8>>),
}

impl VideoSource for CameraFeed {
    fn frames(&self) -> async_channel::Receiver<Vec<u8>> {
        self.untimed.1.clone()
    }

    fn timed_frames(&self) -> Option<async_channel::Receiver<TimedVideoFrame>> {
        Some(self.timed.clone())
    }
}

/// Opens the camera. `failed` hears if it stops by itself later.
pub fn start_camera(
    name: Option<String>,
    tap: Arc<Tap>,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(CameraRun, CameraFeed), AnyError> {
    let run = CameraRun { stop: Arc::default(), keyframe: Arc::default() };
    let (stop, keyframe) = (run.stop.clone(), run.keyframe.clone());
    let (sender, timed) = async_channel::bounded(4);
    let (ready, opened) = sync_channel(1);
    thread::spawn(move || {
        let start = || -> Result<_, AnyError> {
            let camera = Camera::open(name.as_deref())?;
            let encoder = Encoder::new(camera.size(), FPS, BITS_PER_SECOND)?;
            Ok((camera, encoder))
        };
        let (mut camera, mut encoder) = match start() {
            Ok(started) => started,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        let _ = ready.send(Ok(()));
        let result = film(&mut camera, &mut encoder, &tap, &sender, &stop, &keyframe);
        tap.my_picture(None);
        if let Err(error) = result {
            failed(error.to_string());
        }
    });
    opened.recv()??;
    Ok((run, CameraFeed { timed, untimed: async_channel::bounded(1) }))
}

fn film(
    camera: &mut Camera,
    encoder: &mut Encoder,
    tap: &Tap,
    sender: &async_channel::Sender<TimedVideoFrame>,
    stop: &AtomicBool,
    keyframe: &AtomicBool,
) -> Result<(), AnyError> {
    let started = Instant::now();
    // A little under the frame time, so that a 30 fps camera gives every second picture.
    let pace = Duration::from_millis(u64::from(1000 / FPS) - 10);
    let mut last: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let frame = camera.read()?;
        if last.is_some_and(|last| last.elapsed() < pace) {
            continue;
        }
        last = Some(Instant::now());
        if keyframe.swap(false, Ordering::Relaxed) {
            encoder.request_keyframe()?;
        }
        let timestamp = (started.elapsed().as_micros() * 9 / 100) as u32;
        for unit in encoder.encode(&frame)? {
            let unit = TimedVideoFrame::builder().data(unit.data).timestamp(timestamp).build();
            // The other side cannot decode past a gap, so follow one with a keyframe.
            if sender.try_send(unit).is_err() {
                keyframe.store(true, Ordering::Relaxed);
            }
        }
        tap.my_picture(Some(frame));
    }
    Ok(())
}

/// Decodes what the other side sends.
pub struct PeerVideo(async_channel::Sender<VideoFrame>);

impl VideoSink for PeerVideo {
    fn playout(&self) -> async_channel::Sender<VideoFrame> {
        self.0.clone()
    }
}

/// `ask` requests a keyframe from the other side.
pub fn watch_peer(tap: Arc<Tap>, ask: impl Fn() + Send + 'static) -> PeerVideo {
    let (sender, frames) = async_channel::bounded::<VideoFrame>(16);
    thread::spawn(move || {
        let mut decoder: Option<Decoder> = None;
        while let Ok(frame) = frames.recv_blocking() {
            if decoder.is_none() {
                if !frame.keyframe {
                    ask();
                    continue;
                }
                match Decoder::new() {
                    Ok(new) => decoder = Some(new),
                    Err(error) => return log::error!("video decoder: {error}"),
                }
            }
            let Some(running) = &mut decoder else { continue };
            match running.decode(&frame.data) {
                Ok(pictures) => {
                    // Show only the newest when several finish together.
                    if let Some(picture) = pictures.into_iter().last() {
                        tap.their_picture(Some(picture.turned(upright(frame.orientation))));
                    }
                }
                Err(error) => {
                    log::warn!("video picture skipped: {error}");
                    decoder = None;
                    ask();
                }
            }
        }
    });
    PeerVideo(sender)
}

/// Clockwise quarter turns that put a picture upright. The call engine's bits
/// count the other way: a picture that needs a quarter turn clockwise carries 3.
fn upright(orientation: u8) -> u8 {
    orientation.wrapping_neg() % 4
}

#[cfg(test)]
mod tests {
    use whatsrust_video::Frame;

    use super::*;

    #[test]
    fn peer_video_waits_for_a_keyframe_and_reaches_the_screen() {
        let screen = Arc::new(Screen::default());
        let (told, tells) = std::sync::mpsc::channel();
        let tap = Arc::new(Tap::new(screen.clone(), move |_| told.send(()).unwrap()));
        let (asked, asks) = std::sync::mpsc::channel();
        let peer = watch_peer(tap, move || asked.send(()).unwrap());
        let mut encoder = Encoder::new((640, 480), 15, 500_000).unwrap();
        let picture = Frame::black(640, 480);
        let mut units = Vec::new();
        for _ in 0..6 {
            units.extend(encoder.encode(&picture).unwrap());
        }
        let send = |index: usize| {
            let unit = &units[index];
            let frame = VideoFrame::builder()
                .data(unit.data.clone())
                .keyframe(unit.keyframe)
                .orientation(1)
                .timestamp(0)
                .generation(1)
                .build();
            peer.playout().send_blocking(frame).unwrap();
        };
        let wait = Duration::from_secs(10);
        send(1);
        asks.recv_timeout(wait).expect("asks for a keyframe");
        assert!(screen.take().peer.is_none());
        (0..units.len()).for_each(send);
        tells.recv_timeout(wait).expect("a picture");
        let shown = screen.take().peer.unwrap().unwrap();
        assert_eq!((shown.width, shown.height), (480, 640), "turned upright");
    }

    fn quiet_tap() -> (Tap, std::sync::mpsc::Receiver<News>) {
        let (told, news) = std::sync::mpsc::channel();
        (Tap::new(Arc::default(), move |item| told.send(item).unwrap()), news)
    }

    #[test]
    fn a_microphone_without_signal_is_reported_once_until_it_returns() {
        let (tap, news) = quiet_tap();
        (0..SILENT_BLOCKS * 3).for_each(|_| tap.mine(&[0; 960], false));
        tap.mine(&[0; 960], true);
        tap.mine(&[0; 960], true);
        let news: Vec<News> = news.try_iter().collect();
        assert_eq!(news, [News::MicrophoneSilent(true), News::MicrophoneSilent(false)]);
    }

    #[test]
    fn a_recording_holds_both_sides_but_not_what_was_said_while_muted() {
        let path = std::env::temp_dir().join(format!("whatsrust-tap-{}.mp4", std::process::id()));
        let (tap, _news) = quiet_tap();
        tap.record(Some(Recorder::start(path.clone(), |file| drop(file.unwrap())).unwrap()));
        let started = Instant::now();
        for step in 0..51_u32 {
            let (mine, theirs) = if step / 17 == 1 { (0, 4_000) } else { (8_000, 0) };
            tap.muted.store(step / 17 == 2, Ordering::Relaxed);
            tap.mine(&[mine; 960], true);
            tap.theirs(&[theirs; 960]);
            let next = started + Duration::from_millis(60) * (step + 1);
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        tap.record(None);
        assert!(whatsrust_video::finish_recordings(Duration::from_secs(20)));
        let sound = whatsrust_video::read_sound(&path, 60).unwrap();
        let half = (sound.rate * sound.channels / 2) as usize;
        let level = |part: usize| sound.samples[half * part + half / 2];
        assert!((7_000..9_000).contains(&level(0)), "mine: {}", level(0));
        assert!((3_000..5_000).contains(&level(2)), "theirs: {}", level(2));
        assert!(level(4).abs() < 100, "muted: {}", level(4));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_window_is_told_once_per_look() {
        let screen = Screen::default();
        assert!(screen.put(|pictures| pictures.peer = Some(None)));
        assert!(!screen.put(|pictures| pictures.mine = Some(None)));
        screen.take();
        assert!(screen.put(|pictures| pictures.mine = Some(None)));
    }
}
