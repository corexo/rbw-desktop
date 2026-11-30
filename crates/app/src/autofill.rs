//! One-shot native password fill. The first shortcut opens the account search;
//! the second, after confirmation, fills only the original password field.
#[path = "autofill_macos.rs"]
mod macos;

use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{App, Global, Task, Window};
use rbw_desktop_core::{AccountId, Backend, Error, ItemContent, ItemId, LockState, Secret};
use rbw_desktop_ui::Confirmation;

use crate::accounts::Accounts;
use crate::{alerts, backend, window};

const LIFETIME: Duration = Duration::from_secs(30);

struct Selection {
    account: AccountId,
    item: ItemId,
}

struct Pending {
    target: macos::NativeTarget,
    expires: Instant,
    selection: Option<Selection>,
}

struct Autofill {
    pending: Option<Pending>,
    filling: bool,
    _hotkey: macos::Hotkey,
    _events: Task<()>,
}

impl Global for Autofill {}

pub fn init(cx: &mut App) {
    let (send, mut received) = unbounded();
    let hotkey = match macos::Hotkey::register(send) {
        Ok(hotkey) => hotkey,
        Err(status) => {
            log::info!("Autofill shortcut unavailable (OSStatus {status})");
            return;
        }
    };
    let events = cx.spawn(async move |cx| {
        while received.next().await.is_some() {
            cx.update(on_shortcut);
        }
    });
    cx.set_global(Autofill {
        pending: None,
        filling: false,
        _hotkey: hotkey,
        _events: events,
    });
}

fn on_shortcut(cx: &mut App) {
    if cx.global::<Autofill>().filling {
        return;
    }
    // A previous request is consumed once, even when validation fails.
    if let Some(pending) = cx.global_mut::<Autofill>().pending.take()
        && let Some(selection) = pending.selection
    {
        if expired(pending.expires) {
            notify(
                "Autofill expired. Start again in the target application.",
                cx,
            );
        } else if let Err(error) = pending.target.validate() {
            notify(error.message(), cx);
        } else {
            fill(pending.target, pending.expires, selection, cx);
        }
        return;
    }

    let target = match macos::NativeTarget::capture() {
        Ok(target) => target,
        Err(error) => {
            window::with_main_window(cx, move |_, window, cx| {
                alerts::toast(error.message(), window, cx);
            });
            cx.activate(true);
            return;
        }
    };
    let expires = Instant::now() + LIFETIME;
    cx.global_mut::<Autofill>().pending = Some(Pending {
        target,
        expires,
        selection: None,
    });
    window::with_main_window(cx, move |window_view, window, cx| {
        window_view.show_autofill(expires, window, cx);
    });
    cx.activate(true);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(LIFETIME).await;
        cx.update(|cx| {
            let state = cx.global_mut::<Autofill>();
            if state.pending.as_ref().is_some_and(|p| p.expires == expires) {
                state.pending = None;
            }
        });
    })
    .detach();
}

fn expired(expires: Instant) -> bool {
    Instant::now() >= expires
}

pub fn target_name(expires: Instant, cx: &App) -> Option<&'static str> {
    cx.try_global::<Autofill>()?
        .pending
        .as_ref()
        .filter(|pending| {
            pending.expires == expires && pending.selection.is_none() && !expired(expires)
        })
        .map(|pending| pending.target.app_name())
}

pub fn cancel(expires: Instant, cx: &mut App) {
    if let Some(state) = cx.try_global::<Autofill>()
        && state
            .pending
            .as_ref()
            .is_some_and(|p| p.expires == expires && p.selection.is_none())
    {
        cx.global_mut::<Autofill>().pending = None;
    }
}

pub fn choose(
    expires: Instant,
    account: AccountId,
    item: ItemId,
    name: String,
    owner: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(target) = target_name(expires, cx) else {
        alerts::toast(
            "Autofill expired. Start again in the target application.",
            window,
            cx,
        );
        return;
    };
    alerts::confirm(
        Confirmation {
            title: format!("Fill Password in {target}?").into(),
            message: format!(
                "Use {name} from {owner}. Return to the same password field and press ⌘⇧⌥F again."
            )
            .into(),
            confirm: "Prepare Autofill".into(),
            destructive: false,
        },
        window,
        cx,
        move |window, cx| {
            if target_name(expires, cx).is_none() {
                alerts::toast(
                    "Autofill expired. Start again in the target application.",
                    window,
                    cx,
                );
                return;
            }
            if let Some(pending) = &mut cx.global_mut::<Autofill>().pending {
                pending.selection = Some(Selection { account, item });
                window.refresh();
            }
        },
    );
}

