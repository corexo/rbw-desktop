//! Request a fresh verification code only for the chosen account and item.
use std::time::SystemTime;

use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use rbw_desktop_core::{
    Account, Backend, Error, ItemId, LockState, Result, Secret, VerificationCode,
};
use rbw_desktop_ui::{ButtonStyle, IconName, button};

use super::{
    CopyCode, VaultView,
    search_index::{SearchIndex, SearchRow},
};
use crate::accounts::Accounts;
use crate::reprompt::{Reprompt, Unlocked};
use crate::{alerts, backend, clipboard, recent};

#[derive(Default)]
pub(super) enum CodeAction<P = Prompt> {
    #[default]
    Idle,
    Active {
        owner: Account,
        item: ItemId,
        stage: CodeStage<P>,
    },
}

pub(super) enum CodeStage<P> {
    Reading { _task: Task<()> },
    Asking(P),
}

pub(super) struct Prompt {
    label: String,
    view: Entity<Reprompt>,
    _subscription: Subscription,
}

impl<P> CodeAction<P> {
    fn prompt(&self) -> Option<&P> {
        match self {
            Self::Active {
                stage: CodeStage::Asking(prompt),
                ..
            } => Some(prompt),
            _ => None,
        }
    }

    /// Keep a read or a password prompt through unrelated account changes. A
    /// lock, sign-out or profile replacement drops the task and its callback.
    pub(super) fn on_refresh(&mut self, accounts: &[Account]) -> Self {
        let action = std::mem::take(self);
        if matches!(&action, Self::Active { owner, .. } if same_unlocked_owner(owner, accounts)) {
            action
        } else {
            Self::Idle
        }
    }

    /// A failed summary request says nothing about whether the item exists.
    /// Only a successful refresh of its own vault can invalidate the target.
    pub(super) fn validate(&mut self, index: &SearchIndex) {
        if let Self::Active { owner, item, .. } = self
            && !index.failed.contains(&owner.id)
            && !index.rows.iter().any(|row| {
                row.account == owner.id && row.item.summary.id == *item && row.item.summary.has_code
            })
        {
            *self = Self::Idle;
        }
    }
}

fn same_owner(owner: &Account, current: &Account) -> bool {
    current.id == owner.id
        && current.state == LockState::Unlocked
        && current.email == owner.email
        && current.server == owner.server
}

fn same_unlocked_owner(owner: &Account, accounts: &[Account]) -> bool {
    accounts.iter().any(|current| same_owner(owner, current))
}

fn read_code(backend: &dyn Backend, owner: &Account, item: &ItemId) -> Result<VerificationCode> {
    let code = backend.verification_code(&owner.id, item)?;
    // A lock, sign-out or profile replacement may have occurred during the read.
    if !same_owner(owner, &backend.account(&owner.id)?) {
        return Err(Error::Locked);
    }
    Ok(code)
}

/// A slow backend reply can cross the boundary between two TOTP periods.
fn current_code(code: VerificationCode, now: SystemTime) -> Option<Secret> {
    (code.expires_at > now).then_some(code.code)
}

pub(super) fn copy_button(
    row: &SearchRow,
    account: &str,
    position: usize,
    cx: &mut Context<VaultView>,
) -> impl IntoElement + use<> {
    let target = row.clone();
    button(("copy-search-code", position))
        .style(ButtonStyle::Flat)
        .icon(IconName::Clock)
        .accessibility_label(format!(
            "Copy verification code for {} · {account}",
            row.item.summary.name
        ))
        .on_click(cx.listener(move |view, _, window, cx| {
            view.copy_across_code(target.clone(), false, window, cx);
        }))
}

impl VaultView {
    pub(super) fn code_prompt(&self) -> Option<&Entity<Reprompt>> {
        Some(&self.across.as_ref()?.action.prompt()?.view)
    }

