//! Attachment paths travel on stdin, not in the process list. File bytes
//! never pass through the UI or the item's JSON, including on an edit.
use std::path::Path;

use zeroize::Zeroizing;

use super::{RbwBackend, Wait};
use crate::{AccountId, Error, ItemId, Result};

#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: String,
    pub file_name: String,
    /// Size of the encrypted file, not the plaintext that will be saved.
    pub size: Option<u64>,
    pub downloadable: bool,
}

pub trait Attachments {
    fn list(&self, account: &AccountId, item: &ItemId) -> Result<Vec<Attachment>>;
    fn upload(&self, account: &AccountId, item: &ItemId, path: &Path) -> Result<()>;
    fn download(&self, account: &AccountId, item: &ItemId, id: &str, path: &Path) -> Result<()>;
    /// Permanent. The caller must confirm the attachment before calling.
    fn delete_confirmed(&self, account: &AccountId, item: &ItemId, id: &str) -> Result<()>;
}

fn path_input(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    serde_json::to_vec(path)
        .map(Zeroizing::new)
        .map_err(|_| Error::InvalidItem("expected a Unicode file path".into()))
}

impl Attachments for RbwBackend {
    fn list(&self, account: &AccountId, item: &ItemId) -> Result<Vec<Attachment>> {
        self.json(account, &["attachment", "list", "--", &item.0], None, Wait::Network)
    }

    fn upload(&self, account: &AccountId, item: &ItemId, path: &Path) -> Result<()> {
        let input = path_input(path)?;
        self.rbw.run(
            Some(account),
            &["attachment", "upload", "--", &item.0],
            Some(&input),
            Wait::Network,
        )?;
        Ok(())
    }

    fn download(&self, account: &AccountId, item: &ItemId, id: &str, path: &Path) -> Result<()> {
        let input = path_input(path)?;
        self.rbw.run(
            Some(account),
            &["attachment", "download", "--", &item.0, id],
            Some(&input),
            Wait::Network,
        )?;
        Ok(())
    }

    fn delete_confirmed(&self, account: &AccountId, item: &ItemId, id: &str) -> Result<()> {
        self.run(account, &["attachment", "delete", "--confirm", "--", &item.0, id], Wait::Network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_is_one_json_string_even_with_quotes_and_spaces() {
        let path = Path::new("space and \"quote\".bin");
        let input = path_input(path).unwrap();
        assert_eq!(serde_json::from_slice::<std::path::PathBuf>(&input).unwrap(), path);
    }

    #[test]
    fn file_names_are_labels_not_identifiers() {
        let files: Vec<Attachment> = serde_json::from_str(r#"[
            {"id":"a","fileName":"same","size":65,"downloadable":true},
            {"id":"b","fileName":"same","size":null,"downloadable":false}
        ]"#).unwrap();
        assert_ne!(files[0].id, files[1].id);
        assert!(!files[1].downloadable);
    }
}
