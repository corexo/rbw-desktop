//! Accounts: each account on this computer with its server, state, custom
//! display label, order, auto-lock timeout, sync/lock controls, Touch ID
//! (on macOS), and the shared PIN that unlocks them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use gpui::base::input::{InputEvent, InputState};
use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, Focusable as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use rbw_desktop_core::{Account, AccountId, Error, LockState, Secret, pin::MIN_LENGTH};
use rbw_desktop_ui::{
    ActiveTheme as _, ButtonStyle, Confirmation, IconName, Select, Selected, avatar, button, card,
    field_error, setting_row, switch, text_field,
};

use super::general::duration_label;
use super::organizations::Organizations;
use super::store::Store;
use crate::accounts::{self, Accounts, server_name};
use crate::alerts;
use crate::backend;
use crate::clipboard;
use crate::pin;
use crate::preferences;
use crate::vault_cache;
use crate::window;

const LOCK_AFTER: [u64; 7] = [60, 5 * 60, 15 * 60, 30 * 60, 3600, 4 * 3600, 24 * 3600];

struct LabelInput {
    input: Entity<InputState>,
    _subscription: Subscription,
}

struct LockAfter {
    select: Entity<Select>,
    choices: Vec<Duration>,
    _selected: Subscription,
}

pub struct AccountsPage {
    store: Entity<Store>,
    labels: HashMap<AccountId, LabelInput>,
    organizations: HashMap<AccountId, Entity<Organizations>>,
    lock_after: HashMap<AccountId, LockAfter>,
    syncing: HashSet<AccountId>,
    locking: HashSet<AccountId>,
    account_tasks: HashMap<AccountId, Task<()>>,
    syncing_all: bool,
    locking_all: bool,
    bulk_task: Task<()>,
    current_pin: Entity<InputState>,
    new_pin: Entity<InputState>,
    repeat_pin: Entity<InputState>,
    changing_pin: bool,
    pin_problem: Option<SharedString>,
    setting_pin: Task<()>,
    busy: bool,
    _subscriptions: Vec<Subscription>,
}

