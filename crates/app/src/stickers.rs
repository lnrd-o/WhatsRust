//! Stickers: still ones, moving ones, and ones with a sound.
//!
//! A moving sticker is unpacked only while it plays, a few rounds at a time.
//! Between plays just its first frame stays in memory.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use image_webp::WebPDecoder;
use slint::{Image, Model, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};
use whatsrust_engine::Command;
use whatsrust_store::Kind;

use crate::{App, MessageRow, Shared, play_note};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Longest side kept, in pixels. They are drawn at 150.
const SIDE: u32 = 192;
/// Larger pictures are refused: stickers are 512 pixels wide.
const LARGEST: u32 = 2048;
/// Longer animations skip frames to stay within this.
const MOST_FRAMES: u32 = 60;
const ROUNDS: u32 = 3;
/// How many of the latest stickers move by themselves when they appear.
const LIVELY: usize = 3;
const TICK: Duration = Duration::from_millis(40);

#[derive(Clone)]
pub enum Source {
    File(PathBuf),
    Bytes(Arc<[u8]>),
}

struct Job {
    id: String,
    source: Source,
    /// Only the first frame is wanted.
    still: bool,
}

struct Unpacked {
    id: String,
    source: Source,
    still: bool,
    result: Result<Frames, Error>,
}

struct Frame {
    pixels: Vec<u8>,
    size: (u32, u32),
    delay: Duration,
}

struct Frames {
    frames: Vec<Frame>,
    moves: bool,
}

struct Ready {
    first: Image,
    source: Source,
    moves: bool,
}

struct Playing {
    id: String,
    frames: Vec<(Image, Duration)>,
    index: usize,
    rounds: u32,
    next: Instant,
}

#[derive(Default)]
pub struct Stickers {
    worker: Option<async_channel::Sender<Job>>,
    ready: HashMap<String, Ready>,
    sounds: HashMap<String, PathBuf>,
    /// Asked for already, whether or not it worked.
    requested: HashSet<String>,
    playing: Vec<Playing>,
    clock: Timer,
}

impl Stickers {
    /// Adds the picture to a message's row, if there is one.
    pub fn dress(&self, row: &mut MessageRow) {
        let id = row.id.as_str();
        let Some(ready) = self.ready.get(id) else { return };
        let playing = self.playing.iter().find(|playing| playing.id == id);
        row.sticker = playing.map_or(&ready.first, |it| &it.frames[it.index].0).clone();
        row.has_sticker = true;
        row.has_sound = self.sounds.contains_key(id);
    }

    pub fn clear(&mut self) {
        self.ready.clear();
        self.sounds.clear();
        self.requested.clear();
        self.playing.clear();
    }

    pub fn forget_failures(&mut self) {
        let ready = &self.ready;
        self.requested.retain(|id| ready.contains_key(id));
    }

    fn unpack(&self, id: &str, source: Source, still: bool) {
        if let Some(worker) = &self.worker {
            let _ = worker.try_send(Job { id: id.to_owned(), source, still });
        }
    }

    /// Moves every playing sticker on. Returns the IDs that look different now.
    fn advance(&mut self, now: Instant) -> Vec<String> {
        let mut changed = Vec::new();
        self.playing.retain_mut(|it| {
            if now < it.next {
                return true;
            }
            changed.push(it.id.clone());
            it.index += 1;
            if it.index == it.frames.len() {
                it.index = 0;
                it.rounds -= 1;
            }
            it.next = now + it.frames[it.index].1;
            it.rounds > 0
        });
        changed
    }
}

/// Unpacks stickers one at a time, away from the window's thread.
pub fn connect(app: &Shared) {
    let (jobs, waiting) = async_channel::unbounded::<Job>();
    let (done, unpacked) = async_channel::unbounded();
    std::thread::spawn(move || {
        while let Ok(Job { id, source, still }) = waiting.recv_blocking() {
            let result = read(&source, still);
            if done.send_blocking(Unpacked { id, source, still, result }).is_err() {
                return;
            }
        }
    });
    app.borrow().stickers.borrow_mut().worker = Some(jobs);
    let shared = app.clone();
    let listening = slint::spawn_local(async move {
        while let Ok(sticker) = unpacked.recv().await {
            let app = shared.borrow();
            app.sticker_unpacked(sticker);
            app.run_clock(&shared);
        }
    });
    if let Err(error) = listening {
        app.borrow().report("show stickers", error);
    }
}

fn read(source: &Source, still: bool) -> Result<Frames, Error> {
    match source {
        Source::File(path) => unpack(&std::fs::read(path)?, still),
        Source::Bytes(bytes) => unpack(bytes, still),
    }
}

