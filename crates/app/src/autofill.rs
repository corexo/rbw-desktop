//! One-shot native password fill. The user confirms the entry and destination,
//! then invokes the shortcut again in the original field before the deadline.
#[path = "autofill_macos.rs"]
mod macos;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{App, AppContext as _, FocusHandle, Global, Subscription, Task, Window};
use rbw_desktop_core::{Account, AccountId, Backend, Error, ItemContent, ItemId, LockState, Secret};
use rbw_desktop_ui::{ConfirmEvent, Confirmation};

use crate::accounts::{Accounts, same_unlocked_profile};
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
}

trait BoundDestination: Destination {
    fn deliver(
        &self,
        password: Secret,
        expires: Instant,
        permit: WritePermit,
        now: impl Fn() -> Instant + Send + 'static,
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
    fn revoke_for(&self, owner: &AccountId, closing: &AccountId) -> Option<Self> {
        if owner != closing {
            return None;
        }
        self.revoke();
        Some(self.clone())
    }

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
            Self::Unconfirmed => "Select and confirm an entry before filling the password.",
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
    Confirmed(Selection, Instant),
}

struct Pending<T> {
    target: T,
    expires: Instant,
    stage: Stage,
    permit: WritePermit,
}

impl<T: Destination> Pending<T> {
    fn authorize(capture: Result<T, TargetError>, now: Instant) -> Result<Self, Abort> {
        Ok(Self {
            target: capture.map_err(Abort::Target)?,
            expires: now + LIFETIME,
            stage: Stage::Choosing,
            permit: WritePermit::default(),
        })
    }

    fn select(&mut self, expires: Instant, selected: Selection, now: Instant) -> bool {
        if self.expires != expires || self.permit.check(expires, now).is_err() {
            return false;
        }
        self.stage = Stage::Selected(selected);
        true
    }

    fn confirm(&mut self, expires: Instant, selection: &Selection, now: Instant) -> bool {
        if self.expires != expires
            || self.permit.check(expires, now).is_err()
            || !matches!(&self.stage, Stage::Selected(current) if current == selection)
        {
            return false;
        }
        self.stage = Stage::Confirmed(selection.clone(), now);
        true
    }

    fn selection(&self) -> Option<&Selection> {
        match &self.stage {
            Stage::Choosing => None,
            Stage::Selected(selection) | Stage::Confirmed(selection, _) => Some(selection),
        }
    }

    fn confirmed(&self) -> Option<&Selection> {
        match &self.stage {
            Stage::Confirmed(selection, _) => Some(selection),
            _ => None,
        }
    }

    fn verify(&self, now: Instant) -> Result<(), Abort> {
        if !matches!(&self.stage, Stage::Confirmed(_, at) if *at <= now) {
            return Err(Abort::Unconfirmed);
        }
        self.permit.check(self.expires, now).map_err(Abort::Target)?;
        self.target.validate().map_err(Abort::Target)?;
        self.permit
            .check(self.expires, Instant::now())
            .map_err(Abort::Target)
    }
}

impl<T: BoundDestination> Pending<T> {
    fn begin_delivery(self, now: Instant) -> Result<Delivery<T>, Abort> {
        self.verify(now)?;
        let Stage::Confirmed(selection, _) = self.stage else {
            return Err(Abort::Unconfirmed);
        };
        Ok(Delivery {
            target: self.target,
            expires: self.expires,
            selection,
            permit: self.permit,
        })
    }
}

struct Delivery<T> {
    target: T,
    expires: Instant,
    selection: Selection,
    permit: WritePermit,
}

impl<T: BoundDestination> Delivery<T> {
    fn finish(
        self,
        backend: &dyn Backend,
        password: rbw_desktop_core::Result<Secret>,
        now: impl Fn() -> Instant + Send + 'static,
    ) -> Result<(), Abort> {
        self.permit.check(self.expires, now()).map_err(Abort::Target)?;
        let password = password.map_err(Abort::from_read_error)?;
        self.selection
            .check_source(backend)
            .map_err(Abort::from_read_error)?;
        self.target
            .deliver(password, self.expires, self.permit, now)
            .map_err(Abort::Target)
    }
}

struct Inspection {
    expires: Instant,
    selected: Selection,
    target: String,
    permit: WritePermit,
    cancelled: bool,
}

fn same_source(expected: &Account, current: Option<&Account>) -> bool {
    current.is_some_and(|owner| {
        same_unlocked_profile(expected, owner) && expected.last_sync == owner.last_sync
    })
}

impl Inspection {
    fn is_live(&self, current: Option<&Account>, now: Instant) -> bool {
        !self.cancelled && now < self.expires && same_source(&self.selected.account, current)
    }

