//! One-shot native password fill. The first shortcut opens the account search;
//! the second, after confirmation, fills only the original password field.
#[path = "autofill_macos.rs"]
mod macos;

use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{App, Global, Subscription, Task, Window};
use rbw_desktop_core::{Account, Backend, Error, ItemContent, ItemId, Secret};
use rbw_desktop_ui::Confirmation;

use crate::accounts::{Accounts, read_from_unlocked_profile, same_unlocked_profile};
use crate::{alerts, backend, window};

const LIFETIME: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
struct Selection {
    account: Account,
    item: ItemId,
}

use macos::TargetError;

trait Destination {
    fn validate(&self) -> Result<(), TargetError>;
    /// Called only after final validation of the destination.
    fn write_verified(&self, value: &str, expires: Instant) -> Result<(), TargetError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Abort {
    Target(TargetError),
    Unconfirmed,
    Locked,
    Reprompt,
    Unavailable,
}

impl Abort {
    fn message(self) -> &'static str {
        match self {
            Self::Target(error) => error.message(),
            Self::Unconfirmed => "Select and confirm an entry before autofill.",
            Self::Locked => "The source account is locked.",
            Self::Reprompt => "Protected entries are unavailable for Autofill.",
            Self::Unavailable => "The selected password is unavailable.",
        }
    }

    fn from_read_error(error: Error) -> Self {
        match error {
            Error::Locked => Self::Locked,
            Error::RepromptRequired => Self::Reprompt,
            _ => Self::Unavailable,
        }
    }
}

enum Stage {
    Choosing,
    Selected(Selection),
    Confirmed(Selection),
}

struct Pending<T> {
    target: T,
    expires: Instant,
    stage: Stage,
}

impl<T: Destination> Pending<T> {
    fn authorize(capture: Result<T, TargetError>, now: Instant) -> Result<Self, Abort> {
        Ok(Self {
            target: capture.map_err(Abort::Target)?,
            expires: now + LIFETIME,
            stage: Stage::Choosing,
        })
    }

    fn select(&mut self, expires: Instant, selected: Selection, now: Instant) -> bool {
        if self.expires != expires || now >= expires || matches!(self.stage, Stage::Confirmed(_)) {
            return false;
        }
        self.stage = Stage::Selected(selected);
        true
    }

    fn confirm(&mut self, expires: Instant, selection: &Selection, now: Instant) -> bool {
        if self.expires != expires
            || now >= expires
            || !matches!(&self.stage, Stage::Selected(current) if current == selection)
        {
            return false;
        }
        self.stage = Stage::Confirmed(selection.clone());
        true
    }

    fn selection(&self) -> Option<&Selection> {
        match &self.stage {
            Stage::Choosing => None,
            Stage::Selected(selection) | Stage::Confirmed(selection) => Some(selection),
        }
    }

    fn begin(self, now: Instant) -> Result<Delivery<T>, Abort> {
        let Stage::Confirmed(selection) = self.stage else {
            return Err(Abort::Unconfirmed);
        };
        check_deadline(self.expires, now)?;
        self.target.validate().map_err(Abort::Target)?;
        check_deadline(self.expires, Instant::now())?;
        Ok(Delivery {
            target: self.target,
            expires: self.expires,
            selection,
        })
    }
}

/// A single permission to fetch one entry and fill one destination. Each
/// shortcut consumes its request, even when validation fails.
struct Delivery<T> {
    target: T,
    expires: Instant,
    selection: Selection,
}

impl<T: Destination> Delivery<T> {
    fn finish(
        self,
        password: rbw_desktop_core::Result<Secret>,
        owner_unlocked: bool,
        now: impl Fn() -> Instant,
    ) -> Result<(), Abort> {
        check_deadline(self.expires, now())?;
        if !owner_unlocked {
            return Err(Abort::Locked);
        }
        let password = password.map_err(Abort::from_read_error)?;
        // The source read runs asynchronously; establish that the currently
        // focused native destination is still the requested one, then check
        // the deadline once more in case accessibility queries took time.
        self.target.validate().map_err(Abort::Target)?;
        check_deadline(self.expires, now())?;
        self.target
            .write_verified(password.expose(), self.expires)
            .map_err(Abort::Target)
    }
}

