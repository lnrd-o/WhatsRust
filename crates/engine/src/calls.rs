//! One-to-one voice and video calls. Only one call can be in progress at a time.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Instant;

use whatsapp_rust::prelude::*;
use whatsapp_rust::voip::{CallHandle, KeyframeUrgency, VideoState, VideoUpgradeToken};
use whatsapp_rust::wacore::types::call::{CallAction, IncomingCall};
use whatsapp_rust::wacore::voip_control::CallEvent;
use whatsrust_audio::{Noise, NoiseControl, Playback, Processing};
use whatsrust_store::Call;
use whatsrust_video::Recorder;

use crate::video::{CameraFeed, CameraRun, News, PeerVideo, Tap, start_camera, watch_peer};
use crate::{AnyError, Context, Update};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    Ringing,
    Dialing,
    Connected,
    Ended,
}

/// Devices are used from the next call on; noise control changes at once.
#[derive(Debug, Clone, PartialEq)]
pub struct CallSetup {
    pub noise: Noise,
    /// `None` follows the Windows default.
    pub microphone: Option<String>,
    pub speaker: Option<String>,
    pub camera: Option<String>,
}

impl Default for CallSetup {
    fn default() -> Self {
        Self { noise: Noise::Normal, microphone: None, speaker: None, camera: None }
    }
}

/// What is known about a call from the moment it is dialled or answered.
struct Line {
    peer: String,
    outgoing: bool,
    video: bool,
    started: i64,
    connected: Option<Instant>,
    tap: Arc<Tap>,
    camera: Option<CameraRun>,
    /// The other side's open request to add video.
    asked: Option<VideoUpgradeToken>,
    recording: Option<PathBuf>,
}

#[derive(Default)]
enum Current {
    #[default]
    None,
    Ringing(Box<IncomingCall>),
    /// Devices are being opened; nothing else may start meanwhile.
    Starting(Box<Line>),
    Active { line: Box<Line>, handle: Arc<CallHandle>, _speaker: Playback },
}

struct Shared {
    current: Mutex<Current>,
    setup: Mutex<CallSetup>,
    noise: Arc<NoiseControl>,
}

#[derive(Clone)]
pub(crate) struct Calls(Arc<Shared>);

impl Default for Calls {
    fn default() -> Self {
        let setup = CallSetup::default();
        Self(Arc::new(Shared {
            noise: Arc::new(NoiseControl::new(setup.noise)),
            setup: Mutex::new(setup),
            current: Mutex::default(),
        }))
    }
}

/// Filled in once the call exists; its video needs it earlier.
type LateHandle = Arc<OnceLock<Weak<CallHandle>>>;

struct Devices {
    microphone: async_channel::Receiver<Vec<i16>>,
    speaker: async_channel::Sender<Vec<i16>>,
    playback: Playback,
    camera: Option<(CameraRun, CameraFeed)>,
}

fn now() -> i64 {
    whatsapp_rust::time::now_utc().as_secs()
}

fn wants_video(call: &IncomingCall) -> bool {
    matches!(&call.action, CallAction::Offer { is_video: true, .. })
}

