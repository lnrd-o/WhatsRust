#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod background;
mod calls;
mod demo;
mod notifications;
mod settings;
mod sounds;
mod stickers;
mod themes;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use whatsrust_engine::media::Outgoing;
use whatsrust_engine::{
    Activity, Command, Screen, SharedStore, UnreadMessage, Update,
};
use whatsrust_store::{Cursor, Kind, Message, Store};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use tokio::sync::mpsc::UnboundedSender;

slint::include_modules!();

const PAGE_SIZE: u32 = 60;
/// Most recent chats whose profile pictures are looked up.
const PICTURES_AHEAD: usize = 200;

struct Folders {
    data: PathBuf,
    media: PathBuf,
    pictures: PathBuf,
}

struct App {
    window: slint::Weak<MainWindow>,
    store: SharedStore,
    /// Absent in demo mode.
    commands: Option<UnboundedSender<Command>>,
    /// Absent in demo mode.
    folders: Option<Folders>,
    preferences: Preferences,
    /// Whether an account is linked and was connected.
    linked: bool,
    /// This account's ID, once connected.
    me: Option<String>,
    /// Loaded profile pictures; `None` means there is none to show.
    pictures: RefCell<HashMap<String, Option<Image>>>,
    pictures_requested: RefCell<HashSet<String>>,
    /// Unsent text of the chats that are not open.
    drafts: HashMap<String, String>,
    open_chat: Option<String>,
    /// Whose picture and name the header shows: the chat, or a status author.
    shown_person: Option<String>,
    loaded: Vec<Message>,
    reached_start: bool,
    query: String,
    online: HashSet<String>,
    last_seen: HashMap<String, i64>,
    activity: HashMap<String, Activity>,
    typing_sent: bool,
    /// Open microphone while a voice note is being recorded.
    microphone: Option<async_channel::Receiver<Vec<i16>>>,
    recorded: Rc<RefCell<Vec<i16>>>,
    playback: Option<whatsrust_audio::Playback>,
    /// Absent in demo mode.
    screen: Option<Arc<Screen>>,
    /// Name of the person on the call, for the recording's file name.
    caller: String,
    call_started: Option<std::time::Instant>,
    call_clock: slint::Timer,
    sounds: sounds::Sounds,
    stickers: RefCell<stickers::Stickers>,
    /// Both absent in demo mode.
    tray: Option<slint::Weak<Tray>>,
    notifier: Option<notifications::Notifier>,
    /// Whether the user turned the last incoming call down.
    declined: Cell<bool>,
}

type Shared = Rc<RefCell<App>>;

impl App {
    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn command(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn report(&self, action: &str, error: impl std::fmt::Display) {
        log::error!("{action}: {error}");
        if let Some(window) = self.window.upgrade() {
            window.set_notice(format!("Could not {action}.").into());
        }
    }

    fn picture(&self, jid: &str) -> Option<Image> {
        if let Some(known) = self.pictures.borrow().get(jid) {
            return known.clone();
        }
        let path = whatsrust_engine::pictures::path(&self.folders.as_ref()?.pictures, jid);
        let picture = std::fs::read(path).ok().and_then(|bytes| {
            view::avatar(&bytes).map_err(|error| log::warn!("profile picture: {error}")).ok()
        });
        self.pictures.borrow_mut().insert(jid.to_owned(), picture.clone());
        picture
    }

    fn request_pictures<'a>(&self, people: impl Iterator<Item = &'a str>) {
        let mut requested = self.pictures_requested.borrow_mut();
        let new: Vec<String> = people
            .take(PICTURES_AHEAD)
            .filter(|jid| requested.insert((*jid).to_owned()))
            .map(Into::into)
            .collect();
        if !new.is_empty() {
            self.command(Command::Pictures(new));
        }
    }

    fn picture_changed(&self, jid: &str) {
        let Some(window) = self.window.upgrade() else { return };
        self.pictures.borrow_mut().remove(jid);
        let picture = self.picture(jid);
        for rows in [window.get_chats(), window.get_status_authors()] {
            for index in 0..rows.row_count() {
                let Some(mut row) = rows.row_data(index).filter(|row| row.jid == jid) else {
                    continue;
                };
                row.has_picture = picture.is_some();
                row.picture = picture.clone().unwrap_or_default();
                rows.set_row_data(index, row);
            }
        }
        if self.shown_person.as_deref() == Some(jid) {
            self.show_person(jid);
        }
        if self.me.as_deref() == Some(jid) {
            let mut me = window.get_me();
            me.has_picture = picture.is_some();
            me.picture = picture.unwrap_or_default();
            window.set_me(me);
        }
    }

