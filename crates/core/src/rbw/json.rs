//! Items, folders and statuses in the JSON `rbw` reads and writes:
//! Bitwarden's item format, with secrets kept in [`Secret`]s.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{
    Card, CustomField, FieldValue, Folder, FolderId, Identity, Item, ItemContent, ItemData, ItemId,
    ItemKind, ItemSummary, Login, Passkey, Revision, Secret, Server, SshKey, SshKeySummary,
    UriMatch, VerificationCode, Website, ssh,
};

const LOGIN: u8 = 1;
const SECURE_NOTE: u8 = 2;
const CARD: u8 = 3;
const IDENTITY: u8 = 4;
const SSH_KEY: u8 = 5;

const EU_BASE_URL: &str = "https://api.bitwarden.eu";

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ItemJson {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(rename = "type")]
    ty: u8,
    name: Option<String>,
    #[serde(default)]
    notes: Option<Secret>,
    #[serde(default)]
    folder_id: Option<String>,
    // left out of an edit, the item stays in its organization
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
    // left out of an edit, it stays as it is
    #[serde(default, skip_serializing_if = "Option::is_none")]
    favorite: Option<bool>,
    #[serde(default = "yes", skip_serializing)]
    edit: bool,
    #[serde(default, skip_serializing)]
    reprompt: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    login: Option<LoginJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<CardJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<IdentityJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_key: Option<SshKeyJson>,
    #[serde(default)]
    fields: Vec<FieldJson>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision_date: Option<String>,
    // rbw item get --with-code: the login's current code
    #[serde(default, skip_serializing)]
    pub totp_code: Option<CodeJson>,
}

