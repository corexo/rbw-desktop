//! One-shot native password fill. The first shortcut opens the account search;
//! the second, after confirmation, fills only the original password field.
#[path = "autofill_macos.rs"]
mod macos;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{App, AppContext as _, FocusHandle, Global, Subscription, Task, Window};
use rbw_desktop_core::{Account, AccountId, Backend, Error, ItemContent, ItemId, Secret};
use rbw_desktop_ui::Confirmation;

use crate::accounts::{Accounts, read_from_unlocked_profile, same_unlocked_profile};
use crate::{alerts, backend, window};

const LIFETIME: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Selection {
    pub account: Account,
    pub item: ItemId,
    pub name: String,
    pub owner: String,
}

use macos::TargetError;

trait Destination {
    fn validate(&self) -> Result<(), TargetError>;

    fn deliver(
        &self,
        password: Secret,
        expires: Instant,
        permit: WritePermit,
        now: impl Fn() -> Instant,
    ) -> Result<(), TargetError>;
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum WriteState {
    #[default]
    Ready,
    Revoked,
    Dispatching,
    Finished,
}

#[derive(Default)]
struct Handoff {
    state: Mutex<WriteState>,
    finished: Condvar,
}

#[derive(Clone, Default)]
struct WritePermit(Arc<Handoff>);

impl WritePermit {
    fn revoke(&self) {
        let mut state = self.0.state.lock().expect("autofill permit");
        if *state == WriteState::Ready {
            *state = WriteState::Revoked;
        }
    }

    fn check(&self, expires: Instant, now: Instant) -> Result<(), TargetError> {
        Self::check_ready(*self.0.state.lock().expect("autofill permit"), expires, now)
    }

    fn check_ready(state: WriteState, expires: Instant, now: Instant) -> Result<(), TargetError> {
        match state {
            WriteState::Revoked => Err(TargetError::Revoked),
            WriteState::Ready if now >= expires => Err(TargetError::Expired),
            WriteState::Ready => Ok(()),
            WriteState::Dispatching | WriteState::Finished => Err(TargetError::Failed),
        }
    }

    /// The one-shot boundary between an attempt that can still be revoked
    /// and a write already handed to the OS. Never hold the mutex during I/O.
    fn claim(
        &self,
        expires: Instant,
        now: impl FnOnce() -> Instant,
    ) -> Result<WriteGrant<'_>, TargetError> {
        let mut state = self.0.state.lock().expect("autofill permit");
        Self::check_ready(*state, expires, now())?;
        *state = WriteState::Dispatching;
        Ok(WriteGrant { handoff: &self.0 })
    }

    fn wait_for_started_write(&self) {
        let state = self.0.state.lock().expect("autofill permit");
        drop(
            self.0
                .finished
                .wait_while(state, |state| *state == WriteState::Dispatching)
                .expect("autofill write completion"),
        );
    }
}

struct WriteGrant<'a> {
    handoff: &'a Handoff,
}

impl Drop for WriteGrant<'_> {
    fn drop(&mut self) {
        *self.handoff.state.lock().expect("autofill permit") = WriteState::Finished;
        self.handoff.finished.notify_all();
    }
}

