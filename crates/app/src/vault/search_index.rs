//! Item summaries for searching across the unlocked vaults.
use rbw_desktop_core::{Account, AccountId, Backend, LockState};

use super::Indexed;

#[derive(Clone)]
pub(crate) struct SearchRow {
    pub account: AccountId,
    pub item: Indexed,
}

impl SearchRow {
    /// Resolve the selected row against the latest account state before opening it.
    pub(super) fn open_request(&self, accounts: &[Account]) -> Option<crate::accounts::Request> {
        accounts
            .iter()
            .any(|owner| owner.id == self.account && owner.state == LockState::Unlocked)
            .then(|| {
                crate::accounts::Request::OpenItem(
                    self.account.clone(),
                    self.item.summary.id.clone(),
                )
            })
    }
}

#[derive(Default)]
pub(crate) struct SearchIndex {
    pub rows: Vec<SearchRow>,
    /// Unlocked accounts whose items could not be read.
    pub failed: Vec<AccountId>,
}

/// Read once per snapshot, off the UI thread. The caller must invalidate
/// the snapshot when an account locks, signs out, or syncs.
pub(crate) fn load(backend: &dyn Backend, accounts: &[Account]) -> SearchIndex {
    let mut index = SearchIndex::default();
    for account in accounts {
        if account.state != LockState::Unlocked {
            continue;
        }
        match backend.items(&account.id) {
            Ok(items) => index
                .rows
                .extend(items.into_iter().map(|summary| SearchRow {
                    account: account.id.clone(),
                    item: Indexed::new(summary),
                })),
            Err(_) => index.failed.push(account.id.clone()),
        }
    }
    index
        .rows
        .sort_by_cached_key(|row| row.item.summary.name.to_lowercase());
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbw_desktop_core::{Error, FakeBackend};

    #[test]
    fn identical_item_ids_in_two_vaults_keep_both_owners() {
        let backend = FakeBackend::new();
        let accounts = backend.accounts().unwrap();
        // The generated login has the same ID and name in each vault.
        for account in &accounts {
            backend.unlock_now(&account.id);
            backend.add_logins(&account.id, 1);
        }

        let accounts = backend.accounts().unwrap();
        let index = load(&backend, &accounts);
        assert!(index.failed.is_empty());
        let first = backend.items(&accounts[0].id).unwrap();
        let second = backend.items(&accounts[1].id).unwrap();
        let common = first
            .iter()
            .find(|a| second.iter().any(|b| b.id == a.id && b.name == a.name))
            .unwrap();
        let owners: Vec<_> = index
            .rows
            .iter()
            .filter(|row| {
                row.item.summary.id == common.id && row.item.matches(&common.name.to_lowercase())
            })
            .map(|row| &row.account)
            .collect();
        assert_eq!(owners, [&accounts[0].id, &accounts[1].id]);

        // The first account is the active vault. Opening the other matching
        // row must send its owner along with the otherwise identical item ID.
        let other = index
            .rows
            .iter()
            .find(|row| row.account == accounts[1].id && row.item.summary.id == common.id)
            .unwrap();
        assert_eq!(
            other.open_request(&accounts),
            Some(crate::accounts::Request::OpenItem(
                accounts[1].id.clone(),
                common.id.clone()
            ))
        );
        backend.lock(&accounts[1].id).unwrap();
        assert_eq!(other.open_request(&backend.accounts().unwrap()), None);
    }

    #[test]
    fn locked_and_signed_out_accounts_are_skipped() {
        let backend = FakeBackend::new();
        let accounts = backend.accounts().unwrap();
        backend.sign_out_now(&accounts[1].id);
        let index = load(&backend, &backend.accounts().unwrap());
        assert!(index.rows.is_empty());
        assert!(index.failed.is_empty());
    }

    #[test]
    fn one_failed_vault_preserves_the_other_results() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let accounts = backend.accounts().unwrap();
        backend.fail_next(Error::Offline);
        let index = load(&backend, &accounts);
        assert_eq!(index.failed, [accounts[0].id.clone()]);
        assert!(!index.rows.is_empty());
        assert!(index.rows.iter().all(|row| row.account == accounts[1].id));
    }
}