fn yes() -> bool {
    true
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LoginJson {
    username: Option<String>,
    #[serde(default)]
    password: Option<Secret>,
    #[serde(default)]
    totp: Option<Secret>,
    #[serde(default)]
    uris: Vec<UriJson>,
    // rbw's: whether the login has a code, in a list without secrets
    #[serde(default, skip_serializing)]
    has_totp: bool,
    // left out of an edit, they stay as they are
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fido2_credentials: Option<Vec<Passkey>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct UriJson {
    uri: Option<String>,
    #[serde(rename = "match")]
    matching: Option<u8>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CardJson {
    #[serde(default)]
    cardholder_name: Option<String>,
    brand: Option<String>,
    #[serde(default)]
    number: Option<Secret>,
    #[serde(default)]
    exp_month: Option<String>,
    #[serde(default)]
    exp_year: Option<String>,
    #[serde(default)]
    code: Option<Secret>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct IdentityJson {
    title: Option<String>,
    first_name: Option<String>,
    middle_name: Option<String>,
    last_name: Option<String>,
    address1: Option<String>,
    address2: Option<String>,
    address3: Option<String>,
    city: Option<String>,
    state: Option<String>,
    postal_code: Option<String>,
    country: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    username: Option<String>,
    ssn: Option<Secret>,
    license_number: Option<Secret>,
    passport_number: Option<Secret>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SshKeyJson {
    private_key: Option<Secret>,
    public_key: Option<String>,
    key_fingerprint: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct FieldJson {
    name: Option<String>,
    value: Option<Secret>,
    #[serde(rename = "type")]
    ty: u8,
    #[serde(default)]
    linked_id: Option<u16>,
}

const TEXT: u8 = 0;
const HIDDEN: u8 = 1;
const BOOLEAN: u8 = 2;
const LINKED: u8 = 3;

fn text(value: Option<String>) -> String {
    value.unwrap_or_default()
}

fn secret(value: Option<Secret>) -> Secret {
    value.unwrap_or_default()
}

// Bitwarden stores an empty value as null.
fn some(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

fn some_secret(value: &Secret) -> Option<Secret> {
    (!value.is_empty()).then(|| value.clone())
}

fn uri_match(id: u8) -> Option<UriMatch> {
    Some(match id {
        0 => UriMatch::Domain,
        1 => UriMatch::Host,
        2 => UriMatch::StartsWith,
        3 => UriMatch::Exact,
        4 => UriMatch::RegularExpression,
        5 => UriMatch::Never,
        _ => return None,
    })
}

fn uri_match_id(matching: UriMatch) -> u8 {
    match matching {
        UriMatch::Domain => 0,
        UriMatch::Host => 1,
        UriMatch::StartsWith => 2,
        UriMatch::Exact => 3,
        UriMatch::RegularExpression => 4,
        UriMatch::Never => 5,
    }
}

fn kind(ty: u8) -> Option<ItemKind> {
    Some(match ty {
        LOGIN => ItemKind::Login,
        SECURE_NOTE => ItemKind::SecureNote,
        CARD => ItemKind::Card,
        IDENTITY => ItemKind::Identity,
        SSH_KEY => ItemKind::SshKey,
        _ => return None,
    })
}

impl ItemJson {
    /// The item as the list shows it; `None` for kinds this version
    /// doesn't know.
    pub fn summary(self) -> Option<ItemSummary> {
        let kind = kind(self.ty)?;
        let modified = self.revision_date.as_deref().and_then(parse_time);
        let mut passkeys = vec![];
        let (subtitle, websites, has_code) = match kind {
            ItemKind::Login => {
                let login = self.login.unwrap_or_default();
                passkeys = login.fido2_credentials.unwrap_or_default();
                (
                    login.username,
                    login.uris.into_iter().filter_map(|uri| uri.uri).collect(),
                    login.has_totp,
                )
            }
            ItemKind::Card => (self.card.and_then(|card| card.brand), vec![], false),
            ItemKind::Identity => {
                // as Identity::full_name puts them together
                let name = self.identity.map(|identity| {
                    [
                        identity.first_name,
                        identity.middle_name,
                        identity.last_name,
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                });
                (name, vec![], false)
            }
            ItemKind::SshKey => (
                self.ssh_key
                    .and_then(|key| ssh::key_subtitle(key.public_key.as_deref()?)),
                vec![],
                false,
            ),
            ItemKind::SecureNote => (None, vec![], false),
        };
        Some(ItemSummary {
            id: ItemId(self.id.unwrap_or_default()),
            kind,
            name: text(self.name),
            subtitle: subtitle.filter(|subtitle| !subtitle.is_empty()),
            websites,
            folder: self.folder_id.map(FolderId),
            organization: self.organization_id,
            favorite: self.favorite.unwrap_or(false),
            has_code,
            editable: self.edit,
            reprompt: self.reprompt != 0,
            modified,
            passkeys,
        })
    }

    /// The SSH key this item holds, for the keys the agent serves.
    pub fn ssh_key(&self) -> Option<SshKeySummary> {
        let key = self.ssh_key.as_ref().filter(|_| self.ty == SSH_KEY)?;
        Some(SshKeySummary {
            item: ItemId(self.id.clone().unwrap_or_default()),
            name: self.name.clone().unwrap_or_default(),
            key_type: ssh::key_type(key.public_key.as_deref().unwrap_or_default()),
            fingerprint: key.key_fingerprint.clone().unwrap_or_default(),
            public_key: key.public_key.clone().unwrap_or_default(),
        })
    }

    pub fn item(self) -> Option<Item> {
        let content = match kind(self.ty)? {
            ItemKind::Login => {
                let login = self.login.unwrap_or_default();
                ItemContent::Login(Login {
                    username: text(login.username),
                    password: secret(login.password),
                    totp: secret(login.totp),
                    websites: login
                        .uris
                        .into_iter()
                        .filter_map(|uri| {
                            Some(Website {
                                uri: uri.uri?,
                                matching: uri.matching.and_then(uri_match),
                            })
                        })
                        .collect(),
                    // one that can't be sent back must not be lost in an edit
                    passkeys: login
                        .fido2_credentials
                        .filter(|passkeys| passkeys.iter().all(Passkey::complete)),
                })
            }
            ItemKind::SecureNote => ItemContent::SecureNote,
            ItemKind::Card => {
                let card = self.card.unwrap_or_default();
                ItemContent::Card(Card {
                    cardholder_name: text(card.cardholder_name),
                    brand: text(card.brand),
                    number: secret(card.number),
                    exp_month: text(card.exp_month),
                    exp_year: text(card.exp_year),
                    code: secret(card.code),
                })
            }
            ItemKind::Identity => {
                let identity = self.identity.unwrap_or_default();
                ItemContent::Identity(Identity {
                    title: text(identity.title),
                    first_name: text(identity.first_name),
                    middle_name: text(identity.middle_name),
                    last_name: text(identity.last_name),
                    address1: text(identity.address1),
                    address2: text(identity.address2),
                    address3: text(identity.address3),
                    city: text(identity.city),
                    state: text(identity.state),
                    postal_code: text(identity.postal_code),
                    country: text(identity.country),
                    phone: text(identity.phone),
                    email: text(identity.email),
                    username: text(identity.username),
                    ssn: secret(identity.ssn),
                    license_number: secret(identity.license_number),
                    passport_number: secret(identity.passport_number),
                })
            }
            ItemKind::SshKey => {
                let key = self.ssh_key.unwrap_or_default();
                ItemContent::SshKey(SshKey {
                    private_key: secret(key.private_key),
                    public_key: text(key.public_key),
                    fingerprint: text(key.key_fingerprint),
                })
            }
        };
        let fields = self
            .fields
            .into_iter()
            .map(|field| CustomField {
                name: text(field.name),
                value: match field.ty {
                    HIDDEN => FieldValue::Hidden(secret(field.value)),
                    BOOLEAN => FieldValue::Boolean(
                        field.value.is_some_and(|value| value.expose() == "true"),
                    ),
                    LINKED => FieldValue::Linked(field.linked_id.unwrap_or_default()),
                    _ => FieldValue::Text(
                        field
                            .value
                            .map(|value| value.expose().to_string())
                            .unwrap_or_default(),
                    ),
                },
            })
            .collect();
        Some(Item {
            id: ItemId(self.id.unwrap_or_default()),
            data: ItemData {
                name: text(self.name),
                folder: self.folder_id.map(FolderId),
                notes: secret(self.notes),
                fields,
                content,
                revision: self.revision_date.map(Revision),
            },
            organization: self.organization_id,
            favorite: self.favorite.unwrap_or(false),
            editable: self.edit,
            reprompt: self.reprompt != 0,
        })
    }

    /// The item to send to `rbw item create` or `rbw item edit`.
    pub fn from_data(data: &ItemData) -> Self {
        let mut item = Self {
            ty: match data.content.kind() {
                ItemKind::Login => LOGIN,
                ItemKind::SecureNote => SECURE_NOTE,
                ItemKind::Card => CARD,
                ItemKind::Identity => IDENTITY,
                ItemKind::SshKey => SSH_KEY,
            },
            name: Some(data.name.clone()),
            notes: some_secret(&data.notes),
            folder_id: data.folder.as_ref().map(|folder| folder.0.clone()),
            edit: true,
            fields: data.fields.iter().map(field_json).collect(),
            revision_date: data.revision.as_ref().map(|revision| revision.0.clone()),
            ..Self::default()
        };
        match &data.content {
            ItemContent::Login(login) => {
                item.login = Some(LoginJson {
                    username: some(&login.username),
                    password: some_secret(&login.password),
                    totp: some_secret(&login.totp),
                    uris: login
                        .websites
                        .iter()
                        .map(|website| UriJson {
                            uri: Some(website.uri.clone()),
                            matching: website.matching.map(uri_match_id),
                        })
                        .collect(),
                    has_totp: false,
                    fido2_credentials: login.passkeys.clone(),
                });
            }
            ItemContent::SecureNote => {}
            ItemContent::Card(card) => {
                item.card = Some(CardJson {
                    cardholder_name: some(&card.cardholder_name),
                    brand: some(&card.brand),
                    number: some_secret(&card.number),
                    exp_month: some(&card.exp_month),
                    exp_year: some(&card.exp_year),
                    code: some_secret(&card.code),
                });
            }
            ItemContent::Identity(identity) => {
                item.identity = Some(IdentityJson {
                    title: some(&identity.title),
                    first_name: some(&identity.first_name),
                    middle_name: some(&identity.middle_name),
                    last_name: some(&identity.last_name),
                    address1: some(&identity.address1),
                    address2: some(&identity.address2),
                    address3: some(&identity.address3),
                    city: some(&identity.city),
                    state: some(&identity.state),
                    postal_code: some(&identity.postal_code),
                    country: some(&identity.country),
                    phone: some(&identity.phone),
                    email: some(&identity.email),
                    username: some(&identity.username),
                    ssn: some_secret(&identity.ssn),
                    license_number: some_secret(&identity.license_number),
                    passport_number: some_secret(&identity.passport_number),
                });
            }
            ItemContent::SshKey(key) => {
                item.ssh_key = Some(SshKeyJson {
                    private_key: some_secret(&key.private_key),
                    public_key: None,
                    key_fingerprint: None,
                });
            }
        }
        item
    }
}

fn field_json(field: &CustomField) -> FieldJson {
    let (ty, value, linked_id) = match &field.value {
        FieldValue::Text(text) => (TEXT, some(text).map(Secret::new), None),
        FieldValue::Hidden(value) => (HIDDEN, some_secret(value), None),
        FieldValue::Boolean(value) => (BOOLEAN, Some(Secret::new(value.to_string())), None),
        FieldValue::Linked(id) => (LINKED, None, Some(*id)),
    };
    FieldJson {
        name: some(&field.name),
        value,
        ty,
        linked_id,
    }
}

/// JSON for `rbw`'s stdin, written into a buffer of the right size from the
/// start, so that no copy of a secret is left behind by its growing.
pub fn to_stdin(value: &impl serde::Serialize) -> crate::Result<zeroize::Zeroizing<Vec<u8>>> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let invalid = |error: serde_json::Error| crate::Error::Other(error.to_string());
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_err(invalid)?;
    let mut buffer = zeroize::Zeroizing::new(Vec::with_capacity(count.0));
    serde_json::to_writer(&mut *buffer, value).map_err(invalid)?;
    Ok(buffer)
}

#[derive(serde::Deserialize)]
pub struct FolderJson {
    id: String,
    name: String,
}

impl From<FolderJson> for Folder {
    fn from(folder: FolderJson) -> Self {
        Self {
            id: FolderId(folder.id),
            name: folder.name,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeJson {
    code: Secret,
    period: u64,
    expires_at: u64,
}

impl From<CodeJson> for VerificationCode {
    fn from(code: CodeJson) -> Self {
        Self {
            code: code.code,
            period: Duration::from_secs(code.period),
            expires_at: UNIX_EPOCH + Duration::from_secs(code.expires_at),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusJson {
    pub status: String,
    pub server_url: Option<String>,
    pub user_email: Option<String>,
    #[serde(default)]
    pub last_sync: Option<String>,
    pub touch_id: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileJson {
    pub profile: Option<String>,
    pub user_email: Option<String>,
    pub server_url: Option<String>,
}

/// A profile with its status, as `rbw profiles --json --status` lists it.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileStatusJson {
    pub profile: Option<String>,
    #[serde(flatten)]
    pub status: StatusJson,
}

pub fn server(base_url: Option<&str>) -> Server {
    match base_url.map(|url| url.trim_end_matches('/')) {
        None | Some("") => Server::BitwardenCom,
        Some(EU_BASE_URL) => Server::BitwardenEu,
        Some(url) => Server::SelfHosted(url.to_string()),
    }
}

/// The `base_url` rbw's configuration needs for a server; `None` for
/// bitwarden.com, its default.
pub fn base_url(server: &Server) -> Option<&str> {
    match server {
        Server::BitwardenCom => None,
        Server::BitwardenEu => Some(EU_BASE_URL),
        Server::SelfHosted(url) => Some(url),
    }
}

/// A time as RFC 3339 writes it, such as `2026-11-24T09:41:07Z` or
/// `2026-11-24T10:41:07+01:00`, with or without fractions of a second.
/// `None` for anything else, a day the month hasn't included, or a time
/// before 1970.
pub fn parse_time(text: &str) -> Option<SystemTime> {
    let (date, time) = text.split_once(['T', 't'])?;
    // the offset from UTC, in seconds east of it
    let (time, offset) = if let Some(time) = time.strip_suffix(['Z', 'z']) {
        (time, 0)
    } else {
        let at = time.rfind(['+', '-'])?;
        let (time, offset) = time.split_at(at);
        let east = offset.starts_with('+');
        let (hours, minutes) = offset[1..].split_once(':')?;
        let (hours, minutes) = (two_digits(hours)?, two_digits(minutes)?);
        if hours > 23 || minutes > 59 {
            return None;
        }
        let offset = hours * 3600 + minutes * 60;
        (time, if east { offset } else { -offset })
    };

    let mut date = date.splitn(3, '-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    let (time, fraction) = time.split_once('.').unwrap_or((time, "0"));
    if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut time = time.splitn(3, ':');
    let hour = two_digits(time.next()?)?;
    let minute = two_digits(time.next()?)?;
    let second = two_digits(time.next()?)?;
    if !(1..=12).contains(&month)
        || !(1..=days_in(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Howard Hinnant's days_from_civil
    let y = if month <= 2 {
        year.checked_sub(1)?
    } else {
        year
    };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era.checked_mul(146_097)?.checked_add(doe - 719_468)?;
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?
        .checked_sub(offset)?;
    Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?))
}

/// A time as Bitwarden writes it, in UTC: `2026-11-24T09:41:07.000Z`.
pub fn format_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (hour, minute, second) = (seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    // Howard Hinnant's civil_from_days
    let z = seconds / 86_400 + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z")
}

// Exactly two digits, as RFC 3339 writes the parts of a time.
fn two_digits(text: &str) -> Option<i64> {
    (text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn days_in(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_without_secrets() {
        let list: Vec<ItemJson> = serde_json::from_str(
            r#"[
            {"object":"item","id":"a","organizationId":null,"folderId":"f","type":1,"reprompt":0,
             "name":"GitHub","favorite":true,"edit":true,"revisionDate":"x","deletedDate":null,
             "login":{"username":"octo","uris":[{"match":null,"uri":"https://github.com"}],"hasTotp":true,
              "fido2Credentials":[{"credentialId":"c","rpId":"github.com","userName":null}]}},
            {"id":"b","organizationId":"o","type":3,"name":"Visa","favorite":false,"edit":false,
             "reprompt":1,"revisionDate":"2026-11-24T09:41:07.123Z","card":{"brand":"Visa"}},
            {"id":"c","type":4,"name":"Me","identity":{"title":null,"firstName":"Alex","middleName":null,"lastName":"Martin"}},
            {"id":"d","type":5,"name":"Laptop","sshKey":{"publicKey":"ssh-ed25519 AAAA","keyFingerprint":"SHA256:x"}},
            {"id":"e","type":9,"name":"From the future"}
            ]"#,
        )
        .unwrap();
        let summaries: Vec<_> = list.into_iter().filter_map(ItemJson::summary).collect();
        assert_eq!(summaries.len(), 4);
        let login = &summaries[0];
        assert_eq!(login.subtitle.as_deref(), Some("octo"));
        assert_eq!(login.websites, ["https://github.com"]);
        assert_eq!(login.folder, Some(FolderId("f".into())));
        assert_eq!(login.passkeys[0].rp_id, "github.com");
        assert!(login.passkeys[0].private_key.is_empty());
        assert!(login.has_code && login.favorite && login.editable);
        assert_eq!(summaries[1].subtitle.as_deref(), Some("Visa"));
        assert_eq!(summaries[1].organization.as_deref(), Some("o"));
        assert!(!summaries[1].editable && summaries[1].reprompt);
        assert!(!login.reprompt);
        assert_eq!(login.modified, None);
        assert_eq!(summaries[1].modified, parse_time("2026-11-24T09:41:07Z"));
        assert_eq!(summaries[2].subtitle.as_deref(), Some("Alex Martin"));
        assert_eq!(
            summaries[2].subtitle,
            Some(
                Identity {
                    first_name: "Alex".into(),
                    last_name: "Martin".into(),
                    ..Identity::default()
                }
                .full_name()
            )
        );
        assert_eq!(summaries[3].subtitle.as_deref(), Some("Ed25519 key"));
    }

    #[test]
    fn ssh_keys_with_their_type() {
        let list: Vec<ItemJson> = serde_json::from_str(
            r#"[
            {"id":"a","type":1,"name":"GitHub","login":{"username":"octo"}},
            {"id":"d","type":5,"name":"Laptop","sshKey":{"publicKey":"ssh-ed25519 AAAA","keyFingerprint":"SHA256:x"}}
            ]"#,
        )
        .unwrap();
        let keys: Vec<_> = list.iter().filter_map(ItemJson::ssh_key).collect();
        assert_eq!(
            keys,
            [SshKeySummary {
                item: ItemId("d".into()),
                name: "Laptop".into(),
                key_type: "Ed25519".into(),
                fingerprint: "SHA256:x".into(),
                public_key: "ssh-ed25519 AAAA".into(),
            }]
        );
    }

    #[test]
    fn items_go_there_and_back() {
        let mut data = ItemData::new(ItemKind::Login);
        data.name = "GitHub".into();
        data.folder = Some(FolderId("f".into()));
        data.notes = "codes".into();
        data.content = ItemContent::Login(Login {
            username: "octo".into(),
            password: "pw".into(),
            totp: Secret::default(),
            websites: vec![Website {
                uri: "https://github.com".into(),
                matching: Some(UriMatch::Host),
            }],
            passkeys: Some(vec![Passkey {
                credential_id: "00112233-4455-6677-8899-aabbccddeeff".into(),
                key_type: "public-key".into(),
                key_algorithm: "ECDSA".into(),
                key_curve: "P-256".into(),
                private_key: "private".into(),
                rp_id: "github.com".into(),
                user_name: Some("octo".into()),
                counter: "0".into(),
                discoverable: "true".into(),
                creation_date: "2026-11-24T09:41:07.000Z".into(),
                ..Passkey::default()
            }]),
        });
        data.fields = vec![
            CustomField {
                name: "PIN".into(),
                value: FieldValue::Hidden("1234".into()),
            },
            CustomField {
                name: "Remember".into(),
                value: FieldValue::Boolean(true),
            },
            CustomField {
                name: "Note".into(),
                value: FieldValue::Text(String::new()),
            },
            CustomField {
                name: "Who".into(),
                value: FieldValue::Linked(100),
            },
        ];
        let json = to_stdin(&ItemJson::from_data(&data)).unwrap();
        let text = std::str::from_utf8(&json).unwrap();
        assert!(text.contains(r#""totp":null"#), "{text}");
        assert!(
            !text.contains("favorite") && !text.contains("\"id\"") && !text.contains("revision"),
            "{text}"
        );
        let mut back: ItemJson = serde_json::from_slice(&json).unwrap();
        back.id = Some("a".into());
        let item = back.item().unwrap();
        assert_eq!(item.id, ItemId("a".into()));
        assert_eq!(item.data, data);

        // a passkey rbw couldn't read is left as it is, not sent back broken
        let broken = String::from_utf8(json.to_vec())
            .unwrap()
            .replace(r#""keyValue":"private""#, r#""keyValue":null"#);
        let broken: ItemJson = serde_json::from_str(&broken).unwrap();
        let ItemContent::Login(login) = broken.item().unwrap().data.content else {
            panic!("not a login");
        };
        assert_eq!(login.passkeys, None);
        let json = to_stdin(&ItemJson::from_data(&ItemData {
            content: ItemContent::Login(login),
            ..data.clone()
        }))
        .unwrap();
        assert!(!std::str::from_utf8(&json).unwrap().contains("fido2"));

        // an edit sends back the revision the item was read at
        data.revision = Some(Revision("2026-11-24T10:00:00.123456Z".into()));
        let json = to_stdin(&ItemJson::from_data(&data)).unwrap();
        let text = std::str::from_utf8(&json).unwrap();
        assert!(
            text.contains(r#""revisionDate":"2026-11-24T10:00:00.123456Z""#),
            "{text}"
        );
        let back: ItemJson = serde_json::from_slice(&json).unwrap();
        assert_eq!(back.item().unwrap().data, data);

        for kind in [ItemKind::Card, ItemKind::Identity, ItemKind::SecureNote] {
            let mut data = ItemData::new(kind);
            data.name = "x".into();
            let json = to_stdin(&ItemJson::from_data(&data)).unwrap();
            let back: ItemJson = serde_json::from_slice(&json).unwrap();
            assert_eq!(back.item().unwrap().data, data);
        }
    }

    #[test]
    fn an_item_with_its_code_and_an_edit_without_organization() {
        let item: ItemJson = serde_json::from_str(
            r#"{"id":"a","type":1,"name":"GitHub","organizationId":null,
                "login":{"username":"octo","totp":"JBSWY3DPEHPK3PXP"},
                "totpCode":{"code":"123456","period":30,"expiresAt":1795513290}}"#,
        )
        .unwrap();
        let code = VerificationCode::from(item.totp_code.unwrap());
        assert_eq!(code.code.expose(), "123456");
        assert_eq!(code.period, Duration::from_secs(30));
        let without: ItemJson =
            serde_json::from_str(r#"{"id":"a","type":2,"name":"Note"}"#).unwrap();
        assert!(without.totp_code.is_none());

        let json = to_stdin(&ItemJson::from_data(&ItemData::new(ItemKind::Login))).unwrap();
        let text = std::str::from_utf8(&json).unwrap();
        assert!(
            !text.contains("organizationId") && !text.contains("totpCode"),
            "{text}"
        );
    }

    #[test]
    fn profiles_with_their_status() {
        let profiles: Vec<ProfileStatusJson> = serde_json::from_str(
            r#"[{"profile":null,"userEmail":"a@example.com","serverUrl":null,
                 "status":"unlocked","lastSync":"2026-11-24T09:41:07Z","touchId":true},
                {"profile":"work","userEmail":null,"serverUrl":"https://vault.example.com",
                 "status":"not_logged_in","touchId":false}]"#,
        )
        .unwrap();
        assert_eq!(profiles[0].profile, None);
        assert_eq!(profiles[0].status.status, "unlocked");
        assert!(profiles[0].status.touch_id);
        assert!(profiles[0].status.last_sync.is_some());
        assert_eq!(profiles[1].profile.as_deref(), Some("work"));
        assert_eq!(profiles[1].status.user_email, None);
        assert_eq!(profiles[1].status.last_sync, None);
    }

    #[test]
    fn servers_and_their_base_urls() {
        for server in [
            Server::BitwardenCom,
            Server::BitwardenEu,
            Server::SelfHosted("https://vault.example.com".into()),
        ] {
            assert_eq!(super::server(base_url(&server)), server);
        }
        assert_eq!(
            super::server(Some("https://api.bitwarden.eu/")),
            Server::BitwardenEu
        );
    }

    #[test]
    fn times() {
        assert_eq!(
            parse_time("1970-01-02T00:00:01Z"),
            Some(UNIX_EPOCH + Duration::from_secs(86_401))
        );
        assert_eq!(
            parse_time("2026-11-24T09:41:07.123456Z"),
            Some(UNIX_EPOCH + Duration::from_secs(1_795_513_267))
        );
        assert_eq!(
            parse_time("2000-03-01T00:00:00Z"),
            Some(UNIX_EPOCH + Duration::from_secs(951_868_800))
        );
        assert_eq!(parse_time("2026-11-24 09:41:07"), None);
        assert_eq!(parse_time("2026-13-24T09:41:07Z"), None);
        for seconds in [0, 951_782_400, 951_868_799, 1_795_513_267, 4_102_444_800] {
            let time = UNIX_EPOCH + Duration::from_secs(seconds);
            assert_eq!(parse_time(&format_time(time)), Some(time));
        }
        assert_eq!(
            format_time(UNIX_EPOCH + Duration::from_secs(1_795_513_267)),
            "2026-11-24T09:41:07.000Z"
        );
        // the same moment at other offsets
        let moment = parse_time("2026-11-24T09:41:07Z");
        assert_eq!(parse_time("2026-11-24T10:41:07+01:00"), moment);
        assert_eq!(parse_time("2026-11-24T05:11:07.5-04:30"), moment);
        assert_eq!(parse_time("2026-11-24T09:41:07+00:00"), moment);
        assert_eq!(parse_time("2026-11-24T09:41:07.123+01"), None);
        assert_eq!(parse_time("2026-11-24T09:41:07+24:00"), None);
        // days the month hasn't
        assert_eq!(parse_time("2026-02-31T00:00:00Z"), None);
        assert_eq!(parse_time("2026-04-31T00:00:00Z"), None);
        assert_eq!(parse_time("2026-02-29T00:00:00Z"), None);
        assert!(parse_time("2028-02-29T00:00:00Z").is_some());
        assert!(parse_time("2000-02-29T00:00:00Z").is_some());
        assert_eq!(parse_time("2100-02-29T00:00:00Z"), None);
        // nothing that overflows or comes before 1970
        assert_eq!(parse_time("9223372036854775807-01-01T00:00:00Z"), None);
        assert_eq!(parse_time("-9223372036854775808-03-01T00:00:00Z"), None);
        assert_eq!(parse_time("1969-12-31T23:59:59Z"), None);
        assert_eq!(parse_time("1970-01-01T00:30:00+01:00"), None);
        assert_eq!(parse_time("2026-11-24T9:41:07Z"), None);
        assert_eq!(parse_time("2026-11-24T09:41:07.Z"), None);
    }
}
