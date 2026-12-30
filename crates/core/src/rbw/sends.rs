//! Send content, passwords and local file paths travel only on stdin.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{AccountId, Error, RbwBackend, Result, Secret, Wait};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendSummary {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: u8,
    pub disabled: bool,
    pub protected: bool,
    pub access_count: u32,
    pub max_access_count: Option<u32>,
    pub expiration_date: Option<String>,
    pub deletion_date: String,
}

impl SendSummary {
    pub fn unavailable(&self) -> bool {
        self.disabled
            || self.max_access_count.is_some_and(|n| self.access_count >= n)
            || self.expiration_date.iter().chain([&self.deletion_date]).any(|text| {
                super::json::parse_time(text).is_none_or(|date| date <= std::time::SystemTime::now())
            })
    }
}

pub struct NewSend {
    pub name: String,
    pub content: SendContent,
    pub password: Option<Secret>,
    pub hours: u32,
    pub max_access_count: u32,
}

pub enum SendContent {
    Text(Secret),
    File(PathBuf),
}

pub trait SendBackend: Send + Sync {
    fn list(&self, account: &AccountId) -> Result<Vec<SendSummary>>;
    fn create(&self, account: &AccountId, draft: &NewSend) -> Result<()>;
    fn link(&self, account: &AccountId, id: &str) -> Result<Secret>;
    fn set_disabled(&self, account: &AccountId, id: &str, disabled: bool) -> Result<()>;
    fn delete(&self, account: &AccountId, id: &str) -> Result<()>;
}

fn stdin(draft: &NewSend) -> Result<Zeroizing<Vec<u8>>> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Input<'a> {
        name: &'a str,
        text: Option<&'a str>,
        file_path: Option<&'a Path>,
        password: Option<&'a str>,
        hours: u32,
        max_access_count: u32,
    }
    let (text, file_path) = match &draft.content {
        SendContent::Text(value) => (Some(value.expose()), None),
        SendContent::File(path) => (None, Some(path.as_path())),
    };
    let buffer = super::json::to_stdin(&Input {
        name: &draft.name,
        text,
        file_path,
        password: draft.password.as_ref().map(Secret::expose),
        hours: draft.hours,
        max_access_count: draft.max_access_count,
    }).map_err(|_| Error::InvalidItem("Invalid Send input".into()))?;
    if buffer.len() > 65_536 {
        return Err(Error::InvalidItem("Send input too large".into()));
    }
    Ok(buffer)
}

impl SendBackend for RbwBackend {
    fn list(&self, account: &AccountId) -> Result<Vec<SendSummary>> {
        self.json(account, &["send", "list"], None, Wait::Network)
    }

    fn create(&self, account: &AccountId, draft: &NewSend) -> Result<()> {
        let input = stdin(draft)?;
        self.rbw.run(Some(account), &["send", "create"], Some(&input), Wait::Network)?;
        Ok(())
    }

    fn link(&self, account: &AccountId, id: &str) -> Result<Secret> {
        let url: String = self.json(account, &["send", "link", "--", id], None, Wait::Network)?;
        Ok(Secret::new(url))
    }

    fn set_disabled(&self, account: &AccountId, id: &str, disabled: bool) -> Result<()> {
        let command = if disabled { "disable" } else { "enable" };
        self.run(account, &["send", command, "--", id], Wait::Network)
    }

    fn delete(&self, account: &AccountId, id: &str) -> Result<()> {
        self.run(account, &["send", "delete", "--", id], Wait::Network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_disabled_and_exhausted_links_are_unavailable() {
        let mut item: SendSummary = serde_json::from_str(r#"{
            "id":"synthetic", "name":"Example", "type":0,
            "disabled":false, "protected":false, "accessCount":0,
            "maxAccessCount":1, "deletionDate":"2099-01-01T00:00:00Z"
        }"#).unwrap();
        assert!(!item.unavailable());
        item.access_count = 1;
        assert!(item.unavailable());
        item.access_count = 0;
        item.disabled = true;
        assert!(item.unavailable());
        item.disabled = false;
        item.expiration_date = Some("2000-01-01T00:00:00Z".into());
        assert!(item.unavailable());
    }

    #[test]
    fn send_content_is_exclusive_and_limits_are_explicit() {
        let mut draft = NewSend {
            name: "Example".into(),
            content: SendContent::Text(Secret::new("one\ntwo")),
            password: None,
            hours: 24,
            max_access_count: 1,
        };
        let text: serde_json::Value = serde_json::from_slice(&stdin(&draft).unwrap()).unwrap();
        assert_eq!(text["text"], "one\ntwo");
        assert!(text["filePath"].is_null());
        assert_eq!(text["maxAccessCount"], 1);
        assert_eq!(text["hours"], 24);
        draft.content = SendContent::File("example.txt".into());
        let file: serde_json::Value = serde_json::from_slice(&stdin(&draft).unwrap()).unwrap();
        assert!(file["text"].is_null());
        assert_eq!(file["filePath"], "example.txt");
    }
}
