//! The browser extension's way to the vault: Zen (and Firefox) start this
//! program through native messaging, with the extension's id among its
//! arguments, and talk to it on its standard input and output. It answers
//! with what rbw-agent has unlocked, so the browser asks for no password of
//! its own. Only the extension named in the manifest written here can start
//! it this way.

mod passkeys;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rbw_desktop_core::{
    AccountId, Backend, ItemContent, ItemData, ItemId, ItemKind, LockState, PinStore, Secret,
    Website, host_from_uri,
};
use serde_json::{Value, json};

/// The extension's id, in its manifest.json.
pub const EXTENSION_ID: &str = "fastwarden@corexo.github.io";
/// The native messaging host's name, which the extension asks for.
const HOST: &str = "fastwarden";
/// More than any message of the extension's.
const MAX_MESSAGE: u32 = 1 << 20;

/// Whether the browser started this program, to talk to the extension.
pub fn started_by_browser() -> bool {
    std::env::args()
        .skip(1)
        .any(|argument| argument == EXTENSION_ID)
}

/// Answers the extension until the browser closes the connection.
pub fn serve() {
    let backend = match rbw_desktop_core::RbwBackend::new() {
        Ok(backend) => Ok(backend),
        Err(error) => Err(error.to_string()),
    };
    let pin = rbw_desktop_core::pin_store().ok();
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    while let Some(request) = read_message(&mut input) {
        let answer = match &backend {
            Ok(backend) => answer_with_pin(backend, pin.as_ref(), &request),
            Err(error) => json!({ "error": "unavailable", "message": error }),
        };
        if write_message(&mut output, &answer).is_err() {
            break;
        }
    }
}

fn read_message(input: &mut impl Read) -> Option<Value> {
    let mut length = [0; 4];
    input.read_exact(&mut length).ok()?;
    let length = u32::from_le_bytes(length);
    if length > MAX_MESSAGE {
        return None;
    }
    let mut message = vec![0; length as usize];
    input.read_exact(&mut message).ok()?;
    serde_json::from_slice(&message).ok()
}

fn write_message(output: &mut impl Write, message: &Value) -> std::io::Result<()> {
    let message = serde_json::to_vec(message)?;
    let length = u32::try_from(message.len()).map_err(std::io::Error::other)?;
    output.write_all(&length.to_le_bytes())?;
    output.write_all(&message)?;
    output.flush()
}

/// The answer to one request of the extension, without a PIN store.
#[cfg(test)]
fn answer(backend: &dyn Backend, request: &Value) -> Value {
    answer_with_pin(backend, None, request)
}

/// The answer to one request of the extension.
fn answer_with_pin(backend: &dyn Backend, pin: Option<&PinStore>, request: &Value) -> Value {
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let result = match text("type") {
        "logins" => logins(backend, text("url")),
        "fill" => fill(
            backend,
            &AccountId::new(text("account")),
            &ItemId(text("id").into()),
            text("url"),
        ),
        "check" => check(backend, text("url"), text("username"), text("password")),
        "save" => save(
            backend,
            text("url"),
            text("username"),
            text("password"),
            (!text("id").is_empty())
                .then(|| (AccountId::new(text("account")), ItemId(text("id").into()))),
        ),
        "passkeys" => passkeys::list(backend, pin, request),
        "passkey-get" => passkeys::sign_in(backend, pin, request),
        "passkey-check" => passkeys::check(backend, pin, request),
        "passkey-create" => passkeys::create(backend, pin, request),
        // only whether this program answers
        "hello" => Ok(json!({})),
        other => Err(Refusal::Request(format!("unknown request {other:?}"))),
    };
    result.unwrap_or_else(|refusal| match refusal {
        Refusal::Locked => json!({ "error": "locked" }),
        Refusal::PinRequired => json!({
            "error": "pin-required",
            "message": "Set a PIN in Fastwarden Settings > Accounts to verify passkeys.",
        }),
        Refusal::WrongPin { left } => json!({
            "error": "wrong-pin",
            "left": left,
            "message": if left == 1 {
                "Wrong PIN. 1 try left.".to_string()
            } else {
                format!("Wrong PIN. {left} tries left.")
            },
        }),
        Refusal::NoPin => json!({
            "error": "no-pin",
            "message": "Too many wrong PINs. The PIN was removed.",
        }),
        Refusal::Request(message) => json!({ "error": "request", "message": message }),
        Refusal::Backend(error) => json!({ "error": "backend", "message": error.to_string() }),
    })
}