impl AccountsPage {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field =
            |placeholder: &'static str, cx: &mut Context<Self>| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .masked(true)
                        .placeholder(placeholder)
                });
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => {
                            if this.changing_pin {
                                this.save_changed_pin(window, cx);
                            } else {
                                this.set_pin(window, cx);
                            }
                        }
                        InputEvent::Change => {
                            if this.pin_problem.take().is_some() {
                                cx.notify();
                            }
                        }
                        InputEvent::Focus | InputEvent::Blur => {}
                    }
                })
                .detach();
                input
            };
        let current_pin = field("Current PIN", cx);
        let new_pin = field("New PIN", cx);
        let repeat_pin = field("Repeat PIN", cx);
        let mut subscriptions = vec![
            cx.observe(&Accounts::global(cx), |this, _, cx| {
                this.follow_store(cx);
            }),
            cx.observe(&store, |this, _, cx| {
                this.follow_store(cx);
            }),
        ];
        if let Some(prefs) = preferences::try_global(cx) {
            subscriptions.push(cx.observe(&prefs, |_, _, cx| cx.notify()));
        }
        let mut this = Self {
            store,
            labels: HashMap::new(),
            organizations: HashMap::new(),
            lock_after: HashMap::new(),
            syncing: HashSet::new(),
            locking: HashSet::new(),
            account_tasks: HashMap::new(),
            syncing_all: false,
            locking_all: false,
            bulk_task: Task::ready(()),
            current_pin,
            new_pin,
            repeat_pin,
            changing_pin: false,
            pin_problem: None,
            setting_pin: Task::ready(()),
            busy: false,
            _subscriptions: subscriptions,
        };
        this.sync_label_inputs(window, cx);
        this.follow_store(cx);
        this
    }

    fn sync_label_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = Accounts::global(cx).read(cx).list().to_vec();
        self.labels
            .retain(|id, _| accounts.iter().any(|account| account.id == *id));
        for account in accounts {
            let saved = accounts::custom_label(&account, cx).unwrap_or_default();
            if let Some(known) = self.labels.get(&account.id) {
                let focused = known.input.read(cx).focus_handle(cx).is_focused(window);
                if !focused && known.input.read(cx).value() != saved {
                    known
                        .input
                        .update(cx, |input, cx| input.set_value(saved.clone(), window, cx));
                }
                continue;
            }
            let placeholder = accounts::name(&account);
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                if !saved.is_empty() {
                    state.set_value(saved.clone(), window, cx);
                }
                state
            });
            let account_id = account.id.clone();
            let sub = cx.subscribe(&input, move |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    this.save_label(&account_id, cx);
                }
                InputEvent::Change | InputEvent::Focus => {}
            });
            self.labels.insert(
                account.id,
                LabelInput {
                    input,
                    _subscription: sub,
                },
            );
        }
    }

    fn save_label(&mut self, account_id: &AccountId, cx: &mut Context<Self>) {
        let Some(entry) = self.labels.get(account_id) else {
            return;
        };
        let value = entry.input.read(cx).value().to_string();
        let trimmed = value.trim();
        let existing = Accounts::global(cx)
            .read(cx)
            .get(account_id)
            .and_then(|account| accounts::custom_label(account, cx))
            .unwrap_or_default();
        if trimmed == existing {
            return;
        }
        accounts::set_label(account_id, trimmed, cx);
    }

    fn follow_store(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<AccountId> = Accounts::global(cx)
            .read(cx)
            .list()
            .iter()
            .filter(|account| account.state != LockState::SignedOut)
            .map(|account| account.id.clone())
            .collect();
        // The entity owns its directory data, pending confirmation and request.
        // Drop all three on lock, sign-out or reuse of the profile name.
        self.organizations.retain(|_, page| page.read(cx).current(cx));
        if backend::supports_organizations(cx) {
            let accounts = Accounts::global(cx).read(cx).list().to_vec();
            for account in accounts {
                if account.state != LockState::Unlocked || accounts::signing_out(&account.id, cx) {
                    continue;
                }
                self.organizations
                    .entry(account.id.clone())
                    .or_insert_with(|| cx.new(|_| Organizations::new(account)));
            }
        }
        self.lock_after.retain(|id, _| ids.contains(id));
        for id in ids {
            let Some(timeout) = self.store.read(cx).get(&id).map(|s| s.lock_timeout) else {
                continue;
            };
            let mut choices: Vec<Duration> = LOCK_AFTER
                .iter()
                .copied()
                .map(Duration::from_secs)
                .collect();
            if !choices.contains(&timeout) {
                choices.push(timeout);
            }
            let selected = choices
                .iter()
                .position(|d| *d == timeout)
                .unwrap_or_default();
            let labels: Vec<String> = choices.iter().copied().map(duration_label).collect();
            match self.lock_after.get_mut(&id) {
                Some(known) => {
                    if known.choices != choices || known.select.read(cx).selected() != selected {
                        known
                            .select
                            .update(cx, |select, cx| select.set_options(labels, selected, cx));
                        known.choices = choices;
                    }
                }
                None => {
                    let select = cx.new(|cx| Select::new("Lock after", labels, selected, cx));
                    let account = id.clone();
                    let selected = cx.subscribe(&select, move |this, _, Selected(index), cx| {
                        let Some(timeout) = this
                            .lock_after
                            .get(&account)
                            .and_then(|known| known.choices.get(*index).copied())
                        else {
                            return;
                        };
                        this.store.update(cx, |store, cx| {
                            store.update(&account, |s| s.lock_timeout = timeout, cx);
                        });
                    });
                    self.lock_after.insert(
                        id,
                        LockAfter {
                            select,
                            choices,
                            _selected: selected,
                        },
                    );
                }
            }
        }
        cx.notify();
    }

    fn apply_lock_timeout_to_all(
        &mut self,
        timeout: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<AccountId> = self.lock_after.keys().cloned().collect();
        self.store.update(cx, |store, cx| {
            for account in &targets {
                store.update(account, |settings| settings.lock_timeout = timeout, cx);
            }
        });
        alerts::toast("Lock timeout applied to all accounts.", window, cx);
        cx.notify();
    }

    fn sync_one(&mut self, account: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        if self.syncing.contains(&account) {
            return;
        }
        self.syncing.insert(account.clone());
        cx.notify();
        let key = account.clone();
        let finished = account.clone();
        let task = backend::request_network_in(
            window,
            cx,
            move |backend| backend.sync(&account),
            move |this, result, window, cx| {
                this.syncing.remove(&finished);
                this.account_tasks.remove(&finished);
                match result {
                    Ok(()) => {
                        vault_cache::invalidate(&finished, cx);
                        accounts::refresh(cx);
                    }
                    Err(error) => alerts::toast(backend::describe(&error), window, cx),
                }
                cx.notify();
            },
        );
        self.account_tasks.insert(key, task);
    }

    fn lock_one(&mut self, account: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        if self.locking.contains(&account) {
            return;
        }
        self.locking.insert(account.clone());
        cx.notify();
        let lock = pin::lock(account.clone(), cx);
        let key = account.clone();
        let finished = account.clone();
        let task = backend::request_in(window, cx, lock, move |this, result, window, cx| {
            this.locking.remove(&finished);
            this.account_tasks.remove(&finished);
            match result {
                Ok(()) => {
                    clipboard::account_closed(&finished, cx);
                    vault_cache::clear_account(&finished, cx);
                    let any_left = Accounts::global(cx)
                        .read(cx)
                        .list()
                        .iter()
                        .any(|item| item.state == LockState::Unlocked && item.id != finished);
                    if !any_left {
                        clipboard::all_closed(cx);
                    }
                    accounts::refresh(cx);
                }
                Err(error) => alerts::toast(backend::describe(&error), window, cx),
            }
            cx.notify();
        });
        self.account_tasks.insert(key, task);
    }

    fn sync_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.syncing_all {
            return;
        }
        let unlocked: Vec<AccountId> = Accounts::global(cx)
            .read(cx)
            .list()
            .iter()
            .filter(|account| account.state == LockState::Unlocked)
            .map(|account| account.id.clone())
            .collect();
        if unlocked.is_empty() {
            return;
        }
        self.syncing_all = true;
        cx.notify();
        self.bulk_task = backend::request_network_in(
            window,
            cx,
            move |backend| {
                let mut synced = Vec::new();
                let mut failed = Vec::new();
                for account in unlocked {
                    match backend.sync(&account) {
                        Ok(()) => synced.push(account),
                        Err(error) => failed.push((account, error)),
                    }
                }
                Ok((synced, failed))
            },
            |this, result, window, cx| {
                this.syncing_all = false;
                if let Ok((synced, failed)) = result {
                    for account in &synced {
                        vault_cache::invalidate(account, cx);
                    }
                    accounts::refresh(cx);
                    if let Some((_, error)) = failed.into_iter().next() {
                        alerts::toast(backend::describe(&error), window, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn lock_all_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locking_all {
            return;
        }
        self.locking_all = true;
        cx.notify();
        let locking = accounts::lock_all(cx);
        self.bulk_task = cx.spawn_in(window, async move |this, cx| {
            let failed = locking.await;
            this.update_in(cx, |this, window, cx| {
                this.locking_all = false;
                if let Some((_, error)) = failed.into_iter().next() {
                    alerts::toast(backend::describe(&error), window, cx);
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn validate_new_pin(&self, new: &str, repeated: &str) -> Option<SharedString> {
        if new.chars().count() < MIN_LENGTH {
            Some(format!("A PIN has at least {MIN_LENGTH} characters.").into())
        } else if new != repeated {
            Some("The PINs don't match.".into())
        } else {
            None
        }
    }

    fn set_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = self.new_pin.read(cx).value().to_string();
        let repeated = self.repeat_pin.read(cx).value().to_string();
        if self.busy || new.is_empty() {
            return;
        }
        self.pin_problem = self.validate_new_pin(&new, &repeated);
        if self.pin_problem.is_some() {
            cx.notify();
            return;
        }
        self.busy = true;
        cx.notify();
        let setting = pin::set(Secret::new(new), cx);
        self.setting_pin = cx.spawn_in(window, async move |this, cx| {
            let result = setting.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        for input in [&this.new_pin, &this.repeat_pin] {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    }
                    Err(error) => {
                        this.pin_problem = Some(backend::describe(&error).into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn start_change_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.changing_pin = true;
        self.pin_problem = None;
        for input in [&self.current_pin, &self.new_pin, &self.repeat_pin] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.current_pin
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn cancel_change_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.changing_pin = false;
        self.pin_problem = None;
        for input in [&self.current_pin, &self.new_pin, &self.repeat_pin] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    fn save_changed_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current_pin.read(cx).value().to_string();
        let new = self.new_pin.read(cx).value().to_string();
        let repeated = self.repeat_pin.read(cx).value().to_string();
        if self.busy || current.is_empty() || new.is_empty() {
            return;
        }
        self.pin_problem = self.validate_new_pin(&new, &repeated);
        if self.pin_problem.is_some() {
            cx.notify();
            return;
        }
        self.busy = true;
        cx.notify();
        let changing = pin::change(Secret::new(current), Secret::new(new), cx);
        self.setting_pin = cx.spawn_in(window, async move |this, cx| {
            let result = changing.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.changing_pin = false;
                        this.pin_problem = None;
                        for input in [&this.current_pin, &this.new_pin, &this.repeat_pin] {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        alerts::toast("PIN changed.", window, cx);
                    }
                    Err(Error::WrongPin { left: 1 }) => {
                        this.pin_problem = Some("Incorrect current PIN. One try left.".into());
                    }
                    Err(Error::WrongPin { left }) => {
                        this.pin_problem =
                            Some(format!("Incorrect current PIN. {left} tries left.").into());
                    }
                    Err(Error::NoPin) => {
                        this.changing_pin = false;
                        this.pin_problem =
                            Some("Too many wrong PINs. The PIN has been removed.".into());
                        for input in [&this.current_pin, &this.new_pin, &this.repeat_pin] {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    }
                    Err(error) => {
                        this.pin_problem = Some(backend::describe(&error).into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn confirm_remove_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        alerts::confirm(
            Confirmation {
                title: "Remove PIN?".into(),
                message: "You will need each account’s master password to unlock again.".into(),
                confirm: "Remove PIN".into(),
                destructive: true,
            },
            window,
            cx,
            move |window, cx| {
                page.update(cx, |this, cx| this.remove_pin_confirmed(window, cx))
                    .ok();
            },
        );
    }

    fn remove_pin_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = pin::remove(cx) {
            alerts::toast(backend::describe(&error), window, cx);
        }
        self.changing_pin = false;
        self.pin_problem = None;
        for input in [&self.current_pin, &self.new_pin, &self.repeat_pin] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    fn render_pin(&self, accounts: &[Account], cx: &mut Context<Self>) -> Option<AnyElement> {
        if !pin::available(cx) {
            return None;
        }
        let title = "Unlock with a PIN";
        if pin::is_set(cx) {
            let signed_in: Vec<&Account> = accounts
                .iter()
                .filter(|account| account.state != LockState::SignedOut)
                .collect();
            let covered: Vec<String> = signed_in
                .iter()
                .filter(|account| pin::covers(&account.id, cx))
                .map(|account| accounts::display_name(account, cx))
                .collect();
            let summary = pin_summary_text(&covered, signed_in.len());
            let controls = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(!self.changing_pin, |d| {
                    d.child(
                        button("change-pin")
                            .label("Change PIN")
                            .size(px(26.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_change_pin(window, cx);
                            })),
                    )
                })
                .child(
                    button("remove-pin")
                        .label("Remove PIN…")
                        .size(px(26.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_remove_pin(window, cx);
                        })),
                );
            let mut result = card().row(setting_row(title, Some(summary.into()), controls, cx));
            if self.changing_pin {
                let form = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(13.))
                    .py(px(10.))
                    .child(text_field("current-pin", &self.current_pin, "Current PIN"))
                    .child(text_field("new-pin", &self.new_pin, "New PIN"))
                    .child(text_field("repeat-pin", &self.repeat_pin, "Repeat PIN"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button("save-pin")
                                    .label("Save PIN")
                                    .style(ButtonStyle::Primary)
                                    .busy(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save_changed_pin(window, cx);
                                    })),
                            )
                            .child(
                                button("cancel-change-pin")
                                    .label("Cancel")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_change_pin(window, cx);
                                    })),
                            )
                            .children(
                                self.pin_problem
                                    .clone()
                                    .map(|problem| field_error(problem, cx)),
                            ),
                    );
                result = result.row(form);
            }
            return Some(result.into_any_element());
        }
        let unlocked_count = accounts
            .iter()
            .filter(|account| account.state == LockState::Unlocked)
            .count();
        let signed_in_count = accounts
            .iter()
            .filter(|account| account.state != LockState::SignedOut)
            .count();
        let subtitle = if unlocked_count == 0 {
            "Unlock at least one account first to set a PIN.".to_string()
        } else if signed_in_count > 1 {
            format!(
                "Covers {unlocked_count} of {signed_in_count} accounts unlocked now. Unlock the rest with their password afterwards to add them. At least {MIN_LENGTH} characters."
            )
        } else {
            format!(
                "One PIN for this account in place of its master password, also after a restart. At least {MIN_LENGTH} characters."
            )
        };
        let fields = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(13.))
            .py(px(10.))
            .child(text_field("new-pin", &self.new_pin, "New PIN"))
            .child(text_field("repeat-pin", &self.repeat_pin, "Repeat PIN"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        button("set-pin")
                            .label("Set PIN")
                            .style(ButtonStyle::Primary)
                            .busy(self.busy)
                            .disabled(unlocked_count == 0)
                            .on_click(cx.listener(|this, _, window, cx| this.set_pin(window, cx))),
                    )
                    .children(
                        self.pin_problem
                            .clone()
                            .map(|problem| field_error(problem, cx)),
                    ),
            );
        Some(
            card()
                .row(setting_row(title, Some(subtitle.into()), div(), cx))
                .row(fields)
                .into_any_element(),
        )
    }

    fn render_account(
        &self,
        index: usize,
        total: usize,
        account: &Account,
        accounts: &[Account],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let dim = theme.colors.text_secondary;
        let small = theme.metrics.small_text_size;
        let raw_name = accounts::name(account);
        let custom = accounts::custom_label(account, cx);
        let shown_name = custom.clone().unwrap_or_else(|| raw_name.clone());
        let state = match account.state {
            LockState::Unlocked => "Unlocked",
            LockState::Locked => "Locked",
            LockState::SignedOut => "Signed out",
        };
        let id = account.id.profile().to_string();
        let signed_out = account.state == LockState::SignedOut;
        let unlocked = account.state == LockState::Unlocked;
        let pin_covered = !signed_out && pin::is_set(cx) && pin::covers(&account.id, cx);

        let mut parts = Vec::new();
        if let Some(label) = &custom
            && label != &raw_name
        {
            parts.push(raw_name.clone());
        }
        parts.push(server_name(&account.server));
        parts.push(state.to_string());
        if let Some(last_sync) = account.last_sync {
            parts.push(format!(
                "Synced {}",
                format_sync_time(last_sync, SystemTime::now())
            ));
        }
        let subtitle = parts.join(" · ");

        let is_syncing = self.syncing.contains(&account.id);
        let is_locking = self.locking.contains(&account.id);
        let move_up_id = account.id.clone();
        let move_down_id = account.id.clone();
        let sync_id = account.id.clone();
        let lock_id = account.id.clone();
        let (shown, removed) = (account.id.clone(), account.clone());
        let accent = theme.colors.accent;
        let accent_bg = accent.opacity(0.14);

        let controls = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .when(total > 1, |d| {
                d.child(
                    button(ElementId::Name(format!("move-up-{id}").into()))
                        .icon(IconName::Up)
                        .style(ButtonStyle::Flat)
                        .size(px(24.))
                        .disabled(index == 0)
                        .accessibility_label(format!("Move {shown_name} up"))
                        .on_click(move |_, _, cx| accounts::move_account(&move_up_id, -1, cx)),
                )
                .child(
                    button(ElementId::Name(format!("move-down-{id}").into()))
                        .icon(IconName::Down)
                        .style(ButtonStyle::Flat)
                        .size(px(24.))
                        .disabled(index + 1 >= total)
                        .accessibility_label(format!("Move {shown_name} down"))
                        .on_click(move |_, _, cx| accounts::move_account(&move_down_id, 1, cx)),
                )
            })
            .when(unlocked, |d| {
                d.child(
                    button(ElementId::Name(format!("sync-{id}").into()))
                        .icon(IconName::Refresh)
                        .style(ButtonStyle::Flat)
                        .size(px(24.))
                        .busy(is_syncing)
                        .accessibility_label(format!("Sync {shown_name}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.sync_one(sync_id.clone(), window, cx);
                        })),
                )
                .child(
                    button(ElementId::Name(format!("lock-{id}").into()))
                        .label("Lock")
                        .size(px(24.))
                        .busy(is_locking)
                        .accessibility_label(format!("Lock {shown_name}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.lock_one(lock_id.clone(), window, cx);
                        })),
                )
            })
            .when(!unlocked, |d| {
                let open_id = shown.clone();
                let open_label = if signed_out {
                    "Sign In…"
                } else {
                    "Unlock…"
                };
                let access = if signed_out {
                    format!("Sign in to {shown_name}")
                } else {
                    format!("Unlock {shown_name}")
                };
                d.child(
                    button(ElementId::Name(format!("open-{id}").into()))
                        .label(open_label)
                        .size(px(24.))
                        .accessibility_label(access)
                        .on_click(move |_, _, cx| {
                            let id = open_id.clone();
                            window::with_main_window(cx, move |main, window, cx| {
                                main.show_account(id, window, cx)
                            });
                        }),
                )
            })
            .child(
                button(ElementId::Name(format!("sign-out-{id}").into()))
                    .label(if signed_out {
                        "Remove…"
                    } else {
                        "Sign Out…"
                    })
                    .size(px(24.))
                    .disabled(accounts::signing_out(&account.id, cx))
                    .accessibility_label(if signed_out {
                        format!("Remove {shown_name}")
                    } else {
                        format!("Sign out of {shown_name}")
                    })
                    .on_click(move |_, window, cx| {
                        accounts::sign_out(&removed, window, cx, |error, window, cx| {
                            alerts::toast(backend::describe(&error), window, cx);
                        });
                    }),
            );

        let header = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .min_h(px(54.))
            .px(px(13.))
            .py(px(8.))
            .child(avatar(&shown_name, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.35))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(div().truncate().child(shown_name.clone()))
                            .when(pin_covered, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(99.))
                                        .bg(accent_bg)
                                        .text_size(px(10.5))
                                        .text_color(accent)
                                        .child("PIN"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(small)
                            .text_color(dim)
                            .child(subtitle),
                    ),
            )
            .child(controls);

        let mut card = card().row(header);
        if let Some(label_entry) = self.labels.get(&account.id) {
            card = card.row(setting_row(
                "Display name",
                None,
                div().w(px(210.)).child(text_field(
                    ElementId::Name(format!("display-name-{id}").into()),
                    &label_entry.input,
                    raw_name,
                )),
                cx,
            ));
        }
        if !signed_out
            && let Some(lock_entry) = self.lock_after.get(&account.id)
            && let Some(current_timeout) =
                self.store.read(cx).get(&account.id).map(|s| s.lock_timeout)
        {
            let loaded_count = accounts
                .iter()
                .filter(|other| {
                    other.state != LockState::SignedOut
                        && self.lock_after.contains_key(&other.id)
                        && self.store.read(cx).get(&other.id).is_some()
                })
                .count();
            let differs = accounts.iter().any(|other| {
                other.id != account.id
                    && other.state != LockState::SignedOut
                    && self
                        .store
                        .read(cx)
                        .get(&other.id)
                        .is_some_and(|s| s.lock_timeout != current_timeout)
            });
            let control = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(loaded_count > 1 && differs, |d| {
                    d.child(
                        button(ElementId::Name(format!("apply-lock-after-{id}").into()))
                            .label("Apply to All")
                            .style(ButtonStyle::Flat)
                            .size(px(24.))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_lock_timeout_to_all(current_timeout, window, cx);
                            })),
                    )
                })
                .child(lock_entry.select.clone());
            card = card.row(setting_row("Lock after", None, control, cx));
        }
        if unlocked
            && let Some(page) = self.organizations.get(&account.id)
            && page.read(cx).current(cx)
        {
            card = card.row(page.clone());
        }
        let touch_id = self
            .store
            .read(cx)
            .get(&account.id)
            .and_then(|settings| settings.touch_id)
            .filter(|_| !signed_out);
        if let Some(on) = touch_id {
            let (store, account_id) = (self.store.clone(), account.id.clone());
            card = card.row(setting_row(
                "Unlock with Touch ID",
                None,
                switch(
                    ElementId::Name(format!("touch-id-{id}").into()),
                    on,
                    "Unlock with Touch ID",
                )
                .on_change(move |on, _, cx| {
                    store.update(cx, |store, cx| {
                        store.update(&account_id, |settings| settings.touch_id = Some(on), cx);
                    });
                }),
                cx,
            ));
        }
        if pin::is_set(cx) && !signed_out {
            let pin_account = account.id.clone();
            let (sub, action): (SharedString, Option<AnyElement>) = if pin_covered {
                (
                    "This account unlocks with your PIN.".into(),
                    Some(
                        button(ElementId::Name(format!("pin-remove-{id}").into()))
                            .label("Remove")
                            .size(px(24.))
                            .on_click(move |_, _, cx| pin::forget(&pin_account, cx))
                            .into_any_element(),
                    ),
                )
            } else if unlocked && pin::has_key(cx) {
                (
                    "Not included in your PIN yet.".into(),
                    Some(
                        button(ElementId::Name(format!("pin-join-{id}").into()))
                            .label("Add to PIN")
                            .size(px(24.))
                            .on_click(move |_, _, cx| pin::join(&pin_account, cx))
                            .into_any_element(),
                    ),
                )
            } else if unlocked {
                (
                    "Unlock with your PIN once or change the PIN to include this account.".into(),
                    None,
                )
            } else {
                (
                    "Unlock with its master password to include it in your PIN.".into(),
                    None,
                )
            };
            card = card.row(setting_row(
                "PIN unlock",
                Some(sub),
                action.unwrap_or_else(|| div().into_any_element()),
                cx,
            ));
        }
        card.into_any_element()
    }
}

fn add_account(cx: &mut App) {
    window::with_main_window(cx, |main, window, cx| main.add_account(window, cx));
}

fn format_sync_time(synced: SystemTime, now: SystemTime) -> String {
    let seconds = now.duration_since(synced).unwrap_or_default().as_secs();
    match seconds {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

fn pin_summary_text(covered: &[String], total_signed_in: usize) -> String {
    if covered.is_empty() {
        "Covers no account yet. Unlock an account with its password to add it, or change the PIN."
            .to_string()
    } else if total_signed_in <= 1 {
        "Unlocks this account (even after a restart). Five wrong PINs remove it.".to_string()
    } else {
        format!(
            "Unlocks {} ({} of {} accounts). Five wrong PINs remove it.",
            covered.join(", "),
            covered.len(),
            total_signed_in
        )
    }
}

impl Render for AccountsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_label_inputs(window, cx);
        let accounts = Accounts::global(cx).read(cx).list().to_vec();
        let total = accounts.len();
        let unlocked_count = accounts
            .iter()
            .filter(|account| account.state == LockState::Unlocked)
            .count();
        let cards: Vec<AnyElement> = accounts
            .iter()
            .enumerate()
            .map(|(index, account)| self.render_account(index, total, account, &accounts, cx))
            .collect();
        let pin = self.render_pin(&accounts, cx);
        let actions = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                button("add-account")
                    .label("Add Account…")
                    .icon(IconName::Plus)
                    .style(ButtonStyle::Normal)
                    .on_click(|_, _, cx| add_account(cx)),
            )
            .when(unlocked_count >= 2, |d| {
                d.child(
                    button("sync-all-accounts")
                        .label("Sync All")
                        .icon(IconName::Refresh)
                        .busy(self.syncing_all)
                        .on_click(cx.listener(|this, _, window, cx| this.sync_all(window, cx))),
                )
                .child(
                    button("lock-all-accounts")
                        .label("Lock All")
                        .icon(IconName::Lock)
                        .busy(self.locking_all)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.lock_all_accounts(window, cx);
                        })),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .children(cards)
            .child(actions)
            .children(pin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbw_desktop_core::Server;

    #[test]
    fn self_hosted_labels_only_show_the_host_and_port() {
        for (address, label) in [
            (
                "https://sample-user:sample-value@vault.example:8443/path?q=sample#part",
                "vault.example:8443",
            ),
            ("https://vault.example?query=sample", "vault.example"),
            ("https://[::1]:8080#sample", "[::1]:8080"),
            ("vault.example:8443/path", "vault.example:8443"),
            ("invalid address", "Self-hosted server"),
        ] {
            assert_eq!(server_name(&Server::SelfHosted(address.into())), label);
        }
    }

    #[test]
    fn servers_by_their_host() {
        assert_eq!(server_name(&Server::BitwardenEu), "bitwarden.eu");
        assert_eq!(
            server_name(&Server::SelfHosted("https://vault.example.com/".into())),
            "vault.example.com"
        );
        assert_eq!(
            server_name(&Server::SelfHosted("http://127.0.0.1:8080".into())),
            "127.0.0.1:8080"
        );
    }

    #[test]
    fn relative_sync_times_and_pin_summaries_read_clearly() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100_000);
        assert_eq!(
            format_sync_time(now - Duration::from_secs(15), now),
            "just now"
        );
        assert_eq!(
            format_sync_time(now - Duration::from_secs(180), now),
            "3m ago"
        );
        assert_eq!(
            format_sync_time(now - Duration::from_secs(7200), now),
            "2h ago"
        );
        assert_eq!(
            format_sync_time(now - Duration::from_secs(172_800), now),
            "2d ago"
        );

        assert!(pin_summary_text(&[], 2).contains("Covers no account yet"));
        assert!(pin_summary_text(&["Privat".into()], 1).contains("Unlocks this account"));
        assert_eq!(
            pin_summary_text(&["Privat".into(), "Admin".into()], 3),
            "Unlocks Privat, Admin (2 of 3 accounts). Five wrong PINs remove it."
        );
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod headless_tests {
    use super::*;
    use rbw_desktop_core::{Backend, FakeBackend, PinStore};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;

    fn wait_until(cx: &mut gpui::VisualTestContext, mut ready: impl FnMut(&mut App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if cx.update(|_, cx| ready(cx)) {
                cx.run_until_parked();
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for background condition"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn temp_pin_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "rbw-desktop-accounts-page-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    #[test]
    fn account_management_labels_order_lock_timeout_and_pin_flow() {
        let fake = Arc::new(FakeBackend::new());
        let ids: Vec<AccountId> = fake.accounts().unwrap().into_iter().map(|a| a.id).collect();
        fake.unlock_now(&ids[0]);
        let pin_dir = temp_pin_dir();

        let mut test = gpui::TestAppContext::single();
        test.update(|cx| {
            rbw_desktop_ui::init(cx);
            crate::backend::init(fake.clone(), cx);
            crate::clipboard::init(cx);
            crate::icons::init(cx);
            crate::preferences::init(cx);
            crate::vault_cache::init(cx);
            crate::accounts::init(cx);
            crate::pin::use_store(PinStore::new(&pin_dir), cx);
        });

        let mut page_entity = None;
        let (_root, cx) = test.add_window_view(|window, cx| {
            let store = cx.new(Store::new);
            let page = cx.new(|cx| AccountsPage::new(store, window, cx));
            page_entity = Some(page.clone());
            gpui::base::Root::new(page, window, cx)
        });
        let page = page_entity.unwrap();
        wait_until(cx, |cx| {
            let accounts = Accounts::global(cx).read(cx).list();
            let store = page.read(cx).store.read(cx);
            !accounts.is_empty() && accounts.iter().all(|a| store.get(&a.id).is_some())
        });

        // Custom display labels and ordering update Accounts immediately and persist to Prefs.
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.labels[&ids[0]].input.update(cx, |input, cx| {
                    input.set_value("  Privat  ", window, cx);
                });
                page.save_label(&ids[0], cx);
            });
            accounts::move_account(&ids[1], -1, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let list = Accounts::global(cx).read(cx).list();
            assert_eq!(list[0].id, ids[1]);
            assert_eq!(list[1].id, ids[0]);
            assert_eq!(accounts::display_name(&list[1], cx), "Privat");
            assert_eq!(accounts::short_name(&list[1], list, cx), "Privat");
        });

        // "Apply to All" updates every non-signed-out account's lock timeout in backend.
        let desired = Duration::from_secs(900);
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.apply_lock_timeout_to_all(desired, window, cx);
            });
        });
        cx.run_until_parked();
        for id in &ids {
            assert_eq!(fake.account_settings(id).unwrap().lock_timeout, desired);
        }

        // Set PIN (covers unlocked ids[0]), join ids[1] after password unlock, rotate PIN,
        // Lock All keeping sessions, and unlock all back via the new PIN.
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.new_pin
                    .update(cx, |input, cx| input.set_value("123456", window, cx));
                page.repeat_pin
                    .update(cx, |input, cx| input.set_value("123456", window, cx));
                page.set_pin(window, cx);
            });
        });
        wait_until(cx, |cx| !page.read(cx).busy && pin::is_set(cx));
        cx.update(|_, cx| {
            assert!(pin::covers(&ids[0], cx));
            assert!(!pin::covers(&ids[1], cx));
        });

        fake.unlock(&ids[1], &Secret::new(FakeBackend::PASSWORD))
            .unwrap();
        cx.update(|_, cx| accounts::refresh(cx));
        wait_until(cx, |cx| {
            Accounts::global(cx)
                .read(cx)
                .get(&ids[1])
                .is_some_and(|a| a.state == LockState::Unlocked)
        });
        cx.update(|_, cx| pin::join(&ids[1], cx));
        wait_until(cx, |cx| pin::covers(&ids[1], cx));

        // Rotate PIN via AccountsPage::save_changed_pin.
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.start_change_pin(window, cx);
                page.current_pin
                    .update(cx, |input, cx| input.set_value("123456", window, cx));
                page.new_pin
                    .update(cx, |input, cx| input.set_value("654321", window, cx));
                page.repeat_pin
                    .update(cx, |input, cx| input.set_value("654321", window, cx));
                page.save_changed_pin(window, cx);
            });
        });
        wait_until(cx, |cx| !page.read(cx).busy && !page.read(cx).changing_pin);

        // Lock All from AccountsPage keeps PIN sessions intact, and unlocking with the new PIN
        // opens all covered accounts at once.
        cx.update(|window, cx| {
            page.update(cx, |page, cx| page.lock_all_accounts(window, cx));
        });
        wait_until(cx, |cx| {
            !page.read(cx).locking_all
                && Accounts::global(cx)
                    .read(cx)
                    .list()
                    .iter()
                    .all(|a| a.state == LockState::Locked)
        });

        cx.update(|_, cx| {
            let task = pin::unlock(Secret::new("654321"), cx);
            cx.spawn(async move |_| {
                task.await.unwrap();
            })
            .detach();
        });
        wait_until(cx, |cx| {
            Accounts::global(cx)
                .read(cx)
                .list()
                .iter()
                .all(|a| a.state == LockState::Unlocked)
        });

        cx.update(|window, cx| {
            page.update(cx, |page, cx| page.remove_pin_confirmed(window, cx));
            assert!(!pin::is_set(cx));
        });
        let _ = std::fs::remove_dir_all(pin_dir);
    }
}
