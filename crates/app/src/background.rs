//! Keeps the app running in the tray while its window is closed.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::thread;
use std::time::Duration;

use slint::{CloseRequestResponse, ComponentHandle};
use whatsrust_engine::Command;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow,
    GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow,
};
use windows::core::{BOOL, HSTRING};

use crate::{App, MainWindow, Shared, Tray};

/// Lets a later start of the app find this one.
pub struct OnlyOne(HANDLE);

/// Two copies must never use one login. If another copy already uses this data
/// folder, it is asked to show its window and `None` comes back.
pub fn only_one(data: &Path) -> windows::core::Result<Option<OnlyOne>> {
    let mut hasher = DefaultHasher::new();
    data.to_string_lossy().to_lowercase().hash(&mut hasher);
    let name = HSTRING::from(format!("Local\\WhatsRust-{:016x}", hasher.finish()));
    // SAFETY: the name outlives the call, and the handle stays open until the app ends.
    unsafe {
        let event = CreateEventW(None, false, false, &name)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Windows only lets the program in front hand the front on.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event)?;
            return Ok(None);
        }
        Ok(Some(OnlyOne(event)))
    }
}

impl OnlyOne {
    /// Shows the window whenever the app is started again.
    pub fn listen(self, window: &MainWindow) {
        let (weak, event) = (window.as_weak(), self.0.0 as usize);
        thread::spawn(move || {
            // SAFETY: the handle is never closed while the app runs.
            while unsafe { WaitForSingleObject(HANDLE(event as *mut _), INFINITE) }.0 == 0 {
                if weak.upgrade_in_event_loop(|window| window.invoke_bring_forward()).is_err() {
                    break;
                }
            }
        });
    }
}

/// Whether the user is working in one of this app's windows.
pub fn in_front() -> bool {
    let mut process = 0;
    // SAFETY: `process` outlives the call, and a stale window handle is harmless here.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
    process == std::process::id()
}

fn raise_own_window() {
    unsafe extern "system" fn visit(window: HWND, _: LPARAM) -> BOOL {
        let mut process = 0;
        // SAFETY: Windows passes a valid handle, and `process` outlives the call.
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut process));
            let owned = GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
            // The toolkit also has a window without a title, which nobody can see.
            let ours = process == std::process::id() && GetWindowTextLengthW(window) > 0;
            if !ours || owned || !IsWindowVisible(window).as_bool() {
                return true.into();
            }
            let _ = SetForegroundWindow(window);
        }
        false.into()
    }
    // SAFETY: `visit` has the signature Windows expects and keeps nothing. Stopping
    // early is reported as an error, which means that the window was found.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(0)) };
}

pub fn connect(window: &MainWindow, tray: &Tray, app: &Shared) {
    let a = app.clone();
    window.on_bring_forward(move || a.borrow().bring_forward());
    let a = app.clone();
    tray.on_open(move || a.borrow().bring_forward());
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    let a = app.clone();
    window.window().on_close_requested(move || {
        let mut app = a.borrow_mut();
        if app.preferences.keep_running {
            app.went_to_tray();
        } else {
            let _ = slint::quit_event_loop();
        }
        CloseRequestResponse::HideWindow
    });
    app.borrow().show_tray();
}

impl App {
    pub fn bring_forward(&self) {
        let Some(window) = self.window.upgrade() else { return };
        if let Err(error) = window.show() {
            return self.report("show the window", error);
        }
        window.window().set_minimized(false);
        self.tell_online(self.preferences.show_online);
        // The window needs a moment to exist before it can come to the front.
        slint::Timer::single_shot(Duration::from_millis(30), raise_own_window);
    }

    fn went_to_tray(&mut self) {
        self.stop_recording();
        self.stop_typing();
        // While this device counts as online, the phone may keep its own alerts quiet.
        self.tell_online(false);
        let told = self.store().setting("tray_hint");
        if let Ok(None) = told {
            let saved = self.store().set_setting("tray_hint", "1");
            if let Err(error) = saved {
                log::warn!("settings: {error}");
            }
            self.notify_running();
        }
    }

    /// People see this device as online only while its window is open.
    pub fn send_online(&self) {
        let open = self.window.upgrade().is_some_and(|window| window.window().is_visible());
        self.tell_online(open && self.preferences.show_online);
    }

    fn tell_online(&self, online: bool) {
        // Before an account is linked there is nobody to tell.
        if self.linked {
            self.command(Command::SetOnline(online));
        }
    }

    pub fn show_tray(&self) {
        let (Some(window), Some(tray)) =
            (self.window.upgrade(), self.tray.as_ref().and_then(slint::Weak::upgrade))
        else {
            return;
        };
        tray.set_unread(window.get_unread_chats());
        let shown = if self.preferences.keep_running { tray.show() } else { tray.hide() };
        if let Err(error) = shown {
            log::warn!("tray icon: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_data_folder_is_used_by_one_copy_at_a_time() {
        let folder = std::env::temp_dir().join(format!("whatsrust-one-{}", std::process::id()));
        let first = only_one(&folder).unwrap().expect("nobody else uses it");
        assert!(only_one(&folder).unwrap().is_none());
        // SAFETY: the handle is open.
        assert_eq!(unsafe { WaitForSingleObject(first.0, 0) }.0, 0, "the first one was told");
        assert!(only_one(&folder.join("other")).unwrap().is_some());
    }
}