fn check_deadline(expires: Instant, now: Instant) -> Result<(), Abort> {
    if now >= expires {
        Err(Abort::Target(TargetError::Expired))
    } else {
        Ok(())
    }
}

struct Autofill {
    pending: Option<Pending<macos::NativeTarget>>,
    filling: Option<SourceGuard>,
    _accounts: Subscription,
    _hotkey: macos::Hotkey,
    _events: Task<()>,
}

impl Global for Autofill {}

struct SourceGuard {
    account: Account,
    revoked: bool,
}

impl SourceGuard {
    fn observe(&mut self, unlocked: bool) {
        self.revoked |= !unlocked;
    }
}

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
    let accounts = cx.observe(&Accounts::global(cx), |accounts, cx| {
        let accounts = accounts.read(cx);
        let unlocked = |expected: &Account| {
            accounts
                .get(&expected.id)
                .is_some_and(|current| same_unlocked_profile(expected, current))
        };
        let state = cx.global::<Autofill>();
        let cancel_at = state
            .pending
            .as_ref()
            .filter(|pending| pending.selection().is_some_and(|s| !unlocked(&s.account)))
            .map(|pending| pending.expires);
        let source = state.filling.as_ref().map(|guard| unlocked(&guard.account));
        if let Some(expires) = cancel_at {
            cancel(expires, cx);
            clear_chooser(expires, cx);
        }
        if let Some(unlocked) = source
            && let Some(guard) = &mut cx.global_mut::<Autofill>().filling
        {
            guard.observe(unlocked);
        }
    });
    cx.set_global(Autofill {
        pending: None,
        filling: None,
        _accounts: accounts,
        _hotkey: hotkey,
        _events: events,
    });
}

fn on_shortcut(cx: &mut App) {
    if cx.global::<Autofill>().filling.is_some() {
        return;
    }
    if let Some(pending) = cx.global_mut::<Autofill>().pending.take() {
        clear_chooser(pending.expires, cx);
        match pending.begin(Instant::now()) {
            Ok(delivery) => fill(delivery, cx),
            Err(error) => notify(error.message(), cx),
        }
        return;
    }

    let pending = match Pending::authorize(macos::NativeTarget::capture(), Instant::now()) {
        Ok(pending) => pending,
        Err(error) => {
            window::with_main_window(cx, move |_, window, cx| {
                alerts::toast(error.message(), window, cx);
            });
            cx.activate(true);
            return;
        }
    };
    let expires = pending.expires;
    cx.global_mut::<Autofill>().pending = Some(pending);
    window::with_main_window(cx, move |window_view, window, cx| {
        window_view.show_autofill(expires, window, cx);
    });
    cx.activate(true);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(LIFETIME).await;
        cx.update(|cx| {
            cancel(expires, cx);
            clear_chooser(expires, cx);
        });
    })
    .detach();
}

pub fn target_name(expires: Instant, cx: &App) -> Option<String> {
    cx.try_global::<Autofill>()?
        .pending
        .as_ref()
        .filter(|pending| pending.expires == expires && Instant::now() < expires)
        .map(|pending| pending.target.label())
}

fn revoke<T>(pending: &mut Option<Pending<T>>, expires: Instant) {
    if pending
        .as_ref()
        .is_some_and(|pending| pending.expires == expires)
    {
        *pending = None;
    }
}

pub fn cancel(expires: Instant, cx: &mut App) {
    if cx.try_global::<Autofill>().is_some() {
        revoke(&mut cx.global_mut::<Autofill>().pending, expires);
    }
}