    fn outcome(
        &self,
        current: Option<&Account>,
        now: Instant,
        verification: Result<(), Abort>,
    ) -> Option<&'static str> {
        self.is_live(current, now).then(|| match verification {
            Ok(()) => "Password sent to the confirmed field.",
            Err(error) => error.message(),
        })
    }
}

struct Autofill {
    accessibility: macos::Accessibility,
    busy: bool,
    closing: Arc<Mutex<Vec<AccountId>>>,
    pending: Option<Pending<macos::NativeTarget>>,
    inspection: Option<Inspection>,
    _accounts: Subscription,
    _hotkey: macos::Hotkey,
    _events: Task<()>,
}

impl Global for Autofill {}

/// Keep the profile unavailable while a lock or sign-out is queued or running.
/// Dropping an unstarted backend task also releases its reservation.
pub(crate) struct AccountClosing {
    id: AccountId,
    closing: Arc<Mutex<Vec<AccountId>>>,
    permit: Option<WritePermit>,
}

impl AccountClosing {
    pub(crate) fn wait_for_started_write(&self) {
        if let Some(permit) = &self.permit {
            permit.wait_for_started_write();
        }
    }
}

impl Drop for AccountClosing {
    fn drop(&mut self) {
        let mut closing = self.closing.lock().expect("autofill account close");
        if let Some(index) = closing.iter().position(|id| id == &self.id) {
            closing.swap_remove(index);
        }
    }
}

/// Revoke synchronously on the UI thread; only the backend task waits for AX.
pub(crate) fn lock_requested(id: &AccountId, cx: &App) -> Option<AccountClosing> {
    let state = cx.try_global::<Autofill>()?;
    state
        .closing
        .lock()
        .expect("autofill account close")
        .push(id.clone());
    let permit = if let Some(active) = &state.inspection {
        active.permit.revoke_for(&active.selected.account.id, id)
    } else {
        state.pending.as_ref().and_then(|pending| {
            pending.permit.revoke_for(&pending.selection()?.account.id, id)
        })
    };
    Some(AccountClosing {
        id: id.clone(),
        closing: state.closing.clone(),
        permit,
    })
}

fn source_available(account: &Account, cx: &App) -> bool {
    same_source(account, Accounts::global(cx).read(cx).get(&account.id))
        && !cx
            .global::<Autofill>()
            .closing
            .lock()
            .expect("autofill account close")
            .contains(&account.id)
}