    /// Fills the header and the details panel.
    fn show_person(&self, jid: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let (name, number) = {
            let store = self.store();
            let name = store.display_name(jid).unwrap_or_else(|_| jid.to_owned());
            (name, view::number(&store.number_id(jid).unwrap_or_else(|_| jid.to_owned())))
        };
        // Without a saved name the number is the title already.
        let detail = if number == name { String::new() } else { number };
        let picture = self.picture(jid);
        window.set_chat_name(name.as_str().into());
        window.set_chat_detail(detail.into());
        window.set_chat_initials(view::initials(&name).into());
        window.set_chat_tint(view::tint(jid));
        window.set_chat_has_picture(picture.is_some());
        window.set_chat_picture(picture.unwrap_or_default());
    }

    fn show_me(&mut self, jid: String, name: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let number = view::number(&jid);
        let name = if name.is_empty() { number.as_str() } else { name };
        let picture = self.picture(&jid);
        window.set_me(Me {
            name: name.into(),
            initials: view::initials(name).into(),
            number: number.as_str().into(),
            has_picture: picture.is_some(),
            picture: picture.unwrap_or_default(),
        });
        self.request_pictures(std::iter::once(jid.as_str()));
        self.me = Some(jid);
    }

    fn preferences_changed(&mut self) {
        let Some(window) = self.window.upgrade() else { return };
        let new = window.get_preferences();
        if !new.share_typing {
            self.stop_typing();
        }
        let online_changed = new.show_online != self.preferences.show_online;
        settings::show(&window, &new);
        if new.noise != self.preferences.noise {
            self.configure_calls(new.noise);
        }
        let saved = settings::save(&mut self.store(), &new);
        self.preferences = new;
        self.show_tray();
        if online_changed {
            self.send_online();
        }
        if let Err(error) = saved {
            self.report("save your settings", error);
        }
    }

    fn show_storage(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let used = match &self.folders {
            Some(folders) => whatsrust_engine::media::cache_size(&folders.media),
            None => Ok(0),
        };
        match used {
            Ok(bytes) => {
                window.set_storage_used(format!("{:.1} MB", bytes as f64 / 1_048_576.0).into());
            }
            Err(error) => self.report("measure the downloaded files", error),
        }
    }

    fn clear_storage(&mut self) {
        // Windows will not delete a file that is still playing.
        self.playback = None;
        if let Some(folders) = &self.folders {
            if let Err(error) = whatsrust_engine::media::trim_cache(&folders.media, 0) {
                self.report("delete every downloaded file", error);
            }
        }
        self.show_storage();
    }

    fn show_chats(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let chats = match self.store().chats() {
            Ok(chats) => chats,
            Err(error) => return self.report("load chats", error),
        };
        let matching: HashSet<String> = if self.query.is_empty() {
            HashSet::new()
        } else {
            let found = self.store().search(&self.query, 200).unwrap_or_default();
            found.into_iter().map(|message| message.chat).collect()
        };
        let query = self.query.to_lowercase();
        let filter = window.get_filter();
        let waiting = chats.iter().filter(|chat| chat.unread > 0 && !chat.muted && !chat.archived);
        window.set_unread_chats(waiting.count() as i32);
        self.show_tray();
        self.request_pictures(chats.iter().map(|chat| chat.jid.as_str()));
        let rows: Vec<ChatRow> = chats
            .iter()
            .filter(|chat| match filter {
                // Keep the open chat listed, or it would vanish on being read.
                1 => chat.unread > 0 || self.open_chat.as_deref() == Some(&chat.jid),
                2 => chat.jid.ends_with("@g.us"),
                _ => true,
            })
            .filter(|chat| if query.is_empty() { !chat.archived } else {
                chat.name.to_lowercase().contains(&query) || matching.contains(&chat.jid)
            })
            .map(|chat| {
                view::chat_row(
                    chat,
                    self.picture(&chat.jid),
                    self.activity.get(&chat.jid).copied().unwrap_or(Activity::Idle),
                    self.online.contains(&chat.jid),
                    self.open_chat.as_deref() == Some(&chat.jid),
                )
            })
            .collect();
        window.set_chats(ModelRc::new(VecModel::from(rows)));
    }

    fn show_status(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let since = jiff::Timestamp::now().as_second() - 24 * 60 * 60;
        let store = self.store();
        let posts = match store.statuses(since) {
            Ok(posts) => posts,
            Err(error) => {
                drop(store);
                return self.report("load status updates", error);
            }
        };
        let mut rows: Vec<ChatRow> = Vec::new();
        for post in &posts {
            let name = store.display_name(&post.sender).unwrap_or_else(|_| post.sender.clone());
            let row = view::status_row(post, &name, self.picture(&post.sender));
            match rows.last_mut() {
                Some(last) if last.jid == row.jid => *last = row,
                _ => rows.push(row),
            }
        }
        drop(store);
        self.request_pictures(posts.iter().map(|post| post.sender.as_str()));
        window.set_status_authors(ModelRc::new(VecModel::from(rows)));
    }