fn fill(target: macos::NativeTarget, expires: Instant, selection: Selection, cx: &mut App) {
    cx.global_mut::<Autofill>().filling = true;
    let account = selection.account.clone();
    let password = backend::call(cx, move |backend| read_password(backend, &selection));
    cx.spawn(async move |cx| {
        let password = password.await;
        cx.update(|cx| {
            cx.global_mut::<Autofill>().filling = false;
            if expired(expires) {
                notify(
                    "Autofill expired. Start again in the target application.",
                    cx,
                );
                return;
            }
            // Also respect a lock already observed by the UI while the call
            // was running.
            if !Accounts::global(cx)
                .read(cx)
                .get(&account)
                .is_some_and(|owner| owner.state == LockState::Unlocked)
            {
                notify("The source account is locked.", cx);
                return;
            }
            match password {
                Ok(password) => {
                    if let Err(error) = target.fill(password.expose()) {
                        notify(error.message(), cx);
                    }
                }
                Err(Error::RepromptRequired) => notify(
                    "This item must be unlocked in Fastwarden before autofill.",
                    cx,
                ),
                Err(_) => notify("The selected password is unavailable.", cx),
            }
        });
    })
    .detach();
}

fn read_password(backend: &dyn Backend, selection: &Selection) -> rbw_desktop_core::Result<Secret> {
    if backend.account(&selection.account)?.state != LockState::Unlocked {
        return Err(Error::Locked);
    }
    // Do not fetch a secret until the user has confirmed and pressed the
    // shortcut again at the verified destination. `item` enforces reprompt.
    let item = backend.item(&selection.account, &selection.item)?;
    if backend.account(&selection.account)?.state != LockState::Unlocked {
        return Err(Error::Locked);
    }
    match item.data.content {
        ItemContent::Login(login) if !login.password.expose().is_empty() => Ok(login.password),
        _ => Err(Error::NotFound),
    }
}

fn notify(message: &'static str, cx: &mut App) {
    // Keep the focus with the destination when possible. A status message
    // must not activate another window while the user is entering a password.
    if let Some((handle, _)) = window::find_window::<window::MainWindow>(cx) {
        handle
            .update(cx, |_, window, cx| alerts::toast(message, window, cx))
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbw_desktop_core::{FakeBackend, ItemKind};

    #[test]
    fn resolves_the_confirmed_owner_even_when_item_ids_match() {
        let backend = FakeBackend::new();
        let accounts = backend.accounts().unwrap();
        let [first, second] = [&accounts[0].id, &accounts[1].id];
        for account in [first, second] {
            backend.unlock_now(account);
            backend.add_logins(account, 1);
        }
        let left = backend.items(first).unwrap();
        let right = backend.items(second).unwrap();
        let duplicate = left
            .iter()
            .find(|a| a.kind == ItemKind::Login && right.iter().any(|b| b.id == a.id))
            .unwrap();
        for (account, value) in [(first, "mock-first"), (second, "mock-second")] {
            let mut item = backend.item(account, &duplicate.id).unwrap();
            let ItemContent::Login(login) = &mut item.data.content else {
                panic!("expected fixture login");
            };
            login.password = value.into();
            backend
                .edit_item(account, &duplicate.id, &item.data)
                .unwrap();
        }
        let selection = Selection {
            account: second.clone(),
            item: duplicate.id.clone(),
        };
        let password = read_password(&backend, &selection).unwrap();
        assert!(password.expose() == "mock-second");
        backend.lock(second).unwrap();
        assert!(matches!(
            read_password(&backend, &selection),
            Err(Error::Locked)
        ));
    }

    #[test]
    fn respects_backend_reprompt() {
        let backend = FakeBackend::new();
        let account = backend.accounts().unwrap()[0].id.clone();
        backend.unlock_now(&account);
        let item = backend
            .items(&account)
            .unwrap()
            .into_iter()
            .find(|item| item.reprompt && item.kind == ItemKind::Login)
            .unwrap();
        let selection = Selection {
            account,
            item: item.id,
        };
        assert!(matches!(
            read_password(&backend, &selection),
            Err(Error::RepromptRequired)
        ));
    }
}