pub fn init(cx: &mut App) {
    let Ok(accessibility) = macos::Accessibility::new() else {
        return;
    };
    let (send, mut received) = unbounded();
    let Ok(hotkey) = macos::Hotkey::register(send) else {
        return;
    };
    let events = cx.spawn(async move |cx| {
        while let Some(pressed) = received.next().await {
            cx.update(|cx| on_shortcut(pressed, cx));
        }
    });
    let accounts = cx.observe(&Accounts::global(cx), |accounts, cx| {
        let accounts = accounts.read(cx);
        let unlocked = |expected: &Account| same_source(expected, accounts.get(&expected.id));
        let state = cx.global::<Autofill>();
        let cancel_at = state
            .pending
            .as_ref()
            .filter(|pending| pending.selection().is_some_and(|s| !unlocked(&s.account)))
            .map(|pending| pending.expires);
        let cancel_at = cancel_at.or_else(|| {
            state
                .inspection
                .as_ref()
                .filter(|inspection| {
                    !inspection.is_live(
                        accounts.get(&inspection.selected.account.id),
                        Instant::now(),
                    )
                })
                .map(|inspection| inspection.expires)
        });
        if let Some(expires) = cancel_at {
            cancel(expires, cx);
            clear_chooser(expires, cx);
        }
    });
    cx.set_global(Autofill {
        accessibility,
        busy: false,
        closing: Arc::default(),
        pending: None,
        inspection: None,
        _accounts: accounts,
        _hotkey: hotkey,
        _events: events,
    });
    cx.on_app_quit(|cx| {
        let state = cx.global_mut::<Autofill>();
        state.pending = None;
        if let Some(active) = &state.inspection {
            active.permit.revoke();
        }
        async {}
    })
    .detach();
}

fn on_shortcut(pressed: Instant, cx: &mut App) {
    if cx.global::<Autofill>().busy || pressed.elapsed() >= LIFETIME {
        return;
    }
    if let Some(pending) = cx.global_mut::<Autofill>().pending.take() {
        fill_prepared(pending, pressed, cx);
        return;
    }

    let started = pressed;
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
    let state = cx.try_global::<Autofill>()?;
    if let Some(inspection) = state.inspection.as_ref()
        && inspection.expires == expires
    {
        return Some(inspection.target.clone());
    }
    state
        .pending
        .as_ref()
        .filter(|pending| pending.expires == expires && Instant::now() < expires)
        .map(|pending| pending.target.label().to_owned())
}

pub fn confirmed_label(expires: Instant, cx: &App) -> Option<(String, bool)> {
    let state = cx.try_global::<Autofill>()?;
    if let Some(inspection) = state.inspection.as_ref()
        && inspection.expires == expires
    {
        let selected = &inspection.selected;
        return Some((format!("{} · {}", selected.name, selected.owner), true));
    }
    let pending = state.pending.as_ref()?;
    if pending.expires != expires || Instant::now() >= expires {
        return None;
    }
    let selection = pending.confirmed()?;
    Some((format!("{} · {}", selection.name, selection.owner), false))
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
        let state = cx.global_mut::<Autofill>();
        revoke(&mut state.pending, expires);
        if let Some(active) = state.inspection.as_mut()
            && active.expires == expires
        {
            // Keep the barrier reachable even if the UI closes during dispatch.
            active.cancelled = true;
            active.permit.revoke();
        }
    }
}

