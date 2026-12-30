//! The CLI owns the full record schema. Never round-trip through ItemData:
//! it cannot represent all server fields. Relay only over zeroizing pipes.
use std::collections::HashSet;

use super::{Rbw, RbwBackend, Wait, json};
use crate::{
    Account, Backend, Error, FolderId, LockState, Result, TransferMode, TransferSelection,
    TransferSnapshot,
};

pub(super) fn supported(rbw: &Rbw) -> bool {
    rbw.json::<serde_json::Value, _>(None, &["transfer", "capabilities"], None, Wait::Local)
        .is_ok_and(|value| value["copy"] == 1)
}

fn account(account: &Account) -> Result<serde_json::Value> {
    if account.state != LockState::Unlocked || account.email.as_deref().is_none_or(str::is_empty) {
        return Err(Error::Conflict);
    }
    Ok(serde_json::json!({"email":account.email, "server":json::base_url(&account.server)}))
}

#[derive(serde::Deserialize)]
struct Preview {
    name: String,
    revision: String,
    count: usize,
}

#[derive(serde::Deserialize)]
pub(super) struct Receipt {
    verified: bool,
    pub ids: Vec<String>,
    pub folder: Option<String>,
}

impl Receipt {
    fn checked(
        self,
        selection: TransferSelection<'_>,
        count: usize,
        folder: Option<&FolderId>,
    ) -> Result<Self> {
        let destination_matches = match selection {
            TransferSelection::Item(_) => {
                count == 1 && self.folder.as_ref() == folder.map(|id| &id.0)
            }
            TransferSelection::Folder(_) => self.folder.as_ref().is_some_and(|id| !id.is_empty()),
        };
        if !self.verified
            || !destination_matches
            || self.ids.len() != count
            || self.ids.iter().any(String::is_empty)
            || self.ids.iter().collect::<HashSet<_>>().len() != count
        {
            return Err(Error::TransferUnverified);
        }
        Ok(self)
    }
}

fn check_mode(mode: TransferMode, supported: bool) -> Result<()> {
    // Neither trash nor folder deletion has an atomic revision precondition.
    if !supported || mode != TransferMode::Copy {
        return Err(Error::TransferUnavailable);
    }
    Ok(())
}

impl RbwBackend {
    pub(super) fn preview_copy(
        &self,
        owner: &Account,
        selection: TransferSelection<'_>,
    ) -> Result<TransferSnapshot> {
        check_mode(TransferMode::Copy, self.account_copy)?;
        let input = json::to_stdin(&serde_json::json!({
            "account": account(owner)?, "selection": selection,
        }))?;
        let preview: Preview = self
            .json(
                &owner.id,
                &["transfer", "preview"],
                Some(&input),
                Wait::Network,
            )
            .map_err(safe_source_error)?;
        if preview.revision.is_empty()
            || preview.name.trim().is_empty()
            || (matches!(selection, TransferSelection::Item(_)) && preview.count != 1)
        {
            return Err(Error::TransferUnavailable);
        }
        Ok(TransferSnapshot {
            owner: owner.clone(),
            name: preview.name,
            revision: Some(preview.revision),
            count: preview.count,
        })
    }

    pub(super) fn copy_between_accounts(
        &self,
        mode: TransferMode,
        source: &TransferSnapshot,
        selection: TransferSelection<'_>,
        destination: &Account,
        folder: Option<&FolderId>,
    ) -> Result<Receipt> {
        check_mode(mode, self.account_copy)?;
        let owner = &source.owner;
        if owner.id == destination.id
            || (owner.server == destination.server
                && owner
                    .email
                    .as_deref()
                    .zip(destination.email.as_deref())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
        {
            return Err(Error::Conflict);
        }
        let revision = source.revision.as_deref().ok_or(Error::Conflict)?;
        let input = json::to_stdin(&serde_json::json!({
            "account": account(owner)?, "selection": selection, "revision": revision,
            "destination": account(destination)?, "folder": folder.map(|id| &id.0),
        }))?;
        let batch = self
            .rbw
            .run(
                Some(&owner.id),
                &["transfer", "export"],
                Some(&input),
                Wait::Network,
            )
            .map_err(|failure| safe_source_error(failure.error))?;
        if batch.is_empty() || account(&self.account(&owner.id)?)? != account(owner)? {
            return Err(Error::Conflict);
        }
        // A timeout or malformed response after handing off the batch can
        // mean that some POSTs succeeded. Never automatically retry it.
        let receipt: Receipt = self
            .json(
                &destination.id,
                &["transfer", "import"],
                Some(&batch),
                Wait::Network,
            )
            .map_err(|error| match error {
                // The CLI checks this before doing any destination writes.
                Error::AgentIncompatible => error,
                _ => Error::TransferUnverified,
            })?;
        receipt.checked(selection, source.count, folder)
    }
}

fn safe_source_error(error: Error) -> Error {
    match error {
        Error::AgentIncompatible | Error::Conflict | Error::Locked | Error::Offline
        | Error::Timeout | Error::NotSignedIn => {
            error
        }
        _ => Error::TransferUnavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_cli_and_real_moves_fail_before_export() {
        assert!(check_mode(TransferMode::Copy, true).is_ok());
        assert_eq!(
            check_mode(TransferMode::Copy, false),
            Err(Error::TransferUnavailable)
        );
        assert_eq!(
            check_mode(TransferMode::Move, true),
            Err(Error::TransferUnavailable)
        );
    }

    #[test]
    fn receipt_requires_verified_unique_ids_and_exact_destination() {
        let item = TransferSelection::Item("source");
        let folder = TransferSelection::Folder("source-folder");
        let target = FolderId("target".into());
        let receipt = |verified, ids: &[&str]| Receipt {
            verified,
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            folder: Some(target.0.clone()),
        };
        assert!(
            receipt(true, &["new"])
                .checked(item, 1, Some(&target))
                .is_ok()
        );
        assert!(receipt(true, &["new"]).checked(item, 1, None).is_err());
        assert!(
            receipt(false, &["new"])
                .checked(item, 1, Some(&target))
                .is_err()
        );
        assert!(receipt(true, &["a", "a"]).checked(folder, 2, None).is_err());
        assert!(receipt(true, &["a"]).checked(folder, 2, None).is_err());
        assert!(receipt(true, &[]).checked(folder, 0, None).is_ok());
    }
}