enum Refusal {
    /// No account is unlocked.
    Locked,
    /// Passkey verification needs a PIN, and none is set.
    PinRequired,
    /// The PIN given didn't match.
    WrongPin {
        left: u8,
    },
    /// Too many wrong PINs removed it.
    NoPin,
    Request(String),
    Backend(rbw_desktop_core::Error),
}

impl From<rbw_desktop_core::Error> for Refusal {
    fn from(error: rbw_desktop_core::Error) -> Self {
        Self::Backend(error)
    }
}

fn unlocked(backend: &dyn Backend) -> Result<Vec<AccountId>, Refusal> {
    let accounts: Vec<_> = backend
        .accounts()?
        .into_iter()
        .filter(|account| account.state == LockState::Unlocked)
        .map(|account| account.id)
        .collect();
    if accounts.is_empty() {
        return Err(Refusal::Locked);
    }
    Ok(accounts)
}

/// The logins for the page, without their secrets.
fn logins(backend: &dyn Backend, url: &str) -> Result<Value, Refusal> {
    let page = host_from_uri(url).ok_or_else(|| Refusal::Request("not a website".into()))?;
    let mut found = vec![];
    for account in unlocked(backend)? {
        for item in backend.items(&account)? {
            if item.kind == ItemKind::Login
                && item.websites.iter().any(|site| same_site(&page, site))
            {
                found.push(json!({
                    "account": account.profile(),
                    "id": item.id.0,
                    "name": item.name,
                    "username": item.subtitle.unwrap_or_default(),
                    "reprompt": item.reprompt,
                }));
            }
        }
    }
    Ok(json!({ "logins": found }))
}

/// A login's username, password and current verification code, for a
/// page its websites' rules let it be filled into.
fn fill(
    backend: &dyn Backend,
    account: &AccountId,
    item: &ItemId,
    url: &str,
) -> Result<Value, Refusal> {
    let (item, code) = backend.item_with_code(account, item)?;
    let ItemContent::Login(login) = item.data.content else {
        return Err(Refusal::Request("not a login".into()));
    };
    if !login.websites.iter().any(|website| fills(url, website)) {
        return Err(Refusal::Request("the login isn't for this page".into()));
    }
    backend.item_used(account, &item.id).ok();
    Ok(json!({
        "username": login.username,
        "password": login.password.expose(),
        "code": code.map(|code| code.code.expose().to_owned()),
    }))
}

/// The logins a login sent on the page would change: those with its
/// username whose websites' rules let them be filled into the page.
fn sent_login(
    backend: &dyn Backend,
    accounts: &[AccountId],
    url: &str,
    username: &str,
) -> Result<Vec<(AccountId, rbw_desktop_core::Item)>, Refusal> {
    let page = host_from_uri(url).ok_or_else(|| Refusal::Request("not a website".into()))?;
    let mut found = vec![];
    for account in accounts {
        for summary in backend.items(account)? {
            if summary.kind != ItemKind::Login
                || summary.subtitle.as_deref().unwrap_or_default() != username
                || !summary.websites.iter().any(|site| same_site(&page, site))
            {
                continue;
            }
            let item = backend.item(account, &summary.id)?;
            if let ItemContent::Login(login) = &item.data.content
                && login.websites.iter().any(|website| fills(url, website))
            {
                found.push((account.clone(), item));
            }
        }
    }
    Ok(found)
}