fn clear_chooser(expires: Instant, cx: &mut App) {
    if let Some((handle, main)) = window::find_window::<window::MainWindow>(cx) {
        handle
            .update(cx, |_, window, cx| {
                main.update(cx, |main, cx| main.clear_autofill(expires, window, cx));
            })
            .ok();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DialogOutcome {
    Prepared,
    Cancelled,
    Expired,
}

fn dialog_closed<T: Destination>(
    pending: &mut Option<Pending<T>>,
    expires: Instant,
    selection: &Selection,
    outcome: ConfirmEvent,
    now: Instant,
) -> DialogOutcome {
    if outcome != ConfirmEvent::Confirmed {
        revoke(pending, expires);
        DialogOutcome::Cancelled
    } else if pending
        .as_mut()
        .is_some_and(|pending| pending.confirm(expires, selection, now))
    {
        DialogOutcome::Prepared
    } else {
        DialogOutcome::Expired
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
    if !source_available(&selection.account, cx)
        || !cx
            .global_mut::<Autofill>()
            .pending
            .as_mut()
            .is_some_and(|pending| pending.select(expires, selection.clone(), Instant::now()))
    {
        return;
    }
    alerts::confirm_autofill(
        Confirmation {
            title: format!("Fill password in {target}?").into(),
            message: format!(
                "Allow one password fill for {} from {}. Return to this field and press ⌘⇧⌥F again to fill without submitting.",
                selection.name, selection.owner,
            )
            .into(),
            confirm: "Allow One Fill".into(),
            destructive: true, // Default to Cancel, not disclosure.
        },
        expires,
        window,
        cx,
        move |cx| {
            cx.try_global::<Autofill>()
                .and_then(|state| state.pending.as_ref())
                .is_some_and(|pending| pending.expires == expires && Instant::now() < expires)
        },
        move |outcome, window, cx| {
            let state = cx.global_mut::<Autofill>();
            match dialog_closed(
                &mut state.pending,
                expires,
                &selection,
                outcome,
                Instant::now(),
            ) {
                DialogOutcome::Prepared => {
                    window.focus(&prepared_focus, cx);
                    window.refresh();
                }
                DialogOutcome::Cancelled => {
                    cx.defer(move |cx| clear_chooser(expires, cx));
                }
                DialogOutcome::Expired => {
                    alerts::toast("Autofill selection changed or expired.", window, cx);
                }
            }
        },
    );
}

fn fill_prepared(pending: Pending<macos::NativeTarget>, pressed: Instant, cx: &mut App) {
    let expires = pending.expires;
    let Some(selected) = pending.confirmed().cloned() else {
        clear_chooser(expires, cx);
        show_message(Abort::Unconfirmed.message(), cx);
        return;
    };
    if !source_available(&selected.account, cx) {
        clear_chooser(expires, cx);
        show_message(Abort::Locked.message(), cx);
        return;
    }
    let state = cx.global_mut::<Autofill>();
    state.busy = true;
    state.inspection = Some(Inspection {
        expires,
        selected,
        target: pending.target.label().to_owned(),
        permit: pending.permit.clone(),
        cancelled: false,
    });
    refresh_chooser(cx);

    let work = backend::call(cx, move |backend| Ok(fill(pending, pressed, backend)));
    cx.spawn(async move |cx| {
        let result = work.await.unwrap_or(Err(Abort::Unavailable));
        cx.update(|cx| {
            let state = cx.global_mut::<Autofill>();
            state.busy = false;
            let Some(inspection) = state
                .inspection
                .take()
                .filter(|inspection| inspection.expires == expires)
            else {
                return;
            };
            let current = Accounts::global(cx);
            let current = current.read(cx).get(&inspection.selected.account.id);
            let outcome = inspection.outcome(current, Instant::now(), result);
            clear_chooser(expires, cx);
            if let Some(message) = outcome {
                if result.is_err() {
                    show_message(message, cx);
                } else if let Some((handle, _)) = window::find_window::<window::MainWindow>(cx) {
                    // Leave the user in the target application to review the fill.
                    handle
                        .update(cx, |_, window, cx| alerts::toast(message, window, cx))
                        .ok();
                }
            }
        });
    })
    .detach();
}

fn refresh_chooser(cx: &mut App) {
    if let Some((handle, _)) = window::find_window::<window::MainWindow>(cx) {
        handle.update(cx, |_, window, _| window.refresh()).ok();
    }
}

fn fill<T: BoundDestination>(
    pending: Pending<T>,
    pressed: Instant,
    backend: &dyn Backend,
) -> Result<(), Abort> {
    // A queued shortcut from before the dialog was accepted is not consent.
    let delivery = pending.begin_delivery(pressed)?;
    let password = delivery
        .selection
        .read(backend, &delivery.permit, delivery.expires);
    delivery.finish(backend, password, Instant::now)
}

impl Selection {
    fn check_source(&self, backend: &dyn Backend) -> rbw_desktop_core::Result<()> {
        let current = backend.account(&self.account.id)?;
        if !same_unlocked_profile(&self.account, &current) {
            return Err(Error::Locked);
        }
        if current.last_sync != self.account.last_sync {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn read(
        &self,
        backend: &dyn Backend,
        permit: &WritePermit,
        expires: Instant,
    ) -> rbw_desktop_core::Result<Secret> {
        if self.account.state != LockState::Unlocked
            || self
                .account
                .email
                .as_deref()
                .is_none_or(|email| email.trim().is_empty())
        {
            return Err(Error::Locked);
        }
        // The account poll can lag a sync. Do not fetch a password from a
        // newer snapshot than the one the user confirmed.
        self.check_source(backend)?;
        permit
            .check(expires, Instant::now())
            .map_err(|_| Error::Locked)?;
        let item = backend.item(&self.account.id, &self.item);
        self.check_source(backend)?;
        let item = item?;
        if item.reprompt {
            return Err(Error::RepromptRequired);
        }
        if item.id != self.item || item.data.name != self.name {
            return Err(Error::NotFound);
        }
        let ItemContent::Login(login) = item.data.content else {
            return Err(Error::NotFound);
        };
        let password = login.password;
        if password.expose().is_empty() || password.expose().contains('\0') {
            return Err(Error::NotFound);
        }
        Ok(password)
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
            now: impl Fn() -> Instant + Send + 'static,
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
            name: item.data.name.clone(),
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
            delivery
                .selection
                .read(&backend, &delivery.permit, delivery.expires)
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

        let mut late_confirmation = selected();
        assert!(late_confirmation.confirm(
            late_confirmation.expires,
            &selection,
            now + Duration::from_secs(1),
        ));
        assert_eq!(
            fill(late_confirmation, now, &backend),
            Err(Abort::Unconfirmed)
        );
        let revoked = confirmed();
        revoked.permit.revoke();
        assert_eq!(
            fill(revoked, now, &backend),
            Err(Abort::Target(TargetError::Revoked))
        );
        assert_eq!(writes.get(), 0);
        let allowed = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&allowed);
        let used = allowed.permit.clone();
        let expires = allowed.expires;
        assert_eq!(allowed.finish(&backend, password, move || now), Ok(()));
        assert!(matches!(
            used.claim(expires, || now),
            Err(TargetError::Failed)
        ));
        assert_eq!((reads.get(), writes.get()), (1, 1));

        for failure in [TargetError::Permission, TargetError::Changed] {
            let delivery = confirmed().begin_delivery(now).unwrap();
            let password = fetch(&delivery);
            status.set(Err(failure));
            assert_eq!(
                delivery.finish(&backend, password, move || now),
                Err(Abort::Target(failure))
            );
            status.set(Ok(()));
        }

        let delivery = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&delivery);
        let deadline = delivery.expires;
        let clock_reads = Cell::new(0);
        assert_eq!(
            delivery.finish(&backend, password, move || {
                let read = clock_reads.get();
                clock_reads.set(read + 1);
                if read < 2 { now } else { deadline }
            }),
            Err(Abort::Target(TargetError::Expired)),
        );
        let delivery = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&delivery);
        delivery.permit.revoke();
        assert_eq!(
            delivery.finish(&backend, password, move || now),
            Err(Abort::Target(TargetError::Revoked))
        );
        assert_eq!(fill(confirmed(), now, &backend), Ok(()));
        assert_eq!(writes.get(), 2);
        let delivery = confirmed().begin_delivery(now).unwrap();
        let password = fetch(&delivery);
        backend.lock(&selection.account.id).unwrap();
        assert_eq!(
            delivery.finish(&backend, password, move || now),
            Err(Abort::Locked)
        );
        assert_eq!((reads.get(), writes.get()), (6, 2));
    }

    #[test]
    fn preparation_and_verification_alone_do_not_deliver() {
        let backend = FakeBackend::new();
        let selection = Selection {
            account: backend.accounts().unwrap()[0].clone(),
            item: ItemId("synthetic".into()),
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
    fn cancelling_the_confirmation_discards_the_old_request_and_allows_restart() {
        let backend = FakeBackend::new();
        let selection = Selection {
            account: backend.accounts().unwrap()[0].clone(),
            item: ItemId("synthetic".into()),
            name: "Synthetic Login".into(),
            owner: "Test Account".into(),
        };
        let status = Cell::new(Ok(()));
        let writes = Cell::new(0);
        let target = || TestDestination {
            status: &status,
            writes: &writes,
        };
        let now = Instant::now();
        let mut first = Pending::authorize(Ok(target()), now).unwrap();
        let expires = first.expires;
        assert!(first.select(expires, selection.clone(), now));

        // Both Escape and the Cancel button emit this dialog result.
        let mut pending = Some(first);
        assert_eq!(
            dialog_closed(
                &mut pending,
                expires,
                &selection,
                ConfirmEvent::Cancelled,
                now
            ),
            DialogOutcome::Cancelled,
        );
        assert!(pending.is_none());

        let revised = now + Duration::from_secs(1);
        let mut next = Pending::authorize(Ok(target()), revised).unwrap();
        let next_expires = next.expires;
        assert!(next.select(next_expires, selection.clone(), revised));
        let mut pending = Some(next);
        assert_eq!(
            dialog_closed(
                &mut pending,
                expires,
                &selection,
                ConfirmEvent::Cancelled,
                revised
            ),
            DialogOutcome::Cancelled,
        );
        assert_eq!(
            dialog_closed(
                &mut pending,
                next_expires,
                &selection,
                ConfirmEvent::Confirmed,
                revised
            ),
            DialogOutcome::Prepared,
        );
        assert_eq!(pending.unwrap().verify(revised), Ok(()));
        assert_eq!(writes.get(), 0);
    }

    #[test]
    fn a_late_success_is_suppressed_after_the_source_locks_or_changes() {
        let backend = FakeBackend::new();
        let id = backend.accounts().unwrap()[0].id.clone();
        backend.unlock_now(&id);
        let expected = backend.account(&id).unwrap();
        let now = Instant::now();
        let inspection = Inspection {
            expires: now + LIFETIME,
            selected: Selection {
                account: expected.clone(),
                item: ItemId("synthetic".into()),
                name: "Synthetic Login".into(),
                owner: "Test Account".into(),
            },
            target: "Screen Sharing · synthetic.test:5900".into(),
            permit: WritePermit::default(),
            cancelled: false,
        };
        assert!(inspection.outcome(Some(&expected), now, Ok(())).is_some());

        backend.lock(&id).unwrap();
        assert_eq!(
            inspection.outcome(Some(&backend.account(&id).unwrap()), now, Ok(())),
            None
        );
        let mut replaced = expected.clone();
        replaced.email = Some("replaced@example.invalid".into());
        assert_eq!(inspection.outcome(Some(&replaced), now, Ok(())), None);
        let mut synced = expected.clone();
        synced.last_sync = None;
        assert_eq!(inspection.outcome(Some(&synced), now, Ok(())), None);
        assert_eq!(
            inspection.outcome(Some(&expected), inspection.expires, Ok(())),
            None
        );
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
            name: backend.item(second, &duplicate.id).unwrap().data.name,
            owner: "Second Test Account".into(),
        };
        let read = |selected: &Selection| {
            selected.read(&backend, &WritePermit::default(), Instant::now() + LIFETIME)
        };
        let password = read(&selection).unwrap();
        assert!(password.expose() == "mock-second");
        let mut rebound = selection.clone();
        rebound.account.email = Some("replaced@example.invalid".into());
        assert!(matches!(read(&rebound), Err(Error::Locked)));
        let mut renamed = selection.clone();
        renamed.name.push_str(" (stale)");
        assert!(matches!(read(&renamed), Err(Error::NotFound)));
        backend.lock(second).unwrap();
        assert!(matches!(read(&selection), Err(Error::Locked)));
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
            selection.read(&backend, &WritePermit::default(), Instant::now() + LIFETIME),
            Err(Error::RepromptRequired)
        ));
        backend
            .unlock_item(&account, &selection.item, &FakeBackend::PASSWORD.into())
            .unwrap();
        assert!(matches!(
            selection.read(&backend, &WritePermit::default(), Instant::now() + LIFETIME),
            Err(Error::RepromptRequired)
        ));
    }
}