    fn show_messages(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let store = self.store();
        let mut previous = None;
        let mut rows = Vec::with_capacity(self.loaded.len());
        for message in &self.loaded {
            let sender = if message.chat.ends_with("@g.us") && !message.from_me {
                store.display_name(&message.sender).unwrap_or_default()
            } else {
                String::new()
            };
            let reactions = store.reactions(&message.chat, &message.id).unwrap_or_default();
            let mut row = view::message_row(message, previous, &sender, &reactions);
            self.stickers.borrow().dress(&mut row);
            rows.push(row);
            previous = Some(message);
        }
        drop(store);
        window.set_messages(ModelRc::new(VecModel::from(rows)));
        self.request_stickers();
    }

    fn show_presence(&self) {
        let (Some(window), Some(chat)) = (self.window.upgrade(), &self.open_chat) else { return };
        window.set_chat_presence(
            view::presence_text(
                self.activity.get(chat).copied().unwrap_or(Activity::Idle),
                self.online.contains(chat),
                self.last_seen.get(chat).copied(),
            )
            .into(),
        );
    }

    fn open(&mut self, chat: String) {
        let Some(window) = self.window.upgrade() else { return };
        if self.open_chat.as_ref() != Some(&chat) {
            // A recording must never end up in a different chat.
            self.stop_recording();
            self.stop_typing();
            self.swap_draft(&chat);
            self.stickers.borrow_mut().clear();
        }
        let (page, unread) = {
            let store = self.store();
            let unread = store
                .chats()
                .ok()
                .and_then(|chats| chats.into_iter().find(|entry| entry.jid == chat))
                .map_or(0, |entry| entry.unread);
            let page = store.page(&chat, None, PAGE_SIZE);
            if let Err(error) = store.mark_read(&chat) {
                log::error!("mark read: {error}");
            }
            (page, unread)
        };
        self.loaded = match page {
            Ok(page) => page,
            Err(error) => return self.report("open this chat", error),
        };
        self.reached_start = self.loaded.len() < PAGE_SIZE as usize;
        let unread = if self.preferences.send_receipts { unread } else { 0 };
        let unread = self
            .loaded
            .iter()
            .rev()
            .filter(|message| !message.from_me)
            .take(unread as usize)
            .map(|message| UnreadMessage {
                id: message.id.clone(),
                sender: message.sender.clone(),
            })
            .collect();
        self.show_person(&chat);
        self.shown_person = Some(chat.clone());
        window.set_chat_open(true);
        window.set_viewing_status(false);
        window.set_can_call(self.commands.is_some() && !chat.ends_with("@g.us"));
        self.command(Command::OpenChat { chat: chat.clone(), unread });
        self.open_chat = Some(chat);
        self.show_messages();
        self.show_presence();
        self.show_chats();
        self.show_latest();
    }

    /// Puts the open chat's unsent text aside and brings back the next chat's.
    fn swap_draft(&mut self, next: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let text = String::from(window.get_draft());
        if let Some(chat) = self.open_chat.clone().filter(|_| !text.is_empty()) {
            self.drafts.insert(chat, text);
        }
        window.set_draft(self.drafts.remove(next).unwrap_or_default().into());
    }

    /// Shows one person's posts from the last day, oldest first.
    fn open_status(&mut self, author: &str) {
        let Some(window) = self.window.upgrade() else { return };
        self.stop_recording();
        self.stop_typing();
        let since = jiff::Timestamp::now().as_second() - 24 * 60 * 60;
        let posts = self.store().statuses(since);
        let posts = match posts {
            Ok(posts) => posts,
            Err(error) => return self.report("load status updates", error),
        };
        self.swap_draft("status@broadcast");
        self.loaded = posts.into_iter().filter(|post| post.sender == author).collect();
        self.reached_start = true;
        self.open_chat = Some("status@broadcast".into());
        self.show_person(author);
        self.shown_person = Some(author.to_owned());
        window.set_chat_presence("Status".into());
        window.set_viewing_status(true);
        window.set_can_call(false);
        window.set_chat_open(true);
        self.show_messages();
        self.show_chats();
    }