/// Whether a login sent on the page is new or changes one, and which.
fn check(
    backend: &dyn Backend,
    url: &str,
    username: &str,
    password: &str,
) -> Result<Value, Refusal> {
    let page = host_from_uri(url).ok_or_else(|| Refusal::Request("not a website".into()))?;
    if password.is_empty() {
        return Err(Refusal::Request("no password".into()));
    }
    let mut found = sent_login(backend, &unlocked(backend)?, url, username)?;
    // Which of several logins to change is the user's call, in the app.
    if found.len() > 1 {
        return Ok(json!({ "status": "several" }));
    }
    let Some((account, item)) = found.pop() else {
        return Ok(json!({ "status": "new", "name": page }));
    };
    let ItemContent::Login(login) = &item.data.content else {
        return Ok(json!({ "status": "several" }));
    };
    if login.password.expose() == password || !item.editable {
        return Ok(json!({ "status": "same" }));
    }
    Ok(json!({
        "status": "changed",
        "name": item.data.name,
        "account": account.profile(),
        "id": item.id.0,
    }))
}

/// Keeps a login sent on the page: in the login [`check`] named, as its
/// new password, else as a new login in the first unlocked account.
fn save(
    backend: &dyn Backend,
    url: &str,
    username: &str,
    password: &str,
    changing: Option<(AccountId, ItemId)>,
) -> Result<Value, Refusal> {
    let page = host_from_uri(url).ok_or_else(|| Refusal::Request("not a website".into()))?;
    if password.is_empty() {
        return Err(Refusal::Request("no password".into()));
    }
    let accounts = unlocked(backend)?;
    let found = sent_login(backend, &accounts, url, username)?;
    if let Some((account, id)) = changing {
        // still the one login the page's login changes
        let [(found_account, item)] = found.as_slice() else {
            return Err(Refusal::Request("the login changed meanwhile".into()));
        };
        if *found_account != account || item.id != id || !item.editable {
            return Err(Refusal::Request("the login changed meanwhile".into()));
        }
        let mut data = item.data.clone();
        if let ItemContent::Login(login) = &mut data.content {
            login.password = Secret::new(password);
        }
        backend.edit_item(&account, &id, &data)?;
        return Ok(json!({ "status": "updated", "name": data.name }));
    }
    if !found.is_empty() {
        return Err(Refusal::Request("there is a login for it already".into()));
    }
    let mut data = ItemData::new(ItemKind::Login);
    data.name = page.clone();
    if let ItemContent::Login(login) = &mut data.content {
        login.username = username.into();
        login.password = Secret::new(password);
        login.websites = vec![Website {
            uri: format!("https://{page}"),
            matching: None,
        }];
    }
    backend.create_item(&accounts[0], &data)?;
    Ok(json!({ "status": "created", "name": page }))
}

/// Whether a page and a login's website are the same site, as Bitwarden
/// matches by default: by the registered domain, ignoring subdomains.
fn same_site(page: &str, website: &str) -> bool {
    host_from_uri(website).is_some_and(|site| domain(&site) == domain(page))
}

/// Whether a website's rule lets its login be filled into the page at
/// `url`. The account's default rule is taken to be the domain.
fn fills(url: &str, website: &Website) -> bool {
    use rbw_desktop_core::UriMatch;
    let Some(page) = host_from_uri(url) else {
        return false;
    };
    match website.matching {
        None | Some(UriMatch::Domain) => same_site(&page, &website.uri),
        Some(UriMatch::Host) => {
            host_and_port(url).is_some_and(|page| host_and_port(&website.uri) == Some(page))
        }
        Some(UriMatch::StartsWith) => url.starts_with(website.uri.trim()),
        Some(UriMatch::Exact) => url == website.uri.trim(),
        // shortcut: no regular expressions without a regex crate; such
        // logins aren't filled, add the crate if one is missed.
        Some(UriMatch::RegularExpression | UriMatch::Never) => false,
    }
}

