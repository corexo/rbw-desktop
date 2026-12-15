//! Passkeys for the browser extension: this program is the authenticator,
//! and the private keys never go to the browser. The extension names the
//! page's address as the browser knows it, and the website's id is checked
//! against that; what the page signs in to is written here, not taken from
//! the page. When the user has set a PIN, it verifies the user for passkeys
//! unless the website discourages verification; the UV flag is set only when
//! the PIN checked out.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, EncodePublicKey as _};
use rbw_desktop_core::{
    AccountId, Backend, Error, ItemContent, ItemData, ItemId, ItemKind, ItemSummary, Passkey,
    PinStore, Secret, Website, format_time,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{Refusal, same_site, unlocked};

/// ECDSA with P-256 and SHA-256, the only kind Bitwarden keeps.
const ES256: i64 = -7;
// The authenticator data's flags: the person was there, and the passkey
// can be and is synced. VERIFIED is added only when the PIN checked out.
const PRESENT: u8 = 0x01 | 0x08 | 0x10;
const VERIFIED: u8 = 0x04;
const WITH_CREDENTIAL: u8 = 0x40;

fn verification_policy(request: &Value) -> &str {
    match text(request, "userVerification") {
        "required" => "required",
        "discouraged" => "discouraged",
        _ => "preferred",
    }
}

/// Whether the extension should ask for the PIN, tell the user to set one,
/// or proceed with a click.
fn pin_requirement(pin: Option<&PinStore>, request: &Value) -> &'static str {
    let uv = verification_policy(request);
    if uv == "discouraged" {
        return "none";
    }
    if pin.is_some_and(PinStore::is_set) {
        return "required";
    }
    if uv == "required" { "missing" } else { "none" }
}

/// Checks the PIN when verification is needed, returning whether the user
/// was verified (for the WebAuthn UV flag).
fn verify(pin: Option<&PinStore>, request: &Value) -> Result<bool, Refusal> {
    let uv = verification_policy(request);
    if uv == "discouraged" {
        return Ok(false);
    }
    let Some(store) = pin.filter(|store| store.is_set()) else {
        return if uv == "required" {
            Err(Refusal::PinRequired)
        } else {
            Ok(false)
        };
    };
    let given = text(request, "pin");
    if given.is_empty() {
        return refuse("enter your PIN");
    }
    match store.open(&Secret::new(given)) {
        Ok(_key) => Ok(true),
        Err(Error::WrongPin { left }) => Err(Refusal::WrongPin { left }),
        Err(Error::NoPin) => Err(Refusal::NoPin),
        Err(error) => Err(Refusal::Backend(error)),
    }
}

fn refuse<T>(message: &str) -> Result<T, Refusal> {
    Err(Refusal::Request(message.into()))
}

fn text<'a>(request: &'a Value, key: &str) -> &'a str {
    request.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').replace('+', "-");
    URL_SAFE_NO_PAD.decode(text.replace('/', "_")).ok()
}

