//! Fresh verification codes for a result in the combined account search.
use std::time::SystemTime;

use gpui::{Context, IntoElement, Task, Window};
use rbw_desktop_core::{Account, Backend, Error, ItemId, Result, Secret, VerificationCode};
use rbw_desktop_ui::{ButtonStyle, IconName, button};

use super::{
    CopyCode, VaultView,
    search_index::{SearchIndex, SearchRow},
};
use crate::accounts::{Accounts, Request, read_from_unlocked_profile, same_unlocked_profile};
use crate::{alerts, backend, clipboard, recent};

#[derive(Default)]
pub(super) enum CodeAction {
    #[default]
    Idle,
    Reading {
        owner: Account,
        item: ItemId,
        _task: Task<()>,
    },
}

impl CodeAction {
    pub(super) fn on_refresh(&mut self, accounts: &[Account]) -> Self {
        let action = std::mem::take(self);
        if matches!(&action, Self::Reading { owner, .. } if same_unlocked_owner(owner, accounts)) {
            action
        } else {
            Self::Idle
        }
    }

    /// A temporary listing failure cannot establish that the item disappeared.
    pub(super) fn validate(&mut self, index: &SearchIndex) {
        if let Self::Reading { owner, item, .. } = self
            && !index.failed.contains(&owner.id)
            && !index.rows.iter().any(|row| {
                row.account == owner.id && row.item.summary.id == *item && row.item.summary.has_code
            })
        {
            *self = Self::Idle;
        }
    }
}

fn same_unlocked_owner(owner: &Account, accounts: &[Account]) -> bool {
    accounts
        .iter()
        .any(|current| same_unlocked_profile(owner, current))
}

fn read_code(backend: &dyn Backend, owner: &Account, item: &ItemId) -> Result<VerificationCode> {
    read_from_unlocked_profile(backend, owner, |profile| {
        backend.verification_code(profile, item)
    })
}

/// The CLI cannot bind an item-password submission to a previously observed
/// profile in a single request. Protected items use the owning vault's flow.
fn confirm_in_vault(owner: Account, row: &SearchRow, accounts: &[Account]) -> Option<Request> {
    (row.account == owner.id && same_unlocked_owner(&owner, accounts))
        .then(|| Request::ConfirmCode(owner, row.item.summary.id.clone()))
}

/// A slow backend reply can cross the boundary between two TOTP periods.
fn current_code(code: VerificationCode, now: SystemTime) -> Option<Secret> {
    (code.expires_at > now).then_some(code.code)
}

pub(super) fn copy_button(
    row: &SearchRow,
    owner: &Account,
    account_label: &str,
    position: usize,
    cx: &mut Context<VaultView>,
) -> impl IntoElement + use<> {
    let target = row.clone();
    let owner = owner.clone();
    button(("copy-search-code", position))
        .style(ButtonStyle::Flat)
        .icon(IconName::Clock)
        .accessibility_label(format!(
            "Copy verification code for {} · {account_label}",
            row.item.summary.name
        ))
        .on_click(cx.listener(move |view, _, window, cx| {
            view.fetch_across_code(target.clone(), owner.clone(), false, window, cx);
        }))
}

impl VaultView {
    pub(crate) fn cancel_across_code(&mut self) {
        if let Some(across) = &mut self.across {
            across.action = CodeAction::default();
        }
    }

    pub(super) fn copy_selected_across_code(
        &mut self,
        _: &CopyCode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self
            .selected_across_row()
            .filter(|row| row.item.summary.has_code)
            .cloned()
            && let Some(owner) = self
                .accounts
                .iter()
                .find(|owner| owner.id == row.account)
                .cloned()
        {
            self.fetch_across_code(row, owner, false, window, cx);
        }
    }

