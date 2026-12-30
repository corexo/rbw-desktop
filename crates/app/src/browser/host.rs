//! Keep the browser's native-host allowlist and our launch check in sync.
//! Store IDs are public build inputs, never supplied by a page or at runtime.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{EXTENSION_ID as GECKO_ID, HOST};

const CHROME_ID: Option<&str> = option_env!("FASTWARDEN_CHROME_EXTENSION_ID");
const EDGE_ID: Option<&str> = option_env!("FASTWARDEN_EDGE_EXTENSION_ID");

fn origin(id: Option<&str>) -> Option<String> {
    let id = id?;
    (id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b)))
        .then(|| format!("chrome-extension://{id}/"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Client {
    Gecko,
    Chromium,
}

impl Client {
    pub(super) fn allows(self, request: &Value) -> bool {
        self == Self::Gecko
            || matches!(
                request["type"].as_str(),
                Some("hello" | "logins" | "fill" | "check" | "save")
            )
    }
}

// A rejected native launch must not fall through to opening the desktop app.
fn launch(args: &[&str], ids: [Option<&str>; 2]) -> Result<Option<Client>, ()> {
    match args {
        [url, rest @ ..] if url.starts_with("chrome-extension:") => {
            // Chromium on Windows adds the handle of its parent window.
            let valid_tail = rest.is_empty()
                || matches!(rest, [flag] if flag
                .strip_prefix("--parent-window=").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())));
            if valid_tail
                && ids
                    .into_iter()
                    .filter_map(origin)
                    .any(|allowed| allowed == *url)
            {
                Ok(Some(Client::Chromium))
            } else {
                Err(())
            }
        }
        [GECKO_ID] | [_, GECKO_ID] => Ok(Some(Client::Gecko)),
        _ => Ok(None),
    }
}

pub fn handle_launch() -> bool {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let args: Vec<_> = args
        .iter()
        .map(|arg| arg.to_str().unwrap_or_default())
        .collect();
    match launch(&args, [CHROME_ID, EDGE_ID]) {
        Ok(None) => return false,
        Ok(Some(client)) => super::serve(client),
        Err(()) => log::warn!("unrecognized browser extension launch"),
    }
    true
}

struct Browser {
    #[cfg(any(windows, test))]
    windows: &'static str,
    file: &'static str,
    macos: &'static str,
    linux: &'static str,
    origin: Option<String>,
}

fn browsers(chrome: Option<&str>, edge: Option<&str>) -> Vec<Browser> {
    let mut browsers = vec![Browser {
        #[cfg(any(windows, test))]
        windows: r"Software\Mozilla\NativeMessagingHosts\fastwarden",
        file: "fastwarden.json",
        macos: "Mozilla/NativeMessagingHosts",
        linux: ".mozilla/native-messaging-hosts",
        origin: None,
    }];
    if !cfg!(windows) {
        browsers.push(Browser {
            macos: "zen/NativeMessagingHosts",
            linux: ".zen/native-messaging-hosts",
            origin: None,
            ..browsers[0]
        });
    }
    if let Some(url) = origin(chrome) {
        browsers.push(Browser {
            #[cfg(any(windows, test))]
            windows: r"Software\Google\Chrome\NativeMessagingHosts\fastwarden",
            file: "fastwarden-chrome.json",
            macos: "Google/Chrome/NativeMessagingHosts",
            linux: "google-chrome/NativeMessagingHosts",
            origin: Some(url),
        });
    }
    if let Some(url) = origin(edge) {
        browsers.push(Browser {
            #[cfg(any(windows, test))]
            windows: r"Software\Microsoft\Edge\NativeMessagingHosts\fastwarden",
            file: "fastwarden-edge.json",
            macos: "Microsoft Edge/NativeMessagingHosts",
            linux: "microsoft-edge/NativeMessagingHosts",
            origin: Some(url),
        });
    }
    browsers
}

impl Browser {
    fn manifest(&self, exe: &str) -> Value {
        let mut manifest = json!({
            "name": HOST, "description": "Fastwarden", "path": exe, "type": "stdio",
        });
        if let Some(url) = &self.origin {
            manifest["allowed_origins"] = json!([url]);
        } else {
            manifest["allowed_extensions"] = json!([GECKO_ID]);
        }
        manifest
    }

    fn path(&self, exe: &Path) -> Option<PathBuf> {
        if cfg!(windows) {
            return Some(exe.parent()?.join(self.file));
        }
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let dir = if cfg!(target_os = "macos") {
            home.join("Library/Application Support").join(self.macos)
        } else if self.origin.is_some() {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
                .unwrap_or_else(|| home.join(".config"))
                .join(self.linux)
        } else {
            home.join(self.linux)
        };
        dir.is_absolute().then(|| dir.join(format!("{HOST}.json")))
    }
}

pub fn register() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(path) = exe.to_str() else { return };
    for browser in browsers(CHROME_ID, EDGE_ID) {
        let Some(file) = browser.path(&exe) else {
            continue;
        };
        if let Err(error) = write_manifest(&file, &browser.manifest(path)) {
            log::warn!(
                "telling the browser about the app, {}: {error}",
                file.display()
            );
            continue;
        }
        // Refresh the pointer even if the file did not need rewriting.
        #[cfg(windows)]
        if let Err(error) = registry(browser.windows, &file) {
            log::warn!("the browser's registry entry: {error}");
        }
    }
}