/// Stickers come from other people, so sizes are checked before use.
fn unpack(bytes: &[u8], still: bool) -> Result<Frames, Error> {
    let mut picture = WebPDecoder::new(Cursor::new(bytes))?;
    picture.set_memory_limit(64 * 1024 * 1024);
    let (width, height) = picture.dimensions();
    if width.max(height) > LARGEST {
        return Err("the sticker is too large".into());
    }
    let mut whole = vec![0; picture.output_buffer_size().ok_or("the sticker is too large")?];
    let clear = picture.has_alpha();
    if !picture.is_animated() {
        picture.read_image(&mut whole)?;
        let frame = shrink(&whole, clear, (width, height), Duration::ZERO);
        return Ok(Frames { frames: vec![frame], moves: false });
    }
    picture.set_background_color([0; 4])?;
    let count = if still { 1 } else { picture.num_frames() };
    let step = count.div_ceil(MOST_FRAMES).max(1);
    let mut frames: Vec<Frame> = Vec::new();
    for index in 0..count {
        let delay = match picture.read_frame(&mut whole) {
            Ok(delay) => Duration::from_millis(delay.clamp(20, 5000).into()),
            // Show what there is of a damaged sticker.
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(error.into()),
        };
        match frames.last_mut() {
            Some(last) if index % step != 0 => last.delay += delay,
            _ => frames.push(shrink(&whole, clear, (width, height), delay)),
        }
    }
    if frames.is_empty() {
        return Err("the sticker is empty".into());
    }
    Ok(Frames { frames, moves: picture.num_frames() > 1 })
}

/// Averages blocks of pixels. Colors are weighted by opacity, as Slint wants
/// them, so that edges do not pick up the color of invisible pixels.
fn shrink(whole: &[u8], clear: bool, (width, height): (u32, u32), delay: Duration) -> Frame {
    let longest = width.max(height).max(1);
    let scaled = |side: u32| if longest > SIDE { (side * SIDE / longest).max(1) } else { side };
    let size = (scaled(width), scaled(height));
    let channels = if clear { 4 } else { 3 };
    let mut pixels = Vec::with_capacity((size.0 * size.1 * 4) as usize);
    for y in 0..size.1 {
        let rows = y * height / size.1..((y + 1) * height / size.1).max(y * height / size.1 + 1);
        for x in 0..size.0 {
            let first = x * width / size.0;
            let columns = first..((x + 1) * width / size.0).max(first + 1);
            let (mut sum, mut count) = ([0u32; 4], 0);
            for row in rows.clone() {
                for column in columns.clone() {
                    let start = (row * width + column) as usize * channels;
                    let pixel = &whole[start..start + channels];
                    let opacity = if clear { u32::from(pixel[3]) } else { 255 };
                    for (total, &color) in sum.iter_mut().zip(&pixel[..3]) {
                        *total += u32::from(color) * opacity / 255;
                    }
                    sum[3] += opacity;
                    count += 1;
                }
            }
            pixels.extend(sum.map(|total| (total / count) as u8));
        }
    }
    Frame { pixels, size, delay }
}

fn to_image(frame: &Frame) -> Image {
    let (width, height) = frame.size;
    Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &frame.pixels,
        width,
        height,
    ))
}

impl App {
    /// Asks for the stickers of the open chat that are not here yet.
    pub fn request_stickers(&self) {
        let mut stickers = self.stickers.borrow_mut();
        for message in self.loaded.iter().rev().filter(|it| it.kind == Kind::Sticker) {
            if stickers.requested.insert(message.id.clone()) {
                if self.commands.is_some() {
                    let (chat, id) = (message.chat.clone(), message.id.clone());
                    self.command(Command::Sticker { chat, id });
                } else {
                    let source = Source::Bytes(crate::demo::sticker().into());
                    stickers.unpack(&message.id, source, true);
                }
            }
        }
    }

    pub fn sticker_arrived(
        &self,
        id: String,
        picture: Option<PathBuf>,
        sound: Option<PathBuf>,
    ) {
        let mut stickers = self.stickers.borrow_mut();
        // The user may have opened another chat since.
        let Some(picture) = picture.filter(|_| stickers.requested.contains(&id)) else { return };
        if let Some(sound) = sound {
            stickers.sounds.insert(id.clone(), sound);
        }
        stickers.unpack(&id, Source::File(picture), true);
    }

    pub fn press_sticker(&mut self, chat: &str, id: &str) {
        let (known, sound) = {
            let stickers = self.stickers.borrow();
            let known = stickers.ready.get(id).map(|it| (it.source.clone(), it.moves));
            (known, stickers.sounds.get(id).cloned())
        };
        match known {
            Some((source, true)) => self.stickers.borrow().unpack(id, source, false),
            Some(_) => {}
            // Downloading failed before, or is still going on.
            None => self.command(Command::Sticker { chat: chat.to_owned(), id: id.to_owned() }),
        }
        match sound.map(|sound| play_note(&sound)) {
            Some(Ok(playback)) => self.playback = Some(playback),
            Some(Err(error)) => self.report("play the sticker's sound", error),
            None => {}
        }
    }

