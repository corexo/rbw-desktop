//! The accounts on this computer: the list every window shows, asked of
//! the backend every couple of seconds while a window is open, so that
//! locking and signing in or out done anywhere, by the command line or the
//! lock timeout too, shows everywhere at once; and the account menu the
//! screens share.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui::{
    Action, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Global, IntoElement,
    KeyBinding, ParentElement as _, Subscription, Task, Window,
};
use rbw_desktop_core::{Account, AccountId, Error, ItemId, LockState, Server};
use rbw_desktop_ui::{
    Confirmation, IconName, Opening, Popover, WithTooltip as _, account_button, avatar, menu_item,
    menu_separator, popover,
};

use crate::alerts;
use crate::backend::{self, Load};
use crate::clipboard;
use crate::secondary;

/// Switches to an account by its place in the list, counted from 0.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = accounts, no_json)]
pub struct ShowAccount(pub usize);

/// The keys of the first nine accounts.
const KEYS: [&str; 9] = [
    secondary!("1"),
    secondary!("2"),
    secondary!("3"),
    secondary!("4"),
    secondary!("5"),
    secondary!("6"),
    secondary!("7"),
    secondary!("8"),
    secondary!("9"),
];

/// How often the accounts are asked whether they locked, unlocked or synced
/// while a window shows them.
const POLL: Duration = Duration::from_secs(2);
/// How often while no window shows, such as while the app waits in the menu
/// bar or its windows are minimised: often enough to clear the clipboard
/// soon after a lock, and to keep the menu bar item's Lock up to date. A
/// window that opens asks at once.
const POLL_HIDDEN: Duration = Duration::from_secs(30);

/// The accounts on this computer and their state, shared by every window.
pub struct Accounts {
    list: Load<Vec<Account>>,
    /// Unordered snapshot last delivered by the backend, re-sorted whenever
    /// `Preferences::account_order` changes.
    raw: Vec<Account>,
    /// The account chosen last in the main window, which the menu bar panel
    /// follows too.
    chosen: Option<AccountId>,
    refresh_task: Task<()>,
    /// Whether the accounts are being asked for. One call at a time: rbw
    /// may take longer than the poll, and a call is never dropped for
    /// another, which would leave its process running.
    in_flight: bool,
    /// Whether something asked again while a call was on the way, which
    /// may have read the accounts before what changed them: its answer
    /// gives way to one more call.
    pending_refresh: bool,
    /// When the last answer came.
    completed_at: Instant,
    _poll: Task<()>,
    _prefs: Option<Subscription>,
}

/// Each time the accounts have been asked again, changed or not.
pub struct Refreshed;

impl EventEmitter<Refreshed> for Accounts {}

struct Shared(Entity<Accounts>);

impl Global for Shared {}

/// Starts asking for the accounts. Call once the backend is set up.
pub fn init(cx: &mut App) {
    cx.bind_keys(
        KEYS.iter()
            .enumerate()
            .map(|(index, keys)| KeyBinding::new(keys, ShowAccount(index), None)),
    );
    let accounts = cx.new(|cx| {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let asked = this.update(cx, |this: &mut Accounts, cx| {
                    if this.in_flight {
                        return;
                    }
                    // A secret on the clipboard goes soon after its account
                    // locks, even while no window shows.
                    let every = if any_window_shows(cx) || clipboard::has_pending_secret(cx) {
                        POLL
                    } else {
                        POLL_HIDDEN
                    };
                    if this.completed_at.elapsed() >= every {
                        this.refresh(cx);
                    }
                });
                if asked.is_err() {
                    break;
                }
            }
        });
        let prefs = crate::preferences::try_global(cx).map(|prefs| {
            cx.observe(&prefs, |this: &mut Accounts, prefs, cx| {
                let order = prefs.read(cx).get().account_order.clone();
                this.apply_order(&order, cx);
                cx.refresh_windows();
            })
        });
        let mut this = Accounts {
            list: Load::Loading,
            raw: Vec::new(),
            chosen: None,
            refresh_task: Task::ready(()),
            in_flight: false,
            pending_refresh: false,
            completed_at: Instant::now(),
            _poll: poll,
            _prefs: prefs,
        };
        this.refresh(cx);
        this
    });
    cx.set_global(Shared(accounts));
}