fn clear_chooser(expires: Instant, cx: &mut App) {
    if let Some((handle, main)) = window::find_window::<window::MainWindow>(cx) {
        handle
            .update(cx, |_, _, cx| {
                main.update(cx, |main, cx| main.clear_autofill(expires, cx));
            })
            .ok();
    }
}

pub fn choose(
    expires: Instant,
    account: Account,
    item: ItemId,
    name: String,
    owner: String,
    window: &mut Window,
    cx: &mut App,
) {
    let selection = Selection { account, item };
    let Some(target) = target_name(expires, cx) else {
        alerts::toast(
            "Autofill expired. Start again in the target application.",
            window,
            cx,
        );
        return;
    };
    if !cx
        .global_mut::<Autofill>()
        .pending
        .as_mut()
        .is_some_and(|pending| pending.select(expires, selection.clone(), Instant::now()))
    {
        return;
    }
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
            if cx
                .global_mut::<Autofill>()
                .pending
                .as_mut()
                .is_some_and(|pending| pending.confirm(expires, &selection, Instant::now()))
            {
                window.refresh();
            } else {
                alerts::toast(
                    "Autofill expired. Start again in the target application.",
                    window,
                    cx,
                );
            }
        },
    );
}

fn fill(delivery: Delivery<macos::NativeTarget>, cx: &mut App) {
    cx.global_mut::<Autofill>().filling = Some(SourceGuard {
        account: delivery.selection.account.clone(),
        revoked: false,
    });
    let selection = delivery.selection.clone();
    let password = backend::call(cx, move |backend| selection.read(backend));
    cx.spawn(async move |cx| {
        let password = password.await;
        cx.update(|cx| {
            let Some(mut guard) = cx.global_mut::<Autofill>().filling.take() else {
                return;
            };
            let owner_unlocked = Accounts::global(cx)
                .read(cx)
                .get(&delivery.selection.account.id)
                .is_some_and(|current| same_unlocked_profile(&delivery.selection.account, current));
            guard.observe(owner_unlocked);
            if let Err(error) = delivery.finish(password, !guard.revoked, Instant::now) {
                notify(error.message(), cx);
            }
        });
    })
    .detach();
}

impl Selection {
    fn read(&self, backend: &dyn Backend) -> rbw_desktop_core::Result<Secret> {
        // Only a confirmed request reaches here. Check owning profile before
        // asking for an unprotected item and again before using the reply.
        let item = read_from_unlocked_profile(backend, &self.account, |profile| {
            backend.item(profile, &self.item)
        })?;
        if item.reprompt {
            return Err(Error::RepromptRequired);
        }
        match item.data.content {
            ItemContent::Login(login) if !login.password.expose().is_empty() => Ok(login.password),
            _ => Err(Error::NotFound),
        }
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

    use std::cell::Cell;

    struct TestDestination<'a> {
        status: &'a Cell<Result<(), TargetError>>,
        writes: &'a Cell<usize>,
    }

    impl Destination for TestDestination<'_> {
        fn validate(&self) -> Result<(), TargetError> {
            self.status.get()
        }

