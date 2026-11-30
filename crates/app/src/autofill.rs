//! Opt-in preview of a verified native password destination. The second
//! shortcut rechecks the prepared target without reading or writing a password.
#[path = "autofill_macos.rs"]
mod macos;

#[cfg(test)]
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{App, AppContext as _, FocusHandle, Global, Subscription, Task, Window};
use rbw_desktop_core::{Account, ItemId};
#[cfg(test)]
use rbw_desktop_core::{Backend, Error, ItemContent, Secret};
use rbw_desktop_ui::Confirmation;

#[cfg(test)]
use crate::accounts::read_from_unlocked_profile;
use crate::accounts::{Accounts, same_unlocked_profile};
use crate::{alerts, window};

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
}

#[cfg(test)]
trait BoundDestination: Destination {
    fn deliver(
        &self,
        password: Secret,
        expires: Instant,
        permit: WritePermit,
        now: impl Fn() -> Instant,
    ) -> Result<(), TargetError>;
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum WriteState {
    #[default]
    Ready,
    Revoked,
    Dispatching,
    Finished,
}

#[cfg(test)]
#[derive(Default)]
struct Handoff {
    state: Mutex<WriteState>,
    finished: Condvar,
}

#[cfg(test)]
#[derive(Clone, Default)]
struct WritePermit(Arc<Handoff>);

#[cfg(test)]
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

#[cfg(test)]
struct WriteGrant<'a> {
    handoff: &'a Handoff,
}

#[cfg(test)]
impl Drop for WriteGrant<'_> {
    fn drop(&mut self) {
        *self.handoff.state.lock().expect("autofill permit") = WriteState::Finished;
        self.handoff.finished.notify_all();
    }
}

#[cfg(test)]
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
    #[cfg(test)]
    Locked,
    #[cfg(test)]
    Reprompt,
    #[cfg(test)]
    Unavailable,
}

impl Abort {
    fn message(self) -> &'static str {
        match self {
            Self::Target(error) => error.message(),
            Self::Unconfirmed => "Select and confirm an entry before checking the target.",
            #[cfg(test)]
            Self::Locked => "The source account is locked.",
            #[cfg(test)]
            Self::Reprompt => "Protected entries are unavailable for Autofill.",
            #[cfg(test)]
            Self::Unavailable => "The selected password is unavailable.",
        }
    }

    #[cfg(test)]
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

    fn verify(&self, now: Instant) -> Result<(), Abort> {
        if self.confirmed().is_none() {
            return Err(Abort::Unconfirmed);
        }
        check_deadline(self.expires, now)?;
        self.target.validate().map_err(Abort::Target)?;
        check_deadline(self.expires, Instant::now())
    }
}

#[cfg(test)]
impl<T: BoundDestination> Pending<T> {
    fn begin_delivery(self, now: Instant) -> Result<Delivery<T>, Abort> {
        self.verify(now)?;
        let Stage::Confirmed(selection) = self.stage else {
            return Err(Abort::Unconfirmed);
        };
        Ok(Delivery {
            target: self.target,
            expires: self.expires,
            selection,
        })
    }
}

/// Synthetic contract for a future destination that can bind the write to
/// the confirmed target. The AX preview does not implement credential delivery.
#[cfg(test)]
struct Delivery<T> {
    target: T,
    expires: Instant,
    selection: Selection,
}