impl Accounts {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }

    pub fn load(&self) -> &Load<Vec<Account>> {
        &self.list
    }

    /// Every account, or none until they are known.
    pub fn list(&self) -> &[Account] {
        self.list.ready().map(Vec::as_slice).unwrap_or_default()
    }

    pub fn get(&self, id: &AccountId) -> Option<&Account> {
        self.list().iter().find(|account| account.id == *id)
    }

    /// The account the windows show: the one chosen last if it still
    /// exists, else the first unlocked one, else the first.
    pub fn current(&self) -> Option<&Account> {
        current(self.list(), self.chosen.as_ref())
    }

    /// The account the windows show from now on, which may not be listed
    /// yet, such as one just added.
    pub fn choose(&mut self, id: Option<AccountId>, cx: &mut Context<Self>) {
        if self.chosen != id {
            self.chosen = id;
            cx.notify();
        }
    }

    /// Asks for the accounts again now, such as after unlocking one. While
    /// a call is on the way, one more follows it, whose answer is the one
    /// shown.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.in_flight {
            self.pending_refresh = true;
            return;
        }
        self.in_flight = true;
        self.refresh_task = backend::request(
            cx,
            |backend| backend.accounts(),
            |this, result, cx| {
                this.in_flight = false;
                this.completed_at = Instant::now();
                if std::mem::take(&mut this.pending_refresh) {
                    this.refresh(cx);
                    return;
                }
                match result {
                    Ok(accounts) => this.settle(accounts, cx),
                    // A poll failing once leaves the accounts as they were;
                    // only a list that was never read says why.
                    Err(error) => {
                        if this.list.ready().is_none() {
                            this.list = Load::Failed(error);
                            cx.notify();
                        }
                    }
                }
                cx.emit(Refreshed);
            },
        );
    }

    /// Asks for the accounts unless an answer is already on the way, for
    /// a window that wants them fresh without anything having changed.
    pub fn refresh_if_idle(&mut self, cx: &mut Context<Self>) {
        if !self.in_flight {
            self.refresh(cx);
        }
    }

    #[cfg(all(test, feature = "headless-tests"))]
    pub(crate) fn deliver_test_snapshot(&mut self, accounts: Vec<Account>, cx: &mut Context<Self>) {
        self.settle(accounts, cx);
        cx.emit(Refreshed);
    }

    fn apply_order(&mut self, order: &[String], cx: &mut Context<Self>) {
        if !matches!(self.list, Load::Ready(_)) {
            return;
        }
        let mut ordered = self.raw.clone();
        order_accounts(&mut ordered, order);
        if self.list.ready().map(Vec::as_slice) != Some(ordered.as_slice()) {
            self.list = Load::Ready(ordered);
            cx.notify();
        }
    }

    fn settle(&mut self, accounts: Vec<Account>, cx: &mut Context<Self>) {
        self.raw = accounts.clone();
        let mut ordered = accounts;
        let order = crate::preferences::try_global(cx)
            .map(|prefs| prefs.read(cx).get().account_order.clone())
            .unwrap_or_default();
        order_accounts(&mut ordered, &order);
        if self.list.ready() == Some(&ordered) {
            return;
        }
        // A secret copied from an account that locked or signed out goes
        // with it, and once none is unlocked, any secret.
        let closed = closed(self.list(), &ordered);
        for account in &closed {
            clipboard::account_closed(account, cx);
            crate::vault_cache::clear_account(account, cx);
        }
        let none_unlocked = !ordered
            .iter()
            .any(|account| account.state == LockState::Unlocked);
        if !closed.is_empty() && none_unlocked {
            clipboard::all_closed(cx);
        }
        crate::vault_cache::follow_accounts(self.list(), &ordered, cx);
        self.list = Load::Ready(ordered);
        cx.notify();
    }
}

/// The accounts unlocked `before` that aren't any more `now`: locked,
/// signed out or removed.
fn closed(before: &[Account], now: &[Account]) -> Vec<AccountId> {
    before
        .iter()
        .filter(|before| {
            before.state == LockState::Unlocked
                && !now.iter().any(|now| same_unlocked_profile(before, now))
        })
        .map(|account| account.id.clone())
        .collect()
}

/// Whether any of the app's windows is on screen.
fn any_window_shows(cx: &mut App) -> bool {
    cx.windows().into_iter().any(|handle| {
        handle
            .update(cx, |_, window, _| window.is_visible())
            .unwrap_or(false)
    })
}

