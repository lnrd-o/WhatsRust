//! Windows notifications for messages and calls.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use whatsrust_engine::{CallPhase, Command};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::core::{HSTRING, IInspectable, Interface, Result};

use crate::{App, Page, Shared, background, view};

const APP_ID: &str = "WhatsRust.Desktop";
const MESSAGES: &str = "messages";
const CALLS: &str = "calls";
/// Longest part of a message that is shown.
const TEXT: usize = 200;

/// What the user pressed.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    OpenApp,
    OpenChat(String),
    Answer,
    Decline,
}

struct Toast<'a> {
    title: &'a str,
    text: &'a str,
    picture: Option<&'a Path>,
    /// Stays until answered, with buttons.
    ringing: bool,
}

pub struct Notifier {
    notifier: ToastNotifier,
    actions: async_channel::Sender<Action>,
    /// A notification has to stay alive for its buttons to work.
    shown: HashMap<(String, &'static str), ToastNotification>,
}

impl Notifier {
    /// `data` is where the icon for Windows is kept.
    pub fn new(data: &Path) -> std::result::Result<
        (Self, async_channel::Receiver<Action>),
        Box<dyn std::error::Error>,
    > {
        let icon = data.join("notification.png");
        std::fs::write(&icon, include_bytes!("../ui/icon.png"))?;
        // Windows shows notifications only from programs it has a name for.
        set_value("DisplayName", "WhatsRust")?;
        set_value("IconUri", &icon.to_string_lossy())?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?;
        let (actions, pressed) = async_channel::unbounded();
        Ok((Self { notifier, actions, shown: HashMap::new() }, pressed))
    }

    fn show(&mut self, about: &str, group: &'static str, toast: &Toast, body: Action) -> Result<()> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(xml(toast)))?;
        let notification = ToastNotification::CreateToastNotification(&document)?;
        let tag = tag(about);
        // One notification per chat: a newer one takes the place of the last.
        notification.SetTag(&HSTRING::from(&tag))?;
        notification.SetGroup(&HSTRING::from(group))?;
        let actions = self.actions.clone();
        notification.Activated(&TypedEventHandler::new(
            move |_, details: windows::core::Ref<IInspectable>| {
                let pressed = details
                    .as_ref()
                    .and_then(|details| details.cast::<ToastActivatedEventArgs>().ok())
                    .and_then(|details| details.Arguments().ok())
                    .unwrap_or_default();
                let action = match pressed.to_string().as_str() {
                    "answer" => Action::Answer,
                    "decline" => Action::Decline,
                    _ => body.clone(),
                };
                let _ = actions.try_send(action);
                Ok(())
            },
        ))?;
        self.notifier.Show(&notification)?;
        self.shown.insert((tag, group), notification);
        Ok(())
    }

    fn remove(&mut self, about: &str, group: &'static str) {
        let tag = tag(about);
        if self.shown.remove(&(tag.clone(), group)).is_none() {
            return;
        }
        let removed = ToastNotificationManager::History().and_then(|history| {
            history.RemoveGroupedTagWithId(
                &HSTRING::from(tag),
                &HSTRING::from(group),
                &HSTRING::from(APP_ID),
            )
        });
        if let Err(error) = removed {
            log::debug!("notification already gone: {error}");
        }
    }
}

/// Notifications cannot start the app again, so none may outlive it.
impl Drop for Notifier {
    fn drop(&mut self) {
        let cleared = ToastNotificationManager::History()
            .and_then(|history| history.ClearWithId(&HSTRING::from(APP_ID)));
        if let Err(error) = cleared {
            log::debug!("notifications: {error}");
        }
    }
}

fn set_value(name: &str, value: &str) -> Result<()> {
    let key = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{APP_ID}"));
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    // SAFETY: the pointer and size describe `wide`, which outlives the call.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &key,
            &HSTRING::from(name),
            REG_SZ.0,
            Some(wide.as_ptr().cast()),
            (wide.len() * 2) as u32,
        )
        .ok()
    }
}

/// Windows limits the length, and an ID may hold a phone number.
fn tag(about: &str) -> String {
    let mut hasher = DefaultHasher::new();
    about.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn escape(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => safe.push_str("&amp;"),
            '<' => safe.push_str("&lt;"),
            '>' => safe.push_str("&gt;"),
            '"' => safe.push_str("&quot;"),
            '\'' => safe.push_str("&apos;"),
            // XML has no way to write other control characters.
            c if c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}') => safe.push(' '),
            c => safe.push(c),
        }
    }
    safe
}

