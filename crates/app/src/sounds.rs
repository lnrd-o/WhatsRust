//! Sounds for new messages and calls.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use slint::{ModelRc, SharedString, VecModel};
use whatsrust_audio::{MESSAGE_SOUNDS, RATE, RINGTONES};
use whatsrust_engine::CallPhase;

use crate::{App, MainWindow, Shared};

/// "Off", the built-in sounds, and the user's own file.
pub const MESSAGE_CHOICES: i32 = MESSAGE_SOUNDS.len() as i32 + 2;
pub const RINGTONE_CHOICES: i32 = RINGTONES.len() as i32 + 2;

/// Longest part of an own file that is used, in seconds.
const LONGEST: u32 = 30;
/// Messages closer together than this share one sound.
const PAUSE: Duration = Duration::from_secs(2);
/// Older messages arrive after a reconnection. They are not news.
const FRESH: i64 = 60;

#[derive(Debug, Clone, PartialEq)]
enum Sound {
    Message(usize),
    Ringtone(usize),
    Dialing,
    /// If it cannot be read, the first built-in sound plays instead.
    File { path: PathBuf, ringtone: bool },
}

impl Sound {
    fn samples(self) -> Vec<i16> {
        match self {
            Self::Message(index) => whatsrust_audio::message_sound(index),
            Self::Ringtone(index) => whatsrust_audio::ringtone(index),
            Self::Dialing => whatsrust_audio::dialing(),
            Self::File { path, ringtone } => read(&path).unwrap_or_else(|error| {
                log::warn!("own sound file: {error}");
                if ringtone {
                    whatsrust_audio::ringtone(0)
                } else {
                    whatsrust_audio::message_sound(0)
                }
            }),
        }
    }
}

/// Reads an own file on a thread of its own, as [`whatsrust_video::read_sound`] asks.
fn read(path: &Path) -> Result<Vec<i16>, whatsrust_audio::Error> {
    let path = path.to_owned();
    let sound = thread::spawn(move || whatsrust_video::read_sound(&path, LONGEST))
        .join()
        .map_err(|_| "reading the file crashed")??;
    Ok(whatsrust_audio::convert(&sound.samples, sound.rate, sound.channels))
}

/// A sound that stops when dropped.
struct Playing(Arc<AtomicBool>);

impl Drop for Playing {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn play(sound: Sound, speaker: Option<String>, loudness: f32, repeat: bool) -> Playing {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    // Opening the speaker and reading a file take a moment; the window must not wait.
    thread::spawn(move || {
        if let Err(error) = perform(sound, speaker, loudness, repeat, &stopped) {
            log::warn!("could not play a sound: {error}");
        }
    });
    Playing(stop)
}

fn perform(
    sound: Sound,
    speaker: Option<String>,
    loudness: f32,
    repeat: bool,
    stopped: &AtomicBool,
) -> Result<(), whatsrust_audio::Error> {
    let samples: Vec<i16> =
        sound.samples().iter().map(|&sample| (f32::from(sample) * loudness) as i16).collect();
    let (sender, receiver) = async_channel::bounded(4);
    let playback = whatsrust_audio::play_on(speaker, receiver)?;
    'playing: loop {
        for block in samples.chunks(RATE as usize / 20) {
            let mut block = block.to_vec();
            while let Err(error) = sender.try_send(block) {
                if stopped.load(Ordering::Relaxed) || error.is_closed() {
                    return Ok(());
                }
                block = error.into_inner();
                thread::sleep(Duration::from_millis(10));
            }
        }
        if !repeat || samples.is_empty() {
            break 'playing;
        }
    }
    sender.close();
    while !playback.is_finished() && !stopped.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(20));
    }
    // Windows still holds the last moment of the sound.
    if !stopped.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}

#[derive(Default)]
pub struct Sounds {
    /// Heard until the call is answered or ends.
    ringing: Option<Playing>,
    short: Option<Playing>,
    last_message: Option<Instant>,
}

/// Whether the user is working in one of this app's windows.
fn in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut process = 0;
    // SAFETY: `process` outlives the call, and a stale window handle is harmless here.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
    process == std::process::id()
}

pub fn connect(window: &MainWindow, app: &Shared) {
    let names = |list: &[&str]| {
        let names: Vec<SharedString> = list.iter().map(|&name| name.into()).collect();
        ModelRc::from(Rc::new(VecModel::from(names)))
    };
    window.set_message_sounds(names(&MESSAGE_SOUNDS));
    window.set_ringtones(names(&RINGTONES));
    app.borrow().show_sound_files();
    let a = app.clone();
    window.on_play_sound(move |ringtone| a.borrow_mut().try_sound(ringtone));
    let a = app.clone();
    window.on_pick_sound(move |ringtone| {
        let app = a.clone();
        let picking = slint::spawn_local(async move {
            let dialog = rfd::AsyncFileDialog::new()
                .add_filter("Sounds", &["mp3", "wav", "m4a", "aac", "wma", "flac"]);
            let Some(picked) = dialog.pick_file().await else { return };
            app.borrow_mut().use_sound_file(picked.path(), ringtone);
        });
        if let Err(error) = picking {
            a.borrow().report("open the file picker", error);
        }
    });
}