/// The account the windows show: `chosen` if it is listed, else the first
/// unlocked one, else the first.
fn current<'a>(accounts: &'a [Account], chosen: Option<&AccountId>) -> Option<&'a Account> {
    chosen
        .and_then(|id| accounts.iter().find(|account| account.id == *id))
        .or_else(|| {
            accounts
                .iter()
                .find(|account| account.state == LockState::Unlocked)
        })
        .or_else(|| accounts.first())
}

/// [`Accounts::refresh`] from anywhere.
pub fn refresh(cx: &mut App) {
    Accounts::global(cx).update(cx, |accounts, cx| accounts.refresh(cx));
}

/// [`Accounts::refresh_if_idle`] from anywhere.
pub fn refresh_if_idle(cx: &mut App) {
    Accounts::global(cx).update(cx, |accounts, cx| accounts.refresh_if_idle(cx));
}

/// The accounts being signed out of, so that asking twice signs out once.
#[derive(Default)]
struct SigningOut(std::collections::HashSet<AccountId>);

impl Global for SigningOut {}

/// Asks, then signs out of the account and removes it from this computer.
/// `failed` hears of a failure, to say so in the window that asked.
pub fn sign_out(
    account: &Account,
    window: &mut Window,
    cx: &mut App,
    failed: impl FnOnce(Error, &mut Window, &mut App) + 'static,
) {
    let shown = display_name(account, cx);
    let (title, message, confirm) = if account.state == LockState::SignedOut {
        (
            format!("Remove {shown}?"),
            "Its local profile is removed from this computer, for the rbw command line too.",
            "Remove",
        )
    } else {
        (
            format!("Sign out of {shown}?"),
            "Its vault is removed from this computer, for the rbw command line too. \
             You can sign in again at any time.",
            "Sign Out",
        )
    };
    let confirmation = Confirmation {
        title: title.into(),
        message: message.into(),
        confirm: confirm.into(),
        destructive: true,
    };
    let id = account.id.clone();
    if cx.default_global::<SigningOut>().0.contains(&id) {
        return;
    }
    alerts::confirm(confirmation, window, cx, move |window, cx| {
        if !cx.default_global::<SigningOut>().0.insert(id.clone()) {
            return;
        }
        let removing = id.clone();
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        let closing = crate::autofill::lock_requested(&removing, cx);
        let removed = backend::call(cx, move |backend| {
            #[cfg(all(target_os = "macos", feature = "native-autofill"))]
            if let Some(barrier) = &closing {
                barrier.wait_for_started_write();
            }
            backend.remove_account(&removing)
        });
        // The window that asked hears of a failure if it is still open.
        let asked = window.window_handle();
        cx.spawn(async move |cx| {
            let result = removed.await;
            cx.update(|cx| {
                cx.default_global::<SigningOut>().0.remove(&id);
                if result.is_ok() {
                    crate::pin::forget(&id, cx);
                    if let Some(prefs) = crate::preferences::try_global(cx) {
                        let profile = id.profile().to_string();
                        prefs.update(cx, move |prefs, cx| {
                            prefs.update(
                                move |preferences| {
                                    preferences.account_labels.remove(&profile);
                                    preferences.account_order.retain(|known| known != &profile);
                                },
                                cx,
                            );
                        });
                    }
                }
                if let Err(error) = result {
                    asked
                        .update(cx, |_, window, cx| failed(error, window, cx))
                        .ok();
                }
                refresh(cx);
            });
        })
        .detach();
    });
}

/// Locks every currently unlocked account, keeping PIN sessions intact.
pub fn lock_all(cx: &mut App) -> Task<Vec<(AccountId, Error)>> {
    let unlocked: Vec<_> = Accounts::global(cx)
        .read(cx)
        .list()
        .iter()
        .filter(|account| account.state == LockState::Unlocked)
        .map(|account| {
            let id = account.id.clone();
            let call = crate::pin::lock(id.clone(), cx);
            (id, call)
        })
        .collect();
    if unlocked.is_empty() {
        return Task::ready(Vec::new());
    }
    let work = backend::call(cx, move |backend| {
        let mut locked = Vec::new();
        let mut failed = Vec::new();
        for (id, lock_account) in unlocked {
            match lock_account(backend) {
                Ok(()) => locked.push(id),
                Err(error) => failed.push((id, error)),
            }
        }
        Ok((locked, failed))
    });
    cx.spawn(async move |cx| {
        let (locked, failed) = match work.await {
            Ok(outcome) => outcome,
            Err(error) => {
                log::warn!("locking all accounts: {error}");
                return Vec::new();
            }
        };
        cx.update(|cx| {
            for id in &locked {
                clipboard::account_closed(id, cx);
                crate::vault_cache::clear_account(id, cx);
            }
            if failed.is_empty() {
                clipboard::all_closed(cx);
            }
            refresh(cx);
        });
        failed
    })
}

