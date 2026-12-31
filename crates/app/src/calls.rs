//! The calls page and the call screen.

use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use slint::{ModelRc, SharedString, TimerMode, VecModel};
use whatsrust_engine::{CallPhase, CallSetup, Command, Noise};

use crate::{App, CallDevices, MainWindow, Shared, view};

const HISTORY: u32 = 200;
/// First entry of every device list.
const DEFAULT: &str = "Windows default";

pub fn recordings_folder() -> PathBuf {
    dirs::video_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("WhatsRust calls")
}

pub fn connect(window: &MainWindow, app: &Shared) {
    let a = app.clone();
    window.on_open_calls(move || a.borrow().find_devices());
    let a = app.clone();
    window.on_camera(move |on| a.borrow().command(Command::Camera(on)));
    let a = app.clone();
    window.on_toggle_call_recording(move || a.borrow().toggle_call_recording());
    let a = app.clone();
    window.on_choose_device(move |kind, index| a.borrow().choose_device(&kind, index));
    let a = app.clone();
    window.on_open_recording(move |path| {
        // Shows it in its folder, where it can also be renamed or deleted.
        let path = PathBuf::from(path.as_str());
        if let Some(Err(error)) = path.parent().map(open::that) {
            a.borrow().report("open the recordings folder", error);
        }
    });
    let a = app.clone();
    window.on_open_recordings(move || {
        let folder = recordings_folder();
        let opened = std::fs::create_dir_all(&folder).and_then(|()| open::that(&folder));
        if let Err(error) = opened {
            a.borrow().report("open the recordings folder", error);
        }
    });
    let a = app.clone();
    window.on_clear_calls(move || {
        let app = a.borrow();
        let cleared = app.store().clear_calls();
        if let Err(error) = cleared {
            app.report("clear the call history", error);
        }
        app.show_calls();
    });
    let a = app.clone();
    window.on_dial_again(move |chat, video| {
        a.borrow().command(Command::Dial { chat: chat.into(), video });
    });
}