    fn load_older(&mut self) {
        let (Some(chat), Some(first)) = (&self.open_chat, self.loaded.first()) else { return };
        if self.reached_start {
            return;
        }
        let page = self.store().page(chat, Some(&Cursor::from(first)), PAGE_SIZE);
        match page {
            Ok(older) => {
                self.reached_start = older.len() < PAGE_SIZE as usize;
                if !older.is_empty() {
                    self.loaded.splice(0..0, older);
                    self.show_messages();
                }
            }
            Err(error) => self.report("load older messages", error),
        }
    }

    /// Reloads as many messages as are on screen, so edits and receipts show up.
    fn refresh_open(&mut self) {
        let Some(chat) = self.open_chat.as_ref().filter(|chat| *chat != "status@broadcast") else {
            return;
        };
        let count = (self.loaded.len() as u32 + 1).max(PAGE_SIZE);
        let page = self.store().page(chat, None, count);
        match page {
            Ok(page) => {
                self.loaded = page;
                self.show_messages();
            }
            Err(error) => self.report("refresh this chat", error),
        }
    }

    fn send(&mut self, text: String) {
        let Some(chat) = self.open_chat.clone() else { return };
        self.stop_typing();
        if let Some(window) = self.window.upgrade() {
            window.set_draft("".into());
        }
        if self.commands.is_some() {
            self.command(Command::SendText { chat, text });
            return;
        }
        let now = jiff::Timestamp::now();
        let id = format!("demo-sent-{}", now.as_nanosecond());
        let message = Message::text(&chat, &id, "me", true, now.as_second(), &text);
        let saved = self.store().insert_message(&message, false);
        if let Err(error) = saved {
            self.report("save the message", error);
        }
        self.refresh_open();
        self.show_chats();
        self.show_latest();
    }

