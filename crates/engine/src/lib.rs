//! Owns the network session. The UI sends [`Command`]s and receives [`Update`]s;
//! everything worth keeping goes through the store first.

mod calls;
pub mod convert;
pub mod media;
pub mod pictures;
mod names;
mod session;
mod video;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub use calls::{CallPhase, CallSetup};
use calls::Calls;
use convert::{Change, Envelope, change_from};
use whatsrust_store::{Delivery, Kind, Message, Store};
use tokio::sync::{Semaphore, mpsc};
pub use video::Screen;
pub use whatsrust_audio::Noise;
pub use whatsrust_video::{Rgb, finish_recordings};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::events::LazyHistorySync;
use whatsapp_rust::wacore::types::presence::{ChatActivity, PresenceStatus, ReceiptType};
use whatsapp_rust::wacore_binary::jid::JidExt as _;

pub type SharedStore = Arc<Mutex<Store>>;
type AnyError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Typing,
    Recording,
    Idle,
}

#[derive(Debug)]
pub enum Command {
    SendText { chat: String, text: String },
    SendFile { chat: String, file: media::Outgoing },
    /// Send a failed text message again.
    Retry { chat: String, id: String },
    Dial { chat: String, video: bool },
    Answer { video: bool },
    Camera(bool),
    /// Start recording the call to this file, or stop.
    Record(Option<PathBuf>),
    CallSetup(CallSetup),
    HangUp,
    Mute(bool),
    /// Download an attachment if needed, then report where it is.
    Fetch { chat: String, id: String },
    /// Get a sticker ready to be shown, without a word if that fails.
    Sticker { chat: String, id: String },
    React { chat: String, id: String, emoji: String },
    Revoke { chat: String, id: String },
    /// The user opened a chat: subscribe to presence and send read receipts.
    OpenChat { chat: String, unread: Vec<UnreadMessage> },
    SetActivity { chat: String, activity: Activity },
    SetOnline(bool),
    /// Look up profile pictures that are missing or out of date.
    Pictures(Vec<String>),
    Logout,
}

#[derive(Debug, Clone)]
pub struct UnreadMessage {
    pub id: String,
    pub sender: String,
}

#[derive(Debug, Clone)]
pub enum Update {
    /// Show this as a QR code until it expires.
    LinkCode { code: String, valid_for: Duration },
    Connected,
    Disconnected,
    /// The device was unlinked. A new link code follows.
    LoggedOut,
    /// Every shown link code expired. New ones follow in a moment.
    LinkCodesExpired,
    /// A different number was linked, so all chats changed.
    AccountChanged,
    /// The session ended for good, for the reason given.
    Stopped(String),
    ChatsChanged,
    ChatChanged { chat: String },
    NewMessage { chat: String, id: String },
    StatusChanged,
    PictureChanged { jid: String },
    /// Who this device is linked to. `name` is empty until the phone shares it.
    Me { jid: String, name: String },
    /// `video` says whether an incoming call asks for it.
    Call { peer: String, phase: CallPhase, video: bool },
    /// Whether our camera is on.
    Camera(bool),
    /// The other side asks to add video, or no longer does.
    VideoAsked(bool),
    /// New pictures wait in [`Engine::screen`].
    CallPictures,
    /// Whether the microphone gives no signal at all during a call.
    MicrophoneSilent(bool),
    Recording(bool),
    RecordingSaved(PathBuf),
    CallsChanged,
    AttachmentReady { kind: Kind, path: PathBuf },
    /// No picture means it could not be downloaded.
    Sticker { id: String, picture: Option<PathBuf>, sound: Option<PathBuf> },
    Activity { chat: String, sender: String, activity: Activity },
    Presence { contact: String, online: bool, last_seen: Option<i64> },
    HistoryProgress(u32),
    Failed(String),
}

pub struct Engine {
    pub commands: mpsc::UnboundedSender<Command>,
    pub updates: mpsc::UnboundedReceiver<Update>,
    pub store: SharedStore,
    /// Folder of downloaded attachments.
    pub media: PathBuf,
    /// Folder of profile pictures; see [`pictures::path`].
    pub pictures: PathBuf,
    /// What the cameras of a video call show.
    pub screen: Arc<Screen>,
}

#[derive(Clone)]
struct Context {
    store: SharedStore,
    updates: mpsc::UnboundedSender<Update>,
    data: PathBuf,
    cache: PathBuf,
    pictures: PathBuf,
    wanted: mpsc::UnboundedSender<pictures::Wanted>,
    calls: Calls,
    screen: Arc<Screen>,
    sticker_turns: Arc<Semaphore>,
}