impl App {
    pub fn show_call(&mut self, peer: &str, phase: CallPhase, asks_video: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let was = window.get_call_phase();
        let was_idle = was.is_empty();
        if phase == CallPhase::Ended || was_idle {
            // Start and finish clean, so that nothing shows from an earlier call.
            window.set_muted(false);
            window.set_camera_on(false);
            window.set_video_asked(false);
            window.set_microphone_silent(false);
            window.set_call_recording(false);
            window.set_has_peer_picture(false);
            window.set_has_own_picture(false);
            window.set_peer_picture(slint::Image::default());
            window.set_own_picture(slint::Image::default());
            window.set_call_small(false);
            window.set_call_time("".into());
            self.call_started = None;
            self.call_clock.stop();
        }
        self.ring(phase);
        self.notify_call(peer, &was, phase, asks_video);
        if phase == CallPhase::Ended {
            return window.set_call_phase("".into());
        }
        let name = self.store().display_name(peer).unwrap_or_else(|_| peer.to_owned());
        window.set_caller(view::person(peer, &name, self.picture(peer)));
        self.caller = name;
        if phase == CallPhase::Ringing {
            window.set_call_asks_video(asks_video);
        }
        if phase == CallPhase::Connected && self.call_started.is_none() {
            let started = Instant::now();
            self.call_started = Some(started);
            window.set_call_time(view::length(0).into());
            let weak = self.window.clone();
            self.call_clock.start(TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(window) = weak.upgrade() {
                    window.set_call_time(view::length(started.elapsed().as_secs() as u32).into());
                }
            });
        }
        window.set_call_phase(
            match phase {
                CallPhase::Ringing => "ringing",
                CallPhase::Connected => "connected",
                CallPhase::Dialing | CallPhase::Ended => "dialing",
            }
            .into(),
        );
    }

    pub fn show_call_pictures(&self) {
        let (Some(window), Some(screen)) = (self.window.upgrade(), &self.screen) else { return };
        let pictures = screen.take();
        // A last picture can arrive just after the call has ended.
        if window.get_call_phase().is_empty() {
            return;
        }
        if let Some(peer) = pictures.peer {
            window.set_has_peer_picture(peer.is_some());
            window.set_peer_picture(peer.as_ref().map(view::video_image).unwrap_or_default());
        }
        if let Some(mine) = pictures.mine {
            window.set_has_own_picture(mine.is_some());
            window.set_own_picture(mine.as_ref().map(view::video_image).unwrap_or_default());
        }
    }

    pub fn show_calls(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let calls = self.store().calls(HISTORY);
        let calls = match calls {
            Ok(calls) => calls,
            Err(error) => return self.report("load the call history", error),
        };
        let rows: Vec<_> = calls
            .iter()
            .map(|call| {
                let name =
                    self.store().display_name(&call.peer).unwrap_or_else(|_| call.peer.clone());
                view::call_row(call, &name, self.picture(&call.peer))
            })
            .collect();
        window.set_calls(ModelRc::from(Rc::new(VecModel::from(rows))));
    }

    fn toggle_call_recording(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let path = (!window.get_call_recording()).then(|| {
            let now = jiff::Timestamp::now().as_second();
            recordings_folder().join(view::recording_name(&self.caller, now))
        });
        self.command(Command::Record(path));
    }

    pub fn device(&self, kind: &str) -> Option<String> {
        let saved = self.store().setting(kind).ok().flatten();
        saved.filter(|name| !name.is_empty())
    }

    pub fn configure_calls(&self, noise: i32) {
        self.command(Command::CallSetup(CallSetup {
            noise: match noise {
                0 => Noise::Off,
                1 => Noise::Normal,
                _ => Noise::Strong,
            },
            microphone: self.device("microphone"),
            speaker: self.device("speaker"),
            camera: self.device("camera"),
        }));
    }

    fn choose_device(&self, kind: &str, index: i32) {
        use slint::Model as _;
        let Some(window) = self.window.upgrade() else { return };
        let devices = window.get_call_devices();
        let list = match kind {
            "microphone" => devices.microphones,
            "speaker" => devices.speakers,
            _ => devices.cameras,
        };
        let name = if index <= 0 { None } else { list.row_data(index as usize) };
        let saved = self.store().set_setting(kind, name.as_deref().unwrap_or_default());
        if let Err(error) = saved {
            self.report("save the device", error);
        }
        self.configure_calls(self.preferences.noise);
    }

    /// Lists devices without turning any on. Slow drivers must not hold up the window.
    fn find_devices(&self) {
        let chosen = ["microphone", "speaker", "camera"].map(|kind| self.device(kind));
        let weak = self.window.clone();
        thread::spawn(move || {
            let found = [
                whatsrust_audio::microphones(),
                whatsrust_audio::speakers(),
                // Windows wants sound and cameras set up differently, so not on one thread.
                thread::spawn(whatsrust_video::cameras)
                    .join()
                    .unwrap_or_else(|_| Err("the camera search crashed".into())),
            ]
            .map(|list| {
                list.unwrap_or_else(|error| {
                    log::warn!("could not list devices: {error}");
                    Vec::new()
                })
            });
            let shown = weak.upgrade_in_event_loop(move |window| {
                let mut lists = found.into_iter().zip(&chosen).map(|(found, chosen)| {
                    let mut names = vec![SharedString::from(DEFAULT)];
                    names.extend(found.into_iter().map(SharedString::from));
                    // Keep a chosen device in the list while it is unplugged.
                    let index = chosen.as_ref().map_or(0, |chosen| {
                        names.iter().position(|name| name == chosen).unwrap_or_else(|| {
                            names.push(chosen.into());
                            names.len() - 1
                        })
                    });
                    (ModelRc::from(Rc::new(VecModel::from(names))), index as i32)
                });
                let mut next = || lists.next().unwrap_or_default();
                let ((microphones, microphone), (speakers, speaker), (cameras, camera)) =
                    (next(), next(), next());
                window.set_call_devices(CallDevices {
                    microphones,
                    speakers,
                    cameras,
                    microphone,
                    speaker,
                    camera,
                });
            });
            if let Err(error) = shown {
                log::debug!("the window closed first: {error}");
            }
        });
    }
}