#[cfg(test)]
impl<T: BoundDestination> Delivery<T> {
    fn finish(
        self,
        backend: &dyn Backend,
        password: rbw_desktop_core::Result<Secret>,
        permit: WritePermit,
        now: impl Fn() -> Instant,
    ) -> Result<(), Abort> {
        permit.check(self.expires, now()).map_err(Abort::Target)?;
        let password = password.map_err(Abort::from_read_error)?;
        let current = backend
            .account(&self.selection.account.id)
            .map_err(Abort::from_read_error)?;
        if !same_unlocked_profile(&self.selection.account, &current) {
            return Err(Abort::Locked);
        }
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
    busy: bool,
    pending: Option<Pending<macos::NativeTarget>>,
    _accounts: Subscription,
    _hotkey: macos::Hotkey,
    _events: Task<()>,
}

impl Global for Autofill {}

#[cfg(test)]
struct SourceGuard {
    account: Account,
    permit: WritePermit,
}

#[cfg(test)]
impl SourceGuard {
    fn lock_requested(&self, id: &rbw_desktop_core::AccountId) {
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
        if let Some(expires) = cancel_at {
            cancel(expires, cx);
            clear_chooser(expires, cx);
        }
    });
    cx.set_global(Autofill {
        accessibility,
        busy: false,
        pending: None,
        _accounts: accounts,
        _hotkey: hotkey,
        _events: events,
    });
}

fn on_shortcut(cx: &mut App) {
    if cx.global::<Autofill>().busy {
        return;
    }
    if let Some(pending) = cx.global_mut::<Autofill>().pending.take() {
        clear_chooser(pending.expires, cx);
        verify_prepared(pending, cx);
        return;
    }

    let started = Instant::now();
    let accessibility = cx.global::<Autofill>().accessibility.clone();
    cx.global_mut::<Autofill>().busy = true;
    let capture = cx.background_spawn(async move { accessibility.capture(started + LIFETIME) });
    cx.spawn(async move |cx| {
        let capture = capture.await;
        cx.update(|cx| {
            cx.global_mut::<Autofill>().busy = false;
            match Pending::authorize(capture, started) {
                Ok(pending) if Instant::now() < pending.expires => show_chooser(pending, cx),
                Ok(_) => show_message(TargetError::Expired.message(), cx),
                Err(error) => {
                    show_message(error.message(), cx);
                }
            }
        });
    })
    .detach();
}