fn write_manifest(file: &Path, manifest: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(manifest)?;
    if let Ok(metadata) = file.symlink_metadata() {
        if !metadata.is_file() {
            return Err(io::Error::other("not a regular manifest file"));
        }
        if metadata.len() == bytes.len() as u64 && std::fs::read(file)? == bytes {
            return Ok(());
        }
    }
    let folder = file
        .parent()
        .ok_or_else(|| io::Error::other("no manifest directory"))?;
    std::fs::create_dir_all(folder)?;
    let mut temp = tempfile::NamedTempFile::new_in(folder)?;
    temp.write_all(&bytes)?;
    temp.persist(file)?;
    Ok(())
}

#[cfg(windows)]
fn registry(key: &str, file: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

    let key: Vec<_> = key.encode_utf16().chain([0]).collect();
    let path: Vec<_> = file.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: Both strings are terminated, and the byte count includes the NUL.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            std::ptr::null(),
            REG_SZ,
            path.as_ptr().cast(),
            (path.len() * size_of::<u16>()) as u32,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "abcdefghijklmnopabcdefghijklmnop";
    const EDGE: &str = "ponmlkjihgfedcbaponmlkjihgfedcba";

    #[test]
    fn chromium_requires_a_configured_exact_origin() {
        let ids = [Some(CHROME), Some(EDGE)];
        let url = format!("chrome-extension://{CHROME}/");
        assert_eq!(launch(&[&url], ids), Ok(Some(Client::Chromium)));
        assert_eq!(
            launch(
                &[&format!("chrome-extension://{EDGE}/"), "--parent-window=0"],
                ids
            ),
            Ok(Some(Client::Chromium))
        );
        assert!(launch(&[&url], [None, None]).is_err());
        assert!(launch(&[&url], [None, Some(EDGE)]).is_err());
        assert!(launch(&[&url, GECKO_ID], ids).is_err());
        assert!(launch(&[&url, "--parent-window=1x"], ids).is_err());
        for bad in [
            url.trim_end_matches('/'),
            &format!("{url}extra"),
            "chrome-extension://*/",
        ] {
            assert!(launch(&[bad], ids).is_err());
        }
        assert_eq!(
            launch(&["/manifest.json", GECKO_ID], ids),
            Ok(Some(Client::Gecko))
        );
        assert_eq!(launch(&[GECKO_ID], ids), Ok(Some(Client::Gecko)));
        assert_eq!(launch(&["--background"], ids), Ok(None));
        assert_eq!(launch(&[], ids), Ok(None));
    }

    #[test]
    fn chromium_has_only_login_requests() {
        for name in ["hello", "logins", "fill", "check", "save"] {
            assert!(Client::Chromium.allows(&json!({"type": name})));
        }
        for name in ["passkeys", "passkey-get", "passkey-check", "passkey-create"] {
            let request = json!({"type": name});
            assert!(!Client::Chromium.allows(&request));
            assert!(Client::Gecko.allows(&request));
        }
    }

    #[test]
    fn manifests_are_browser_specific_and_closed_by_default() {
        for bad in [
            "",
            "*",
            "abcdefghijklmnop",
            "abcdefghijklmnopabcdefghijklmnox",
            "ABCDEFGHIJKLMNOPABCDEFGHIJKLMNOP",
            &format!("{CHROME}/"),
        ] {
            assert!(browsers(Some(bad), None).iter().all(|b| b.origin.is_none()));
        }
        let browsers = browsers(Some(CHROME), Some(EDGE));
        let exe = "/Synthetic App/fastwarden";
        let mozilla = browsers[0].manifest(exe);
        assert_eq!(mozilla["allowed_extensions"], json!([GECKO_ID]));
        assert!(mozilla.get("allowed_origins").is_none());
        for (vendor, id, file) in [
            (r"Google\Chrome", CHROME, "fastwarden-chrome.json"),
            (r"Microsoft\Edge", EDGE, "fastwarden-edge.json"),
        ] {
            let browser = browsers.iter().find(|b| b.file == file).unwrap();
            assert_eq!(
                browser.windows,
                format!(r"Software\{vendor}\NativeMessagingHosts\fastwarden")
            );
            let manifest = browser.manifest(exe);
            assert_eq!(
                manifest["allowed_origins"],
                json!([format!("chrome-extension://{id}/")])
            );
            assert!(manifest.get("allowed_extensions").is_none());
            assert_eq!(manifest["path"], exe);
            assert_eq!(manifest["type"], "stdio");
            assert_eq!(manifest["name"], HOST);
        }
    }

    #[test]
    fn manifest_is_written_in_an_isolated_directory() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("NativeMessagingHosts/fastwarden.json");
        let manifest = browsers(Some(CHROME), None)
            .last()
            .unwrap()
            .manifest("/synthetic");
        write_manifest(&file, &manifest)?;
        let modified = file.metadata()?.modified()?;
        write_manifest(&file, &manifest)?;
        assert_eq!(file.metadata()?.modified()?, modified);
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(&file)?)?,
            manifest
        );
        #[cfg(unix)]
        {
            let link = root.path().join("other.json");
            std::os::unix::fs::symlink(&file, &link)?;
            assert!(write_manifest(&link, &json!({})).is_err());
        }
        Ok(())
    }
}