impl Calls {
    fn lock(&self) -> MutexGuard<'_, Current> {
        self.0.current.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn setup(&self) -> CallSetup {
        self.0.setup.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn configure(&self, setup: CallSetup) {
        self.0.noise.set(setup.noise);
        *self.0.setup.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = setup;
    }

    /// Reacts to call signalling from the other side.
    pub async fn on_signal(&self, context: &Context, client: &Client, call: &IncomingCall) {
        match &call.action {
            CallAction::Offer { group_jid, .. } => {
                if call.offline || call.call_ended {
                    return;
                }
                let busy = {
                    let mut current = self.lock();
                    let free = matches!(*current, Current::None) && group_jid.is_none();
                    if free {
                        *current = Current::Ringing(Box::new(call.clone()));
                    }
                    !free
                };
                if !busy {
                    context.emit(Update::Call {
                        peer: call.from.to_non_ad_string(),
                        phase: CallPhase::Ringing,
                        video: wants_video(call),
                    });
                } else if group_jid.is_none() {
                    remember_missed(context, call);
                    if let Err(error) = client.voip().reject(call).await {
                        log::warn!("could not decline a second call: {error}");
                    }
                }
            }
            CallAction::Terminate { call_id, reason, .. } => {
                let ringing = {
                    let mut current = self.lock();
                    match &*current {
                        Current::Ringing(offer) if offer.action.call_id() == call_id => {
                            std::mem::take(&mut *current)
                        }
                        _ => return,
                    }
                };
                if let Current::Ringing(offer) = ringing {
                    // Answered or declined on another device is not a missed call.
                    if !reason.as_deref().is_some_and(|reason| reason.ends_with("_elsewhere")) {
                        remember_missed(context, &offer);
                    }
                    context.call(&offer.from.to_non_ad_string(), CallPhase::Ended);
                }
            }
            _ => {}
        }
    }

    fn line(&self, context: &Context, peer: &str, outgoing: bool, video: bool) -> Box<Line> {
        let announcing = context.clone();
        let tap = Tap::new(context.screen.clone(), move |news| {
            announcing.emit(match news {
                News::Pictures => Update::CallPictures,
                News::MicrophoneSilent(silent) => Update::MicrophoneSilent(silent),
            });
        });
        // Drop anything a previous call left behind.
        context.screen.take();
        Box::new(Line {
            peer: peer.to_owned(),
            outgoing,
            video,
            started: now(),
            connected: None,
            tap: Arc::new(tap),
            camera: None,
            asked: None,
            recording: None,
        })
    }

    pub async fn dial(
        &self,
        context: &Context,
        client: &Arc<Client>,
        peer: String,
        video: bool,
    ) -> Result<(), AnyError> {
        let jid: Jid = peer.parse()?;
        let tap = {
            let mut current = self.lock();
            if !matches!(*current, Current::None) {
                return Err("Finish the current call first.".into());
            }
            let line = self.line(context, &peer, true, video);
            let tap = line.tap.clone();
            *current = Current::Starting(line);
            tap
        };
        context.call(&peer, CallPhase::Dialing);
        let late = LateHandle::default();
        let started = async {
            let devices = self.open_devices(context, &tap, video).await?;
            let voip = client.voip();
            let call = voip.call(&jid).audio_opus(devices.microphone, devices.speaker);
            let (handle, camera) = match devices.camera {
                Some((run, feed)) => {
                    let sink = peer_video(&tap, &late);
                    (call.video(feed, sink).start().await?, Some(run))
                }
                None => (call.start().await?, None),
            };
            Ok((handle, devices.playback, camera))
        }
        .await;
        self.activate(context, &peer, &late, started)
    }

    pub async fn answer(
        &self,
        context: &Context,
        client: &Arc<Client>,
        video: bool,
    ) -> Result<(), AnyError> {
        let (offer, peer, tap) = {
            let mut current = self.lock();
            match std::mem::take(&mut *current) {
                Current::Ringing(offer) => {
                    let peer = offer.from.to_non_ad_string();
                    let line = self.line(context, &peer, false, wants_video(&offer));
                    let tap = line.tap.clone();
                    *current = Current::Starting(line);
                    (offer, peer, tap)
                }
                other => {
                    *current = other;
                    return Ok(());
                }
            }
        };
        let video = video && wants_video(&offer);
        let late = LateHandle::default();
        let started = async {
            let devices = self.open_devices(context, &tap, video).await?;
            let voip = client.voip();
            let call = voip.accept(&offer);
            let call = call.audio_opus(devices.microphone, devices.speaker);
            let (handle, camera) = match devices.camera {
                Some((run, feed)) => {
                    let sink = peer_video(&tap, &late);
                    (call.video(feed, sink).start().await?, Some(run))
                }
                None => (call.start().await?, None),
            };
            Ok((handle, devices.playback, camera))
        }
        .await;
        self.activate(context, &peer, &late, started)
    }

    async fn open_devices(
        &self,
        context: &Context,
        tap: &Arc<Tap>,
        video: bool,
    ) -> Result<Devices, AnyError> {
        let setup = self.setup();
        let heard = tap.clone();
        let processing = Processing {
            noise: self.0.noise.clone(),
            heard: Box::new(move |samples, signal| heard.mine(samples, signal)),
        };
        // Opening devices can take a second or more.
        let (microphone, playback, output) = tokio::task::spawn_blocking(move || {
            let microphone = whatsrust_audio::capture_call(setup.microphone, processing)?;
            // About a second of sound; more would only add delay.
            let (output, incoming) = async_channel::bounded(16);
            let playback = whatsrust_audio::play_on(setup.speaker, incoming)?;
            Ok::<_, AnyError>((microphone, playback, output))
        })
        .await??;
        let (speaker, incoming) = async_channel::bounded::<Vec<i16>>(16);
        let listening = tap.clone();
        tokio::spawn(async move {
            while let Ok(block) = incoming.recv().await {
                listening.theirs(&block);
                // Late sound is worth less than keeping up.
                let _ = output.try_send(block);
            }
        });
        let camera = if video { Some(self.open_camera(context, tap).await?) } else { None };
        Ok(Devices { microphone, speaker, playback, camera })
    }

    async fn open_camera(
        &self,
        context: &Context,
        tap: &Arc<Tap>,
    ) -> Result<(CameraRun, CameraFeed), AnyError> {
        let (name, tap) = (self.setup().camera, tap.clone());
        let (calls, context, runtime) =
            (self.clone(), context.clone(), tokio::runtime::Handle::current());
        let failed = move |error: String| {
            context.emit(Update::Failed(format!("The camera stopped: {error}")));
            runtime.spawn(async move {
                if let Err(error) = calls.camera_off(&context).await {
                    log::warn!("could not say that the camera is off: {error}");
                }
            });
        };
        tokio::task::spawn_blocking(move || start_camera(name, tap, failed)).await?
    }

    fn activate(
        &self,
        context: &Context,
        peer: &str,
        late: &LateHandle,
        started: Result<(CallHandle, Playback, Option<CameraRun>), AnyError>,
    ) -> Result<(), AnyError> {
        let (handle, speaker, camera) = match started {
            Ok(started) => started,
            Err(error) => {
                let previous = {
                    let mut current = self.lock();
                    if matches!(*current, Current::Starting(_)) {
                        std::mem::take(&mut *current)
                    } else {
                        Current::None
                    }
                };
                if let Current::Starting(line) = previous {
                    close(context, *line);
                }
                return Err(error);
            }
        };
        let handle = Arc::new(handle);
        let _ = late.set(Arc::downgrade(&handle));
        let filming = camera.is_some();
        let abandoned = {
            let mut current = self.lock();
            match std::mem::take(&mut *current) {
                Current::Starting(mut line) => {
                    line.camera = camera;
                    *current =
                        Current::Active { line, handle: handle.clone(), _speaker: speaker };
                    false
                }
                // The user hung up while the call was being set up.
                other => {
                    *current = other;
                    true
                }
            }
        };
        if filming && !abandoned {
            context.emit(Update::Camera(true));
        }
        let (calls, context, peer) = (self.clone(), context.clone(), peer.to_owned());
        tokio::spawn(async move {
            if abandoned {
                handle.terminate().await;
                return;
            }
            if let Some(mut events) = handle.take_events() {
                let (calls, context, call_id) =
                    (calls.clone(), context.clone(), handle.call_id().to_owned());
                tokio::spawn(async move {
                    while let Ok(event) = events.recv().await {
                        calls.on_event(&context, &peer, &call_id, event);
                    }
                });
            }
            handle.wait_ended().await;
            calls.finish(&context, handle.call_id());
        });
        Ok(())
    }

    fn on_event(&self, context: &Context, peer: &str, call_id: &str, event: CallEvent) {
        let mut current = self.lock();
        let Current::Active { line, handle, .. } = &mut *current else { return };
        if handle.call_id() != call_id {
            return;
        }
        match event {
            CallEvent::MediaConnected => {
                line.connected.get_or_insert_with(Instant::now);
                context.call(peer, CallPhase::Connected);
            }
            CallEvent::MediaSetupFailed(reason) => {
                context.emit(Update::Failed(format!("Call failed: {reason}")));
            }
            CallEvent::VideoKeyframeNeeded => {
                if let Some(camera) = &line.camera {
                    camera.send_keyframe();
                }
            }
            CallEvent::OutboundMediaDropped { video_access_units, .. } => {
                if let Some(camera) = line.camera.as_ref().filter(|_| video_access_units > 0) {
                    camera.send_keyframe();
                }
            }
            CallEvent::PeerVideoStateChanged { state, upgrade_token, .. } => {
                match state {
                    VideoState::UpgradeRequest | VideoState::UpgradeRequestV2 => {
                        line.asked = upgrade_token;
                        context.emit(Update::VideoAsked(line.asked.is_some()));
                    }
                    VideoState::UpgradeCancel | VideoState::UpgradeCancelByTimeout => {
                        line.asked = None;
                        context.emit(Update::VideoAsked(false));
                    }
                    VideoState::UpgradeReject | VideoState::UpgradeRejectByTimeout => {
                        line.camera = None;
                        context.emit(Update::Camera(false));
                        context.emit(Update::Failed("They did not switch to video.".into()));
                    }
                    _ => {}
                }
                if state.is_inactive_for_call_mode() {
                    line.tap.their_picture(None);
                }
            }
            _ => {}
        }
    }

    async fn camera_off(&self, context: &Context) -> Result<(), AnyError> {
        let handle = {
            let mut current = self.lock();
            let Current::Active { line, handle, .. } = &mut *current else { return Ok(()) };
            if line.camera.take().is_none() {
                return Ok(());
            }
            handle.clone()
        };
        context.emit(Update::Camera(false));
        Ok(handle.stop_video().await?)
    }

    pub async fn camera(&self, context: &Context, on: bool) -> Result<(), AnyError> {
        if !on {
            return self.camera_off(context).await;
        }
        let (handle, tap, asked) = {
            let current = self.lock();
            match &*current {
                Current::Active { line, handle, .. } if line.camera.is_none() => {
                    (handle.clone(), line.tap.clone(), line.asked)
                }
                _ => return Ok(()),
            }
        };
        let started = async {
            let (run, feed) = self.open_camera(context, &tap).await?;
            let late = LateHandle::default();
            let _ = late.set(Arc::downgrade(&handle));
            let sink = peer_video(&tap, &late);
            let theirs_is_on =
                handle.video_states().is_some_and(|(_, peer)| peer == VideoState::Enabled);
            match asked {
                Some(request) => handle.accept_video(request, feed, sink).await?,
                None if theirs_is_on => handle.resume_video(feed, sink).await?,
                None => handle.start_video(feed, sink).await?,
            }
            Ok::<_, AnyError>(run)
        }
        .await;
        let run = match started {
            Ok(run) => run,
            Err(error) => {
                context.emit(Update::Camera(false));
                return Err(error);
            }
        };
        let mut current = self.lock();
        match &mut *current {
            Current::Active { line, handle: now, .. } if Arc::ptr_eq(now, &handle) => {
                line.camera = Some(run);
                line.video = true;
                line.asked = None;
                context.emit(Update::VideoAsked(false));
                context.emit(Update::Camera(true));
            }
            // The call ended meanwhile, and dropping `run` turns the camera off.
            _ => {}
        }
        Ok(())
    }

    /// Records the connected call to `path`, or stops.
    pub fn record(&self, context: &Context, path: Option<PathBuf>) -> Result<(), AnyError> {
        let mut current = self.lock();
        let Current::Active { line, .. } = &mut *current else { return Ok(()) };
        let Some(path) = path else {
            line.tap.record(None);
            context.emit(Update::Recording(false));
            return Ok(());
        };
        if line.connected.is_none() || line.tap.is_recording() {
            return Ok(());
        }
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let ending = context.clone();
        let recorder = Recorder::start(path, move |result| match result {
            Ok(path) => ending.emit(Update::RecordingSaved(path)),
            Err(error) => {
                ending.emit(Update::Recording(false));
                ending.emit(Update::Failed(format!("The recording stopped: {error}")));
            }
        })?;
        line.recording.get_or_insert_with(|| recorder.path().to_owned());
        line.tap.record(Some(recorder));
        context.emit(Update::Recording(true));
        Ok(())
    }

    /// Declines a ringing call, or ends one in progress.
    pub async fn hang_up(&self, context: &Context, client: &Client) -> Result<(), AnyError> {
        let previous = std::mem::take(&mut *self.lock());
        match previous {
            Current::None => {}
            Current::Ringing(offer) => {
                remember_missed(context, &offer);
                context.call(&offer.from.to_non_ad_string(), CallPhase::Ended);
                client.voip().reject(&offer).await?;
            }
            Current::Starting(line) => close(context, *line),
            Current::Active { line, handle, .. } => {
                close(context, *line);
                handle.terminate().await;
            }
        }
        Ok(())
    }

    /// Forgets any call because its session is gone.
    pub fn reset(&self, context: &Context) {
        let previous = std::mem::take(&mut *self.lock());
        match previous {
            Current::None => {}
            Current::Ringing(offer) => {
                context.call(&offer.from.to_non_ad_string(), CallPhase::Ended);
            }
            Current::Starting(line) | Current::Active { line, .. } => close(context, *line),
        }
    }

    pub async fn mute(&self, muted: bool) -> Result<(), AnyError> {
        let handle = match &*self.lock() {
            Current::Active { line, handle, .. } => {
                line.tap.muted.store(muted, Ordering::Relaxed);
                handle.clone()
            }
            _ => return Ok(()),
        };
        Ok(handle.set_muted(muted).await?)
    }

    /// Clears the call, unless a newer one has replaced it.
    fn finish(&self, context: &Context, call_id: &str) {
        let previous = {
            let mut current = self.lock();
            match &*current {
                Current::Active { handle, .. } if handle.call_id() == call_id => {
                    std::mem::take(&mut *current)
                }
                _ => return,
            }
        };
        if let Current::Active { line, .. } = previous {
            close(context, *line);
        }
    }
}

fn peer_video(tap: &Arc<Tap>, late: &LateHandle) -> PeerVideo {
    let late = late.clone();
    watch_peer(tap.clone(), move || {
        if let Some(handle) = late.get().and_then(Weak::upgrade) {
            handle.request_peer_keyframe(KeyframeUrgency::Coalesced);
        }
    })
}

/// Ends the recording, saves the call to the history and tells the window.
fn close(context: &Context, line: Line) {
    line.tap.record(None);
    line.tap.their_picture(None);
    save(context, &Call {
        peer: line.peer.clone(),
        outgoing: line.outgoing,
        video: line.video,
        started: line.started,
        duration_secs: line.connected.map(|since| since.elapsed().as_secs() as u32),
        recording: line.recording.map(|path| path.to_string_lossy().into_owned()),
    });
    context.call(&line.peer, CallPhase::Ended);
}

fn remember_missed(context: &Context, offer: &IncomingCall) {
    save(context, &Call {
        peer: offer.from.to_non_ad_string(),
        outgoing: false,
        video: wants_video(offer),
        started: offer.timestamp.map_or_else(now, |time| time.as_secs()),
        duration_secs: None,
        recording: None,
    });
}

fn save(context: &Context, call: &Call) {
    context.check("call history", context.store().add_call(call));
    context.emit(Update::CallsChanged);
}