    fn show_latest(&self) {
        let Some(window) = self.window.upgrade() else { return };
        window.invoke_show_latest();
        // Row heights are estimates until the first layout, so settle afterwards.
        let weak = self.window.clone();
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            if let Some(window) = weak.upgrade() {
                window.invoke_show_latest();
            }
        });
    }

    fn draft_changed(&mut self, text: &str) {
        let typing = !text.is_empty();
        if typing == self.typing_sent {
            return;
        }
        if typing && !self.preferences.share_typing {
            return;
        }
        if let Some(chat) = self.open_chat.clone() {
            let activity = if typing { Activity::Typing } else { Activity::Idle };
            self.command(Command::SetActivity { chat, activity });
            self.typing_sent = typing;
        }
    }

    fn start_recording(&mut self) {
        let Some(chat) = self.open_chat.clone() else { return };
        let microphone = match whatsrust_audio::capture() {
            Ok(microphone) => microphone,
            Err(error) => return self.report("use the microphone", error),
        };
        self.playback = None;
        self.recorded = Rc::default();
        let (source, recorded) = (microphone.clone(), self.recorded.clone());
        let collecting = slint::spawn_local(async move {
            while let Ok(block) = source.recv().await {
                recorded.borrow_mut().extend(block);
            }
        });
        if let Err(error) = collecting {
            return self.report("record", error);
        }
        self.microphone = Some(microphone);
        if self.preferences.share_typing {
            self.command(Command::SetActivity { chat, activity: Activity::Recording });
        }
        self.show_recording(true);
    }

    /// Closes the microphone and returns what was recorded.
    fn stop_recording(&mut self) -> Vec<i16> {
        let Some(microphone) = self.microphone.take() else { return Vec::new() };
        let mut samples = self.recorded.take();
        while let Ok(block) = microphone.try_recv() {
            samples.extend(block);
        }
        microphone.close();
        if let Some(chat) = self.open_chat.clone().filter(|_| self.preferences.share_typing) {
            self.command(Command::SetActivity { chat, activity: Activity::Idle });
        }
        self.show_recording(false);
        samples
    }

    fn send_recording(&mut self) {
        let samples = self.stop_recording();
        let Some(chat) = self.open_chat.clone() else { return };
        match whatsrust_audio::encode(&samples) {
            Ok(note) => self.send_file(chat, Outgoing {
                kind: Kind::Voice,
                bytes: note.ogg,
                file_name: String::new(),
                caption: String::new(),
                thumbnail: None,
                seconds: note.seconds,
                waveform: note.waveform,
            }),
            Err(error) => self.report("save the voice note", error),
        }
    }

    fn show_recording(&self, recording: bool) {
        if let Some(window) = self.window.upgrade() {
            window.set_recording(recording);
        }
    }

    fn send_file(&self, chat: String, file: Outgoing) {
        if self.commands.is_none() {
            return self.notice("Demo mode cannot send files.");
        }
        self.command(Command::SendFile { chat, file });
    }

    fn notice(&self, text: &str) {
        if let Some(window) = self.window.upgrade() {
            window.set_notice(text.into());
        }
    }

    fn open_attachment(&mut self, id: String) {
        // Pressing a voice note again while it plays stops it.
        if self.playback.take().is_some_and(|playback| !playback.is_finished()) {
            return;
        }
        let Some(chat) = self.open_chat.clone() else { return };
        if self.loaded.iter().any(|message| message.id == id && message.kind == Kind::Sticker) {
            return self.press_sticker(&chat, &id);
        }
        if self.commands.is_none() {
            return self.notice("Demo messages have no attachments to open.");
        }
        self.command(Command::Fetch { chat, id });
    }

    fn attachment_ready(&mut self, kind: Kind, path: &Path) {
        match kind {
            Kind::Voice => match play_note(path) {
                Ok(playback) => self.playback = Some(playback),
                Err(error) => self.report("play the voice note", error),
            },
            // Documents can be programs. Show them in their folder; never run them.
            Kind::Document => {
                if let Some(Err(error)) = path.parent().map(open::that) {
                    self.report("open the folder", error);
                }
            }
            _ => {
                if let Err(error) = open::that(path) {
                    self.report("open the attachment", error);
                }
            }
        }
    }

    fn close_chat(&mut self) {
        self.stop_recording();
        self.playback = None;
        self.typing_sent = false;
        self.open_chat = None;
        self.shown_person = None;
        self.loaded.clear();
        self.stickers.borrow_mut().clear();
        self.online.clear();
        self.activity.clear();
        if let Some(window) = self.window.upgrade() {
            window.set_draft("".into());
            window.set_chat_open(false);
        }
        self.show_messages();
    }

    fn stop_typing(&mut self) {
        self.draft_changed("");
    }

    fn handle(&mut self, update: Update) {
        let Some(window) = self.window.upgrade() else { return };
        match update {
            Update::LinkCode { code, .. } => match view::qr_image(&code) {
                Ok(image) => {
                    window.set_link_code(image);
                    window.set_has_link_code(true);
                    window.set_page(Page::Linking);
                }
                Err(error) => self.report("show the link code", error),
            },
            Update::Connected => {
                window.set_connection("Connected".into());
                window.set_has_link_code(false);
                window.set_linking_note("".into());
                self.linked = true;
                self.send_online();
                self.pictures_requested.borrow_mut().clear();
                if window.get_page() == Page::Linking {
                    window.set_page(Page::Chats);
                }
                self.show_chats();
                self.show_status();
                self.stickers.borrow_mut().forget_failures();
                self.request_stickers();
            }
            Update::Disconnected => {
                window.set_connection("Reconnecting…".into());
                self.online.clear();
                self.activity.clear();
                self.show_presence();
            }
            Update::LoggedOut => {
                self.linked = false;
                self.close_chat();
                window.set_connection("Unlinked".into());
                window.set_has_link_code(false);
                window.set_linking_note(
                    "This device was unlinked. Scan the new code to link it again.".into(),
                );
                window.set_page(Page::Linking);
            }
            Update::LinkCodesExpired => window.set_has_link_code(false),
            Update::AccountChanged => {
                self.close_chat();
                self.drafts.clear();
                self.show_chats();
                self.show_status();
            }
            Update::Stopped(reason) => {
                window.set_connection("Stopped".into());
                window.set_linking_note(reason.as_str().into());
                window.set_notice(reason.into());
            }
            Update::ChatsChanged => self.show_chats(),
            Update::StatusChanged => self.show_status(),
            Update::HistoryProgress(percent) if percent < 100 => {
                window.set_connection(format!("Loading history {percent}%").into());
            }
            Update::HistoryProgress(_) => window.set_connection("Connected".into()),
            Update::ChatChanged { chat } => {
                if self.open_chat.as_ref() == Some(&chat) {
                    self.refresh_open();
                }
                self.show_chats();
            }
            Update::NewMessage { chat, id } => {
                let is_open = self.open_chat.as_ref() == Some(&chat);
                let on_screen = window.window().is_visible()
                    && !window.window().is_minimized()
                    && window.get_page() != Page::Settings;
                self.announce_message(&chat, &id, is_open && on_screen);
                if is_open && on_screen {
                    self.open(chat);
                } else {
                    if is_open {
                        self.refresh_open();
                    }
                    self.show_chats();
                }
            }
            Update::Activity { chat, activity, .. } => {
                self.activity.insert(chat, activity);
                self.show_presence();
                self.show_chats();
            }
            Update::Presence { contact, online, last_seen } => {
                if online {
                    self.online.insert(contact.clone());
                } else {
                    self.online.remove(&contact);
                    self.activity.remove(&contact);
                }
                if let Some(time) = last_seen {
                    self.last_seen.insert(contact, time);
                }
                self.show_presence();
                self.show_chats();
            }
            Update::PictureChanged { jid } => self.picture_changed(&jid),
            Update::Me { jid, name } => self.show_me(jid, &name),
            Update::Call { peer, phase, video } => self.show_call(&peer, phase, video),
            Update::Camera(on) => window.set_camera_on(on),
            Update::VideoAsked(asked) => window.set_video_asked(asked),
            Update::CallPictures => self.show_call_pictures(),
            Update::MicrophoneSilent(silent) => window.set_microphone_silent(silent),
            Update::Recording(on) => window.set_call_recording(on),
            Update::RecordingSaved(path) => {
                window.set_notice(format!("Recording saved: {}", path.display()).into());
                self.show_calls();
            }
            Update::CallsChanged => self.show_calls(),
            Update::Sticker { id, picture, sound } => self.sticker_arrived(id, picture, sound),
            Update::AttachmentReady { kind, path } => self.attachment_ready(kind, &path),
            Update::Failed(reason) => {
                // The linking page has no notice bar.
                if window.get_page() == Page::Linking {
                    window.set_linking_note(reason.as_str().into());
                }
                window.set_notice(reason.into());
            }
        }
    }
}