impl Context {
    fn store(&self) -> MutexGuard<'_, Store> {
        // A panic elsewhere cannot leave SQLite half-written, so keep going.
        self.store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit(&self, update: Update) {
        // Fails only while the UI is shutting down.
        let _ = self.updates.send(update);
    }

    /// See [`Store::chat_for`].
    fn chat_for(&self, jid: &str) -> String {
        self.store().chat_for(jid).unwrap_or_else(|_| jid.to_owned())
    }

    fn want_picture(&self, jid: String, changed: bool) {
        let _ = self.wanted.send(pictures::Wanted { jid, changed });
    }

    fn call(&self, peer: &str, phase: CallPhase) {
        self.emit(Update::Call { peer: peer.to_owned(), phase, video: false });
    }

    fn check<T>(&self, action: &str, result: whatsrust_store::Result<T>) -> Option<T> {
        result
            .map_err(|error| {
                log::error!("{action}: {error}");
                self.emit(Update::Failed(format!("Could not save data: {action}")));
            })
            .ok()
    }
}

pub fn session_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.db")
}

/// Starts the session on the current Tokio runtime. A saved session reconnects
/// by itself; otherwise the first update is a link code.
pub async fn start(data_dir: &Path) -> Result<Engine, AnyError> {
    let cache = data_dir.join("media");
    let faces = data_dir.join("pictures");
    std::fs::create_dir_all(&cache)?;
    std::fs::create_dir_all(&faces)?;
    let store = Arc::new(Mutex::new(Store::open(&data_dir.join("chats.db"))?));
    let (update_tx, updates) = mpsc::unbounded_channel();
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (wanted, wanted_rx) = mpsc::unbounded_channel();
    let context = Context {
        store: store.clone(),
        updates: update_tx,
        data: data_dir.to_owned(),
        cache: cache.clone(),
        pictures: faces.clone(),
        wanted,
        calls: Calls::default(),
        screen: Arc::default(),
        sticker_turns: Arc::new(Semaphore::new(3)),
    };
    let screen = context.screen.clone();
    let database = session::open(&session_path(data_dir)).await?;
    names::learn_ids(&context, &database.store(session::DEVICE)).await;
    let bot = session::build(&context, &database).await?;
    tokio::spawn(session::supervise(context, database, bot, command_rx, wanted_rx));
    Ok(Engine { commands, updates, store, media: cache, pictures: faces, screen })
}

async fn handle_event(context: &Context, event: &Event, client: &Arc<Client>) {
    match event {
        Event::PairingQrCode(qr) => {
            context.emit(Update::LinkCode { code: qr.code.clone(), valid_for: qr.timeout });
        }
        // Arrives before any of the new account's messages.
        Event::PairSuccess(paired) => use_account(context, &paired.id),
        Event::Connected(_) => {
            if let Some(id) = client.pn() {
                use_account(context, &id);
            }
            // The UI decides whether to appear online, from the user's settings.
            context.emit(Update::Connected);
            context.emit(Update::Me { jid: own_id(client), name: client.push_name() });
            names::refresh(context, client).await;
        }
        Event::Disconnected(_) => context.emit(Update::Disconnected),
        Event::Messages(batch) => {
            for item in batch.iter() {
                on_message(context, item);
            }
        }
        Event::Receipt(receipt) => {
            let state = match receipt.r#type {
                ReceiptType::Delivered => Delivery::Delivered,
                ReceiptType::Read => Delivery::Read,
                ReceiptType::Played => Delivery::Played,
                _ => return,
            };
            let chat = context.chat_for(&receipt.source.chat.to_string());
            {
                let store = context.store();
                for id in &receipt.message_ids {
                    context.check("receipt", store.advance_delivery(&chat, id.as_ref(), state));
                }
            }
            context.emit(Update::ChatChanged { chat });
        }
        Event::ChatPresence(update) => context.emit(Update::Activity {
            chat: context.chat_for(&update.source.chat.to_string()),
            sender: update.source.sender.to_non_ad_string(),
            activity: match update.state {
                ChatActivity::Typing => Activity::Typing,
                ChatActivity::RecordingAudio => Activity::Recording,
                _ => Activity::Idle,
            },
        }),
        Event::Presence(update) => context.emit(Update::Presence {
            contact: context.chat_for(&update.from.to_non_ad_string()),
            online: update.status == PresenceStatus::Available,
            last_seen: update.last_seen.map(|time| time.as_secs()),
        }),
        Event::ContactUpdate(update) => {
            if let (Some(lid), Some(pn)) = (&update.action.lid_jid, &update.action.pn_jid) {
                names::same_person(context, lid, pn);
            }
            let name = update.action.full_name.as_deref().filter(|name| !name.is_empty());
            if let Some(name) = name.or(update.action.first_name.as_deref()) {
                let saved = context.store().set_saved_name(&update.jid.to_non_ad_string(), name);
                context.check("contact", saved);
                context.emit(Update::ChatsChanged);
            }
        }
        Event::ReachoutTimelockUpdate(update) if update.state.is_active == Some(true) => {
            context.emit(Update::Failed(
                "WhatsApp has restricted this account. Check your phone before sending more.".into(),
            ));
        }
        Event::PictureUpdate(update) => {
            context.want_picture(update.jid.to_non_ad_string(), true);
        }
        Event::SelfPushNameUpdated(_) => {
            context.emit(Update::Me { jid: own_id(client), name: client.push_name() });
        }
        Event::IncomingCall(call) => context.calls.on_signal(context, client, call).await,
        Event::HistorySync(history) => {
            import_history(context, history);
            names::refresh(context, client).await;
        }
        _ => {}
    }
}

