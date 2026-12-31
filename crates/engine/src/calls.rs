//! One-to-one voice calls. Only one call can be in progress at a time.

use std::sync::{Arc, Mutex, MutexGuard};

use whatsrust_audio::Playback;
use whatsapp_rust::prelude::*;
use whatsapp_rust::voip::CallHandle;
use whatsapp_rust::wacore::types::call::{CallAction, IncomingCall};
use whatsapp_rust::wacore::voip_control::CallEvent;

use crate::{AnyError, Context, Update};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    Ringing,
    Dialing,
    Connected,
    Ended,
}

#[derive(Default)]
enum Current {
    #[default]
    None,
    Ringing(Box<IncomingCall>),
    /// Devices are being opened; nothing else may start meanwhile.
    Starting { peer: String },
    Active { peer: String, handle: Arc<CallHandle>, _speaker: Playback },
}

#[derive(Clone, Default)]
pub(crate) struct Calls(Arc<Mutex<Current>>);

impl Calls {
    fn lock(&self) -> MutexGuard<'_, Current> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
                    context.call(&call.from.to_non_ad_string(), CallPhase::Ringing);
                } else if group_jid.is_none()
                    && let Err(error) = client.voip().reject(call).await
                {
                    log::warn!("could not decline a second call: {error}");
                }
            }
            CallAction::Terminate { call_id, .. } => {
                let ringing = matches!(&*self.lock(),
                    Current::Ringing(offer) if offer.action.call_id() == call_id);
                if ringing {
                    self.finish(context, call_id);
                }
            }
            _ => {}
        }
    }

    pub async fn dial(
        &self,
        context: &Context,
        client: &Arc<Client>,
        peer: String,
    ) -> Result<(), AnyError> {
        let jid: Jid = peer.parse()?;
        {
            let mut current = self.lock();
            if !matches!(*current, Current::None) {
                return Err("Finish the current call first.".into());
            }
            *current = Current::Starting { peer: peer.clone() };
        }
        context.call(&peer, CallPhase::Dialing);
        let started = async {
            let (microphone, speaker, playback) = open_devices()?;
            let handle =
                client.voip().call(&jid).audio_opus(microphone, speaker).start().await?;
            Ok((handle, playback))
        }
        .await;
        self.activate(context, peer, started)
    }

    pub async fn answer(&self, context: &Context, client: &Arc<Client>) -> Result<(), AnyError> {
        let (offer, peer) = {
            let mut current = self.lock();
            match std::mem::take(&mut *current) {
                Current::Ringing(offer) => {
                    let peer = offer.from.to_non_ad_string();
                    *current = Current::Starting { peer: peer.clone() };
                    (offer, peer)
                }
                other => {
                    *current = other;
                    return Ok(());
                }
            }
        };
        let started = async {
            let (microphone, speaker, playback) = open_devices()?;
            let handle =
                client.voip().accept(&offer).audio_opus(microphone, speaker).start().await?;
            Ok((handle, playback))
        }
        .await;
        self.activate(context, peer, started)
    }

    fn activate(
        &self,
        context: &Context,
        peer: String,
        started: Result<(CallHandle, Playback), AnyError>,
    ) -> Result<(), AnyError> {
        let (handle, speaker) = match started {
            Ok(started) => started,
            Err(error) => {
                *self.lock() = Current::None;
                context.call(&peer, CallPhase::Ended);
                return Err(error);
            }
        };
        let handle = Arc::new(handle);
        let abandoned = {
            let mut current = self.lock();
            // The user may have hung up while the call was being set up.
            let abandoned = !matches!(*current, Current::Starting { .. });
            if !abandoned {
                *current = Current::Active {
                    peer: peer.clone(),
                    handle: handle.clone(),
                    _speaker: speaker,
                };
            }
            abandoned
        };
        let (calls, context) = (self.clone(), context.clone());
        tokio::spawn(async move {
            if abandoned {
                handle.terminate().await;
                return;
            }
            if let Some(mut events) = handle.take_events() {
                let (context, peer) = (context.clone(), peer.clone());
                tokio::spawn(async move {
                    while let Ok(event) = events.recv().await {
                        match event {
                            CallEvent::MediaConnected => context.call(&peer, CallPhase::Connected),
                            CallEvent::MediaSetupFailed(reason) => {
                                context.emit(Update::Failed(format!("Call failed: {reason}")));
                            }
                            _ => {}
                        }
                    }
                });
            }
            handle.wait_ended().await;
            calls.finish(&context, handle.call_id());
        });
        Ok(())
    }

    /// Declines a ringing call, or ends one in progress.
    pub async fn hang_up(&self, context: &Context, client: &Client) -> Result<(), AnyError> {
        let previous = std::mem::take(&mut *self.lock());
        match previous {
            Current::None => {}
            Current::Ringing(offer) => {
                context.call(&offer.from.to_non_ad_string(), CallPhase::Ended);
                client.voip().reject(&offer).await?;
            }
            Current::Starting { peer } => context.call(&peer, CallPhase::Ended),
            Current::Active { peer, handle, .. } => {
                context.call(&peer, CallPhase::Ended);
                handle.terminate().await;
            }
        }
        Ok(())
    }

    /// Forgets any call because its session is gone.
    pub fn reset(&self, context: &Context) {
        let previous = std::mem::take(&mut *self.lock());
        let peer = match previous {
            Current::None => return,
            Current::Ringing(offer) => offer.from.to_non_ad_string(),
            Current::Starting { peer } | Current::Active { peer, .. } => peer,
        };
        context.call(&peer, CallPhase::Ended);
    }

    pub async fn mute(&self, muted: bool) -> Result<(), AnyError> {
        let handle = match &*self.lock() {
            Current::Active { handle, .. } => handle.clone(),
            _ => return Ok(()),
        };
        Ok(handle.set_muted(muted).await?)
    }

    /// Clears the call, unless a newer one has replaced it.
    fn finish(&self, context: &Context, call_id: &str) {
        let peer = {
            let mut current = self.lock();
            let peer = match &*current {
                Current::Ringing(offer) if offer.action.call_id() == call_id => {
                    offer.from.to_non_ad_string()
                }
                Current::Active { peer, handle, .. } if handle.call_id() == call_id => peer.clone(),
                _ => return,
            };
            *current = Current::None;
            peer
        };
        context.call(&peer, CallPhase::Ended);
    }
}

type Devices =
    (async_channel::Receiver<Vec<i16>>, async_channel::Sender<Vec<i16>>, Playback);

fn open_devices() -> Result<Devices, AnyError> {
    let microphone = whatsrust_audio::capture()?;
    // About a second of sound; more would only add delay.
    let (speaker, incoming) = async_channel::bounded(16);
    Ok((microphone, speaker, whatsrust_audio::play(incoming)?))
}