fn play_note(path: &Path) -> Result<whatsrust_audio::Playback, whatsrust_audio::Error> {
    // Stickers may bring other formats than voice notes do.
    let samples = match whatsrust_audio::decode(&std::fs::read(path)?) {
        Ok(samples) => samples,
        Err(_) => sounds::read(path)?,
    };
    let (sender, receiver) = async_channel::unbounded();
    for block in samples.chunks(whatsrust_audio::RATE as usize / 10) {
        sender.try_send(block.to_vec())?;
    }
    whatsrust_audio::play(receiver)
}

fn argument(name: &str) -> Option<String> {
    std::env::args().skip_while(|arg| arg != name).nth(1)
}

/// Demo mode only: picks what a snapshot shows.
fn arrange_demo(window: &MainWindow, app: &Shared) {
    let given = |name: &str| std::env::args().any(|arg| arg == name);
    window.set_show_info(given("--info"));
    let number = |name: &str| argument(name).and_then(|value| value.parse().ok()).unwrap_or(0);
    let chosen = Preferences {
        theme: argument("--theme").and_then(|id| themes::index(&id)).unwrap_or(0),
        accent: number("--accent"),
        backdrop: number("--backdrop"),
        ..Preferences::initial()
    };
    settings::show(window, &chosen);
    app.borrow_mut().preferences = chosen;
    window.set_section(match argument("--section").as_deref() {
        Some("appearance") => Section::Appearance,
        Some("sounds") => Section::Sounds,
        Some("privacy") => Section::Privacy,
        Some("storage") => Section::Storage,
        Some("about") => Section::About,
        _ => Section::Account,
    });
    app.borrow().show_storage();
    match argument("--page").as_deref() {
        Some("settings") => window.set_page(Page::Settings),
        Some("calls") => {
            window.set_page(Page::Calls);
            window.invoke_open_calls();
        }
        Some("call") => demo::show_call(window),
        Some("status") => {
            window.set_page(Page::Status);
            app.borrow_mut().open_status("demo-2@s.whatsapp.net");
        }
        Some("linking") => {
            if let Ok(code) = view::qr_image("This is only a demo code") {
                window.set_link_code(code);
                window.set_has_link_code(true);
            }
            window.set_page(Page::Linking);
        }
        _ => {}
    }
}

/// Demo mode only: opens the first chat, saves a picture of the window, and quits.
fn snapshot_soon(window: &MainWindow, app: &Shared, path: String) {
    let (weak, app) = (window.as_weak(), app.clone());
    slint::Timer::single_shot(Duration::from_millis(600), move || {
        let chat = argument("--open");
        app.borrow_mut().open(chat.unwrap_or_else(|| "demo-1@s.whatsapp.net".into()));
        if let Some(window) = weak.upgrade() {
            arrange_demo(&window, &app);
        }
        slint::Timer::single_shot(Duration::from_millis(600), move || {
            let Some(window) = weak.upgrade() else { return };
            let saved = window.window().take_snapshot().map_err(Box::<dyn Error>::from).and_then(
                |pixels| {
                    let (width, height) = (pixels.width(), pixels.height());
                    let format = image::ColorType::Rgba8;
                    Ok(image::save_buffer(&path, pixels.as_bytes(), width, height, format)?)
                },
            );
            if let Err(error) = saved {
                log::error!("snapshot: {error}");
            }
            let _ = slint::quit_event_loop();
        });
    });
}