fn use_account(context: &Context, id: &Jid) {
    match session::use_account(context, id) {
        Ok(true) => context.emit(Update::AccountChanged),
        Ok(false) => {}
        Err(error) => {
            log::error!("could not separate this account's chats: {error}");
            context.emit(Update::Failed("Could not separate this account's chats.".into()));
        }
    }
}

fn on_message(context: &Context, item: &InboundMessage) {
    let source = &item.info.source;
    if let Some(alt) = &source.sender_alt {
        names::same_person(context, &source.sender.to_non_ad_string(), &alt.to_non_ad_string());
    }
    let envelope = Envelope {
        chat: context.chat_for(&source.chat.to_string()),
        id: item.info.id.to_string(),
        sender: source.sender.to_non_ad_string(),
        from_me: source.is_from_me,
        timestamp: item.info.timestamp.as_secs(),
    };
    let Some(change) = change_from(&envelope, &item.message) else { return };
    let is_status = source.chat.is_status_broadcast();
    let added = matches!(change, Change::Add(_));
    {
        let store = context.store();
        if !source.is_from_me && !item.info.push_name.is_empty() {
            let named = store.set_push_name(&envelope.sender, item.info.push_name.as_str());
            context.check("contact name", named);
        }
        let business = item.info.verified_name.as_ref().and_then(|it| it.name.as_deref());
        if let Some(name) = business.filter(|name| !source.is_from_me && !name.is_empty()) {
            let named = store.set_push_name_if_missing(&envelope.sender, name);
            context.check("business name", named);
        }
        match context.check("message", apply(&store, &envelope, change, !is_status)) {
            Some(true) => {}
            _ => return,
        }
    }
    context.emit(if is_status {
        Update::StatusChanged
    } else if added && !source.is_from_me {
        Update::NewMessage { chat: envelope.chat, id: envelope.id }
    } else {
        Update::ChatChanged { chat: envelope.chat }
    });
}

/// Returns whether anything visible changed.
fn apply(
    store: &Store,
    envelope: &Envelope,
    change: Change,
    count_unread: bool,
) -> whatsrust_store::Result<bool> {
    let Envelope { chat, sender, .. } = envelope;
    match change {
        Change::Add(message) => store.insert_message(&message, count_unread),
        Change::React { target, emoji } => {
            store.react(chat, &target, sender, &emoji).map(|()| true)
        }
        Change::Edit { target, text } => store.edit(chat, &target, sender, &text),
        Change::Revoke { target } => store.revoke(chat, &target),
    }
}

