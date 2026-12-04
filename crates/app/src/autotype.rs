//! Auto-Type: the tray menu's "Fill into previous window". Opening it
//! remembers the window in front; picking a login in the panel then brings
//! that window back and types the username, Tab and the password into it
//! as Unicode key presses. Secrets are never logged.

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::Mutex;

/// The window to type into, remembered when the menu asked for it.
static TARGET: Mutex<Option<isize>> = Mutex::new(None);

/// Remembers the window in front, to type into later.
pub fn remember_foreground() {
    *TARGET.lock().unwrap_or_else(|e| e.into_inner()) = platform::foreground();
}

/// Whether a pick in the panel types into a remembered window.
pub fn pending() -> bool {
    TARGET.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Forgets the remembered window, as closing the panel does.
pub fn cancel() {
    TARGET.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// Brings back the remembered window and types into it, on a thread of its
/// own so the panel can close first. Does nothing without a window.
pub fn fill(username: String, password: rbw_desktop_core::Secret) {
    let Some(target) = TARGET.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    std::thread::spawn(move || {
        // Lets the panel close and the system hand focus back.
        std::thread::sleep(std::time::Duration::from_millis(150));
        if !platform::focus(target) {
            log::warn!("auto-type: the previous window can't be brought back");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        platform::type_text(&username);
        platform::tab();
        platform::type_text(password.expose());
    });
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput,
        VK_TAB,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, IsWindow, SetForegroundWindow,
    };

    pub fn foreground() -> Option<isize> {
        let window = unsafe { GetForegroundWindow() };
        (!window.is_null()).then_some(window as isize)
    }

    pub fn focus(target: isize) -> bool {
        let window = target as _;
        unsafe { IsWindow(window) != 0 && SetForegroundWindow(window) != 0 }
    }

    fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send(inputs: &[INPUT]) {
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    pub fn type_text(text: &str) {
        let mut inputs = Vec::with_capacity(text.len() * 4);
        for unit in text.encode_utf16() {
            inputs.push(key(0, unit, KEYEVENTF_UNICODE));
            inputs.push(key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
        send(&inputs);
        // The key presses held the secret: clear them.
        for input in &mut inputs {
            *input = key(0, 0, 0);
        }
    }

    pub fn tab() {
        send(&[key(VK_TAB, 0, 0), key(VK_TAB, 0, KEYEVENTF_KEYUP)]);
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn foreground() -> Option<isize> {
        None
    }

    pub fn focus(_: isize) -> bool {
        false
    }

    pub fn type_text(_: &str) {}

    pub fn tab() {}
}