/// An address's host and port, the scheme's when it names none.
fn host_and_port(uri: &str) -> Option<(String, u16)> {
    let uri = uri.trim();
    let url = url::Url::parse(uri)
        .ok()
        .filter(|url| url.has_host())
        .or_else(|| url::Url::parse(&format!("https://{uri}")).ok())?;
    Some((
        url.host_str()?.to_ascii_lowercase(),
        url.port_or_known_default()?,
    ))
}

/// The domain a host is registered under, by the public suffix list with
/// its private part: each site on github.io is a domain of its own.
fn domain(host: &str) -> &str {
    psl::domain_str(host).unwrap_or(host)
}

/// Tells Zen and Firefox where this program is, for the extension. Call
/// once at start; it changes nothing that is already so.
pub fn register() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let manifest = json!({
        "name": HOST,
        "description": "Fastwarden",
        "path": exe,
        "type": "stdio",
        "allowed_extensions": [EXTENSION_ID],
    });
    let manifest = serde_json::to_string_pretty(&manifest).unwrap_or_default();
    for folder in manifest_folders(&exe) {
        let file = folder.join(format!("{HOST}.json"));
        let written = std::fs::read_to_string(&file).is_ok_and(|found| found == manifest)
            || std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::write(&file, &manifest))
                .inspect_err(|error| {
                    log::warn!(
                        "telling the browser about the app, {}: {error}",
                        file.display()
                    );
                })
                .is_ok();
        // the key too each time: it may have gone, or failed before
        #[cfg(windows)]
        if written {
            registry(&file);
        }
        #[cfg(not(windows))]
        let _ = written;
    }
}

/// Where the browsers look for the manifest: on Windows beside the app,
/// with the registry pointing at it.
fn manifest_folders(exe: &Path) -> Vec<PathBuf> {
    if cfg!(windows) {
        return exe.parent().map(Path::to_path_buf).into_iter().collect();
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return vec![];
    };
    if cfg!(target_os = "macos") {
        let support = home.join("Library/Application Support");
        vec![
            support.join("Mozilla/NativeMessagingHosts"),
            support.join("zen/NativeMessagingHosts"),
        ]
    } else {
        vec![
            home.join(".mozilla/native-messaging-hosts"),
            home.join(".zen/native-messaging-hosts"),
        ]
    }
}

