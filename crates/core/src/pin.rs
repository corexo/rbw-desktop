//! A PIN that unlocks accounts in place of their master passwords.
//!
//! Each account's rbw session key ([`Backend::new_session`]) is kept here,
//! sealed with one random key. That key is sealed with the PIN: Argon2id
//! of the PIN, with a secret of this computer's account mixed in, which
//! Windows protects with DPAPI and macOS keeps in the login keychain. Wrong PINs are counted in the file, and the
//! fifth one removes it, after which the master passwords are needed again.
//!
//! The limit: whoever can run programs as this user can copy the files and
//! try PINs without the count. A longer PIN holds out longer.
//!
//! [`Backend::new_session`]: crate::Backend::new_session

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore as _;
use zeroize::Zeroizing;

use crate::{Error, Result, Secret};

/// How many wrong PINs in a row remove it.
pub const TRIES: u8 = 5;
/// The shortest PIN.
pub const MIN_LENGTH: usize = 6;

const VERSION: u8 = 1;

/// The key the PIN opens, which seals the session keys.
pub struct PinKey(Zeroizing<[u8; 32]>);

#[derive(serde::Serialize, serde::Deserialize)]
struct File {
    version: u8,
    salt: Vec<u8>,
    failures: u8,
    key: Sealed,
    accounts: BTreeMap<String, Sealed>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Sealed {
    nonce: Vec<u8>,
    sealed: Vec<u8>,
}

/// The PIN's files in a folder of the app's.
pub struct PinStore {
    file: PathBuf,
    device: PathBuf,
    /// Held over each change, so that two never mix.
    changing: Mutex<()>,
}

impl PinStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join("pin.json"),
            device: dir.join("pin-device.bin"),
            changing: Mutex::new(()),
        }
    }

    fn changing(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_set(&self) -> bool {
        self.file.exists()
    }

    /// The profiles the PIN unlocks.
    pub fn accounts(&self) -> Vec<String> {
        self.read()
            .map(|file| file.accounts.into_keys().collect())
            .unwrap_or_default()
    }

    /// Makes `pin` the PIN, for no account yet: a PIN set before goes,
    /// with the accounts it unlocked.
    pub fn set(&self, pin: &Secret) -> Result<PinKey> {
        if pin.expose().chars().count() < MIN_LENGTH {
            return Err(Error::Other(format!(
                "a PIN has at least {MIN_LENGTH} characters"
            )));
        }
        let _changing = self.changing();
        let device = device::create(&self.device)?;
        let mut key = Zeroizing::new([0u8; 32]);
        rand::rng().fill_bytes(key.as_mut());
        let mut salt = vec![0u8; 16];
        rand::rng().fill_bytes(&mut salt);
        let derived = derive(pin, &salt, &device)?;
        let file = File {
            version: VERSION,
            key: seal(&derived, b"pin", key.as_ref())?,
            salt,
            failures: 0,
            accounts: BTreeMap::new(),
        };
        self.write(&file)?;
        Ok(PinKey(key))
    }

    /// The key, if `pin` is the PIN. A wrong one fails with
    /// [`Error::WrongPin`], the last of [`TRIES`] with [`Error::NoPin`] as
    /// it removes the PIN.
    pub fn open(&self, pin: &Secret) -> Result<PinKey> {
        let _changing = self.changing();
        let mut file = self.read().ok_or(Error::NoPin)?;
        let Some(device) = device::read(&self.device)? else {
            // made on another computer, or its secret is gone
            self.remove_files()?;
            return Err(Error::NoPin);
        };
        let key = self.verify_pin(pin, &mut file, &device)?;
        if file.failures > 0 {
            file.failures = 0;
            self.write(&file)?;
        }
        Ok(PinKey(key))
    }

    /// Replaces the current PIN with `new_pin` while re-sealing every covered
    /// account session under a fresh key and salt.
    pub fn change(&self, current: &Secret, new_pin: &Secret) -> Result<PinKey> {
        if new_pin.expose().chars().count() < MIN_LENGTH {
            return Err(Error::Other(format!(
                "a PIN has at least {MIN_LENGTH} characters"
            )));
        }
        let _changing = self.changing();
        let mut file = self.read().ok_or(Error::NoPin)?;
        let Some(device) = device::read(&self.device)? else {
            self.remove_files()?;
            return Err(Error::NoPin);
        };
        let old_key = self.verify_pin(current, &mut file, &device)?;
        let mut sessions = Vec::with_capacity(file.accounts.len());
        for (profile, sealed) in &file.accounts {
            if let Some(session) = open(&old_key, profile.as_bytes(), sealed) {
                sessions.push((profile.clone(), session));
            }
        }
        let mut new_key = Zeroizing::new([0u8; 32]);
        rand::rng().fill_bytes(new_key.as_mut());
        let mut new_salt = vec![0u8; 16];
        rand::rng().fill_bytes(&mut new_salt);
        let derived = derive(new_pin, &new_salt, &device)?;
        let sealed_key = seal(&derived, b"pin", new_key.as_ref())?;
        let mut accounts = BTreeMap::new();
        for (profile, session) in sessions {
            accounts.insert(
                profile.clone(),
                seal(&new_key, profile.as_bytes(), &session)?,
            );
        }
        let next = File {
            version: VERSION,
            salt: new_salt,
            failures: 0,
            key: sealed_key,
            accounts,
        };
        self.write(&next)?;
        Ok(PinKey(new_key))
    }

    fn verify_pin(
        &self,
        pin: &Secret,
        file: &mut File,
        device: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>> {
        let derived = derive(pin, &file.salt, device)?;
        match open(&derived, b"pin", &file.key) {
            Some(key) if key.len() == 32 => {
                let mut opened = Zeroizing::new([0u8; 32]);
                opened.copy_from_slice(&key);
                Ok(opened)
            }
            _ => {
                file.failures += 1;
                if file.failures >= TRIES {
                    self.remove_files()?;
                    return Err(Error::NoPin);
                }
                self.write(file)?;
                Err(Error::WrongPin {
                    left: TRIES - file.failures,
                })
            }
        }
    }

    /// Keeps `session` for `profile`, for the PIN to unlock it.
    pub fn seal(&self, key: &PinKey, profile: &str, session: &Secret) -> Result<()> {
        let _changing = self.changing();
        let mut file = self.read().ok_or(Error::NoPin)?;
        let sealed = seal(&key.0, profile.as_bytes(), session.expose().as_bytes())?;
        file.accounts.insert(profile.to_string(), sealed);
        self.write(&file)
    }

    /// The session kept for `profile`, if any.
    pub fn unseal(&self, key: &PinKey, profile: &str) -> Option<Secret> {
        let file = self.read()?;
        let opened = open(&key.0, profile.as_bytes(), file.accounts.get(profile)?)?;
        String::from_utf8(opened.to_vec()).ok().map(Secret::new)
    }

    /// Forgets `profile`'s session, as when it signs out.
    pub fn forget(&self, profile: &str) -> Result<()> {
        let _changing = self.changing();
        let Some(mut file) = self.read() else {
            return Ok(());
        };
        if file.accounts.remove(profile).is_some() {
            self.write(&file)?;
        }
        Ok(())
    }

    /// Removes the PIN, with the sessions it kept.
    pub fn remove(&self) -> Result<()> {
        let _changing = self.changing();
        self.remove_files()
    }

    fn remove_files(&self) -> Result<()> {
        device::remove(&self.device);
        for path in [&self.file, &self.device] {
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(Error::Other(format!("can't remove the PIN: {error}")));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn read(&self) -> Option<File> {
        let text = std::fs::read(&self.file).ok()?;
        serde_json::from_slice::<File>(&text)
            .ok()
            .filter(|file| file.version == VERSION)
    }

    fn write(&self, file: &File) -> Result<()> {
        crate::rbw::write_json(&self.file, file)
            .map_err(|error| Error::Other(format!("can't save the PIN: {error}")))
    }
}

/// Argon2id of the PIN, with this computer's secret.
fn derive(pin: &Secret, salt: &[u8], device: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    // shortcut: cheap parameters in tests only, which run it many times
    let params = if cfg!(test) {
        Params::new(1024, 1, 1, Some(32))
    } else {
        Params::new(64 * 1024, 3, 1, Some(32))
    }
    .map_err(|error| Error::Other(error.to_string()))?;
    let argon2 = Argon2::new_with_secret(device, Algorithm::Argon2id, Version::V0x13, params)
        .map_err(|error| Error::Other(error.to_string()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(pin.expose().as_bytes(), salt, key.as_mut())
        .map_err(|error| Error::Other(error.to_string()))?;
    Ok(key)
}

fn seal(key: &[u8; 32], label: &[u8], plain: &[u8]) -> Result<Sealed> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let mut nonce = vec![0u8; 24];
    rand::rng().fill_bytes(&mut nonce);
    let sealed = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plain,
                aad: label,
            },
        )
        .map_err(|_| Error::Other("can't seal".into()))?;
    Ok(Sealed { nonce, sealed })
}

fn open(key: &[u8; 32], label: &[u8], sealed: &Sealed) -> Option<Zeroizing<Vec<u8>>> {
    if sealed.nonce.len() != 24 {
        return None;
    }
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(&sealed.nonce),
            Payload {
                msg: &sealed.sealed,
                aad: label,
            },
        )
        .ok()
        .map(Zeroizing::new)
}

/// The secret of this computer's account mixed into the PIN.
mod device {
    use std::path::Path;

    use rand::RngCore as _;
    use zeroize::Zeroizing;

    use crate::{Error, Result};

    /// A new secret, kept in `path`.
    pub fn create(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
        let mut secret = Zeroizing::new(vec![0u8; 32]);
        rand::rng().fill_bytes(&mut secret);
        let stored = protect(&secret)?;
        remove(path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|error| Error::Other(format!("can't save the PIN: {error}")))?;
        }
        write_private(path, &stored)
            .map_err(|error| Error::Other(format!("can't save the PIN: {error}")))?;
        Ok(secret)
    }

    /// A new file only this user can read.
    fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    /// The secret, or none where it is gone; the keychain refusing it
    /// now is an error, which keeps the PIN.
    pub fn read(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
        match std::fs::read(path) {
            Ok(stored) => unprotect(&stored),
            Err(_) => Ok(None),
        }
    }

    /// Removes the secret kept in `path`, wherever it is.
    pub fn remove(path: &Path) {
        if let Ok(stored) = std::fs::read(path) {
            discard(&stored);
        }
        let _ = std::fs::remove_file(path);
    }

    // shortcut: on Linux the secret is a file only this user can read; the
    // Secret Service would keep it from a copy of the disk too.
    #[cfg(not(any(windows, target_os = "macos")))]
    fn protect(secret: &[u8]) -> Result<Vec<u8>> {
        Ok(secret.to_vec())
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[allow(clippy::unnecessary_wraps)]
    fn unprotect(stored: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok((stored.len() == 32).then(|| Zeroizing::new(stored.to_vec())))
    }

    #[cfg(not(target_os = "macos"))]
    fn discard(_stored: &[u8]) {}

    /// The login keychain keeps the secret; the file names its item.
    #[cfg(target_os = "macos")]
    const SERVICE: &str = "io.github.timothefcn.RbwDesktop.pin";

    #[cfg(target_os = "macos")]
    fn protect(secret: &[u8]) -> Result<Vec<u8>> {
        let mut id = [0u8; 16];
        rand::rng().fill_bytes(&mut id);
        let name: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        security_framework::passwords::set_generic_password(SERVICE, &name, secret)
            .map_err(|error| Error::Other(format!("the keychain can't keep the PIN: {error}")))?;
        Ok(name.into_bytes())
    }

    #[cfg(target_os = "macos")]
    fn unprotect(stored: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>> {
        // errSecItemNotFound
        const NOT_FOUND: i32 = -25300;
        let Ok(name) = std::str::from_utf8(stored) else {
            return Ok(None);
        };
        match security_framework::passwords::get_generic_password(SERVICE, name) {
            Ok(secret) => Ok((secret.len() == 32).then(|| Zeroizing::new(secret))),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(Error::Other(format!(
                "the keychain can't give the PIN's secret: {error}"
            ))),
        }
    }

    #[cfg(target_os = "macos")]
    fn discard(stored: &[u8]) {
        if let Ok(name) = std::str::from_utf8(stored) {
            let _ = security_framework::passwords::delete_generic_password(SERVICE, name);
        }
    }

    /// DPAPI: only this Windows account, on this computer, can unprotect.
    #[cfg(windows)]
    fn protect(secret: &[u8]) -> Result<Vec<u8>> {
        dpapi(secret, true).ok_or_else(|| Error::Other("Windows can't protect the PIN".into()))
    }

    // another account's or computer's, which can never open
    #[cfg(windows)]
    #[allow(clippy::unnecessary_wraps)]
    fn unprotect(stored: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(dpapi(stored, false).map(Zeroizing::new))
    }

    #[cfg(windows)]
    fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        };
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(data.len()).ok()?,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: the blobs point at memory that outlives the call; the
        // output is Windows', copied, then freed with LocalFree.
        unsafe {
            let done = if protect {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            };
            if done == 0 || output.pbData.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            std::ptr::write_bytes(output.pbData, 0, output.cbData as usize);
            LocalFree(output.pbData.cast());
            Some(bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (PinStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "rbw-desktop-pin-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        (PinStore::new(&dir), dir)
    }

    #[test]
    fn the_pin_keeps_sessions_and_wrong_ones_wear_it_out() {
        let (store, dir) = store();
        assert!(!store.is_set());
        assert!(store.set(&Secret::new("12345")).is_err());
        let key = store.set(&Secret::new("123456")).unwrap();
        assert!(store.is_set());
        store.seal(&key, "home", &Secret::new("session-a")).unwrap();
        store.seal(&key, "work", &Secret::new("session-b")).unwrap();
        assert_eq!(store.accounts(), ["home", "work"]);

        let key = store.open(&Secret::new("123456")).unwrap();
        assert_eq!(store.unseal(&key, "home").unwrap().expose(), "session-a");
        assert!(store.unseal(&key, "other").is_none());
        store.forget("work").unwrap();
        assert_eq!(store.accounts(), ["home"]);

        // A right PIN starts the count again.
        assert_eq!(
            store.open(&Secret::new("000000")).err(),
            Some(Error::WrongPin { left: 4 })
        );
        store.open(&Secret::new("123456")).unwrap();
        for left in (1..TRIES).rev() {
            assert_eq!(
                store.open(&Secret::new("000000")).err(),
                Some(Error::WrongPin { left })
            );
        }
        assert_eq!(store.open(&Secret::new("000000")).err(), Some(Error::NoPin));
        assert!(!store.is_set());
        assert_eq!(store.open(&Secret::new("123456")).err(), Some(Error::NoPin));
        store.remove().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sessions_sealed_at_once_all_stay() {
        let (store, dir) = store();
        let key = store.set(&Secret::new("123456")).unwrap();
        std::thread::scope(|scope| {
            for n in 0..8 {
                let (store, key) = (&store, &key);
                scope.spawn(move || {
                    store
                        .seal(key, &format!("p{n}"), &Secret::new("session"))
                        .unwrap();
                });
            }
        });
        assert_eq!(store.accounts().len(), 8);
        store.remove().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_moved_to_another_account_doesnt_open() {
        let (store, dir) = store();
        let key = store.set(&Secret::new("123456")).unwrap();
        store.seal(&key, "home", &Secret::new("session-a")).unwrap();
        let mut file = store.read().unwrap();
        let moved = file.accounts.remove("home").unwrap();
        file.accounts.insert("work".into(), moved);
        store.write(&file).unwrap();
        assert!(store.unseal(&key, "work").is_none());
        store.remove().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn without_this_computers_secret_the_pin_goes() {
        let (store, dir) = store();
        store.set(&Secret::new("123456")).unwrap();
        device::remove(&store.device);
        assert_eq!(store.open(&Secret::new("123456")).err(), Some(Error::NoPin));
        assert!(!store.is_set());
        store.remove().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changing_the_pin_re_seals_existing_sessions_and_enforces_tries() {
        let (store, dir) = store();
        let key = store.set(&Secret::new("123456")).unwrap();
        store.seal(&key, "home", &Secret::new("session-a")).unwrap();
        store.seal(&key, "work", &Secret::new("session-b")).unwrap();

        // A short new PIN fails before touching failure count or current PIN.
        assert!(
            store
                .change(&Secret::new("wrong-unused"), &Secret::new("123"))
                .is_err()
        );
        assert_eq!(
            store
                .change(&Secret::new("000000"), &Secret::new("654321"))
                .err(),
            Some(Error::WrongPin { left: 4 })
        );

        // Changing with the valid current PIN resets failures, keeps all sessions,
        // and rejects the previous PIN afterward.
        let rotated = store
            .change(&Secret::new("123456"), &Secret::new("654321"))
            .unwrap();
        assert_eq!(store.accounts(), ["home", "work"]);
        assert_eq!(
            store.unseal(&rotated, "home").unwrap().expose(),
            "session-a"
        );
        assert_eq!(
            store.unseal(&rotated, "work").unwrap().expose(),
            "session-b"
        );
        assert_eq!(
            store.open(&Secret::new("123456")).err(),
            Some(Error::WrongPin { left: 4 })
        );
        let reopened = store.open(&Secret::new("654321")).unwrap();
        assert_eq!(
            store.unseal(&reopened, "home").unwrap().expose(),
            "session-a"
        );

        // Five wrong current-PIN attempts during change remove the PIN too.
        for left in (1..TRIES).rev() {
            assert_eq!(
                store
                    .change(&Secret::new("000000"), &Secret::new("999999"))
                    .err(),
                Some(Error::WrongPin { left })
            );
        }
        assert_eq!(
            store
                .change(&Secret::new("000000"), &Secret::new("999999"))
                .err(),
            Some(Error::NoPin)
        );
        assert!(!store.is_set());
        let _ = std::fs::remove_dir_all(dir);
    }
}