fn connect_callbacks(window: &MainWindow, app: &Shared) {
    let a = app.clone();
    window.on_open_chat(move |jid| {
        let mut app = a.borrow_mut();
        app.forget_notification(&jid);
        app.open(jid.into());
    });
    let a = app.clone();
    window.on_send(move |text| a.borrow_mut().send(text.into()));
    let a = app.clone();
    window.on_draft_changed(move |text| a.borrow_mut().draft_changed(&text));
    let a = app.clone();
    window.on_load_older(move || a.borrow_mut().load_older());
    let a = app.clone();
    window.on_search(move |query| {
        let mut app = a.borrow_mut();
        app.query = query.trim().into();
        app.show_chats();
    });
    let a = app.clone();
    window.on_filter_changed(move || a.borrow().show_chats());
    let a = app.clone();
    window.on_open_settings(move || a.borrow().show_storage());
    let a = app.clone();
    window.on_preferences_changed(move || a.borrow_mut().preferences_changed());
    let a = app.clone();
    window.on_clear_storage(move || a.borrow_mut().clear_storage());
    let a = app.clone();
    window.on_unlink(move || a.borrow().command(Command::Logout));
    let a = app.clone();
    window.on_react(move |id, emoji| {
        let mut app = a.borrow_mut();
        let Some(chat) = app.open_chat.clone() else { return };
        if app.commands.is_some() {
            app.command(Command::React { chat, id: id.into(), emoji: emoji.into() });
        } else {
            let saved = app.store().react(&chat, &id, "me", &emoji);
            if let Err(error) = saved {
                app.report("save the reaction", error);
            }
            app.refresh_open();
        }
    });
    let a = app.clone();
    window.on_open_attachment(move |id| a.borrow_mut().open_attachment(id.into()));
    let a = app.clone();
    window.on_open_status(move |author| a.borrow_mut().open_status(&author));
    let a = app.clone();
    window.on_retry(move |id| {
        let app = a.borrow();
        if let Some(chat) = app.open_chat.clone() {
            app.command(Command::Retry { chat, id: id.into() });
        }
    });
    let a = app.clone();
    window.on_dial(move |video| {
        let app = a.borrow();
        if let Some(chat) = app.open_chat.clone() {
            app.command(Command::Dial { chat, video });
        }
    });
    let a = app.clone();
    window.on_answer(move |video| a.borrow().command(Command::Answer { video }));
    calls::connect(window, app);
    sounds::connect(window, app);
    stickers::connect(app);
    let a = app.clone();
    window.on_hang_up(move || {
        let app = a.borrow();
        app.declined.set(true);
        app.command(Command::HangUp);
    });
    let a = app.clone();
    window.on_mute(move |muted| a.borrow().command(Command::Mute(muted)));
    let a = app.clone();
    window.on_toggle_recording(move || {
        let mut app = a.borrow_mut();
        if app.microphone.is_some() { app.send_recording() } else { app.start_recording() }
    });
    let a = app.clone();
    window.on_cancel_recording(move || drop(a.borrow_mut().stop_recording()));
    let a = app.clone();
    window.on_attach(move || {
        // Remember the chat now: the user may switch while the dialog is open.
        let Some(chat) = a.borrow().open_chat.clone() else { return };
        let app = a.clone();
        let picking = slint::spawn_local(async move {
            let Some(picked) = rfd::AsyncFileDialog::new().pick_file().await else { return };
            let app = app.borrow();
            match whatsrust_engine::media::read_file(picked.path(), String::new()) {
                Ok(file) => app.send_file(chat, file),
                Err(error) => app.report("attach the file", error),
            }
        });
        if let Err(error) = picking {
            a.borrow().report("open the file picker", error);
        }
    });
    let weak = window.as_weak();
    window.on_dismiss_notice(move || {
        if let Some(window) = weak.upgrade() {
            window.set_notice("".into());
        }
    });
}

/// The app was first called Ferrite; its data moves over so nobody has to link again.
fn data_folder(local: &Path) -> std::io::Result<PathBuf> {
    let (folder, old) = (local.join("WhatsRust"), local.join("Ferrite"));
    if !folder.exists() && old.join("session.db").is_file() {
        std::fs::rename(&old, &folder)?;
    }
    Ok(folder)
}