fn xml(toast: &Toast) -> String {
    let text: String = toast.text.chars().take(TEXT).collect();
    let picture = toast.picture.map_or_else(String::new, |path| {
        let path = path.to_string_lossy().replace('\\', "/");
        let path = path.replace('%', "%25").replace('#', "%23").replace(' ', "%20");
        format!(r#"<image placement="appLogoOverride" src="file:///{}"/>"#, escape(&path))
    });
    let (scenario, actions) = if toast.ringing {
        (
            r#" scenario="incomingCall""#,
            concat!(
                r#"<actions><action content="Answer" arguments="answer"/>"#,
                r#"<action content="Decline" arguments="decline"/></actions>"#,
            ),
        )
    } else {
        ("", "")
    };
    // The app plays its own sounds.
    format!(
        r#"<toast launch="open"{scenario}><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text>{picture}</binding></visual><audio silent="true"/>{actions}</toast>"#,
        escape(toast.title),
        escape(&text),
    )
}

pub fn connect(app: &Shared, pressed: async_channel::Receiver<Action>) {
    let a = app.clone();
    let listening = slint::spawn_local(async move {
        while let Ok(action) = pressed.recv().await {
            a.borrow_mut().pressed(action);
        }
    });
    if let Err(error) = listening {
        log::error!("notifications: {error}");
    }
}

impl App {
    fn pressed(&mut self, action: Action) {
        let Some(window) = self.window.upgrade() else { return };
        let ringing = window.get_call_phase() == "ringing";
        match action {
            Action::OpenApp => self.bring_forward(),
            Action::OpenChat(chat) => {
                self.bring_forward();
                window.set_page(Page::Chats);
                self.forget_notification(&chat);
                self.open(chat);
            }
            // The call may have ended just before the button was pressed.
            Action::Answer if ringing => {
                self.bring_forward();
                self.command(Command::Answer { video: false });
            }
            Action::Decline if ringing => {
                self.declined.set(true);
                self.command(Command::HangUp);
            }
            Action::Answer | Action::Decline => {}
        }
    }

    fn picture_file(&self, jid: &str) -> Option<std::path::PathBuf> {
        let path = whatsrust_engine::pictures::path(&self.folders.as_ref()?.pictures, jid);
        path.is_file().then_some(path)
    }

    /// Returns whether Windows took it.
    fn notify(&mut self, about: &str, group: &'static str, toast: &Toast, body: Action) -> bool {
        if !self.preferences.notify {
            return false;
        }
        let Some(notifier) = &mut self.notifier else { return false };
        match notifier.show(about, group, toast, body) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("notification: {error}");
                false
            }
        }
    }

    pub fn forget_notification(&mut self, chat: &str) {
        if let Some(notifier) = &mut self.notifier {
            notifier.remove(chat, MESSAGES);
        }
    }

    pub fn notify_message(&mut self, message: &whatsrust_store::Message) {
        let chat = &message.chat;
        let name = self.store().display_name(chat).unwrap_or_default();
        let text = if !self.preferences.notify_text {
            "New message".into()
        } else if chat.ends_with("@g.us") {
            let sender = self.store().display_name(&message.sender).unwrap_or_default();
            format!("{sender}: {}", view::preview(message))
        } else {
            view::preview(message)
        };
        let picture = self.picture_file(chat);
        let toast =
            Toast { title: &name, text: &text, picture: picture.as_deref(), ringing: false };
        self.notify(chat, MESSAGES, &toast, Action::OpenChat(chat.clone()));
    }

    pub fn notify_running(&mut self) {
        let text = "Messages and calls still reach you. Quit from the icon next to the clock.";
        let toast =
            Toast { title: "WhatsRust is still running", text, picture: None, ringing: false };
        self.notify("running", MESSAGES, &toast, Action::OpenApp);
    }

    /// `was` is the phase before, as the window names it.
    pub fn notify_call(&mut self, peer: &str, was: &str, phase: CallPhase, video: bool) {
        if let Some(notifier) = &mut self.notifier {
            notifier.remove(peer, CALLS);
        }
        let name = self.store().display_name(peer).unwrap_or_default();
        let picture = self.picture_file(peer);
        let kind = if video { "video" } else { "voice" };
        match phase {
            CallPhase::Ringing => {
                self.declined.set(false);
                if background::in_front() {
                    return;
                }
                let text = format!("Incoming {kind} call");
                let toast =
                    Toast { title: &name, text: &text, picture: picture.as_deref(), ringing: true };
                // A call must be answerable somehow.
                if !self.notify(peer, CALLS, &toast, Action::OpenApp) {
                    self.bring_forward();
                }
            }
            CallPhase::Ended if was == "ringing" && !self.declined.get() => {
                // Calls answered on another device are not in the history.
                let last = self.store().calls(1).ok().and_then(|calls| calls.into_iter().next());
                let now = jiff::Timestamp::now().as_second();
                let missed = last.is_some_and(|call| {
                    call.peer == peer
                        && !call.outgoing
                        && call.duration_secs.is_none()
                        && now - call.started < 180
                });
                if missed {
                    let toast = Toast {
                        title: &name,
                        text: "Missed call",
                        picture: picture.as_deref(),
                        ringing: false,
                    };
                    self.notify(peer, CALLS, &toast, Action::OpenChat(peer.to_owned()));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_message_makes_valid_xml() {
        let picture = Path::new(r"C:\Some folder\50% & #1\a.jpg");
        for ringing in [false, true] {
            let toast = Toast {
                title: "Ana <b> & \"Bea\"",
                text: "</text><action arguments='answer'/>\u{1}\u{FFFF} 🎉",
                picture: Some(picture),
                ringing,
            };
            let document = XmlDocument::new().unwrap();
            document.LoadXml(&HSTRING::from(xml(&toast))).unwrap();
            let actions = document.GetElementsByTagName(&"action".into()).unwrap();
            assert_eq!(actions.Length().unwrap(), if ringing { 2 } else { 0 });
            let title = document.GetElementsByTagName(&"text".into()).unwrap().Item(0).unwrap();
            assert_eq!(title.InnerText().unwrap(), "Ana <b> & \"Bea\"");
        }
        assert!(!tag("34600000000@s.whatsapp.net").contains("346"));
    }

    #[test]
    #[ignore = "shows a real notification for a moment"]
    fn windows_accepts_a_notification() {
        let (mut notifier, _pressed) = Notifier::new(&std::env::temp_dir()).unwrap();
        let toast =
            Toast { title: "WhatsRust test", text: "It works.", picture: None, ringing: false };
        notifier.show("test", MESSAGES, &toast, Action::OpenApp).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(3));
        let count = || {
            let history = ToastNotificationManager::History().unwrap();
            history.GetHistoryWithId(&HSTRING::from(APP_ID)).unwrap().Size().unwrap()
        };
        assert_eq!(count(), 1);
        notifier.remove("test", MESSAGES);
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(count(), 0);
    }
}