    fn fetch_across_code(
        &mut self,
        row: SearchRow,
        owner: Account,
        retried: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locking || self.autofill_active() {
            return;
        }
        if !same_unlocked_owner(&owner, Accounts::global(cx).read(cx).list()) {
            crate::accounts::refresh(cx);
            alerts::toast("The account changed. Search again.", window, cx);
            return;
        }
        let Some(across) = &mut self.across else {
            return;
        };
        let request = owner.clone();
        let item = row.item.summary.id.clone();
        let requested_item = item.clone();
        let expected_owner = owner.clone();
        let task = backend::request_in(
            window,
            cx,
            move |backend| read_code(backend, &request, &requested_item),
            move |this, result, window, cx| {
                this.cancel_across_code();
                if this.across.is_none()
                    || this.locking
                    || this.autofill_active()
                    || !same_unlocked_owner(&expected_owner, Accounts::global(cx).read(cx).list())
                {
                    return;
                }
                match result.map(|code| current_code(code, SystemTime::now())) {
                    Ok(None) => {
                        if retried {
                            alerts::toast("The verification code expired. Try again.", window, cx);
                        } else {
                            this.fetch_across_code(row, expected_owner, true, window, cx);
                        }
                    }
                    Ok(Some(code)) if !code.is_empty() => {
                        clipboard::copy_secret(&code, Some(&row.account), cx);
                        recent::used(&row.account, &row.item.summary.id, cx);
                        alerts::toast("Verification code copied", window, cx);
                    }
                    Ok(Some(_)) => {
                        alerts::toast("This login has no verification code.", window, cx)
                    }
                    Err(Error::RepromptRequired) => {
                        if let Some(request) = confirm_in_vault(
                            expected_owner,
                            &row,
                            Accounts::global(cx).read(cx).list(),
                        ) {
                            cx.emit(request);
                        }
                    }
                    Err(error @ (Error::Locked | Error::NotSignedIn | Error::AccountNotFound)) => {
                        crate::accounts::refresh(cx);
                        alerts::toast(backend::describe(&error), window, cx);
                    }
                    Err(error) => alerts::toast(backend::describe(&error), window, cx),
                }
            },
        );
        across.action = CodeAction::Reading {
            owner,
            item,
            _task: task,
        };
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::search_index;
    use rbw_desktop_core::{FakeBackend, ItemContent, LockState, Operation};

    #[test]
    fn refresh_keeps_a_read_only_for_the_same_unlocked_identity() {
        let backend = FakeBackend::new();
        let mut accounts = backend.accounts().unwrap();
        accounts[0].state = LockState::Unlocked;
        let owner = accounts[0].clone();
        accounts[0].last_sync = Some(SystemTime::now());
        assert!(same_unlocked_owner(&owner, &accounts));
        accounts[0].state = LockState::Locked;
        assert!(!same_unlocked_owner(&owner, &accounts));
        accounts[0].state = LockState::Unlocked;
        accounts[0].email = Some("different@example.invalid".into());
        assert!(!same_unlocked_owner(&owner, &accounts));
        assert!(!same_unlocked_owner(&owner, &accounts[1..]));
    }

    #[test]
    fn in_flight_code_action_survives_two_refreshes_and_a_failed_owner_listing() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let mut accounts = backend.accounts().unwrap();
        let index = search_index::load(&backend, &accounts);
        let row = index
            .rows
            .iter()
            .find(|row| row.item.summary.has_code && !row.item.summary.reprompt)
            .unwrap();
        let owner = backend.account(&row.account).unwrap();
        let other = accounts.iter_mut().find(|a| a.id != owner.id).unwrap();
        other.state = LockState::Locked;
        let mut initial = CodeAction::Reading {
            owner: owner.clone(),
            item: row.item.summary.id.clone(),
            _task: Task::ready(()),
        };
        let mut first = initial.on_refresh(&accounts);
        assert!(matches!(initial, CodeAction::Idle));
        let mut next = first.on_refresh(&accounts);
        next.validate(&SearchIndex {
            rows: vec![],
            failed: vec![owner.id.clone()],
        });
        assert!(matches!(next, CodeAction::Reading { .. }));
        next.validate(&index);
        assert!(matches!(next, CodeAction::Reading { .. }));
        assert!(read_code(&backend, &owner, &row.item.summary.id).is_ok());

        // A successful read of the owner's vault that omits the item is definitive.
        next.validate(&SearchIndex::default());
        assert!(matches!(next, CodeAction::Idle));
    }