fn main() -> Result<(), Box<dyn Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let demo_mode = std::env::args().any(|arg| arg == "--demo");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    // The GPU renderer loads the graphics driver, which used over 100 MB in our
    // measurements. SLINT_BACKEND still overrides this.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new().renderer_name("software".into()).select()?;
    }
    let window = MainWindow::new()?;
    let (store, commands, updates, folders, screen) = if demo_mode {
        let mut store = Store::in_memory()?;
        demo::fill(&mut store, jiff::Timestamp::now().as_second())?;
        (Arc::new(Mutex::new(store)), None, None, None, None)
    } else {
        let data = match argument("--data") {
            Some(folder) => PathBuf::from(folder),
            None => data_folder(&dirs::data_local_dir().ok_or("no local data folder")?)?,
        };
        match background::only_one(&data)? {
            Some(this) => this.listen(&window),
            None => return Ok(()),
        }
        let engine = runtime
            .block_on(whatsrust_engine::start(&data))
            .map_err(|error| error.to_string())?;
        let folders = Folders { data, media: engine.media, pictures: engine.pictures };
        (engine.store, Some(engine.commands), Some(engine.updates), Some(folders), Some(engine.screen))
    };
    let preferences = {
        let store = store.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        settings::load(&store)?
    };
    window.set_themes(themes::cards());
    settings::show(&window, &preferences);
    window.set_version(env!("CARGO_PKG_VERSION").into());
    window.set_data_folder(folders.as_ref().map_or_else(
        || "Demo mode keeps nothing on disk.".into(),
        |folders| folders.data.display().to_string().into(),
    ));

    let app: Shared = Rc::new(RefCell::new(App {
        window: window.as_weak(),
        store,
        commands,
        folders,
        preferences,
        linked: false,
        me: None,
        pictures: RefCell::default(),
        pictures_requested: RefCell::default(),
        drafts: HashMap::new(),
        shown_person: None,
        open_chat: None,
        loaded: Vec::new(),
        reached_start: false,
        query: String::new(),
        online: HashSet::new(),
        last_seen: HashMap::new(),
        activity: HashMap::new(),
        typing_sent: false,
        microphone: None,
        recorded: Rc::default(),
        playback: None,
        screen,
        caller: String::new(),
        call_started: None,
        call_clock: slint::Timer::default(),
        sounds: sounds::Sounds::default(),
        stickers: RefCell::default(),
        tray: None,
        notifier: None,
        declined: Cell::default(),
    }));
    connect_callbacks(&window, &app);
    window.set_recordings_folder(calls::recordings_folder().display().to_string().into());
    {
        let app = app.borrow();
        app.configure_calls(app.preferences.noise);
        app.show_calls();
    }

    if let Some(mut updates) = updates {
        let app = app.clone();
        slint::spawn_local(async move {
            while let Some(update) = updates.recv().await {
                app.borrow_mut().handle(update);
            }
        })?;
    } else {
        window.set_connection("Demo".into());
        for (jid, picture) in demo::pictures() {
            app.borrow().pictures.borrow_mut().insert(jid.into(), Some(picture));
        }
        app.borrow_mut().show_me("me".into(), "Demo account");
        window.set_page(Page::Chats);
        app.borrow().show_chats();
        app.borrow().show_status();
        if let Some(path) = argument("--snapshot") {
            snapshot_soon(&window, &app, path);
        } else if let Some(chat) = argument("--open") {
            app.borrow_mut().open(chat);
        }
    }
    let tray = if demo_mode { None } else { Some(Tray::new()?) };
    if let Some(tray) = &tray {
        app.borrow_mut().tray = Some(tray.as_weak());
        background::connect(&window, tray, &app);
        let data = app.borrow().folders.as_ref().map(|folders| folders.data.clone());
        match notifications::Notifier::new(&data.unwrap_or_default()) {
            Ok((notifier, pressed)) => {
                app.borrow_mut().notifier = Some(notifier);
                notifications::connect(&app, pressed);
            }
            Err(error) => log::warn!("notifications: {error}"),
        }
    }

    window.show()?;
    slint::run_event_loop()?;
    let _ = window.hide();
    drop(tray);
    app.borrow_mut().notifier = None;
    // Quitting ends the call. Give a recording time to complete its file.
    app.borrow().command(Command::HangUp);
    std::thread::sleep(Duration::from_millis(if app.borrow().call_started.is_some() { 300 } else { 0 }));
    if !whatsrust_engine::finish_recordings(Duration::from_secs(10)) {
        log::error!("a recording could not be completed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_data_moves_once_and_never_overwrites() {
        let local = std::env::temp_dir().join(format!("whatsrust-move-{}", std::process::id()));
        let old = local.join("Ferrite");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("session.db"), "first").unwrap();
        let folder = data_folder(&local).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("session.db")).unwrap(), "first");
        assert!(!old.exists());

        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("session.db"), "second").unwrap();
        data_folder(&local).unwrap();
        assert_eq!(std::fs::read_to_string(folder.join("session.db")).unwrap(), "first");
        std::fs::remove_dir_all(&local).unwrap();
    }
}