/// Whether the account is being signed out of.
pub fn signing_out(id: &AccountId, cx: &App) -> bool {
    cx.try_global::<SigningOut>()
        .is_some_and(|signing_out| signing_out.0.contains(id))
}

/// What a screen asks of the window that shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Show this account, in whatever state it is.
    Show(AccountId),
    OpenItem(AccountId, ItemId),
    AddAccount,
    /// Ask, then sign out of this account and remove it from this computer.
    SignOut(AccountId),
    /// Leave adding an account for the account shown before.
    CancelAdd,
    /// Signing in to this account succeeded: show it once its new state is
    /// known.
    SignedIn(AccountId),
    /// The person locked this account in the window.
    Locked(AccountId),
    /// Lock every unlocked account.
    LockAll,
    /// Open Settings directly on the Accounts page.
    ManageAccounts,
}

/// A profile name may be reused after an account is removed.
pub(crate) fn same_unlocked_profile(expected: &Account, current: &Account) -> bool {
    current.id == expected.id
        && current.state == LockState::Unlocked
        && current.email == expected.email
        && current.server == expected.server
}

/// A queued read can finish after the shared account poll retired its owner.
pub(crate) fn is_unlocked_profile(expected: &Account, cx: &App) -> bool {
    Accounts::global(cx)
        .read(cx)
        .get(&expected.id)
        .is_some_and(|current| same_unlocked_profile(expected, current))
}

/// Only for reads: CLI profile lookups are separate requests. An owner
/// check can discard stale output, but cannot undo a credential delivery.
pub(crate) fn read_from_unlocked_profile<T>(
    backend: &dyn rbw_desktop_core::Backend,
    expected: &Account,
    operation: impl FnOnce(&AccountId) -> rbw_desktop_core::Result<T>,
) -> rbw_desktop_core::Result<T> {
    let check = || {
        if same_unlocked_profile(expected, &backend.account(&expected.id)?) {
            Ok(())
        } else {
            Err(Error::Locked)
        }
    };
    check()?;
    let result = operation(&expected.id);
    check()?;
    result
}

/// How people know the server: its host name.
pub(crate) fn server_name(server: &Server) -> String {
    match server {
        Server::BitwardenCom => "bitwarden.com".to_string(),
        Server::BitwardenEu => "bitwarden.eu".to_string(),
        Server::SelfHosted(address) => {
            let parsed = if address.contains("://") {
                url::Url::parse(address)
            } else {
                url::Url::parse(&format!("https://{address}"))
            };
            parsed
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                .map(|url| url[url::Position::BeforeHost..url::Position::AfterPort].to_owned())
                .unwrap_or_else(|| "Self-hosted server".into())
        }
    }
}

pub(crate) fn order_accounts(accounts: &mut [Account], order: &[String]) {
    if order.is_empty() {
        return;
    }
    accounts.sort_by_key(|account| {
        order
            .iter()
            .position(|profile| profile == account.id.profile())
            .map_or((1, 0), |index| (0, index))
    });
}

fn account_labels(cx: &App) -> BTreeMap<String, String> {
    crate::preferences::try_global(cx)
        .map(|prefs| prefs.read(cx).get().account_labels.clone())
        .unwrap_or_default()
}

/// Optional custom label set by the user for `account`.
pub fn custom_label(account: &Account, cx: &App) -> Option<String> {
    crate::preferences::try_global(cx).and_then(|prefs| {
        prefs
            .read(cx)
            .get()
            .account_labels
            .get(account.id.profile())
            .map(|label| label.trim())
            .filter(|label| !label.is_empty())
            .map(ToOwned::to_owned)
    })
}

/// Custom display label if set, otherwise the account's email or profile name.
pub fn display_name(account: &Account, cx: &App) -> String {
    custom_label(account, cx).unwrap_or_else(|| name(account))
}