    #[test]
    fn successful_code_read_is_discarded_if_owner_locks_before_delivery() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let accounts = backend.accounts().unwrap();
        let index = search_index::load(&backend, &accounts);
        let row = index
            .rows
            .iter()
            .find(|row| row.item.summary.has_code && !row.item.summary.reprompt)
            .unwrap();
        let owner = backend.account(&row.account).unwrap();
        let result = read_from_unlocked_profile(&backend, &owner, |id| {
            let code = backend.verification_code(id, &row.item.summary.id)?;
            backend.lock(id)?;
            Ok(code)
        });
        assert!(matches!(result, Err(Error::Locked)));
    }

    #[test]
    fn profile_change_during_code_lookup_supersedes_a_reprompt_reply() {
        let backend = FakeBackend::new();
        let id = backend.accounts().unwrap().remove(0).id;
        backend.unlock_now(&id);
        let owner = backend.account(&id).unwrap();
        let reply: Result<()> = read_from_unlocked_profile(&backend, &owner, |profile| {
            backend.sign_out_now(profile);
            Err(Error::RepromptRequired)
        });
        assert_eq!(reply, Err(Error::Locked));
    }

    #[test]
    fn only_the_current_periods_code_can_reach_the_clipboard() {
        let period = std::time::Duration::from_secs(30);
        let boundary = SystemTime::UNIX_EPOCH + period;
        let code = |expires_at| VerificationCode {
            code: "fixture".into(),
            period,
            expires_at,
        };
        assert!(
            current_code(
                code(boundary),
                boundary - std::time::Duration::from_millis(1)
            )
            .is_some()
        );
        assert!(current_code(code(boundary), boundary).is_none());
        assert!(current_code(code(boundary), boundary + period).is_none());
        assert!(current_code(code(boundary + period), boundary).is_some());
    }

    #[test]
    fn code_lookup_uses_the_owner_even_when_item_ids_are_identical() {
        let backend = FakeBackend::new();
        let accounts = backend.accounts().unwrap();
        for account in &accounts {
            backend.unlock_now(&account.id);
            backend.add_logins(&account.id, 1);
        }
        let accounts = backend.accounts().unwrap();
        let index = search_index::load(&backend, &accounts);
        let first = index
            .rows
            .iter()
            .find(|row| {
                row.account == accounts[0].id
                    && index.rows.iter().any(|other| {
                        other.account == accounts[1].id
                            && other.item.summary.id == row.item.summary.id
                    })
            })
            .unwrap();
        let second = index
            .rows
            .iter()
            .find(|row| {
                row.account == accounts[1].id && row.item.summary.id == first.item.summary.id
            })
            .unwrap();
        let mut item = backend
            .item(&second.account, &second.item.summary.id)
            .unwrap();
        let ItemContent::Login(login) = &mut item.data.content else {
            panic!("expected login")
        };
        login.totp = "synthetic fixture".into();
        backend
            .edit_item(&second.account, &second.item.summary.id, &item.data)
            .unwrap();

        assert!(matches!(
            read_code(&backend, &accounts[0], &first.item.summary.id),
            Err(Error::NotFound)
        ));
        assert!(read_code(&backend, &accounts[1], &second.item.summary.id).is_ok());
        // A code read can succeed while the following status check detects
        // a lock or goes unavailable. Neither may release the fetched code.
        backend.fail(Operation::Account, Error::Offline);
        assert!(matches!(
            read_code(&backend, &accounts[1], &second.item.summary.id),
            Err(Error::Offline)
        ));
        backend.succeed(Operation::Account);
        backend.lock(&second.account).unwrap();
        assert!(matches!(
            read_code(&backend, &accounts[1], &second.item.summary.id),
            Err(Error::Locked)
        ));
    }

    #[test]
    fn protected_codes_require_the_item_reprompt() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let index = search_index::load(&backend, &backend.accounts().unwrap());
        let target = index
            .rows
            .iter()
            .find(|row| row.item.summary.has_code && row.item.summary.reprompt)
            .unwrap();
        assert!(matches!(
            read_code(
                &backend,
                &backend.account(&target.account).unwrap(),
                &target.item.summary.id
            ),
            Err(Error::RepromptRequired)
        ));
        let owner = backend.account(&target.account).unwrap();
        let mut current = backend.accounts().unwrap();
        assert_eq!(
            confirm_in_vault(owner.clone(), target, &current),
            Some(Request::ConfirmCode(
                owner.clone(),
                target.item.summary.id.clone()
            ))
        );
        current.iter_mut().find(|a| a.id == owner.id).unwrap().email =
            Some("different@example.invalid".into());
        assert_eq!(confirm_in_vault(owner, target, &current), None);
        backend
            .unlock_item(
                &target.account,
                &target.item.summary.id,
                &FakeBackend::PASSWORD.into(),
            )
            .unwrap();
        assert!(
            read_code(
                &backend,
                &backend.account(&target.account).unwrap(),
                &target.item.summary.id
            )
            .is_ok()
        );
    }
}