#[cfg(windows)]
fn registry(file: &Path) {
    use std::os::windows::process::CommandExt as _;
    let key = format!(r"HKCU\Software\Mozilla\NativeMessagingHosts\{HOST}");
    let added = std::process::Command::new("reg")
        .args(["add", &key, "/ve", "/t", "REG_SZ", "/f", "/d"])
        .arg(file)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output();
    match added {
        Ok(output) if output.status.success() => {}
        Ok(output) => log::warn!("the browser's registry key: {}", output.status),
        Err(error) => log::warn!("the browser's registry key: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use rbw_desktop_core::FakeBackend;

    use super::*;

    #[test]
    fn domains_ignore_subdomains() {
        assert_eq!(domain("github.com"), "github.com");
        assert_eq!(domain("www.github.com"), "github.com");
        assert_eq!(domain("a.b.example.co.uk"), "example.co.uk");
        assert!(same_site("login.github.com", "https://github.com/login"));
        assert!(!same_site("github.io", "https://github.com"));
        assert!(!same_site("evilgithub.com", "https://github.com"));
        assert!(!same_site("evil.github.io", "https://me.github.io"));
        assert!(same_site("docs.me.github.io", "https://me.github.io"));
        assert_eq!(domain("github.io"), "github.io");
        assert!(!same_site(
            "a.someone.netlify.app",
            "https://other.netlify.app"
        ));
    }

    #[test]
    fn website_rules_decide_where_a_login_is_filled() {
        use rbw_desktop_core::UriMatch;
        let site = |uri: &str, matching| Website {
            uri: uri.into(),
            matching,
        };
        let page = "https://login.example.com/in";
        assert!(fills(page, &site("https://example.com", None)));
        assert!(!fills(
            page,
            &site("https://example.com", Some(UriMatch::Never))
        ));
        assert!(!fills(
            page,
            &site("https://example.com", Some(UriMatch::Host))
        ));
        assert!(fills(
            page,
            &site("https://login.example.com", Some(UriMatch::Host))
        ));
        assert!(fills(
            page,
            &site("https://login.example.com/", Some(UriMatch::StartsWith))
        ));
        assert!(!fills(
            page,
            &site("https://login.example.com/x", Some(UriMatch::Exact))
        ));
        let port = "https://example.com:9443/";
        assert!(!fills(
            port,
            &site("https://example.com:8443", Some(UriMatch::Host))
        ));
        assert!(fills(port, &site("example.com:9443", Some(UriMatch::Host))));
    }

    #[test]
    fn messages_go_both_ways() {
        let mut wire = vec![];
        write_message(&mut wire, &json!({ "type": "logins" })).unwrap();
        assert_eq!(
            read_message(&mut &wire[..]),
            Some(json!({ "type": "logins" }))
        );
        assert_eq!(read_message(&mut &u32::MAX.to_le_bytes()[..]), None);
    }

    fn unlocked_backend() -> (FakeBackend, AccountId) {
        let backend = FakeBackend::new();
        let account = AccountId::new("personal");
        backend
            .unlock(&account, &Secret::new(FakeBackend::PASSWORD))
            .unwrap();
        (backend, account)
    }

    #[test]
    fn a_locked_vault_answers_locked() {
        let answer = answer(
            &FakeBackend::new(),
            &json!({ "type": "logins", "url": "https://github.com/login" }),
        );
        assert_eq!(answer["error"], "locked");
    }

    #[test]
    fn the_page_finds_its_login_and_fills_it() {
        let (backend, _) = unlocked_backend();
        let found = answer(
            &backend,
            &json!({ "type": "logins", "url": "https://github.com/session" }),
        );
        let login = &found["logins"][0];
        assert_eq!(login["username"], "alexmartin");
        let filled = answer(
            &backend,
            &json!({ "type": "fill", "account": login["account"], "id": login["id"],
                     "url": "https://github.com/session" }),
        );
        assert_eq!(filled["username"], "alexmartin");
        let elsewhere = answer(
            &backend,
            &json!({ "type": "fill", "account": login["account"], "id": login["id"],
                     "url": "https://evil.example" }),
        );
        assert_eq!(elsewhere["error"], "request");
        assert!(!filled["password"].as_str().unwrap().is_empty());
    }

    #[test]
    fn a_new_login_is_saved_and_then_known() {
        let (backend, _) = unlocked_backend();
        let login = |kind: &str, password: &str, changing: &Value| {
            let mut request = json!({
                "type": kind,
                "url": "https://news.example.org/login",
                "username": "me",
                "password": password,
            });
            if let Some(id) = changing.get("id") {
                request["id"] = id.clone();
                request["account"] = changing["account"].clone();
            }
            answer(&backend, &request)
        };
        let none = json!({});
        assert_eq!(login("check", "one", &none)["status"], "new");
        assert_eq!(login("save", "one", &none)["status"], "created");
        assert_eq!(login("save", "one", &none)["error"], "request");
        assert_eq!(login("check", "one", &none)["status"], "same");
        let changed = login("check", "two", &none);
        assert_eq!(changed["status"], "changed");
        assert_eq!(login("save", "two", &changed)["status"], "updated");
        assert_eq!(login("check", "two", &none)["status"], "same");
    }
}