/// Saves or clears a custom display label for `id`.
pub fn set_label(id: &AccountId, label: &str, cx: &mut App) {
    let Some(prefs) = crate::preferences::try_global(cx) else {
        return;
    };
    let profile = id.profile().to_string();
    let trimmed = label.trim().to_string();
    prefs.update(cx, |prefs, cx| {
        prefs.update(
            move |preferences| {
                if trimmed.is_empty() {
                    preferences.account_labels.remove(&profile);
                } else {
                    preferences
                        .account_labels
                        .insert(profile.clone(), trimmed.clone());
                }
            },
            cx,
        );
    });
    cx.refresh_windows();
}

/// Moves `id` up (`delta = -1`) or down (`delta = 1`) in the saved account order.
pub fn move_account(id: &AccountId, delta: isize, cx: &mut App) {
    let Some(prefs) = crate::preferences::try_global(cx) else {
        return;
    };
    let mut profiles: Vec<String> = Accounts::global(cx)
        .read(cx)
        .list()
        .iter()
        .map(|account| account.id.profile().to_string())
        .collect();
    let Some(pos) = profiles.iter().position(|profile| profile == id.profile()) else {
        return;
    };
    let Some(target) = pos.checked_add_signed(delta) else {
        return;
    };
    if target >= profiles.len() {
        return;
    }
    profiles.swap(pos, target);
    prefs.update(cx, |prefs, cx| {
        prefs.update(
            move |preferences| preferences.account_order = profiles.clone(),
            cx,
        );
    });
}

pub fn name(account: &Account) -> String {
    account
        .email
        .clone()
        .unwrap_or_else(|| account.id.to_string())
}

pub(crate) fn short_name_with(
    account: &Account,
    accounts: &[Account],
    label: Option<&str>,
) -> String {
    if let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) {
        return label.to_string();
    }
    let name = name(account);
    match name.split_once('@') {
        Some((local, _)) if accounts.len() <= 1 && !local.is_empty() => local.to_string(),
        _ => name,
    }
}

/// The account's name where there is little room, as in the sidebar: its custom
/// label when set, else the part of its email before the @ when it is the only
/// account, which can't be mistaken for another.
pub fn short_name(account: &Account, accounts: &[Account], cx: &App) -> String {
    short_name_with(account, accounts, custom_label(account, cx).as_deref())
}

fn label_from(account: &Account, labels: &BTreeMap<String, String>) -> Option<String> {
    labels
        .get(account.id.profile())
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
        .map(ToOwned::to_owned)
}

/// The account's name in the switcher, where all are in view: its custom label
/// when set, else the part of its email before the @, or after it where another
/// account shares that.
fn switcher_label(
    account: &Account,
    accounts: &[Account],
    labels: &BTreeMap<String, String>,
) -> String {
    let custom = label_from(account, labels);
    let shown = custom.clone().unwrap_or_else(|| name(account));
    let other_shown = |other: &Account| label_from(other, labels).unwrap_or_else(|| name(other));
    let same = |other: &&Account| other.id != account.id && other_shown(other) == shown;
    if accounts
        .iter()
        .filter(same)
        .any(|other| other.server == account.server)
    {
        return format!("{shown} · {}", account.id);
    }
    if accounts.iter().any(|other| same(&other)) {
        return format!("{shown} · {}", server_name(&account.server));
    }
    if let Some(custom) = custom {
        return custom;
    }
    let others = || {
        accounts
            .iter()
            .filter(|other| other.id != account.id)
            .map(other_shown)
    };
    let Some((local, domain)) = shown.split_once('@').filter(|(local, _)| !local.is_empty()) else {
        return shown;
    };
    if others().all(|other| other.split('@').next() != Some(local) && other != local) {
        local.to_string()
    } else if others()
        .all(|other| other.split_once('@').map(|(_, d)| d) != Some(domain) && other != domain)
    {
        domain.to_string()
    } else {
        shown
    }
}