    fn sticker_unpacked(&self, sticker: Unpacked) {
        let Unpacked { id, source, still, result } = sticker;
        let mut stickers = self.stickers.borrow_mut();
        if !stickers.requested.contains(&id) {
            return;
        }
        let Frames { frames, moves } = match result {
            Ok(frames) => frames,
            Err(error) => return log::info!("sticker: {error}"),
        };
        if still {
            let latest = self.loaded.iter().rev().filter(|it| it.kind == Kind::Sticker);
            if moves && latest.take(LIVELY).any(|it| it.id == id) {
                stickers.unpack(&id, source.clone(), false);
            }
            stickers.ready.insert(id.clone(), Ready { first: to_image(&frames[0]), source, moves });
        } else {
            stickers.playing.retain(|playing| playing.id != id);
            let frames: Vec<_> = frames.iter().map(|it| (to_image(it), it.delay)).collect();
            let next = Instant::now() + frames[0].1;
            stickers.playing.push(Playing { id: id.clone(), frames, index: 0, rounds: ROUNDS, next });
        }
        drop(stickers);
        self.redraw_stickers(&[id]);
    }

    fn redraw_stickers(&self, changed: &[String]) {
        let Some(window) = self.window.upgrade() else { return };
        let rows = window.get_messages();
        for index in 0..rows.row_count() {
            let Some(mut row) = rows.row_data(index) else { continue };
            if changed.iter().any(|id| row.id == id) {
                self.stickers.borrow().dress(&mut row);
                rows.set_row_data(index, row);
            }
        }
    }

    /// The clock runs only while something plays.
    fn run_clock(&self, shared: &Shared) {
        let stickers = self.stickers.borrow();
        if stickers.playing.is_empty() || stickers.clock.running() {
            return;
        }
        let shared = std::rc::Rc::downgrade(shared);
        stickers.clock.start(TimerMode::Repeated, TICK, move || {
            let Some(shared) = shared.upgrade() else { return };
            let app = shared.borrow();
            let changed = app.stickers.borrow_mut().advance(Instant::now());
            app.redraw_stickers(&changed);
            let stickers = app.stickers.borrow();
            if stickers.playing.is_empty() {
                stickers.clock.stop();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(side: u32, color: [u8; 4]) -> Vec<u8> {
        color.repeat((side * side) as usize)
    }

    #[test]
    fn a_moving_sticker_is_unpacked_and_made_small() {
        let colors = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 128]];
        let webp = crate::demo::moving_webp(400, 90, colors.iter().map(|&it| plain(400, it)));
        let all = unpack(&webp, false).unwrap();
        assert!(all.moves);
        assert_eq!(all.frames.len(), 3);
        assert!(all.frames.iter().all(|it| it.size == (SIDE, SIDE)));
        assert!(all.frames.iter().all(|it| it.delay == Duration::from_millis(90)));
        assert_eq!(all.frames[1].pixels[..4], [0, 255, 0, 255]);
        // Half-clear blue is stored weighted by its opacity.
        assert_eq!(all.frames[2].pixels[..4], [0, 0, 128, 128]);
        assert_eq!(unpack(&webp, true).unwrap().frames.len(), 1);
    }

    #[test]
    fn a_long_animation_keeps_its_length_with_fewer_frames() {
        let frames = (0..150).map(|step| plain(8, [step, 0, 0, 255]));
        let all = unpack(&crate::demo::moving_webp(8, 40, frames), false).unwrap();
        assert!(all.frames.len() <= MOST_FRAMES as usize);
        let total: Duration = all.frames.iter().map(|it| it.delay).sum();
        assert_eq!(total, Duration::from_millis(150 * 40));
    }

    #[test]
    fn damaged_stickers_are_refused() {
        let webp = crate::demo::sticker();
        assert!(unpack(&webp[..40], true).is_err());
        assert!(unpack(b"PK\x03\x04 not a picture", true).is_err());
        assert!(unpack(&crate::demo::moving_webp(2100, 40, std::iter::empty()), true).is_err());
    }

    #[test]
    fn playing_ends_after_its_rounds() {
        let start = Instant::now();
        let step = Duration::from_millis(50);
        let mut stickers = Stickers::default();
        let frames = vec![(Image::default(), step); 2];
        stickers.playing.push(Playing { id: "a".into(), frames, index: 0, rounds: 2, next: start });
        for turn in 0..4 {
            assert_eq!(stickers.advance(start + step * turn), ["a"]);
        }
        assert!(stickers.playing.is_empty());
        assert!(stickers.advance(start + step * 9).is_empty());
    }
}