fn file_setting(ringtone: bool) -> &'static str {
    if ringtone { "ringtone_file" } else { "message_file" }
}

impl App {
    fn chosen_sound(&self, ringtone: bool) -> Option<Sound> {
        let (choice, count) = if ringtone {
            (self.preferences.ringtone, RINGTONES.len())
        } else {
            (self.preferences.message_sound, MESSAGE_SOUNDS.len())
        };
        let index = usize::try_from(choice).ok()?.checked_sub(1)?;
        if index < count {
            return Some(if ringtone { Sound::Ringtone(index) } else { Sound::Message(index) });
        }
        let path = self.store().setting(file_setting(ringtone)).ok().flatten().unwrap_or_default();
        Some(Sound::File { path: path.into(), ringtone })
    }

    fn start(&self, sound: Sound, repeat: bool) -> Playing {
        let loudness = match self.preferences.volume {
            0 => 0.3,
            1 => 0.8,
            _ => 2.0,
        };
        play(sound, self.device("speaker"), loudness, repeat)
    }

    /// Lets the user hear the current choice.
    fn try_sound(&mut self, ringtone: bool) {
        self.sounds.short = None;
        self.sounds.short = self.chosen_sound(ringtone).map(|sound| self.start(sound, false));
    }

    fn use_sound_file(&mut self, path: &Path, ringtone: bool) {
        if let Err(error) = read(path) {
            return self.report("use that file as a sound", error);
        }
        let saved = self.store().set_setting(file_setting(ringtone), &path.to_string_lossy());
        if let Err(error) = saved {
            return self.report("save the sound", error);
        }
        let Some(window) = self.window.upgrade() else { return };
        let mut preferences = window.get_preferences();
        if ringtone {
            preferences.ringtone = RINGTONE_CHOICES - 1;
        } else {
            preferences.message_sound = MESSAGE_CHOICES - 1;
        }
        window.set_preferences(preferences);
        self.show_sound_files();
        self.preferences_changed();
        self.try_sound(ringtone);
    }

    fn show_sound_files(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let file = |ringtone| self.store().setting(file_setting(ringtone)).ok().flatten();
        window.set_message_file(file(false).unwrap_or_default().into());
        window.set_ringtone_file(file(true).unwrap_or_default().into());
    }

    /// `seen` says that the message is on screen already.
    pub fn announce_message(&mut self, chat: &str, id: &str, seen: bool) {
        let in_call = self.window.upgrade().is_some_and(|it| !it.get_call_phase().is_empty());
        let recent = self.sounds.last_message.is_some_and(|last| last.elapsed() < PAUSE);
        // A sound would also end up in a voice note being recorded.
        if in_call || recent || self.microphone.is_some() || seen && in_front() {
            return;
        }
        let now = jiff::Timestamp::now().as_second();
        let wanted = {
            let store = self.store();
            let fresh = store.message(chat, id).ok().flatten();
            let fresh = fresh.is_some_and(|message| now - message.timestamp < FRESH);
            let chats = store.chats().unwrap_or_default();
            fresh && !chats.iter().any(|entry| entry.jid == chat && (entry.muted || entry.archived))
        };
        if !wanted {
            return;
        }
        if let Some(sound) = self.chosen_sound(false) {
            self.sounds.last_message = Some(Instant::now());
            self.sounds.short = Some(self.start(sound, false));
        }
    }

    pub fn ring(&mut self, phase: CallPhase) {
        self.sounds.ringing = None;
        let sound = match phase {
            CallPhase::Ringing => self.chosen_sound(true),
            CallPhase::Dialing => Some(Sound::Dialing),
            CallPhase::Connected | CallPhase::Ended => None,
        };
        self.sounds.ringing = sound.map(|sound| self.start(sound, true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_own_wav_file_is_used_and_a_missing_one_is_replaced() {
        let path = std::env::temp_dir().join(format!("whatsrust-own-{}.wav", std::process::id()));
        let samples: Vec<u8> = (0..44_100).flat_map(|_| [0xD0, 0x07, 0xD0, 0x07]).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        for (value, size) in [(16, 4), (1, 2), (2, 2), (44_100, 4), (176_400, 4), (4, 2), (16, 2)] {
            wav.extend(&u32::to_le_bytes(value)[..size]);
        }
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        std::fs::write(&path, wav).unwrap();
        let own = Sound::File { path: path.clone(), ringtone: false }.samples();
        std::fs::remove_file(&path).unwrap();
        assert!(own.len().abs_diff(16_000) < 100, "{}", own.len());
        assert!(own.iter().all(|&sample| sample == 2000));
        let missing = Sound::File { path, ringtone: true }.samples();
        assert_eq!(missing, whatsrust_audio::ringtone(0));
    }
}