fn encode(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The credential ids in a list of the request.
fn ids(request: &Value, key: &str) -> Vec<Vec<u8>> {
    let ids = request.get(key).and_then(Value::as_array);
    ids.into_iter()
        .flatten()
        .filter_map(|id| decode(id.as_str()?))
        .collect()
}

fn credential_id(passkey: &Passkey) -> Option<Vec<u8>> {
    match passkey.credential_id.strip_prefix("b64.") {
        Some(id) => decode(id),
        None => Some(
            uuid::Uuid::parse_str(&passkey.credential_id)
                .ok()?
                .as_bytes()
                .to_vec(),
        ),
    }
}

/// The page's origin and the website's id it may use: its host, or a
/// domain above it that isn't a public suffix.
struct Site {
    origin: String,
    rp_id: String,
}

impl Site {
    fn of(request: &Value) -> Result<Self, Refusal> {
        let Ok(url) = url::Url::parse(text(request, "url")) else {
            return refuse("not a website");
        };
        let Some(url::Host::Domain(host)) = url.host() else {
            return refuse("passkeys need a website with a name");
        };
        let local = host == "localhost" || host.ends_with(".localhost");
        if url.scheme() != "https" && !(url.scheme() == "http" && local) {
            return refuse("passkeys need a secure website");
        }
        let rp_id = match text(request, "rpId") {
            "" => host,
            rp_id => rp_id,
        };
        let above = host
            .strip_suffix(rp_id)
            .is_some_and(|below| below.ends_with('.'))
            && psl::domain_str(rp_id).is_some();
        if rp_id != host && !above {
            return refuse("the passkey isn't for this page");
        }
        Ok(Self {
            origin: url.origin().ascii_serialization(),
            rp_id: rp_id.into(),
        })
    }

    /// The client data, in the order and spelling WebAuthn gives it.
    fn client_data(&self, ceremony: &str, request: &Value) -> Result<String, Refusal> {
        let challenge = decode(text(request, "challenge")).filter(|bytes| !bytes.is_empty());
        let Some(challenge) = challenge else {
            return refuse("no challenge");
        };
        Ok(format!(
            r#"{{"type":"{ceremony}","challenge":"{}","origin":{},"crossOrigin":false}}"#,
            encode(challenge),
            json!(self.origin)
        ))
    }

    fn authenticator_data(&self, flags: u8, counter: u32) -> Vec<u8> {
        let mut data = Sha256::digest(&self.rp_id).to_vec();
        data.push(flags);
        data.extend(counter.to_be_bytes());
        data
    }
}

/// The vault's passkeys for the website, with the logins that hold them.
fn stored(
    backend: &dyn Backend,
    site: &Site,
) -> Result<Vec<(AccountId, ItemSummary, Passkey)>, Refusal> {
    let mut found = vec![];
    for account in unlocked(backend)? {
        for mut item in backend.items(&account)? {
            for passkey in std::mem::take(&mut item.passkeys) {
                if passkey.rp_id == site.rp_id {
                    found.push((account.clone(), item.clone(), passkey));
                }
            }
        }
    }
    Ok(found)
}

/// The passkeys the page can be signed in to with: those it names, or
/// those that need no username when it names none.
pub fn list(
    backend: &dyn Backend,
    pin: Option<&PinStore>,
    request: &Value,
) -> Result<Value, Refusal> {
    let site = Site::of(request)?;
    let allowed = ids(request, "allow");
    let passkeys: Vec<_> = stored(backend, &site)?
        .into_iter()
        .filter_map(|(account, item, passkey)| {
            let id = credential_id(&passkey)?;
            let usable = if allowed.is_empty() {
                passkey.discoverable == "true"
            } else {
                allowed.contains(&id)
            };
            usable.then(|| {
                let username = passkey.user_name.or(item.subtitle);
                json!({
                    "account": account.profile(),
                    "id": item.id.0,
                    "credentialId": encode(id),
                    "name": item.name,
                    "username": username.unwrap_or_default(),
                })
            })
        })
        .collect();
    Ok(json!({
        "rpId": site.rp_id,
        "pin": pin_requirement(pin, request),
        "passkeys": passkeys,
    }))
}

/// Signs in to the page with the passkey chosen.
pub fn sign_in(
    backend: &dyn Backend,
    pin: Option<&PinStore>,
    request: &Value,
) -> Result<Value, Refusal> {
    let site = Site::of(request)?;
    let client_data = site.client_data("webauthn.get", request)?;
    let wanted = decode(text(request, "credentialId"));
    let account = AccountId::new(text(request, "account"));
    let verified = verify(pin, request)?;
    let mut item = backend.item(&account, &ItemId(text(request, "id").into()))?;
    let ItemContent::Login(login) = &mut item.data.content else {
        return refuse("not a login");
    };
    let Some(passkey) = login
        .passkeys
        .iter_mut()
        .flatten()
        .find(|passkey| passkey.rp_id == site.rp_id && credential_id(passkey) == wanted)
    else {
        return refuse("the passkey is gone");
    };
    let key = decode(passkey.private_key.expose()).map(zeroize::Zeroizing::new);
    let Some(key) = key.and_then(|key| SigningKey::from_pkcs8_der(&key).ok()) else {
        return refuse("the passkey isn't one Fastwarden can use");
    };
    // As the official clients: a passkey that doesn't count stays at 0, and
    // one that does must have its new count saved before a website sees it.
    let mut counter: u32 = passkey.counter.parse().unwrap_or(0);
    let user_handle = passkey.user_handle.as_deref().and_then(decode).map(encode);
    if counter > 0 {
        counter = counter.saturating_add(1);
        passkey.counter = counter.to_string();
        backend.edit_item(&account, &item.id, &item.data)?;
    }
    let flags = PRESENT | if verified { VERIFIED } else { 0 };
    let data = site.authenticator_data(flags, counter);
    let signed = [&data[..], &Sha256::digest(&client_data)].concat();
    let signature: Signature = key.sign(&signed);
    backend.item_used(&account, &item.id).ok();
    Ok(json!({
        "credentialId": wanted.map(encode),
        "clientDataJSON": encode(client_data),
        "authenticatorData": encode(data),
        "signature": encode(signature.to_der()),
        "userHandle": user_handle,
    }))
}

/// Whether the vault has one of the passkeys the page excludes: the user
/// already has a passkey there.
fn excluded(backend: &dyn Backend, site: &Site, request: &Value) -> Result<bool, Refusal> {
    let excluded = ids(request, "exclude");
    Ok(stored(backend, site)?
        .iter()
        .filter_map(|(_, _, passkey)| credential_id(passkey))
        .any(|id| excluded.contains(&id)))
}

/// The page's logins a new passkey can go into. One with a passkey isn't
/// offered: the official clients use only a login's first.
fn hosts(
    backend: &dyn Backend,
    accounts: &[AccountId],
    site: &Site,
) -> Result<Vec<(AccountId, ItemSummary)>, Refusal> {
    let mut found = vec![];
    for account in accounts {
        found.extend(
            backend
                .items(account)?
                .into_iter()
                .filter(|item| {
                    item.kind == ItemKind::Login
                        && item.editable
                        && item.passkeys.is_empty()
                        && item
                            .websites
                            .iter()
                            .any(|website| same_site(&site.rp_id, website))
                })
                .map(|item| (account.clone(), item)),
        );
    }
    Ok(found)
}

/// What to ask before a passkey is made for the page: where it can go.
pub fn check(
    backend: &dyn Backend,
    pin: Option<&PinStore>,
    request: &Value,
) -> Result<Value, Refusal> {
    let site = Site::of(request)?;
    let algorithms = request.get("algorithms").and_then(Value::as_array);
    if algorithms.is_some_and(|known| !known.is_empty() && !known.contains(&json!(ES256))) {
        return refuse("the website takes no passkey Fastwarden can make");
    }
    let username = text(request, "userName");
    let mut logins = hosts(backend, &unlocked(backend)?, &site)?;
    // the user's own login first
    logins.sort_by_key(|(_, item)| item.subtitle.as_deref() != Some(username));
    let logins: Vec<_> = logins
        .into_iter()
        .map(|(account, item)| {
            json!({
                "account": account.profile(),
                "id": item.id.0,
                "name": item.name,
                "username": item.subtitle.unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({
        "rpId": site.rp_id,
        "pin": pin_requirement(pin, request),
        "excluded": excluded(backend, &site, request)?,
        "logins": logins,
    }))
}

/// Puts a passkey into a login just read, which may have got one since it
/// was listed, or have some that couldn't be read: those stay.
fn add(data: &mut ItemData, passkey: Passkey) -> Result<(), Refusal> {
    match &mut data.content {
        ItemContent::Login(login) if login.passkeys.as_ref().is_some_and(Vec::is_empty) => {
            login.passkeys = Some(vec![passkey]);
            Ok(())
        }
        _ => refuse("the login has a passkey already"),
    }
}

/// Makes a passkey for the page and saves it, in the login chosen or in a
/// new one. The page gets it only once the server has it.
pub fn create(
    backend: &dyn Backend,
    pin: Option<&PinStore>,
    request: &Value,
) -> Result<Value, Refusal> {
    let site = Site::of(request)?;
    let client_data = site.client_data("webauthn.create", request)?;
    let user_handle = decode(text(request, "userId"));
    let Some(user_handle) = user_handle.filter(|id| (1..=64).contains(&id.len())) else {
        return refuse("no user id");
    };
    if excluded(backend, &site, request)? {
        return refuse("there is a passkey for it already");
    }
    let verified = verify(pin, request)?;
    let some = |key| Some(text(request, key).to_owned()).filter(|text| !text.is_empty());

    let key = p256::SecretKey::generate();
    let public = key.public_key();
    let (Ok(private), Ok(public_der)) = (key.to_pkcs8_der(), public.to_public_key_der()) else {
        return refuse("the passkey couldn't be made");
    };
    let id = uuid::Uuid::new_v4();
    let passkey = Passkey {
        credential_id: id.to_string(),
        key_type: "public-key".into(),
        key_algorithm: "ECDSA".into(),
        key_curve: "P-256".into(),
        private_key: Secret::new(encode(private.as_bytes())),
        rp_id: site.rp_id.clone(),
        user_handle: Some(encode(user_handle)),
        user_name: some("userName"),
        counter: "0".into(),
        rp_name: some("rpName"),
        user_display_name: some("userDisplayName"),
        discoverable: "true".into(),
        creation_date: format_time(std::time::SystemTime::now()),
    };

    let accounts = unlocked(backend)?;
    if text(request, "id").is_empty() {
        let mut data = ItemData::new(ItemKind::Login);
        data.name = some("rpName").unwrap_or_else(|| site.rp_id.clone());
        if let ItemContent::Login(login) = &mut data.content {
            login.username = text(request, "userName").into();
            login.websites = vec![Website {
                uri: site.origin.clone(),
                matching: None,
            }];
            login.passkeys = Some(vec![passkey]);
        }
        backend.create_item(&accounts[0], &data)?;
    } else {
        let (account, item) = (text(request, "account"), text(request, "id"));
        let Some((account, item)) = hosts(backend, &accounts, &site)?
            .into_iter()
            .find(|(found, summary)| found.profile() == account && summary.id.0 == item)
        else {
            return refuse("the login changed meanwhile");
        };
        let mut data = backend.item(&account, &item.id)?.data;
        add(&mut data, passkey)?;
        backend.edit_item(&account, &item.id, &data)?;
    }

    let point = public.to_sec1_point(false);
    let flags = PRESENT | WITH_CREDENTIAL | if verified { VERIFIED } else { 0 };
    let mut data = site.authenticator_data(flags, 0);
    // No model: the zeros say it isn't told, as without an attestation.
    data.extend([0; 16]);
    data.extend([0, 16]);
    data.extend(id.as_bytes());
    // The public key as COSE: an EC2 key for ES256 on P-256, its x and y.
    data.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
    data.extend(point.x().into_iter().flatten());
    data.extend([0x22, 0x58, 0x20]);
    data.extend(point.y().into_iter().flatten());
    // CBOR of {fmt: "none", attStmt: {}, authData: data}
    let mut attestation = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58".to_vec();
    attestation.push(u8::try_from(data.len()).expect("always 148 bytes"));
    attestation.extend(&data);
    Ok(json!({
        "credentialId": encode(id.as_bytes()),
        "clientDataJSON": encode(client_data),
        "attestationObject": encode(attestation),
        "authenticatorData": encode(data),
        "publicKey": encode(public_der.as_bytes()),
        "publicKeyAlgorithm": ES256,
        "transports": ["internal", "hybrid"],
    }))
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier as _;
    use p256::pkcs8::DecodePublicKey as _;
    use rbw_desktop_core::FakeBackend;

    use super::super::{answer, answer_with_pin};
    use super::*;

    const CHALLENGE: &str = "Y2hhbGxlbmdl";

    fn backend() -> FakeBackend {
        let backend = FakeBackend::new();
        backend
            .unlock(
                &AccountId::new("personal"),
                &Secret::new(FakeBackend::PASSWORD),
            )
            .unwrap();
        backend
    }

    fn with(mut request: Value, more: &Value) -> Value {
        for (key, value) in more.as_object().unwrap() {
            request[key] = value.clone();
        }
        request
    }

    fn new(more: &Value) -> Value {
        with(
            json!({
                "type": "passkey-create", "url": "https://login.example.org/new", "rpId": "example.org",
                "rpName": "Example", "userId": "dXNlcg", "userName": "me", "challenge": CHALLENGE,
            }),
            more,
        )
    }

    /// Signs in and checks the signature as the website would.
    fn signs_in(backend: &FakeBackend, made: &Value, passkey: &Value) -> Value {
        let signed = answer(
            backend,
            &with(
                json!({ "type": "passkey-get", "url": "https://example.org/", "rpId": "example.org",
                        "challenge": CHALLENGE }),
                passkey,
            ),
        );
        let bytes = |key: &str| decode(signed[key].as_str().unwrap()).unwrap();
        let client_data = bytes("clientDataJSON");
        assert_eq!(
            String::from_utf8(client_data.clone()).unwrap(),
            r#"{"type":"webauthn.get","challenge":"Y2hhbGxlbmdl","origin":"https://example.org","crossOrigin":false}"#
        );
        let data = bytes("authenticatorData");
        assert_eq!(data[..32], Sha256::digest("example.org")[..]);
        assert_eq!(data[32], 0x19);
        let key = VerifyingKey::from_public_key_der(
            &decode(made["publicKey"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        let message = [&data[..], &Sha256::digest(client_data)].concat();
        key.verify(&message, &Signature::from_der(&bytes("signature")).unwrap())
            .unwrap();
        signed
    }

    #[test]
    fn a_passkey_is_made_and_signs_in() {
        let backend = backend();
        let made = answer(&backend, &new(&json!({})));
        let attestation = decode(made["attestationObject"].as_str().unwrap()).unwrap();
        let data = decode(made["authenticatorData"].as_str().unwrap()).unwrap();
        assert_eq!(data.len(), 148);
        assert_eq!(data[32], 0x59);
        assert!(attestation.ends_with(&data));

        let found = answer(
            &backend,
            &json!({ "type": "passkeys", "url": "https://example.org/", "allow": [] }),
        );
        let passkey = &found["passkeys"][0];
        assert_eq!(passkey["username"], "me");
        assert_eq!(passkey["name"], "Example");
        assert_eq!(passkey["credentialId"], made["credentialId"]);
        let signed = signs_in(&backend, &made, passkey);
        assert_eq!(signed["userHandle"], "dXNlcg");

        // named by the page, or another one
        for (allowed, count) in [(made["credentialId"].clone(), 1), (json!("AAAA"), 0)] {
            let found = answer(
                &backend,
                &json!({ "type": "passkeys", "url": "https://example.org/", "allow": [allowed] }),
            );
            assert_eq!(found["passkeys"].as_array().unwrap().len(), count);
        }

        // the website excludes it: there is no second one
        let again = json!({ "exclude": [made["credentialId"]] });
        let checked = answer(
            &backend,
            &with(new(&again), &json!({ "type": "passkey-check" })),
        );
        assert_eq!(checked["excluded"], true);
        assert_eq!(answer(&backend, &new(&again))["error"], "request");
    }

    #[test]
    fn a_passkey_goes_into_the_login_chosen() {
        let backend = backend();
        let github = json!({ "url": "https://github.com/settings", "rpId": "github.com",
                             "userName": "alexmartin" });
        let check = with(new(&github), &json!({ "type": "passkey-check" }));
        let login = answer(&backend, &check)["logins"][0].clone();
        assert_eq!(login["username"], "alexmartin");
        let chosen = json!({ "account": login["account"], "id": login["id"] });
        let (account, id) = (
            AccountId::new("personal"),
            ItemId(login["id"].as_str().unwrap().into()),
        );
        let before = backend.item(&account, &id).unwrap();

        // another website can't put one there
        assert_eq!(answer(&backend, &new(&chosen))["error"], "request");
        let made = answer(&backend, &with(new(&github), &chosen));
        assert!(made["credentialId"].is_string(), "{made}");
        let after = backend.item(&account, &id).unwrap();
        let (ItemContent::Login(before), ItemContent::Login(after)) =
            (before.data.content, after.data.content)
        else {
            panic!("not logins");
        };
        assert_eq!(after.password, before.password);
        assert_eq!(after.passkeys.unwrap().len(), 1);
        // it has one now
        let left = answer(&backend, &check)["logins"].clone();
        assert!(
            left.as_array()
                .unwrap()
                .iter()
                .all(|it| it["id"] != login["id"])
        );
    }

    #[test]
    fn a_passkey_never_replaces_one() {
        let mut data = ItemData::new(ItemKind::Login);
        let mut with = |passkeys| {
            if let ItemContent::Login(login) = &mut data.content {
                login.passkeys = passkeys;
            }
            let before = data.clone();
            let added = add(&mut data, Passkey::default()).is_ok();
            assert_eq!(added, data != before);
            added
        };
        assert!(with(Some(vec![])));
        // saved meanwhile by another client, or not readable
        assert!(!with(Some(vec![Passkey::default()])));
        assert!(!with(None));
    }

    #[test]
    fn a_passkey_that_counts_goes_on_counting() {
        let backend = backend();
        let made = answer(&backend, &new(&json!({})));
        let found = answer(
            &backend,
            &json!({ "type": "passkeys", "url": "https://example.org/" }),
        );
        let passkey = &found["passkeys"][0];
        let account = AccountId::new("personal");
        let id = ItemId(passkey["id"].as_str().unwrap().into());
        let mut data = backend.item(&account, &id).unwrap().data;
        if let ItemContent::Login(login) = &mut data.content {
            login.passkeys.as_mut().unwrap()[0].counter = "7".into();
        }
        backend.edit_item(&account, &id, &data).unwrap();
        for count in [8, 9] {
            let signed = signs_in(&backend, &made, passkey);
            let data = decode(signed["authenticatorData"].as_str().unwrap()).unwrap();
            assert_eq!(data[33..37], u32::to_be_bytes(count));
        }
    }

    #[test]
    fn only_the_page_s_own_website_id_counts() {
        let allowed =
            |url: &str, rp_id: &str| Site::of(&json!({ "url": url, "rpId": rp_id })).is_ok();
        assert!(allowed("https://example.org/", ""));
        assert!(allowed("https://a.b.example.org/", "example.org"));
        assert!(allowed("https://me.github.io/", "me.github.io"));
        assert!(allowed("http://localhost:8080/", "localhost"));
        for (url, rp_id) in [
            ("https://example.org/", "a.example.org"),
            ("https://evilexample.org/", "example.org"),
            ("https://example.org/", "org"),
            ("https://example.co.uk/", "co.uk"),
            ("https://me.github.io/", "github.io"),
            ("http://example.org/", "example.org"),
            ("https://192.168.0.1/", ""),
            ("https://192.168.0.1/", "0.1"),
            ("file:///etc/hosts", ""),
            ("", ""),
        ] {
            assert!(!allowed(url, rp_id), "{url} {rp_id}");
        }
    }

    #[test]
    fn ids_are_uuids_or_base64() {
        let id = |id: &str| {
            credential_id(&Passkey {
                credential_id: id.into(),
                ..Passkey::default()
            })
        };
        assert_eq!(
            id("00112233-4455-6677-8899-aabbccddeeff").unwrap()[..4],
            [0x00, 0x11, 0x22, 0x33]
        );
        assert_eq!(id("b64._-8").unwrap(), [0xff, 0xef]);
        assert_eq!(id("nonsense"), None);
    }

    #[test]
    fn pin_verifies_passkeys_when_set() {
        let backend = backend();
        let dir = std::env::temp_dir().join(format!("fw-passkey-pin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = PinStore::new(&dir);

        // Without a PIN: required is refused, preferred works unverified.
        let req_check = with(
            new(&json!({ "userVerification": "required" })),
            &json!({ "type": "passkey-check" }),
        );
        assert_eq!(
            answer_with_pin(&backend, Some(&store), &req_check)["pin"],
            "missing"
        );
        assert_eq!(
            answer_with_pin(
                &backend,
                Some(&store),
                &new(&json!({ "userVerification": "required" }))
            )["error"],
            "pin-required"
        );

        // With a PIN set: preferred and required need it, discouraged does not.
        store.set(&Secret::new("123456")).unwrap();
        assert_eq!(
            answer_with_pin(&backend, Some(&store), &req_check)["pin"],
            "required"
        );
        assert_eq!(
            answer_with_pin(
                &backend,
                Some(&store),
                &with(
                    new(&json!({ "userVerification": "discouraged" })),
                    &json!({ "type": "passkey-check" })
                )
            )["pin"],
            "none"
        );
        // Empty PIN does not burn a try; wrong PIN does.
        assert_eq!(
            answer_with_pin(&backend, Some(&store), &new(&json!({})))["error"],
            "request"
        );
        let wrong = answer_with_pin(&backend, Some(&store), &new(&json!({ "pin": "000000" })));
        assert_eq!(wrong["error"], "wrong-pin");
        assert_eq!(wrong["left"], 4);

        // Correct PIN creates with UV flag set (0x5d).
        let made = answer_with_pin(&backend, Some(&store), &new(&json!({ "pin": "123456" })));
        let create_data = decode(made["authenticatorData"].as_str().unwrap()).unwrap();
        assert_eq!(create_data[32], 0x5d);

        let found = answer_with_pin(
            &backend,
            Some(&store),
            &json!({ "type": "passkeys", "url": "https://example.org/", "allow": [] }),
        );
        assert_eq!(found["pin"], "required");
        let passkey = &found["passkeys"][0];

        // Sign in with wrong PIN fails; with right PIN succeeds and sets UV (0x1d).
        let get = with(
            json!({ "type": "passkey-get", "url": "https://example.org/", "rpId": "example.org",
                    "challenge": CHALLENGE }),
            passkey,
        );
        let wrong_get = answer_with_pin(
            &backend,
            Some(&store),
            &with(get.clone(), &json!({ "pin": "999999" })),
        );
        assert_eq!(wrong_get["error"], "wrong-pin");
        assert_eq!(wrong_get["left"], 4);

        let signed = answer_with_pin(
            &backend,
            Some(&store),
            &with(get.clone(), &json!({ "pin": "123456" })),
        );
        let get_data = decode(signed["authenticatorData"].as_str().unwrap()).unwrap();
        assert_eq!(get_data[32], 0x1d);

        // Discouraged signs in without PIN and with UV=0 (0x19).
        let unverified = answer_with_pin(
            &backend,
            Some(&store),
            &with(get, &json!({ "userVerification": "discouraged" })),
        );
        let unverified_data = decode(unverified["authenticatorData"].as_str().unwrap()).unwrap();
        assert_eq!(unverified_data[32], 0x19);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
