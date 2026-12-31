//! Preferences for this computer, saved in the chat database.

use whatsrust_store::{Result, Store};
use slint::ComponentHandle;

use crate::{MainWindow, Preferences, Theme, sounds, themes};

impl Preferences {
    pub const fn initial() -> Self {
        Self {
            theme: 0,
            accent: 0,
            backdrop: 2,
            text_size: 1,
            send_receipts: true,
            show_online: true,
            share_typing: true,
            noise: 1,
            message_sound: 1,
            ringtone: 1,
            volume: 1,
            notify: true,
            notify_text: true,
            keep_running: true,
        }
    }
}

pub fn load(store: &Store) -> Result<Preferences> {
    let initial = Preferences::initial();
    let flag = |key: &str, initial: bool| -> Result<bool> {
        Ok(store.setting(key)?.map_or(initial, |value| value == "1"))
    };
    let choice = |key: &str, count: i32, initial: i32| -> Result<i32> {
        let saved = store.setting(key)?.and_then(|value| value.parse().ok());
        Ok(saved.filter(|value| (0..count).contains(value)).unwrap_or(initial))
    };
    let theme = match store.setting("theme")? {
        Some(id) => themes::index(&id),
        // Version 0.1.0 only had a dark switch.
        None if !flag("dark", true)? => themes::index("slate"),
        None => None,
    };
    Ok(Preferences {
        theme: theme.unwrap_or(initial.theme),
        accent: choice("accent", themes::ACCENT_COUNT, initial.accent)?,
        backdrop: choice("backdrop", themes::BACKDROP_COUNT, initial.backdrop)?,
        text_size: choice("text_size", 3, initial.text_size)?,
        send_receipts: flag("send_receipts", initial.send_receipts)?,
        show_online: flag("show_online", initial.show_online)?,
        share_typing: flag("share_typing", initial.share_typing)?,
        noise: choice("noise", 3, initial.noise)?,
        message_sound: choice("message_sound", sounds::MESSAGE_CHOICES, initial.message_sound)?,
        ringtone: choice("ringtone", sounds::RINGTONE_CHOICES, initial.ringtone)?,
        volume: choice("volume", 3, initial.volume)?,
        notify: flag("notify", initial.notify)?,
        notify_text: flag("notify_text", initial.notify_text)?,
        keep_running: flag("keep_running", initial.keep_running)?,
    })
}

pub fn save(store: &mut Store, preferences: &Preferences) -> Result<()> {
    let flag = |on: bool| if on { "1" } else { "0" };
    store.batch(|store| {
        store.set_setting("theme", themes::id(preferences.theme))?;
        store.set_setting("accent", &preferences.accent.to_string())?;
        store.set_setting("backdrop", &preferences.backdrop.to_string())?;
        store.set_setting("text_size", &preferences.text_size.to_string())?;
        store.set_setting("send_receipts", flag(preferences.send_receipts))?;
        store.set_setting("show_online", flag(preferences.show_online))?;
        store.set_setting("share_typing", flag(preferences.share_typing))?;
        store.set_setting("noise", &preferences.noise.to_string())?;
        store.set_setting("message_sound", &preferences.message_sound.to_string())?;
        store.set_setting("ringtone", &preferences.ringtone.to_string())?;
        store.set_setting("volume", &preferences.volume.to_string())?;
        store.set_setting("notify", flag(preferences.notify))?;
        store.set_setting("notify_text", flag(preferences.notify_text))?;
        store.set_setting("keep_running", flag(preferences.keep_running))
    })
}

pub fn show(window: &MainWindow, preferences: &Preferences) {
    themes::show(window, preferences);
    window.global::<Theme>().set_text_scale(match preferences.text_size {
        0 => 0.9,
        2 => 1.2,
        _ => 1.0,
    });
    window.set_preferences(preferences.clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_survive_saving_and_ignore_damage() {
        let mut store = Store::in_memory().unwrap();
        assert_eq!(load(&store).unwrap(), Preferences::initial());
        let changed = Preferences {
            theme: 3,
            accent: 2,
            backdrop: 4,
            text_size: 2,
            send_receipts: false,
            show_online: false,
            share_typing: false,
            noise: 2,
            message_sound: 6,
            ringtone: 0,
            volume: 2,
            notify: false,
            notify_text: false,
            keep_running: false,
        };
        save(&mut store, &changed).unwrap();
        assert_eq!(load(&store).unwrap(), changed);
        store.set_setting("text_size", "99").unwrap();
        assert_eq!(load(&store).unwrap().text_size, 1);
        store.set_setting("theme", "no such theme").unwrap();
        assert_eq!(load(&store).unwrap().theme, 0);
    }

    #[test]
    fn the_old_light_switch_is_carried_over() {
        let store = Store::in_memory().unwrap();
        store.set_setting("dark", "0").unwrap();
        assert_eq!(load(&store).unwrap().theme, themes::index("slate").unwrap());
    }
}
