//! The browser extension's way to the vault: Zen (and Firefox) start this
//! program through native messaging, with the extension's id among its
//! arguments, and talk to it on its standard input and output. It answers
//! with what rbw-agent has unlocked, so the browser asks for no password of
//! its own. Only the extension named in the manifest written here can start
//! it this way.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rbw_desktop_core::{
    AccountId, Backend, ItemContent, ItemData, ItemId, ItemKind, LockState, Secret, Website,
    host_from_uri,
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
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    while let Some(request) = read_message(&mut input) {
        let answer = match &backend {
            Ok(backend) => answer(backend, &request),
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

/// The answer to one request of the extension.
fn answer(backend: &dyn Backend, request: &Value) -> Value {
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let result = match text("type") {
        "logins" => logins(backend, text("url")),
        "fill" => fill(
            backend,
            &AccountId::new(text("account")),
            &ItemId(text("id").into()),
            text("url"),
        ),
        "check" => saving(
            backend,
            text("url"),
            text("username"),
            text("password"),
            false,
        ),
        "save" => saving(
            backend,
            text("url"),
            text("username"),
            text("password"),
            true,
        ),
        other => Err(Refusal::Request(format!("unknown request {other:?}"))),
    };
    result.unwrap_or_else(|refusal| match refusal {
        Refusal::Locked => json!({ "error": "locked" }),
        Refusal::Request(message) => json!({ "error": "request", "message": message }),
        Refusal::Backend(error) => json!({ "error": "backend", "message": error.to_string() }),
    })
}

enum Refusal {
    /// No account is unlocked.
    Locked,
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

/// Whether a login sent on the page is new or changed, and with `save`,
/// keeps it: a changed password goes into the login with its username,
/// anything else becomes a new login in the first unlocked account.
fn saving(
    backend: &dyn Backend,
    url: &str,
    username: &str,
    password: &str,
    save: bool,
) -> Result<Value, Refusal> {
    let page = host_from_uri(url).ok_or_else(|| Refusal::Request("not a website".into()))?;
    if password.is_empty() {
        return Err(Refusal::Request("no password".into()));
    }
    let accounts = unlocked(backend)?;
    let mut same = vec![];
    for account in &accounts {
        for summary in backend.items(account)? {
            if summary.kind == ItemKind::Login
                && summary.subtitle.as_deref().unwrap_or_default() == username
                && summary.websites.iter().any(|site| same_site(&page, site))
            {
                same.push((account, summary));
            }
        }
    }
    // Which of several logins with the username to change is the user's
    // call, in the app.
    if same.len() > 1 {
        return Ok(json!({ "status": "several" }));
    }
    if let Some((account, summary)) = same.pop() {
        let mut data = backend.item(account, &summary.id)?.data;
        let ItemContent::Login(login) = &mut data.content else {
            return Ok(json!({ "status": "several" }));
        };
        if login.password.expose() == password || !summary.editable {
            return Ok(json!({ "status": "same" }));
        }
        if !save {
            return Ok(json!({ "status": "changed", "name": summary.name }));
        }
        login.password = Secret::new(password);
        backend.edit_item(account, &summary.id, &data)?;
        return Ok(json!({ "status": "updated", "name": summary.name }));
    }
    if !save {
        return Ok(json!({ "status": "new", "name": page }));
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
/// matches by default: by the domain, ignoring subdomains.
fn same_site(page: &str, website: &str) -> bool {
    host_from_uri(website).is_some_and(|site| domain(&site) == domain(page))
}

/// Whether a website's rule lets its login be filled into the page at
/// `url`. The account's default rule is taken to be the domain.
fn fills(url: &str, website: &rbw_desktop_core::Website) -> bool {
    use rbw_desktop_core::UriMatch;
    let Some(page) = host_from_uri(url) else {
        return false;
    };
    match website.matching {
        None | Some(UriMatch::Domain) => same_site(&page, &website.uri),
        Some(UriMatch::Host) => host_from_uri(&website.uri).is_some_and(|host| host == page),
        Some(UriMatch::StartsWith) => url.starts_with(website.uri.trim()),
        Some(UriMatch::Exact) => url == website.uri.trim(),
        // shortcut: no regular expressions without a regex crate; such
        // logins aren't filled, add the crate if one is missed.
        Some(UriMatch::RegularExpression | UriMatch::Never) => false,
    }
}

/// Endings under which anyone gets a site of their own, as the public
/// suffix list's private part has them: each site is a domain of its own.
const SHARED: &[&str] = &[
    "github.io",
    "gitlab.io",
    "netlify.app",
    "vercel.app",
    "pages.dev",
    "workers.dev",
    "herokuapp.com",
    "azurewebsites.net",
    "cloudfront.net",
    "blogspot.com",
    "web.app",
    "firebaseapp.com",
    "appspot.com",
    "onrender.com",
    "fly.dev",
    "ngrok.io",
    "ngrok-free.app",
];

/// The domain a host is registered under.
// shortcut: guesses two-part endings (co.uk, com.au) by their length and
// knows the shared endings above, instead of the whole public suffix list;
// add the list if a site is mismatched.
fn domain(host: &str) -> &str {
    let labels: Vec<_> = host.rsplitn(5, '.').collect();
    let shared = SHARED
        .iter()
        .find(|ending| host.ends_with(&format!(".{ending}")))
        .map(|ending| ending.split('.').count());
    let keep = match (shared, labels.as_slice()) {
        (Some(ending), _) => ending + 1,
        (None, [top, second, _, ..]) if top.len() == 2 && second.len() <= 3 => 3,
        _ => 2,
    }
    .min(labels.len());
    let cut: usize = labels.iter().take(keep).map(|label| label.len() + 1).sum();
    &host[host.len().saturating_sub(cut - 1)..]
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
        let login = |kind: &str, password: &str| {
            answer(
                &backend,
                &json!({
                    "type": kind,
                    "url": "https://news.example.org/login",
                    "username": "me",
                    "password": password,
                }),
            )
        };
        assert_eq!(login("check", "one")["status"], "new");
        assert_eq!(login("save", "one")["status"], "created");
        assert_eq!(login("check", "one")["status"], "same");
        assert_eq!(login("check", "two")["status"], "changed");
        assert_eq!(login("save", "two")["status"], "updated");
        assert_eq!(login("check", "two")["status"], "same");
    }
}