    /// Replacing the action drops both the in-flight delivery and any unlock prompt.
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
        if self
            .across
            .as_ref()
            .is_some_and(|a| a.action.prompt().is_some())
        {
            return;
        }
        if let Some(row) = self
            .selected_across_row()
            .filter(|row| row.item.summary.has_code)
            .cloned()
        {
            self.copy_across_code(row, false, window, cx);
        }
    }

    fn copy_across_code(
        &mut self,
        row: SearchRow,
        retried: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locking {
            return;
        }
        let Some(owner) = Accounts::global(cx)
            .read(cx)
            .get(&row.account)
            .filter(|owner| owner.state == LockState::Unlocked)
            .cloned()
        else {
            return;
        };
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
                    || !same_unlocked_owner(&expected_owner, Accounts::global(cx).read(cx).list())
                {
                    return;
                }
                match result.map(|code| current_code(code, SystemTime::now())) {
                    Ok(None) => {
                        if retried {
                            alerts::toast("The verification code expired. Try again.", window, cx);
                        } else {
                            this.copy_across_code(row, true, window, cx);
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
                    Err(Error::RepromptRequired) => this.ask_for_code(row, window, cx),
                    Err(error) => alerts::toast(backend::describe(&error), window, cx),
                }
            },
        );
        across.action = CodeAction::Active {
            owner,
            item,
            stage: CodeStage::Reading { _task: task },
        };
        cx.notify();
    }

    fn ask_for_code(&mut self, row: SearchRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.accounts.iter().find(|a| a.id == row.account) else {
            return;
        };
        let label = format!(
            "{} · {}",
            row.item.summary.name,
            super::across::account_label(account, &self.accounts)
        );
        let prompt = cx
            .new(|cx| Reprompt::new(row.account.clone(), row.item.summary.id.clone(), window, cx));
        let item = row.item.summary.id.clone();
        let subscription =
            cx.subscribe_in(&prompt, window, move |this, _, _: &Unlocked, window, cx| {
                this.cancel_across_code();
                this.find(&super::Find, window, cx);
                this.copy_across_code(row.clone(), false, window, cx);
            });
        prompt.update(cx, |view, cx| view.focus(window, cx));
        if let Some(across) = &mut self.across {
            across.action = CodeAction::Active {
                owner: account.clone(),
                item,
                stage: CodeStage::Asking(Prompt {
                    label,
                    view: prompt,
                    _subscription: subscription,
                }),
            };
        }
        cx.notify();
    }

    pub(super) fn render_code_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let asking = self.across.as_ref()?.action.prompt()?;
        let cancel = cx.listener(|this, _, window, cx| {
            this.cancel_across_code();
            this.find(&super::Find, window, cx);
            cx.notify();
        });
        Some(
            div()
                .key_context("AccountCode")
                .on_action(cx.listener(|this, _: &super::ClearSearch, window, cx| {
                    this.cancel_across_code();
                    this.find(&super::Find, window, cx);
                    cx.notify();
                }))
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(300.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(asking.label.clone())
                        .child(asking.view.clone())
                        .child(
                            button("cancel-search-code")
                                .label("Cancel")
                                .on_click(cancel),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::search_index;
    use rbw_desktop_core::{FakeBackend, ItemContent, Operation};

    #[test]
    fn refresh_keeps_prompt_only_for_the_same_unlocked_identity() {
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
        let mut initial: CodeAction = CodeAction::Active {
            owner: owner.clone(),
            item: row.item.summary.id.clone(),
            stage: CodeStage::Reading {
                _task: Task::ready(()),
            },
        };
        let mut first = initial.on_refresh(&accounts);
        assert!(matches!(initial, CodeAction::Idle));
        let mut next = first.on_refresh(&accounts);
        next.validate(&SearchIndex {
            rows: vec![],
            failed: vec![owner.id.clone()],
        });
        assert!(matches!(
            next,
            CodeAction::Active {
                stage: CodeStage::Reading { .. },
                ..
            }
        ));
        next.validate(&index);
        assert!(matches!(next, CodeAction::Active { .. }));
        assert!(read_code(&backend, &owner, &row.item.summary.id).is_ok());

        // A successful read of the owner's vault that omits the item is definitive.
        next.validate(&SearchIndex::default());
        assert!(matches!(next, CodeAction::Idle));
    }

    #[test]
    fn typed_prompt_survives_temporary_list_failure_but_closes_on_owner_lock() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let mut accounts = backend.accounts().unwrap();
        let index = search_index::load(&backend, &accounts);
        let row = index
            .rows
            .iter()
            .find(|row| row.item.summary.has_code && row.item.summary.reprompt)
            .unwrap();
        let owner = backend.account(&row.account).unwrap();
        // Substitute a prompt payload for GPUI's password field. Keeping it
        // intact across refreshes is what preserves the user's typing and focus.
        let mut action = CodeAction::Active {
            owner: owner.clone(),
            item: row.item.summary.id.clone(),
            stage: CodeStage::Asking(vec!["input state"]),
        };
        let mut refreshed = action.on_refresh(&accounts);
        refreshed.validate(&SearchIndex {
            rows: vec![],
            failed: vec![owner.id.clone()],
        });
        assert_eq!(refreshed.prompt().unwrap().as_slice(), ["input state"]);
        refreshed.validate(&index);
        assert!(refreshed.prompt().is_some());
        accounts
            .iter_mut()
            .find(|a| a.id == owner.id)
            .unwrap()
            .state = LockState::Locked;
        assert!(matches!(refreshed.on_refresh(&accounts), CodeAction::Idle));
        assert!(matches!(refreshed, CodeAction::Idle));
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