fn import_history(context: &Context, history: &LazyHistorySync) {
    let mut stream = history.stream();
    let mut conversation = wa::Conversation::default();
    loop {
        match stream.next_conversation_into(&mut conversation) {
            Ok(true) => {
                let mut store = context.store();
                let imported = store.batch(|store| import_conversation(store, &conversation));
                context.check("history", imported);
            }
            Ok(false) => break,
            Err(error) => {
                log::error!("history sync stopped early: {error}");
                break;
            }
        }
    }
    match stream.remainder() {
        Ok(rest) => {
            let mut store = context.store();
            let named = store.batch(|store| {
                for entry in &rest.pushnames {
                    if let (Some(jid), Some(name)) = (&entry.id, &entry.pushname) {
                        store.set_push_name(jid, name)?;
                    }
                }
                Ok(())
            });
            context.check("contact names", named);
        }
        Err(error) => log::warn!("history sync names were unreadable: {error}"),
    }
    if let Some(progress) = history.progress() {
        context.emit(Update::HistoryProgress(progress));
    }
    context.emit(Update::ChatsChanged);
}

fn import_conversation(store: &Store, conversation: &wa::Conversation) -> whatsrust_store::Result<()> {
    let chat = conversation.id.as_str();
    store.ensure_chat(chat)?;
    if let Some(name) = conversation.name.as_deref().filter(|name| !name.is_empty()) {
        store.set_saved_name(chat, name)?;
    }
    if let (Some(lid), Some(pn)) = (&conversation.lid_jid, &conversation.pn_jid) {
        if names::is_pair(lid, pn) {
            store.set_alias(lid, pn)?;
        }
    }
    store.set_flags(
        chat,
        conversation.pinned.unwrap_or(0) > 0,
        conversation.mute_end_time.unwrap_or(0) > 0,
        conversation.archived.unwrap_or(false),
    )?;
    // History arrives newest first; reactions and edits need their target stored.
    for entry in conversation.messages.iter().rev() {
        let Some(info) = entry.message.as_option() else { continue };
        let (Some(key), Some(raw)) = (info.key.as_option(), info.message.as_option()) else {
            continue;
        };
        let Some(id) = key.id.clone() else { continue };
        let from_me = key.from_me.unwrap_or(false);
        let sender = info
            .participant
            .clone()
            .or_else(|| key.participant.clone())
            .unwrap_or_else(|| if from_me { "me".into() } else { chat.to_owned() });
        let named = info.verified_biz_name.as_ref().or(info.push_name.as_ref());
        if let Some(name) = named.filter(|name| !from_me && !name.is_empty()) {
            store.set_push_name_if_missing(&sender, name)?;
        }
        let envelope = Envelope {
            chat: chat.to_owned(),
            id,
            sender,
            from_me,
            timestamp: info.message_timestamp.unwrap_or_default() as i64,
        };
        if let Some(change) = change_from(&envelope, raw) {
            apply(store, &envelope, change, false)?;
        }
    }
    store.set_unread(chat, conversation.unread_count.unwrap_or_default())
}