        fn write_verified(&self, value: &str, _: Instant) -> Result<(), TargetError> {
            assert!(value == "synthetic-password");
            self.writes.set(self.writes.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn only_a_confirmed_current_request_reaches_the_verified_field() {
        let backend = FakeBackend::new();
        let account = backend.accounts().unwrap()[0].id.clone();
        backend.unlock_now(&account);
        let id = backend
            .items(&account)
            .unwrap()
            .into_iter()
            .find(|item| item.kind == ItemKind::Login && !item.reprompt)
            .unwrap()
            .id;
        let mut item = backend.item(&account, &id).unwrap();
        let ItemContent::Login(login) = &mut item.data.content else {
            panic!("expected fixture login");
        };
        login.password = "synthetic-password".into();
        backend.edit_item(&account, &id, &item.data).unwrap();
        let selection = Selection {
            account: backend.account(&account).unwrap(),
            item: id,
        };
        let reads = Cell::new(0);
        let writes = Cell::new(0);
        let status = Cell::new(Ok(()));
        let now = Instant::now();
        let authorized = || {
            Pending::authorize(
                status.get().map(|()| TestDestination {
                    status: &status,
                    writes: &writes,
                }),
                now,
            )
        };
        let selected = || {
            let mut request = authorized().unwrap();
            assert!(request.select(request.expires, selection.clone(), now));
            request
        };
        let confirmed = || {
            let mut request = selected();
            assert!(request.confirm(request.expires, &selection, now));
            request
        };
        let fetch = |delivery: &Delivery<TestDestination<'_>>| {
            reads.set(reads.get() + 1);
            delivery.selection.read(&backend)
        };

        assert!(matches!(
            authorized().unwrap().begin(now),
            Err(Abort::Unconfirmed)
        ));
        assert!(matches!(selected().begin(now), Err(Abort::Unconfirmed)));

        let mut cancelled = Some(confirmed());
        let expiry = cancelled.as_ref().unwrap().expires;
        revoke(&mut cancelled, expiry);
        assert!(cancelled.take().is_none());

        status.set(Err(TargetError::Permission));
        assert!(matches!(
            authorized(),
            Err(Abort::Target(TargetError::Permission))
        ));
        status.set(Ok(()));
        let changed = confirmed();
        status.set(Err(TargetError::Changed));
        assert!(matches!(
            changed.begin(now),
            Err(Abort::Target(TargetError::Changed))
        ));
        status.set(Ok(()));
        let expired = confirmed();
        let expiry = expired.expires;
        assert!(matches!(
            expired.begin(expiry),
            Err(Abort::Target(TargetError::Expired))
        ));
        assert_eq!((reads.get(), writes.get()), (0, 0));

        let allowed = confirmed().begin(now).unwrap();
        let password = fetch(&allowed);
        assert_eq!(allowed.finish(password, true, || now), Ok(()));
        assert_eq!((reads.get(), writes.get()), (1, 1));

        for failure in [TargetError::Permission, TargetError::Changed] {
            let delivery = confirmed().begin(now).unwrap();
            let password = fetch(&delivery);
            status.set(Err(failure));
            assert_eq!(
                delivery.finish(password, true, || now),
                Err(Abort::Target(failure))
            );
            status.set(Ok(()));
        }

        let delivery = confirmed().begin(now).unwrap();
        let password = fetch(&delivery);
        let deadline = delivery.expires;
        let clock = Cell::new(now);
        assert_eq!(
            delivery.finish(password, true, || clock.replace(deadline)),
            Err(Abort::Target(TargetError::Expired)),
        );
        let delivery = confirmed().begin(now).unwrap();
        let mut guard = SourceGuard {
            account: selection.account.clone(),
            revoked: false,
        };
        let password = fetch(&delivery);
        guard.observe(false);
        guard.observe(true);
        assert_eq!(
            delivery.finish(password, !guard.revoked, || now),
            Err(Abort::Locked)
        );
        assert_eq!((reads.get(), writes.get()), (5, 1));
    }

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
            account: backend.account(second).unwrap(),
            item: duplicate.id.clone(),
        };
        let password = selection.read(&backend).unwrap();
        assert!(password.expose() == "mock-second");
        let mut rebound = selection.clone();
        rebound.account.email = Some("replaced@example.invalid".into());
        assert!(matches!(rebound.read(&backend), Err(Error::Locked)));
        backend.lock(second).unwrap();
        assert!(matches!(selection.read(&backend), Err(Error::Locked)));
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
            account: backend.account(&account).unwrap(),
            item: item.id,
        };
        assert!(matches!(
            selection.read(&backend),
            Err(Error::RepromptRequired)
        ));
        backend
            .unlock_item(&account, &selection.item, &FakeBackend::PASSWORD.into())
            .unwrap();
        assert!(matches!(
            selection.read(&backend),
            Err(Error::RepromptRequired)
        ));
    }
}