/// Every account in view, each a click away, `shown` marked; none while
/// there is only one: rows of the sidebar, or `compact` side by side.
pub fn switcher(
    accounts: &[Account],
    shown: Option<&AccountId>,
    compact: bool,
    cx: &App,
    choose: impl Fn(&AccountId, &mut Window, &mut App) + Clone + 'static,
) -> Vec<gpui::AnyElement> {
    if accounts.len() < 2 {
        return Vec::new();
    }
    let labels = account_labels(cx);
    accounts
        .iter()
        .enumerate()
        .map(|(index, account)| {
            let id = gpui::ElementId::Name(format!("switch-{}", account.id.profile()).into());
            let full = name(account);
            let custom = label_from(account, &labels);
            let closed = match account.state {
                LockState::Unlocked => None,
                LockState::Locked => Some(IconName::Lock),
                LockState::SignedOut => Some(IconName::Identity),
            };
            let selected = shown == Some(&account.id);
            let label = switcher_label(account, accounts, &labels);
            let avatar_name = custom.as_deref().unwrap_or(&full);
            let named = match &custom {
                Some(custom) if custom != &full => format!("{custom} ({full})"),
                Some(custom) => custom.clone(),
                None if label.contains(" · ") => label.clone(),
                None => full.clone(),
            };
            let pin_tag = if crate::pin::covers(&account.id, cx) {
                " · PIN"
            } else {
                ""
            };
            let tip = format!("{named}, {}{pin_tag}", state(account));
            let keys = KEYS.get(index).copied();
            let button = account_button(id, avatar_name, label, closed, selected, compact, cx)
                .accessibility_label(tip.clone())
                .with_tooltip(tip, keys, cx);
            let (choose, account) = (choose.clone(), account.id.clone());
            button
                .on_click(move |_, window, cx| choose(&account, window, cx))
                .into_any_element()
        })
        .collect()
}

fn state(account: &Account) -> &'static str {
    match account.state {
        LockState::Unlocked => "Unlocked",
        LockState::Locked => "Locked",
        LockState::SignedOut => "Signed out",
    }
}

/// A screen that offers the account menu.
pub trait AccountMenu: EventEmitter<Request> + Sized + 'static {
    fn menu_open(&self) -> bool;
    fn set_menu_open(&mut self, open: bool);
    fn menu_focus(&self) -> &FocusHandle;
    /// Where the keyboard goes back to when the menu closes.
    fn menu_return(&self, cx: &App) -> FocusHandle;
}

pub fn toggle<V: AccountMenu>(view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    if view.menu_open() {
        close(view, window, cx);
    } else {
        view.set_menu_open(true);
        window.focus(view.menu_focus(), cx);
        cx.notify();
    }
}

fn close<V: AccountMenu>(view: &mut V, window: &mut Window, cx: &mut Context<V>) {
    view.set_menu_open(false);
    window.focus(&view.menu_return(cx), cx);
    cx.notify();
}

/// The account menu of a screen showing `current`.
pub fn menu<V: AccountMenu>(
    view: &V,
    _accounts: &[Account],
    current: &AccountId,
    opening: Opening,
    cx: &mut Context<V>,
) -> Popover {
    let this = cx.entity().downgrade();
    let owner = cx.entity();
    let current = current.clone();
    popover(
        "account-menu",
        view.menu_open(),
        view.menu_focus(),
        "Accounts",
    )
    .opening(opening)
    .on_dismiss(move |window, cx| {
        this.update(cx, |this, cx| close(this, window, cx)).ok();
    })
    .when_shown(move |mut menu, _, cx| {
        let accounts: Vec<Account> = Accounts::global(cx).read(cx).list().to_vec();
        let current_account = accounts.iter().find(|account| account.id == current);
        let unlocked_count = accounts
            .iter()
            .filter(|account| account.state == LockState::Unlocked)
            .count();
        let rows: Vec<_> = accounts
            .iter()
            .map(|account| {
                let title = display_name(account, cx);
                let detail = if crate::pin::covers(&account.id, cx) {
                    format!("{} · PIN", state(account))
                } else {
                    state(account).to_string()
                };
                (account.id.clone(), title, detail)
            })
            .collect();
        let sign_out_label = if current_account.is_some_and(|a| a.state == LockState::SignedOut) {
            "Remove Account…"
        } else {
            "Sign Out…"
        };
        owner.update(cx, |_, cx| {
            for (id, title, detail) in rows {
                menu = menu.child(
                    menu_item(
                        gpui::ElementId::Name(format!("account-{}", id.profile()).into()),
                        title.clone(),
                    )
                    .leading(avatar(&title, cx))
                    .detail(detail)
                    .checked(id == current)
                    .on_click(choose(Request::Show(id), cx)),
                );
            }
            menu = menu.child(menu_separator(cx));
            if unlocked_count >= 2 {
                menu = menu.child(
                    menu_item("lock-all", "Lock All Accounts")
                        .icon(IconName::Lock)
                        .on_click(choose(Request::LockAll, cx)),
                );
            }
            menu.child(
                menu_item("manage-accounts", "Manage Accounts…")
                    .icon(IconName::Gear)
                    .on_click(choose(Request::ManageAccounts, cx)),
            )
            .child(
                menu_item("add-account", "Add Account…")
                    .icon(IconName::Plus)
                    .on_click(choose(Request::AddAccount, cx)),
            )
            .child(
                menu_item("sign-out", sign_out_label)
                    .on_click(choose(Request::SignOut(current.clone()), cx)),
            )
        })
    })
}