/// Returns true when the user asked to unlink, and false when the UI is gone.
async fn run_commands(
    context: &Context,
    client: &Arc<Client>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> bool {
    while let Some(command) = commands.recv().await {
        if matches!(command, Command::Logout) {
            return true;
        }
        if let Command::CallSetup(setup) = command {
            context.calls.configure(setup);
            continue;
        }
        if let Err(error) = run_command(context, client, command).await {
            log::warn!("command failed: {error}");
            context.emit(Update::Failed(error.to_string()));
        }
    }
    false
}

async fn send_text(
    context: &Context,
    client: &Client,
    chat: &str,
    jid: &Jid,
    id: MessageId,
    text: String,
) -> Result<(), AnyError> {
    let request = SendRequest::new(jid, wa::Message::text(text))
        .with_options(SendOptions::default().with_message_id(id.clone()));
    let sent = client.send(request).await.map(drop).map_err(AnyError::from);
    settle(context, chat, id.as_ref(), sent)
}

/// Records the result of a send and passes any error on.
fn settle(
    context: &Context,
    chat: &str,
    id: &str,
    sent: Result<(), AnyError>,
) -> Result<(), AnyError> {
    {
        let store = context.store();
        match &sent {
            Ok(()) => store.advance_delivery(chat, id, Delivery::Sent)?,
            Err(_) => store.mark_failed(chat, id)?,
        };
    }
    context.emit(Update::ChatChanged { chat: chat.to_owned() });
    sent
}

async fn send_file(
    context: &Context,
    client: &Client,
    chat: String,
    file: media::Outgoing,
) -> Result<(), AnyError> {
    let jid: Jid = chat.parse()?;
    let id = client.generate_message_id();
    let now = whatsapp_rust::time::now_utc().as_secs();
    let label = if file.kind == Kind::Document { &file.file_name } else { &file.caption };
    let mut pending = Message::text(&chat, id.as_ref(), &own_id(client), true, now, label);
    pending.kind = file.kind;
    pending.duration_secs = file.seconds;
    pending.thumbnail = file.thumbnail.clone();
    context.store().insert_message(&pending, false)?;
    context.emit(Update::ChatChanged { chat: chat.clone() });

    let sent = async {
        let message = media::upload(client, file).await?;
        context.store().set_media_ref(&chat, id.as_ref(), &convert::encode(&message))?;
        let request = SendRequest::new(&jid, message)
            .with_options(SendOptions::default().with_message_id(id.clone()));
        client.send(request).await?;
        Ok(())
    }
    .await;
    settle(context, &chat, id.as_ref(), sent)
}

async fn fetch(context: &Context, client: &Client, chat: &str, id: &str) -> Result<(), AnyError> {
    let message = context.store().message(chat, id)?.ok_or("the message is gone")?;
    let kind = message.kind;
    let path = file_of(context, client, message).await?;
    context.emit(Update::AttachmentReady { kind, path });
    Ok(())
}

/// The sticker's picture, and its sound if it has one.
async fn fetch_sticker(
    context: &Context,
    client: &Client,
    chat: &str,
    id: &str,
) -> Result<(PathBuf, Option<PathBuf>), AnyError> {
    let message = context.store().message(chat, id)?.ok_or("the message is gone")?;
    let media_ref = message.media_ref.clone();
    let picture = file_of(context, client, message).await?;
    let known = ["ogg", "mp3", "m4a", "wav"].map(|it| picture.with_extension(it));
    if let Some(sound) = known.into_iter().find(|path| path.is_file()) {
        return Ok((picture, Some(sound)));
    }
    let sound = match media_ref {
        Some(media_ref) => media::sticker_sound(client, &media_ref).await,
        None => Ok(None),
    };
    let sound = match sound {
        Ok(Some((bytes, extension))) => {
            let path = picture.with_extension(extension);
            std::fs::write(&path, bytes)?;
            Some(path)
        }
        Ok(None) => None,
        // The picture is still worth showing.
        Err(error) => {
            log::warn!("sticker sound: {error}");
            None
        }
    };
    Ok((picture, sound))
}

/// Where the attachment is on disk, downloading it first if needed.
async fn file_of(
    context: &Context,
    client: &Client,
    message: Message,
) -> Result<PathBuf, AnyError> {
    let (chat, id, kind) = (&message.chat, &message.id, message.kind);
    if let Some(path) = message.media_path.map(PathBuf::from).filter(|path| path.is_file()) {
        return Ok(path);
    }
    let media_ref = message.media_ref.ok_or("it was never uploaded")?;
    let bytes = media::download(client, &media_ref).await?;
    let path = context.cache.join(media::cache_name(id, kind, &message.text));
    std::fs::write(&path, bytes)?;
    context.store().set_media_path(chat, id, Some(&path.to_string_lossy()))?;
    media::trim_cache(&context.cache, media::CACHE_LIMIT)?;
    Ok(path)
}

fn own_id(client: &Client) -> String {
    client.pn().map_or_else(|| "me".into(), |jid| jid.to_non_ad_string())
}

async fn run_command(
    context: &Context,
    client: &Arc<Client>,
    command: Command,
) -> Result<(), AnyError> {
    match command {
        Command::SendText { chat, text } => {
            let jid: Jid = chat.parse()?;
            let id = client.generate_message_id();
            let now = whatsapp_rust::time::now_utc().as_secs();
            let pending =
                Message::text(&chat, id.as_ref(), &own_id(client), true, now, &text);
            context.store().insert_message(&pending, false)?;
            context.emit(Update::ChatChanged { chat: chat.clone() });

            send_text(context, client, &chat, &jid, id, text).await?;
        }
        Command::Retry { chat, id } => {
            let failed = context.store().message(&chat, &id)?;
            let Some(message) = failed.filter(|m| m.delivery == Delivery::Failed) else {
                return Ok(());
            };
            if message.kind != Kind::Text {
                return Err("Attach the file again to resend it.".into());
            }
            // The same ID lets the server drop a duplicate if the first try got through.
            let jid: Jid = chat.parse()?;
            send_text(context, client, &chat, &jid, MessageId::new(&id)?, message.text).await?;
        }
        Command::Dial { chat, video } => {
            let (context, client) = (context.clone(), client.clone());
            tokio::spawn(async move {
                if let Err(error) = context.calls.dial(&context, &client, chat, video).await {
                    context.emit(Update::Failed(format!("Could not call: {error}")));
                }
            });
        }
        Command::Answer { video } => {
            let (context, client) = (context.clone(), client.clone());
            tokio::spawn(async move {
                if let Err(error) = context.calls.answer(&context, &client, video).await {
                    context.emit(Update::Failed(format!("Could not answer: {error}")));
                }
            });
        }
        Command::HangUp => context.calls.hang_up(context, client).await?,
        Command::Mute(muted) => context.calls.mute(muted).await?,
        Command::Camera(on) => {
            let context = context.clone();
            tokio::spawn(async move {
                if let Err(error) = context.calls.camera(&context, on).await {
                    context.emit(Update::Failed(format!("Could not change the camera: {error}")));
                }
            });
        }
        Command::Record(path) => context.calls.record(context, path)?,
        Command::SendFile { chat, file } => {
            let (context, client) = (context.clone(), client.clone());
            // Uploads take a while; keep handling other commands meanwhile.
            tokio::spawn(async move {
                if let Err(error) = send_file(&context, &client, chat, file).await {
                    context.emit(Update::Failed(error.to_string()));
                }
            });
        }
        Command::Fetch { chat, id } => {
            let (context, client) = (context.clone(), client.clone());
            tokio::spawn(async move {
                if let Err(error) = fetch(&context, &client, &chat, &id).await {
                    context.emit(Update::Failed(format!("Could not open the attachment: {error}")));
                }
            });
        }
        Command::Sticker { chat, id } => {
            let (context, client) = (context.clone(), client.clone());
            tokio::spawn(async move {
                // A chat can hold dozens of stickers; a few at a time is enough.
                let _turn = context.sticker_turns.acquire().await;
                let (picture, sound) = match fetch_sticker(&context, &client, &chat, &id).await {
                    Ok((picture, sound)) => (Some(picture), sound),
                    Err(error) => {
                        log::info!("sticker: {error}");
                        (None, None)
                    }
                };
                context.emit(Update::Sticker { id, picture, sound });
            });
        }
        Command::React { chat, id, emoji } => {
            let Some(target) = context.store().message(&chat, &id)? else { return Ok(()) };
            let chat_jid: Jid = chat.parse()?;
            let sender: Option<Jid> = target.sender.parse().ok();
            let reference =
                MessageRef::new(&chat_jid, MessageId::new(&id)?, sender.as_ref(), target.from_me)?;
            client.send_reaction(&reference, &emoji).await?;
            context.store().react(&chat, &id, &own_id(client), &emoji)?;
            context.emit(Update::ChatChanged { chat });
        }
        Command::Revoke { chat, id } => {
            let chat_jid: Jid = chat.parse()?;
            let own: Option<Jid> = client.pn();
            let reference = MessageRef::new(&chat_jid, MessageId::new(&id)?, own.as_ref(), true)?;
            client.revoke_message(&reference).await?;
            context.store().revoke(&chat, &id)?;
            context.emit(Update::ChatChanged { chat });
        }
        Command::OpenChat { chat, unread } => {
            let jid: Jid = chat.parse()?;
            context.store().mark_read(&chat)?;
            context.emit(Update::ChatsChanged);
            if !jid.is_group() && !jid.is_status_broadcast() {
                client.presence().subscribe(jid.clone()).await?;
            }
            for message in unread {
                let sender: Jid = message.sender.parse()?;
                // Outside groups, answer the ID the message came from: the chat
                // may be kept under the person's other one.
                let (chat, sender) =
                    if jid.is_group() { (&jid, Some(&sender)) } else { (&sender, None) };
                client.mark_as_read(chat, sender, &[&message.id]).await?;
            }
        }
        Command::SetActivity { chat, activity } => {
            let jid: Jid = chat.parse()?;
            let state = match activity {
                Activity::Typing => ChatActivity::Typing,
                Activity::Recording => ChatActivity::RecordingAudio,
                Activity::Idle => ChatActivity::Idle,
            };
            client.chatstate().send(&jid, state).await?;
        }
        Command::SetOnline(true) => client.presence().set_available().await?,
        Command::SetOnline(false) => client.presence().set_unavailable().await?,
        Command::Pictures(people) => {
            for jid in people {
                context.want_picture(jid, false);
            }
        }
        // `run_commands` deals with these itself.
        Command::CallSetup(_) | Command::Logout => {}
    }
    Ok(())
}
