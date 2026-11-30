//! Request a fresh verification code only for the chosen account and item.
use std::time::SystemTime;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use rbw_desktop_core::{Account, Backend, Error, LockState, Result, Secret, VerificationCode};
use rbw_desktop_ui::{ButtonStyle, IconName, button};

use super::{
    CopyCode, VaultView,
    search_index::{SearchIndex, SearchRow},
};
use crate::accounts::Accounts;
use crate::reprompt::{Reprompt, Unlocked};
use crate::{alerts, backend, clipboard, recent};

#[derive(Default)]
pub(super) struct CodeAction {
    _task: Option<Task<()>>,
    asking: Option<Prompt>,
}

struct Prompt {
    owner: Account,
    label: String,
    view: Entity<Reprompt>,
    _subscription: Subscription,
}

impl CodeAction {
    /// Carry only an active password prompt through an index refresh. An in-flight
    /// code delivery is always canceled when the account snapshot changes.
    pub(super) fn on_refresh(&mut self, accounts: &[Account]) -> Self {
        Self {
            _task: None,
            asking: self
                .asking
                .take()
                .filter(|prompt| same_unlocked_owner(&prompt.owner, accounts)),
        }
    }

    pub(super) fn validate_prompt(&mut self, index: &SearchIndex, cx: &App) {
        if let Some(prompt) = &self.asking {
            let item = prompt.view.read(cx).item();
            if !index.rows.iter().any(|row| {
                row.account == prompt.owner.id
                    && row.item.summary.id == *item
                    && row.item.summary.has_code
            }) {
                self.asking = None;
            }
        }
    }
}

fn same_unlocked_owner(owner: &Account, accounts: &[Account]) -> bool {
    accounts.iter().any(|account| {
        account.id == owner.id
            && account.state == LockState::Unlocked
            && account.email == owner.email
            && account.server == owner.server
    })
}

fn unlocked(row: &SearchRow, accounts: &[Account]) -> bool {
    accounts
        .iter()
        .any(|a| a.id == row.account && a.state == LockState::Unlocked)
}

fn read_code(backend: &dyn Backend, row: &SearchRow) -> Result<VerificationCode> {
    let code = backend.verification_code(&row.account, &row.item.summary.id)?;
    // A lock or sign-out may have completed while rbw was returning the code.
    if backend.account(&row.account)?.state != LockState::Unlocked {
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
        Some(&self.across.as_ref()?.action.asking.as_ref()?.view)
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
            .is_some_and(|a| a.action.asking.is_some())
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
        if self.locking || !unlocked(&row, Accounts::global(cx).read(cx).list()) {
            return;
        }
        let Some(across) = &mut self.across else {
            return;
        };
        let request = row.clone();
        let task = backend::request_in(
            window,
            cx,
            move |backend| read_code(backend, &request),
            move |this, result, window, cx| {
                if this.across.is_none()
                    || this.locking
                    || !unlocked(&row, Accounts::global(cx).read(cx).list())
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
        across.action = CodeAction {
            _task: Some(task),
            asking: None,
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
        let subscription =
            cx.subscribe_in(&prompt, window, move |this, _, _: &Unlocked, window, cx| {
                this.cancel_across_code();
                this.find(&super::Find, window, cx);
                this.copy_across_code(row.clone(), false, window, cx);
            });
        prompt.update(cx, |view, cx| view.focus(window, cx));
        if let Some(across) = &mut self.across {
            across.action.asking = Some(Prompt {
                owner: account.clone(),
                label,
                view: prompt,
                _subscription: subscription,
            });
        }
        cx.notify();
    }

    pub(super) fn render_code_prompt(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let asking = self.across.as_ref()?.action.asking.as_ref()?;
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

        assert!(matches!(read_code(&backend, first), Err(Error::NotFound)));
        assert!(read_code(&backend, second).is_ok());
        // A code read can succeed while the following status check detects
        // a lock or goes unavailable. Neither may release the fetched code.
        backend.fail(Operation::Account, Error::Offline);
        assert!(matches!(read_code(&backend, second), Err(Error::Offline)));
        backend.succeed(Operation::Account);
        backend.lock(&second.account).unwrap();
        assert!(!unlocked(second, &backend.accounts().unwrap()));
        assert!(matches!(read_code(&backend, second), Err(Error::Locked)));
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
            read_code(&backend, target),
            Err(Error::RepromptRequired)
        ));
        backend
            .unlock_item(
                &target.account,
                &target.item.summary.id,
                &FakeBackend::PASSWORD.into(),
            )
            .unwrap();
        assert!(read_code(&backend, target).is_ok());
    }
}
