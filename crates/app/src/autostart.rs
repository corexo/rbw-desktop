//! An opt-in Run value for the current Windows user, never for the machine.

use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};

/// Asks for no window at the start.
pub const ARGUMENT: &str = "--background";

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
// Stable across releases: the uninstaller removes this exact value.
const VALUE: &str = "Fastwarden";

pub fn enabled() -> io::Result<bool> {
    enabled_at(RUN)
}

fn enabled_at(key: &str) -> io::Result<bool> {
    let mut bytes = 0;
    // SAFETY: Both strings are terminated; bytes is writable. No data buffer is requested.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(VALUE).as_ptr(),
            RRF_RT_ANY,
            null_mut(),
            null_mut(),
            &mut bytes,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

pub fn set(on: bool) -> io::Result<()> {
    set_at(RUN, on)
}

fn set_at(key: &str, on: bool) -> io::Result<()> {
    let key = wide(key);
    let name = wide(VALUE);
    let status = if on {
        let exe = std::env::current_exe()?;
        let mut command: Vec<u16> = "\"".encode_utf16().collect();
        command.extend(exe.as_os_str().encode_wide());
        command.extend("\" ".encode_utf16().chain(ARGUMENT.encode_utf16()));
        if command.len() > 260 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the sign-in command exceeds the Windows Run limit",
            ));
        }
        command.push(0);
        // SAFETY: Strings are terminated and the byte count covers the UTF-16 buffer.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * size_of::<u16>()) as u32,
            )
        }
    } else {
        // SAFETY: Both pointers reference terminated strings valid for the call.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) }
    };
    if status == ERROR_SUCCESS || (!on && status == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use windows_sys::Win32::System::Registry::RRF_RT_REG_SZ;

    #[test]
    fn current_user_registration_is_opt_in_and_idempotent() -> std::io::Result<()> {
        // Never set a real login entry on a developer machine.
        let key = format!(r"Software\Fastwarden.Autostart.Test-{}", std::process::id());
        let reg_key = format!(r"HKCU\{key}");
        struct Cleanup<'a>(&'a str);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = Command::new("reg.exe")
                    .args(["delete", self.0, "/f"])
                    .output();
            }
        }
        assert!(!enabled_at(&key)?);
        let cleanup = Cleanup(&reg_key);
        set_at(&key, false)?;
        set_at(&key, true)?;
        assert!(enabled_at(&key)?);
        let query = || {
            Command::new("reg.exe")
                .args(["query", &reg_key])
                .output()
                .unwrap()
        };
        let first = query();
        assert!(first.status.success());
        let values = String::from_utf8_lossy(&first.stdout);
        assert_eq!(values.matches("REG_SZ").count(), 1);
        assert!(values.contains("Fastwarden"));
        // Check the command as UTF-16 rather than using reg.exe's local code page.
        let mut actual = [0u16; 261];
        let mut bytes = size_of_val(&actual) as u32;
        // SAFETY: Names are terminated and bytes describes the writable buffer.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(&key).as_ptr(),
                wide("Fastwarden").as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                actual.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        let expected = "\""
            .encode_utf16()
            .chain(std::env::current_exe()?.as_os_str().encode_wide())
            .chain("\" --background\0".encode_utf16())
            .collect::<Vec<_>>();
        assert_eq!(&actual[..bytes as usize / size_of::<u16>()], expected);
        set_at(&key, true)?;
        assert_eq!(query().stdout, first.stdout);
        set_at(&key, false)?;
        assert!(!enabled_at(&key)?);
        let empty = query();
        assert!(empty.status.success());
        assert!(!String::from_utf8_lossy(&empty.stdout).contains("REG_SZ"));
        assert!(set_at(&key, false).is_ok(), "disabling again must not fail");
        drop(cleanup);
        assert!(!query().status.success(), "test fixture must be removed");
        Ok(())
    }
}