fn show_chooser(pending: Pending<macos::NativeTarget>, cx: &mut App) {
    let Some((handle, main)) = window::find_window::<window::MainWindow>(cx) else {
        return;
    };
    let expires = pending.expires;
    cx.global_mut::<Autofill>().pending = Some(pending);
    if handle
        .update(cx, |_, window, cx| {
            window.activate_window();
            main.update(cx, |window_view, cx| {
                window_view.show_autofill(expires, window, cx)
            });
        })
        .is_err()
    {
        cancel(expires, cx);
        return;
    }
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
            title: format!("Preview Autofill in {target}?").into(),
            message: format!(
                "Check the destination for {} from {}. This preview does not read the password.",
                selection.name, selection.owner,
            )
            .into(),
            confirm: "Prepare Target Check".into(),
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

fn verify_prepared(pending: Pending<macos::NativeTarget>, cx: &mut App) {
    cx.global_mut::<Autofill>().busy = true;
    let verification = cx.background_spawn(async move { pending.verify(Instant::now()) });
    cx.spawn(async move |cx| {
        let verification = verification.await;
        cx.update(|cx| {
            cx.global_mut::<Autofill>().busy = false;
            let message = match verification {
                Ok(()) => "Target verified. This macOS preview cannot fill the password.",
                Err(error) => error.message(),
            };
            show_message(message, cx);
        });
    })
    .detach();
}

#[cfg(test)]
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

fn show_message(message: &'static str, cx: &mut App) {
    if let Some((handle, _)) = window::find_window::<window::MainWindow>(cx) {
        handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                alerts::toast(message, window, cx);
            })
            .ok();
        cx.activate(true);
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
    }

    impl BoundDestination for TestDestination<'_> {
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
            authorized().unwrap().begin_delivery(now),
            Err(Abort::Unconfirmed)
        ));
        assert!(matches!(
            selected().begin_delivery(now),
            Err(Abort::Unconfirmed)
        ));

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
            changed.begin_delivery(now),
            Err(Abort::Target(TargetError::Changed))
        ));
        status.set(Ok(()));
        let expired = confirmed();
        let expiry = expired.expires;
        assert!(matches!(
            expired.begin_delivery(expiry),
            Err(Abort::Target(TargetError::Expired))
        ));
        assert_eq!((reads.get(), writes.get()), (0, 0));

        let allowed = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&allowed);
        assert_eq!(
            allowed.finish(&backend, password, WritePermit::default(), || now),
            Ok(())
        );
        assert_eq!((reads.get(), writes.get()), (1, 1));

        for failure in [TargetError::Permission, TargetError::Changed] {
            let delivery = confirmed().begin_delivery(now).unwrap();
            let password = fetch(&delivery);
            status.set(Err(failure));
            assert_eq!(
                delivery.finish(&backend, password, WritePermit::default(), || now),
                Err(Abort::Target(failure))
            );
            status.set(Ok(()));
        }

        let delivery = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&delivery);
        let deadline = delivery.expires;
        let clock_reads = Cell::new(0);
        assert_eq!(
            delivery.finish(&backend, password, WritePermit::default(), || {
                let read = clock_reads.get();
                clock_reads.set(read + 1);
                if read < 2 { now } else { deadline }
            }),
            Err(Abort::Target(TargetError::Expired)),
        );
        let delivery = confirmed().begin_delivery(now).unwrap();
        let guard = SourceGuard {
            account: selection.account.clone(),
            permit: WritePermit::default(),
        };
        let password = fetch(&delivery);
        guard.observe(false);
        guard.observe(true);
        assert_eq!(
            delivery.finish(&backend, password, guard.permit.clone(), || now),
            Err(Abort::Target(TargetError::Revoked))
        );
        let delivery = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&delivery);
        backend.lock(&selection.account.id).unwrap();
        assert_eq!(
            delivery.finish(&backend, password, WritePermit::default(), || now),
            Err(Abort::Locked)
        );
        assert_eq!((reads.get(), writes.get()), (6, 1));
    }

    #[test]
    fn the_preview_validates_the_prepared_target_without_delivering() {
        let backend = FakeBackend::new();
        let selection = Selection {
            account: backend.accounts().unwrap()[0].clone(),
            item: ItemId("preview".into()),
            name: "Synthetic Login".into(),
            owner: "Test Account".into(),
        };
        let status = Cell::new(Ok(()));
        let writes = Cell::new(0);
        let now = Instant::now();
        let mut pending = Pending::authorize(
            Ok(TestDestination {
                status: &status,
                writes: &writes,
            }),
            now,
        )
        .unwrap();
        assert!(pending.select(pending.expires, selection.clone(), now));
        assert!(pending.confirm(pending.expires, &selection, now));
        assert_eq!(pending.verify(now), Ok(()));
        status.set(Err(TargetError::Changed));
        assert_eq!(
            pending.verify(now),
            Err(Abort::Target(TargetError::Changed))
        );
        assert_eq!(writes.get(), 0);
    }

    #[test]
    fn a_bound_destination_rejects_retargeting_after_the_client_check() {
        let target = Cell::new("prepared.example");
        let writes = Cell::new(0);
        let exact_destination = || {
            (target.get() == "prepared.example")
                .then_some(())
                .ok_or(TargetError::Changed)
        };
        let permit = WritePermit::default();
        let expires = Instant::now() + LIFETIME;

        assert_eq!(
            checked_write(expires, &permit, Instant::now, exact_destination, || {
                // A hypothetical provider accepts the expected target as part
                // of delivery. A client-side recheck alone is insufficient.
                target.set("other.example");
                let _grant = permit.claim(expires, Instant::now)?;
                exact_destination()?;
                writes.set(writes.get() + 1);
                Ok(())
            }),
            Err(TargetError::Changed)
        );
        assert_eq!(writes.get(), 0);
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
            prepare_then_replace().begin_delivery(now),
            Err(Abort::Unconfirmed)
        ));
        let mut pending = prepare_then_replace();
        assert!(pending.confirm(pending.expires, &second, now));
        let delivery = pending.begin_delivery(now).unwrap();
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
