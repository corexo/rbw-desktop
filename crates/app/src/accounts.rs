//! The accounts on this computer: the list every window shows, asked of
//! the backend every couple of seconds while a window is open, so that
//! locking and signing in or out done anywhere, by the command line or the
//! lock timeout too, shows everywhere at once; and the account menu the
//! screens share.

use std::time::{Duration, Instant};

use gpui::{
    Action, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Global, IntoElement,
    KeyBinding, ParentElement as _, Task, Window,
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
        let mut this = Accounts {
            list: Load::Loading,
            chosen: None,
            refresh_task: Task::ready(()),
            in_flight: false,
            pending_refresh: false,
            completed_at: Instant::now(),
            _poll: poll,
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

    fn settle(&mut self, accounts: Vec<Account>, cx: &mut Context<Self>) {
        if self.list.ready() == Some(&accounts) {
            return;
        }
        // A secret copied from an account that locked or signed out goes
        // with it, and once none is unlocked, any secret.
        let closed = closed(self.list(), &accounts);
        for account in &closed {
            clipboard::account_closed(account, cx);
            crate::vault_cache::clear_account(account, cx);
        }
        let none_unlocked = !accounts
            .iter()
            .any(|account| account.state == LockState::Unlocked);
        if !closed.is_empty() && none_unlocked {
            clipboard::all_closed(cx);
        }
        crate::vault_cache::follow_accounts(self.list(), &accounts, cx);
        self.list = Load::Ready(accounts);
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
    let confirmation = Confirmation {
        title: format!("Sign out of {}?", name(account)).into(),
        message: "Its vault is removed from this computer, for the rbw command line too. \
                  You can sign in again at any time."
            .into(),
        confirm: "Sign Out".into(),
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
        let removed = backend::call(cx, move |backend| backend.remove_account(&removing));
        // The window that asked hears of a failure if it is still open.
        let asked = window.window_handle();
        cx.spawn(async move |cx| {
            let result = removed.await;
            cx.update(|cx| {
                cx.default_global::<SigningOut>().0.remove(&id);
                if result.is_ok() {
                    crate::pin::forget(&id, cx);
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

pub fn name(account: &Account) -> String {
    account
        .email
        .clone()
        .unwrap_or_else(|| account.id.to_string())
}

/// The account's name where there is little room, as in the sidebar: the
/// part of its email before the @ when it is the only account, which can't
/// be mistaken for another.
pub fn short_name(account: &Account, accounts: &[Account]) -> String {
    let name = name(account);
    match name.split_once('@') {
        Some((local, _)) if accounts.len() <= 1 && !local.is_empty() => local.to_string(),
        _ => name,
    }
}

/// The account's name in the switcher, where all are in view: the part of
/// its email before the @, or after it where another account shares that.
fn switcher_label(account: &Account, accounts: &[Account]) -> String {
    let full = name(account);
    let others = || {
        accounts
            .iter()
            .filter(|other| other.id != account.id)
            .map(name)
    };
    // The same email on another server: the server says which.
    // The same on the same server too: the profile's name.
    let same = |other: &&Account| name(other) == full && other.id != account.id;
    if accounts
        .iter()
        .filter(same)
        .any(|other| other.server == account.server)
    {
        return format!("{full} · {}", account.id.profile());
    }
    if accounts.iter().any(|other| same(&other)) {
        return format!("{full} · {}", server_name(&account.server));
    }
    let Some((local, domain)) = full.split_once('@').filter(|(local, _)| !local.is_empty()) else {
        return full;
    };
    if others().all(|other| other.split('@').next() != Some(local)) {
        local.to_string()
    } else if others().all(|other| other.split_once('@').map(|(_, d)| d) != Some(domain)) {
        domain.to_string()
    } else {
        full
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
    accounts
        .iter()
        .enumerate()
        .map(|(index, account)| {
            let id = gpui::ElementId::Name(format!("switch-{}", account.id.profile()).into());
            let full = name(account);
            let closed = match account.state {
                LockState::Unlocked => None,
                LockState::Locked => Some(IconName::Lock),
                LockState::SignedOut => Some(IconName::Identity),
            };
            let selected = shown == Some(&account.id);
            let label = switcher_label(account, accounts);
            // The tip names the account in full: its server too where
            // another has its email.
            let named = if label.contains(" · ") {
                &label
            } else {
                &full
            };
            let tip = format!("{named}, {}", state(account));
            let keys = KEYS.get(index).copied();
            let button = account_button(id, &full, label, closed, selected, compact, cx)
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
        owner.update(cx, |_, cx| {
            for account in &accounts {
                let name = name(account);
                menu = menu.child(
                    menu_item(
                        gpui::ElementId::Name(format!("account-{}", account.id.profile()).into()),
                        name.clone(),
                    )
                    .leading(avatar(&name, cx))
                    .detail(state(account))
                    .checked(account.id == current)
                    .on_click(choose(Request::Show(account.id.clone()), cx)),
                );
            }
            menu.child(menu_separator(cx))
                .child(
                    menu_item("add-account", "Add Account…")
                        .icon(IconName::Plus)
                        .on_click(choose(Request::AddAccount, cx)),
                )
                .child(
                    menu_item("sign-out", "Sign Out…")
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
        let labels: Vec<_> = accounts
            .iter()
            .map(|account| switcher_label(account, &accounts))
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
            short_name(&home, std::slice::from_ref(&home)),
            "alex.martin"
        );
        assert_eq!(
            short_name(&home, &[home.clone(), work]),
            "alex.martin@example.com"
        );
    }
}