/// A menu item's click: closes the menu and makes the request.
fn choose<V: AccountMenu>(
    request: Request,
    cx: &mut Context<V>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |this: &mut V, _, window, cx| {
        close(this, window, cx);
        cx.emit(request.clone());
    })
}

#[cfg(test)]
mod tests {
    use rbw_desktop_core::Server;

    use super::*;

    fn account(profile: &str, state: LockState) -> Account {
        Account {
            id: AccountId::new(profile),
            email: Some(format!("{profile}@example.com")),
            server: Server::BitwardenCom,
            state,
            touch_id_ready: false,
            last_sync: None,
        }
    }

    #[test]
    fn the_current_account_is_the_chosen_then_an_unlocked_one() {
        let accounts = [
            account("home", LockState::Locked),
            account("work", LockState::Unlocked),
        ];
        let id = |account: Option<&Account>| account.map(|account| account.id.clone());
        assert_eq!(id(current(&accounts, None)), Some(accounts[1].id.clone()));
        assert_eq!(
            id(current(&accounts, Some(&accounts[0].id))),
            Some(accounts[0].id.clone())
        );
        let gone = AccountId::new("gone");
        assert_eq!(
            id(current(&accounts, Some(&gone))),
            Some(accounts[1].id.clone())
        );
        assert_eq!(
            id(current(&accounts[..1], None)),
            Some(accounts[0].id.clone())
        );
        assert!(current(&[], None).is_none());
    }

    #[test]
    fn the_switcher_names_tell_accounts_apart() {
        let with_email = |profile: &str, email: &str| Account {
            email: Some(email.into()),
            ..account(profile, LockState::Unlocked)
        };
        let accounts = [
            with_email("a", "alex@home.example"),
            with_email("b", "alex@work.example"),
            with_email("c", "sam@work.example"),
            with_email("d", "kim@one.example"),
            Account {
                server: Server::BitwardenEu,
                ..with_email("e", "kim@one.example")
            },
            with_email("f", "kim@one.example"),
            with_email("g", "kim@one.example"),
        ];
        let empty = BTreeMap::new();
        let labels: Vec<_> = accounts
            .iter()
            .map(|account| switcher_label(account, &accounts, &empty))
            .collect();
        assert_eq!(
            labels,
            [
                "home.example",
                // The domain is another account's too.
                "alex@work.example",
                "sam",
                "kim@one.example · d",
                "kim@one.example · bitwarden.eu",
                "kim@one.example · f",
                "kim@one.example · g",
            ]
        );
    }

    #[test]
    fn the_only_account_goes_by_its_name() {
        let home = account("alex.martin", LockState::Unlocked);
        let work = account("alex", LockState::Locked);
        assert_eq!(
            short_name_with(&home, std::slice::from_ref(&home), None),
            "alex.martin"
        );
        assert_eq!(
            short_name_with(&home, &[home.clone(), work], None),
            "alex.martin@example.com"
        );
        assert_eq!(
            short_name_with(&home, std::slice::from_ref(&home), Some("  Privat  ")),
            "Privat"
        );
    }

    #[test]
    fn ordering_and_custom_labels_work_with_disambiguation() {
        let mut accounts = [
            account("", LockState::Unlocked),
            account("work", LockState::Locked),
            account("admin", LockState::Locked),
        ];
        order_accounts(&mut accounts, &["admin".into(), String::new()]);
        assert_eq!(
            accounts
                .iter()
                .map(|a| a.id.profile().to_string())
                .collect::<Vec<_>>(),
            vec!["admin", "", "work"]
        );

        let labels = BTreeMap::from([
            ("admin".into(), "Admin".into()),
            (String::new(), "Team".into()),
            ("work".into(), "Team".into()),
        ]);
        let shown: Vec<_> = accounts
            .iter()
            .map(|a| switcher_label(a, &accounts, &labels))
            .collect();
        assert_eq!(shown, ["Admin", "Team · (default)", "Team · work"]);
    }
}