fn checked_write(
    expires: Instant,
    permit: &WritePermit,
    now: impl Fn() -> Instant,
    validate: impl FnOnce() -> Result<(), TargetError>,
    write: impl FnOnce() -> Result<(), TargetError>,
) -> Result<(), TargetError> {
    permit.check(expires, now())?;
    validate()?;
    permit.check(expires, now())?;
    write()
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
        if self.expires != expires || now >= expires {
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

    fn confirmed(&self) -> Option<&Selection> {
        match &self.stage {
            Stage::Confirmed(selection) => Some(selection),
            _ => None,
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
        permit: WritePermit,
        now: impl Fn() -> Instant,
    ) -> Result<(), Abort> {
        permit.check(self.expires, now()).map_err(Abort::Target)?;
        let password = password.map_err(Abort::from_read_error)?;
        self.target
            .deliver(password, self.expires, permit, now)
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
    accessibility: macos::Accessibility,
    capturing: bool,
    pending: Option<Pending<macos::NativeTarget>>,
    filling: Option<SourceGuard>,
    _accounts: Subscription,
    _hotkey: macos::Hotkey,
    _events: Task<()>,
}

impl Global for Autofill {}

struct SourceGuard {
    account: Account,
    permit: WritePermit,
}

impl Drop for SourceGuard {
    fn drop(&mut self) {
        self.permit.revoke();
    }
}

impl SourceGuard {
    fn lock_requested(&self, id: &AccountId) {
        if self.account.id == *id {
            self.permit.revoke();
        }
    }

    fn observe(&self, unlocked: bool) {
        if !unlocked {
            self.permit.revoke();
        }
    }
}

pub fn init(cx: &mut App) {
    let Ok(accessibility) = macos::Accessibility::new() else {
        return;
    };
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
            && let Some(guard) = &cx.global::<Autofill>().filling
        {
            guard.observe(unlocked);
        }
    });
    cx.set_global(Autofill {
        accessibility,
        capturing: false,
        pending: None,
        filling: None,
        _accounts: accounts,
        _hotkey: hotkey,
        _events: events,
    });
}

fn on_shortcut(cx: &mut App) {
    let state = cx.global::<Autofill>();
    if state.capturing || state.filling.is_some() {
        return;
    }
    if let Some(pending) = cx.global_mut::<Autofill>().pending.take() {
        clear_chooser(pending.expires, cx);
        if let Some(owner) = pending
            .confirmed()
            .map(|selection| selection.account.clone())
        {
            begin_fill(pending, owner, cx);
        } else {
            notify(Abort::Unconfirmed.message(), cx);
        }
        return;
    }

    let started = Instant::now();
    let accessibility = cx.global::<Autofill>().accessibility.clone();
    cx.global_mut::<Autofill>().capturing = true;
    let capture = cx.background_spawn(async move { accessibility.capture(started + LIFETIME) });
    cx.spawn(async move |cx| {
        let capture = capture.await;
        cx.update(|cx| {
            cx.global_mut::<Autofill>().capturing = false;
            match Pending::authorize(capture, started) {
                Ok(pending) if Instant::now() < pending.expires => show_chooser(pending, cx),
                Ok(_) => notify(TargetError::Expired.message(), cx),
                Err(error) => {
                    window::with_main_window(cx, move |_, window, cx| {
                        alerts::toast(error.message(), window, cx);
                    });
                    cx.activate(true);
                }
            }
        });
    })
    .detach();
}

fn show_chooser(pending: Pending<macos::NativeTarget>, cx: &mut App) {
    let expires = pending.expires;
    cx.global_mut::<Autofill>().pending = Some(pending);
    window::with_main_window(cx, move |window_view, window, cx| {
        window_view.show_autofill(expires, window, cx);
    });
    cx.activate(true);
    cx.spawn(async move |cx| {
        let remaining = expires.saturating_duration_since(Instant::now());
        cx.background_executor().timer(remaining).await;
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
        .map(|pending| pending.target.label().to_owned())
}

pub fn confirmed_label(expires: Instant, cx: &App) -> Option<String> {
    let pending = cx.try_global::<Autofill>()?.pending.as_ref()?;
    if pending.expires != expires || Instant::now() >= expires {
        return None;
    }
    let selection = pending.confirmed()?;
    Some(format!("{} · {}", selection.name, selection.owner))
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

/// Revokes a queued autofill synchronously. The returned barrier belongs on
/// the backend thread, before lock or sign-out. It waits only when handing
/// the value to macOS already won the race with revocation.
pub fn account_lock_requested(id: &AccountId, cx: &mut App) -> impl FnOnce() + Send + use<> {
    let permit = cx.try_global::<Autofill>().and_then(|state| {
        let guard = state
            .filling
            .as_ref()
            .filter(|guard| guard.account.id == *id)?;
        guard.lock_requested(id);
        Some(guard.permit.clone())
    });
    let expires = cx
        .try_global::<Autofill>()
        .and_then(|state| state.pending.as_ref())
        .and_then(|pending| {
            pending
                .selection()
                .filter(|selection| selection.account.id == *id)
                .map(|_| pending.expires)
        });
    if let Some(expires) = expires {
        cancel(expires, cx);
        cx.defer(move |cx| clear_chooser(expires, cx));
    }
    move || {
        if let Some(permit) = permit {
            permit.wait_for_started_write();
        }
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
    selection: Selection,
    prepared_focus: FocusHandle,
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
                "Use {} from {}. Return to the same password field and press ⌘⇧⌥F again.",
                selection.name, selection.owner,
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
                window.focus(&prepared_focus, cx);
                window.refresh();
            } else {
                alerts::toast("Autofill selection changed or expired.", window, cx);
            }
        },
    );
}

fn begin_fill(pending: Pending<macos::NativeTarget>, owner: Account, cx: &mut App) {
    let permit = WritePermit::default();
    cx.global_mut::<Autofill>().filling = Some(SourceGuard {
        account: owner,
        permit: permit.clone(),
    });
    let precheck = cx.background_spawn(async move { pending.begin(Instant::now()) });
    cx.spawn(async move |cx| {
        let result = async {
            let delivery = precheck.await?;
            let password = cx.update(|cx| {
                check_source(&delivery, &permit, cx)?;
                let selection = delivery.selection.clone();
                Ok(backend::call(cx, move |backend| selection.read(backend)))
            })?;
            let password = password.await;
            cx.update(|cx| check_source(&delivery, &permit, cx))?;
            cx.background_executor()
                .spawn(async move { delivery.finish(password, permit, Instant::now) })
                .await
        }
        .await;
        cx.update(|cx| {
            cx.global_mut::<Autofill>().filling = None;
            if let Err(error) = result {
                notify(error.message(), cx);
            }
        });
    })
    .detach();
}

fn check_source(
    delivery: &Delivery<macos::NativeTarget>,
    permit: &WritePermit,
    cx: &App,
) -> Result<(), Abort> {
    let expected = &delivery.selection.account;
    if !Accounts::global(cx)
        .read(cx)
        .get(&expected.id)
        .is_some_and(|current| same_unlocked_profile(expected, current))
    {
        permit.revoke();
    }
    permit
        .check(delivery.expires, Instant::now())
        .map_err(Abort::Target)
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

        fn deliver(
            &self,
            password: Secret,
            expires: Instant,
            permit: WritePermit,
            now: impl Fn() -> Instant,
        ) -> Result<(), TargetError> {
            checked_write(
                expires,
                &permit,
                &now,
                || self.validate(),
                || {
                    let _grant = permit.claim(expires, &now)?;
                    assert!(password.expose() == "synthetic-password");
                    self.writes.set(self.writes.get() + 1);
                    Ok(())
                },
            )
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
            name: "Synthetic Login".into(),
            owner: "Test Account".into(),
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
        assert_eq!(
            allowed.finish(password, WritePermit::default(), || now),
            Ok(())
        );
        assert_eq!((reads.get(), writes.get()), (1, 1));

        for failure in [TargetError::Permission, TargetError::Changed] {
            let delivery = confirmed().begin(now).unwrap();
            let password = fetch(&delivery);
            status.set(Err(failure));
            assert_eq!(
                delivery.finish(password, WritePermit::default(), || now),
                Err(Abort::Target(failure))
            );
            status.set(Ok(()));
        }

        let delivery = confirmed().begin(now).unwrap();
        let password = fetch(&delivery);
        let deadline = delivery.expires;
        let clock_reads = Cell::new(0);
        assert_eq!(
            delivery.finish(password, WritePermit::default(), || {
                let read = clock_reads.get();
                clock_reads.set(read + 1);
                if read < 2 { now } else { deadline }
            }),
            Err(Abort::Target(TargetError::Expired)),
        );
        let delivery = confirmed().begin(now).unwrap();
        let guard = SourceGuard {
            account: selection.account.clone(),
            permit: WritePermit::default(),
        };
        let password = fetch(&delivery);
        guard.observe(false);
        guard.observe(true);
        assert_eq!(
            delivery.finish(password, guard.permit.clone(), || now),
            Err(Abort::Target(TargetError::Revoked))
        );
        assert_eq!((reads.get(), writes.get()), (5, 1));
    }

    #[test]
    fn a_replacement_choice_revokes_the_first_preparation() {
        let backend = FakeBackend::new();
        let account = backend.accounts().unwrap()[0].clone();
        let first = Selection {
            account,
            item: ItemId("first".into()),
            name: "First Login".into(),
            owner: "Test Account".into(),
        };
        let second = Selection {
            item: ItemId("second".into()),
            name: "Second Login".into(),
            ..first.clone()
        };
        let status = Cell::new(Ok(()));
        let writes = Cell::new(0);
        let now = Instant::now();
        let target = || TestDestination {
            status: &status,
            writes: &writes,
        };
        let prepare_then_replace = || {
            let mut pending = Pending::authorize(Ok(target()), now).unwrap();
            assert!(pending.select(pending.expires, first.clone(), now));
            assert!(pending.confirm(pending.expires, &first, now));
            assert!(pending.select(pending.expires, second.clone(), now));
            assert!(!pending.confirm(pending.expires, &first, now));
            assert!(pending.confirmed().is_none());
            pending
        };

        assert!(matches!(
            prepare_then_replace().begin(now),
            Err(Abort::Unconfirmed)
        ));
        let mut pending = prepare_then_replace();
        assert!(pending.confirm(pending.expires, &second, now));
        let delivery = pending.begin(now).unwrap();
        assert!(delivery.selection == second);
        assert_eq!(writes.get(), 0);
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
            name: "Synthetic Login".into(),
            owner: "Second Test Account".into(),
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
            name: "Protected Login".into(),
            owner: "Test Account".into(),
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
