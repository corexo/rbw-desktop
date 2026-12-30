//! The app's window. It shows one screen at a time, chosen from the accounts
//! on this computer and their state: adding a first account, signing in,
//! the lock screen or the vault. It follows the shared [`Accounts`], so that
//! locking and signing in or out done elsewhere, in Settings, by the command
//! line or the lock timeout, show here too.

use std::time::Duration;

use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, DisplayId, Entity,
    FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Size,
    Styled as _, Subscription, Task, Window, WindowBounds, WindowHandle, WindowOptions, actions,
    div, point, prelude::FluentBuilder as _, px, size,
};
use rbw_desktop_core::{
    APP_ID, APP_NAME, Account, AccountId, Error, ItemId, LockState, REQUIRED_RBW, WindowPlace,
};
use rbw_desktop_ui::{
    ActiveTheme as _, ButtonStyle, Theme, app_icon, button, chrome, loading_rows, motion,
    screen_title,
};

use crate::CloseWindow;
use crate::accounts::{self, Accounts, Refreshed, Request, ShowAccount};
use crate::alerts::{self, Alerts};
use crate::backend;
use crate::command_line::OtherRbwNotice;
use crate::lock::LockScreen;
use crate::preferences::{self, Prefs};
use crate::sign_in::SignIn;
use crate::vault::VaultView;

actions!(
    window,
    [
        /// Starts adding another account.
        AddAccount
    ]
);

const CONTEXT: &str = "MainWindow";

/// Where rbw-ng is, for the screen that says it is missing.
const RBW_NG: &str = "https://github.com/TimotheFCN/rbw-ng";

/// The main window's size the first time, and the smallest it gets.
const SIZE: Size<Pixels> = size(px(880.), px(580.));
const MIN_SIZE: Size<Pixels> = size(px(680.), px(440.));
/// How long the window rests after a move or a resize before where it is
/// is saved.
const SAVE_PLACE_AFTER: Duration = Duration::from_millis(500);

/// Opens the main window, where it was last if that is still on a
/// display. `missing` says why there is no backend, such as rbw not being
/// installed; the window then says so and offers to look again.
pub fn open(missing: Option<Error>, cx: &mut App) -> Option<(AnyWindowHandle, Entity<MainWindow>)> {
    let mut options = WindowOptions {
        app_id: Some(APP_ID.into()),
        ..chrome::window_options("Vault", SIZE, MIN_SIZE, cx)
    };
    let saved = backend::ready(cx)
        .then(|| Prefs::global(cx).read(cx).get().window.clone())
        .flatten();
    if let Some((bounds, display)) = saved.and_then(|place| restored(place, cx)) {
        options.window_bounds = Some(bounds);
        options.display_id = display;
    }
    crate::dock::show();
    // gpui-base's Root around the view gives the window Tab and Shift-Tab.
    let window = gpui::open_window(options, cx, |window, cx| {
        cx.new(|cx| MainWindow::new(missing, window, cx))
    });
    match window {
        Ok((handle, main)) => Some((handle, main)),
        Err(error) => {
            log::error!("opening the window: {error:#}");
            None
        }
    }
}

/// Where a window saved at `place` opens: there, at least its smallest
/// size, unless no display shows it any more, as after one was unplugged.
fn restored(place: WindowPlace, cx: &App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let bounds = Bounds::new(
        point(px(place.x), px(place.y)),
        size(
            px(place.width).max(MIN_SIZE.width),
            px(place.height).max(MIN_SIZE.height),
        ),
    );
    let (shown, display) = if cfg!(target_os = "macos") {
        // The place counts from its display's top-left corner: that
        // display's if it is still plugged in, else the primary one's,
        // where the window then opens.
        let saved = place.display.as_deref().and_then(|saved| {
            cx.displays()
                .into_iter()
                .find(|display| display.uuid().is_ok_and(|uuid| uuid.to_string() == saved))
        });
        let display = saved.or_else(|| cx.primary_display());
        let shown = display
            .as_ref()
            .is_some_and(|display| display.bounds().intersects(&bounds));
        (shown, display.map(|display| display.id()))
    } else {
        // The place counts on the whole screen, as the displays' bounds do.
        let shown = cx
            .displays()
            .iter()
            .any(|display| display.bounds().intersects(&bounds));
        (shown, None)
    };
    let bounds = if place.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    };
    shown.then_some((bounds, display))
}

/// Where a window is, on `display`, to open there again; full screen, it
/// opens as it was before.
fn place(bounds: WindowBounds, display: Option<String>) -> WindowPlace {
    let (rect, maximized) = match bounds {
        WindowBounds::Windowed(rect) | WindowBounds::Fullscreen(rect) => (rect, false),
        WindowBounds::Maximized(rect) => (rect, true),
    };
    WindowPlace {
        x: rect.origin.x.into(),
        y: rect.origin.y.into(),
        width: rect.size.width.into(),
        height: rect.size.height.into(),
        maximized,
        display,
    }
}

/// The first window whose view, inside gpui-base's Root, is a `V`, with
/// that view.
pub fn find_window<V: 'static>(cx: &App) -> Option<(WindowHandle<gpui::base::Root>, Entity<V>)> {
    cx.windows().into_iter().find_map(|handle| {
        let root = handle.downcast::<gpui::base::Root>()?;
        let view = root.read(cx).ok()?.view().clone().downcast::<V>().ok()?;
        Some((root, view))
    })
}

/// Brings the main window forward and runs `then` on it, opening it first
/// if it was closed, as it is while the app waits in the menu bar.
pub fn with_main_window(
    cx: &mut App,
    then: impl FnOnce(&mut MainWindow, &mut Window, &mut Context<MainWindow>) + 'static,
) {
    if let Some((root, main)) = find_window::<MainWindow>(cx) {
        root.update(cx, |_, window, cx| {
            window.activate_window();
            main.update(cx, |main, cx| then(main, window, cx));
        })
        .ok();
        return;
    }
    if let Some((handle, main)) = open(None, cx) {
        // Once the window has its view.
        cx.defer(move |cx| {
            handle
                .update(cx, |_, window, cx| {
                    main.update(cx, |main, cx| then(main, window, cx))
                })
                .ok();
        });
    }
}

/// The app found rbw, or found it missing, after the main window opened,
/// as one opened from the Dock while it looked: the window follows the
/// accounts, or says what is missing. Whether a main window was there.
pub fn connected(missing: Option<Error>, cx: &mut App) -> bool {
    let Some((root, main)) = find_window::<MainWindow>(cx) else {
        return false;
    };
    root.update(cx, |_, window, cx| {
        main.update(cx, |main, cx| {
            if main.accounts.is_some() || !matches!(main.screen, Screen::Loading) {
                return;
            }
            match missing {
                Some(error) => main.show(Screen::Unavailable(error), window, cx),
                None => main.follow_accounts(window, cx),
            }
        })
    })
    .ok();
    true
}

/// What the window shows until the accounts are known: nothing at first,
/// then, if that takes a moment, quiet rows that fade in.
fn render_loading(window: &mut Window, cx: &mut App) -> AnyElement {
    let rows = div().w(px(270.)).child(loading_rows("loading-accounts", 3));
    chrome::plain_screen("loading", rows, window, cx)
}

enum Screen {
    /// Until the accounts are known.
    Loading,
    /// There is no backend, such as when rbw is missing, or the accounts
    /// can't be read.
    Unavailable(Error),
    Adding(Entity<SignIn>),
    SignIn(Entity<SignIn>),
    Lock(Entity<LockScreen>),
    Vault(Entity<VaultView>),
}

impl Screen {
    fn view(&self) -> Option<AnyView> {
        match self {
            Screen::Loading | Screen::Unavailable(_) => None,
            Screen::Adding(view) | Screen::SignIn(view) => Some(view.clone().into()),
            Screen::Lock(view) => Some(view.clone().into()),
            Screen::Vault(view) => Some(view.clone().into()),
        }
    }

    fn retired_vault(&self, cx: &App) -> bool {
        matches!(self, Screen::Vault(view) if !view.read(cx).owner_is_unlocked(cx))
    }

    /// Whether the screen is the one an account in `state` calls for.
    fn suits(&self, state: LockState) -> bool {
        matches!(
            (self, state),
            (Screen::SignIn(_), LockState::SignedOut)
                | (Screen::Lock(_), LockState::Locked)
                | (Screen::Vault(_), LockState::Unlocked)
        )
    }
}

pub struct MainWindow {
    /// `None` until there is a backend to ask. Its current account is the
    /// one shown, or the one to go back to while adding another.
    accounts: Option<Entity<Accounts>>,
    screen: Screen,
    /// Names the screen shown, so that each new one plays its entrance.
    generation: usize,
    /// The screen being replaced, which fades out before the new one fades
    /// in.
    leaving: Option<Screen>,
    alerts: Entity<Alerts>,
    /// Says when another rbw would lock the vault, once there is a backend
    /// to ask.
    other_rbw: Option<Entity<OtherRbwNotice>>,
    /// The window's own focus, so that its shortcuts work while no screen
    /// has the keyboard.
    focus: FocusHandle,
    /// Whether the next accounts to arrive replace even the sign-in that
    /// just finished.
    show_next: bool,
    /// Whether the screen saying the backend is missing is looking again.
    retrying: bool,
    /// An item to show once its account's vault shows, such as one the
    /// menu bar panel opened while the account was locked.
    reveal: Option<(AccountId, ItemId)>,
    /// The account the person just locked in this window, whose lock
    /// screen doesn't ask for Touch ID until the window comes forward
    /// again.
    locked_here: Option<AccountId>,
    _screen_events: Option<Subscription>,
    _accounts_events: Option<Subscription>,
    leave_task: Task<()>,
    retry_task: Task<()>,
    /// Saves where the window is once it rests.
    place_task: Task<()>,
}

impl MainWindow {
    fn new(missing: Option<Error>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, window, cx| {
            Theme::follow_window_appearance(window, cx);
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, cx| this.save_place_later(window, cx))
            .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            accounts: None,
            screen: Screen::Loading,
            generation: 0,
            leaving: None,
            alerts: Alerts::new(window, cx),
            other_rbw: None,
            focus,
            show_next: false,
            retrying: false,
            reveal: None,
            locked_here: None,
            _screen_events: None,
            _accounts_events: None,
            leave_task: Task::ready(()),
            retry_task: Task::ready(()),
            place_task: Task::ready(()),
        };
        match missing {
            Some(error) => this.screen = Screen::Unavailable(error),
            // Opened while the app still looks for rbw, as from the Dock:
            // it waits for [`connected`].
            None if !backend::ready(cx) => {}
            None => this.follow_accounts(window, cx),
        }
        this
    }

    fn follow_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.other_rbw.is_none() {
            self.other_rbw = Some(cx.new(OtherRbwNotice::new));
        }
        // They may have changed while no window asked for them; an answer
        // already on the way will do.
        accounts::refresh_if_idle(cx);
        let accounts = Accounts::global(cx);
        self._accounts_events = Some(cx.subscribe_in(
            &accounts,
            window,
            |this, _, _: &Refreshed, window, cx| this.accounts_refreshed(window, cx),
        ));
        self.accounts = Some(accounts);
        self.accounts_refreshed(window, cx);
    }

    /// Saves where the window is once it has rested there, for the next
    /// launch.
    fn save_place_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !backend::ready(cx) {
            return;
        }
        self.place_task = cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(SAVE_PLACE_AFTER).await;
            cx.update(|window, cx| {
                let display = window.display(cx).and_then(|display| display.uuid().ok());
                let place = place(window.window_bounds(), display.map(|uuid| uuid.to_string()));
                preferences::update(cx, move |preferences| {
                    preferences.window = Some(place.clone())
                });
            })
            .ok();
        });
    }

    fn account_list(&self, cx: &App) -> Vec<Account> {
        self.accounts
            .as_ref()
            .map(|accounts| accounts.read(cx).list().to_vec())
            .unwrap_or_default()
    }

    fn accounts_refreshed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(accounts) = &self.accounts else {
            return;
        };
        match accounts.read(cx).load() {
            backend::Load::Loading => {}
            backend::Load::Failed(error) => {
                if matches!(self.screen, Screen::Loading | Screen::Unavailable(_)) {
                    let error = error.clone();
                    self.retrying = false;
                    self.show(Screen::Unavailable(error), window, cx);
                }
            }
            backend::Load::Ready(_) => {
                if self
                    .leaving
                    .as_ref()
                    .is_some_and(|screen| screen.retired_vault(cx))
                {
                    self.leaving = None;
                    cx.notify();
                }
                self.retrying = false;
                if std::mem::take(&mut self.show_next) {
                    self.show_current(window, cx);
                } else {
                    self.settle(window, cx);
                }
            }
        }
    }

    /// Shows the screen the current account's state calls for, or keeps the
    /// one on screen up to date. Adding an account stays on screen until it
    /// is done or abandoned.
    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Adding(sign_in) = &self.screen {
            let accounts = self.account_list(cx);
            sign_in.update(cx, |sign_in, cx| sign_in.set_accounts(accounts, cx));
            return;
        }
        // The panel may have switched to another account: what is being
        // edited here stays until it is saved or dropped, unless its
        // account closed.
        if let Screen::Vault(vault) = &self.screen
            && vault.read(cx).editing()
        {
            let accounts = self.account_list(cx);
            let edited = accounts
                .iter()
                .find(|account| vault.read(cx).owns_profile(account));
            if let Some(account) = edited.cloned() {
                vault.update(cx, |vault, cx| vault.set_account(account, accounts, cx));
                return;
            }
        }
        self.show_current(window, cx);
    }

    /// Makes `id` the account shown from now on, in every window.
    fn choose(&self, id: Option<AccountId>, cx: &mut App) {
        if let Some(accounts) = &self.accounts {
            accounts.update(cx, |accounts, cx| accounts.choose(id, cx));
        }
    }

    fn show_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = self.account_list(cx);
        let current = self
            .accounts
            .as_ref()
            .and_then(|accounts| accounts.read(cx).current().cloned());
        let Some(account) = current else {
            self.choose(None, cx);
            self.add_account(window, cx);
            return;
        };
        self.choose(Some(account.id.clone()), cx);
        if !self.screen.suits(account.state) || !self.shows_account(&account, cx) {
            let screen = self.screen_for(account, accounts, window, cx);
            self.show(screen, window, cx);
            return;
        }
        match &self.screen {
            Screen::Lock(lock) => {
                lock.update(cx, |lock, cx| {
                    lock.set_account(account, accounts, window, cx)
                });
            }
            Screen::Vault(vault) => {
                vault.update(cx, |vault, cx| vault.set_account(account, accounts, cx));
            }
            Screen::SignIn(sign_in) => {
                sign_in.update(cx, |sign_in, cx| sign_in.set_accounts(accounts, cx));
            }
            Screen::Loading | Screen::Unavailable(_) | Screen::Adding(_) => {}
        }
    }

    fn shows_account(&self, account: &Account, cx: &App) -> bool {
        let id = &account.id;
        match &self.screen {
            Screen::SignIn(view) => view.read(cx).account() == Some(id),
            Screen::Lock(view) => view.read(cx).account() == id,
            Screen::Vault(view) => view.read(cx).owns_profile(account),
            Screen::Loading | Screen::Unavailable(_) | Screen::Adding(_) => false,
        }
    }

    fn screen_for(
        &mut self,
        account: Account,
        accounts: Vec<Account>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Screen {
        match account.state {
            LockState::SignedOut => {
                let view = cx.new(|cx| SignIn::existing(account, accounts, window, cx));
                self.listen(&view, window, cx);
                Screen::SignIn(view)
            }
            LockState::Locked => {
                let locked_here = self
                    .locked_here
                    .take_if(|locked| *locked == account.id)
                    .is_some();
                let view = cx.new(|cx| LockScreen::new(account, accounts, locked_here, window, cx));
                self.listen(&view, window, cx);
                Screen::Lock(view)
            }
            LockState::Unlocked => {
                let reveal = self
                    .reveal
                    .take_if(|(id, _)| *id == account.id)
                    .map(|(_, item)| item);
                let view = cx.new(|cx| VaultView::new(account, accounts, window, cx));
                if let Some(item) = reveal {
                    view.update(cx, |vault, cx| vault.reveal(item, window, cx));
                }
                self.listen(&view, window, cx);
                Screen::Vault(view)
            }
        }
    }

    fn listen<V: gpui::EventEmitter<Request>>(
        &mut self,
        view: &Entity<V>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self._screen_events = Some(cx.subscribe_in(
            view,
            window,
            |this, _, request, window, cx| this.handle(request.clone(), window, cx),
        ));
    }

    fn handle(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        match request {
            Request::Show(id) => self.show_account(id, window, cx),
            Request::OpenItem(account, item) => {
                self.open_item(account.clone(), item.clone(), window, cx);
                if let Screen::Vault(view) = &self.screen
                    && view.read(cx).account() == &account
                {
                    view.update(cx, |vault, _| vault.restrict_open(item));
                }
            }
            Request::AddAccount => self.add_account(window, cx),
            Request::CancelAdd => self.show_current(window, cx),
            Request::Locked(id) => self.locked_here = Some(id),
            Request::LockAll => self.lock_all_accounts(window, cx),
            Request::ManageAccounts => {
                crate::settings::open(Some(crate::settings::Page::Accounts), cx);
            }
            Request::SignedIn(id) => {
                self.choose(Some(id), cx);
                self.show_next = true;
                accounts::refresh(cx);
            }
            Request::SignOut(id) => {
                let Some(account) = self.account_list(cx).into_iter().find(|a| a.id == id) else {
                    return;
                };
                accounts::sign_out(&account, window, cx, |error, window, cx| {
                    alerts::toast(backend::describe(&error), window, cx);
                });
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub fn show_autofill(
        &mut self,
        expires: std::time::Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Screen::Vault(view) = &self.screen {
            view.update(cx, |vault, cx| vault.show_autofill(expires, window, cx));
        } else {
            crate::autofill::cancel(expires, cx);
            alerts::toast(
                "Open an unlocked vault window to use Autofill.",
                window,
                cx,
            );
        }
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub fn clear_autofill(
        &mut self,
        expires: std::time::Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        alerts::dismiss_autofill(expires, window, cx);
        if let Screen::Vault(view) = &self.screen {
            view.update(cx, |vault, cx| vault.finish_autofill(expires, window, cx));
        }
    }

    fn lock_all_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Screen::Vault(view) = &self.screen {
            if view.read(cx).editing() {
                alerts::toast("Save or cancel the item you’re editing first.", window, cx);
                return;
            }
            #[cfg(all(target_os = "macos", feature = "native-autofill"))]
            view.update(cx, |vault, cx| vault.dismiss_autofill(cx));
        }
        self.locked_here = self.accounts.as_ref().and_then(|accounts| {
            accounts
                .read(cx)
                .current()
                .map(|account| account.id.clone())
        });
        let locking = accounts::lock_all(cx);
        let asked = window.window_handle();
        cx.spawn(async move |_, cx| {
            let failed = locking.await;
            if let Some((_, error)) = failed.into_iter().next() {
                asked
                    .update(cx, |_, window, cx| {
                        alerts::toast(backend::describe(&error), window, cx);
                    })
                    .ok();
            }
        })
        .detach();
    }

    /// Shows this account, in whatever state it is.
    pub fn show_account(&mut self, id: AccountId, window: &mut Window, cx: &mut Context<Self>) {
        // An item being edited in another account stays until it is saved
        // or dropped.
        if let Screen::Vault(view) = &self.screen
            && view.read(cx).editing()
            && view.read(cx).account() != &id
        {
            alerts::toast("Save or cancel the item you’re editing first.", window, cx);
            return;
        }
        if let Screen::Vault(view) = &self.screen
            && view.read(cx).account() == &id
        {
            view.update(cx, |vault, cx| vault.leave_across(cx));
        }
        self.choose(Some(id), cx);
        if !matches!(self.screen, Screen::Unavailable(_)) {
            self.show_current(window, cx);
        }
        accounts::refresh(cx);
    }

    /// The keys of an account: not while adding one, which would lose what
    /// was typed.
    fn show_account_action(
        &mut self,
        action: &ShowAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.screen, Screen::Adding(_)) {
            return;
        }
        if let Some(account) = self.account_list(cx).get(action.0) {
            self.show_account(account.id.clone(), window, cx);
        }
    }

    /// Shows an item of an account, such as one the menu bar panel can't
    /// copy from without the master password, which it then asks for.
    pub fn open_item(
        &mut self,
        account: AccountId,
        item: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal = Some((account.clone(), item));
        self.show_account(account.clone(), window, cx);
        // An edit in another account kept this one from showing.
        if let Screen::Vault(vault) = &self.screen
            && vault.read(cx).account() != &account
        {
            self.reveal = None;
            return;
        }
        if let Screen::Vault(vault) = &self.screen
            && vault.read(cx).account() == &account
            && let Some((_, item)) = self.reveal.take()
        {
            vault.update(cx, |vault, cx| vault.reveal(item, window, cx));
        }
    }

    pub fn add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.screen, Screen::Adding(_) | Screen::Unavailable(_)) {
            return;
        }
        let accounts = self.account_list(cx);
        let view = cx.new(|cx| SignIn::add(accounts, window, cx));
        self.listen(&view, window, cx);
        self.show(Screen::Adding(view), window, cx);
    }

    fn add_account_action(&mut self, _: &AddAccount, window: &mut Window, cx: &mut Context<Self>) {
        self.add_account(window, cx);
    }

    /// Replaces the screen: the old one fades out, then the new one in. A
    /// vault that locks or signs out goes at once, with what it showed
    /// and any editor open in it.
    fn show(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        // A vault replaced by another, or by a closed screen, goes at once:
        // its account may lock while it fades.
        let closes_vault = matches!(
            screen,
            Screen::Lock(_) | Screen::SignIn(_) | Screen::Unavailable(_) | Screen::Vault(_)
        );
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        if let Screen::Vault(vault) = &self.screen {
            vault.update(cx, |vault, cx| vault.dismiss_autofill(cx));
        }
        let old = std::mem::replace(&mut self.screen, screen);
        if let Screen::Vault(view) = &old {
            view.update(cx, |vault, _| vault.cancel_across_code());
        }
        self.leaving = match old {
            Screen::Loading | Screen::Unavailable(_) => None,
            Screen::Vault(_) if closes_vault || old.retired_vault(cx) => None,
            old => Some(old),
        };
        self.generation += 1;
        // Nothing of a vault stays behind it once it has gone.
        self.alerts.update(cx, |alerts, cx| alerts.dismiss(cx));
        self.leave_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(motion::SCREEN).await;
            this.update(cx, |this, cx| {
                this.leaving = None;
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    /// Looks again for what was missing: rbw, or the accounts.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.retrying {
            return;
        }
        self.retrying = true;
        cx.notify();
        if self.accounts.is_some() {
            accounts::refresh(cx);
            return;
        }
        let connecting = cx.background_spawn(async { backend::connect() });
        self.retry_task = cx.spawn_in(window, async move |this, cx| {
            let result = connecting.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(backend) => {
                        crate::start(backend, cx);
                        this.follow_accounts(window, cx);
                    }
                    Err(error) => {
                        this.retrying = false;
                        this.screen = Screen::Unavailable(error);
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn render_unavailable(
        &self,
        error: &Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dim = cx.theme().colors.text_secondary;
        let (title, message) = match error {
            Error::RbwNotFound => (
                "rbw isn’t installed".to_string(),
                format!(
                    "{APP_NAME} keeps your vault with rbw-ng, the Bitwarden client it is \
                     built on. Install it, then try again."
                ),
            ),
            Error::RbwTooOld { found, required } => (
                "rbw needs updating".to_string(),
                format!(
                    "The rbw on this computer is version {found}. {APP_NAME} needs rbw-ng \
                     {required} or later."
                ),
            ),
            error => (
                "Your accounts can’t be read".to_string(),
                backend::describe(error).to_string(),
            ),
        };
        let missing = matches!(error, Error::RbwNotFound | Error::RbwTooOld { .. });
        let content = div()
            .flex()
            .flex_col()
            .items_center()
            .w(px(320.))
            .text_center()
            .child(app_icon(cx))
            .child(screen_title(title).mt(px(16.)))
            .child(div().mt(px(6.)).text_color(dim).child(message))
            .child(
                div()
                    .mt(px(20.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        button("retry")
                            .label("Try Again")
                            .style(ButtonStyle::Primary)
                            .busy(self.retrying)
                            .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx))),
                    )
                    .when(missing, |d| {
                        d.child(
                            button("get-rbw")
                                .label(format!("Get rbw-ng {REQUIRED_RBW}"))
                                .style(ButtonStyle::Link)
                                .on_click(|_, _, cx| cx.open_url(RBW_NG)),
                        )
                    }),
            );
        chrome::plain_screen("unavailable", content, window, cx)
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current: Option<AnyElement> = match &self.screen {
            Screen::Loading => Some(render_loading(window, cx)),
            Screen::Unavailable(error) => {
                let error = error.clone();
                Some(self.render_unavailable(&error, window, cx))
            }
            screen => screen.view().map(|view| view.into_any_element()),
        };
        let leaving = self.leaving.as_ref().and_then(Screen::view);
        let content = div()
            .key_context(CONTEXT)
            // Screens hold the keyboard themselves; a click on an empty
            // part of one mustn't take it from them.
            .when(
                matches!(self.screen, Screen::Loading | Screen::Unavailable(_)),
                |d| d.track_focus(&self.focus),
            )
            .on_action(cx.listener(Self::add_account_action))
            .on_action(cx.listener(Self::show_account_action))
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .relative()
            .size_full()
            .children(leaving.map(|view| {
                motion::screen_leave(
                    ("screen-leaving", self.generation),
                    div().absolute().inset_0().child(view),
                )
            }))
            .children(current.map(|screen| {
                motion::screen_replace(
                    ("screen", self.generation),
                    div().absolute().inset_0().child(screen),
                    point(px(0.), px(6.)),
                )
            }))
            .children(self.other_rbw.clone())
            .child(self.alerts.clone());
        chrome::window_frame(content, window, cx)
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use rbw_desktop_core::{Backend, FakeBackend, ItemContent};

    fn test_app(fake: &std::sync::Arc<FakeBackend>) -> gpui::TestAppContext {
        let test = gpui::TestAppContext::single();
        test.update(|cx| {
            rbw_desktop_ui::init(cx);
            crate::backend::init(fake.clone(), cx);
            crate::clipboard::init(cx);
            crate::icons::init(cx);
            crate::preferences::init(cx);
            crate::vault_cache::init(cx);
            crate::accounts::init(cx);
            crate::vault::init(cx);
        });
        test
    }

    fn open_test_window(
        test: &mut gpui::TestAppContext,
    ) -> (Entity<MainWindow>, &mut gpui::VisualTestContext) {
        let mut main = None;
        let (_root, cx) = test.add_window_view(|window, cx| {
            let view = cx.new(|cx| MainWindow::new(None, window, cx));
            main = Some(view.clone());
            gpui::base::Root::new(view, window, cx)
        });
        let main = main.unwrap();
        cx.run_until_parked();
        (main, cx)
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    #[test]
    fn ending_autofill_closes_its_open_dialog_and_restores_search_focus() {
        let fake = std::sync::Arc::new(FakeBackend::new());
        let id = fake.accounts().unwrap()[0].id.clone();
        fake.unlock_now(&id);
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        let tag = std::time::Instant::now();
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(id, window, cx);
                main.show_autofill(tag, window, cx);
                window.focus(&main.focus, cx);
            });
            alerts::confirm_autofill(
                rbw_desktop_ui::Confirmation {
                    title: "Synthetic Autofill".into(),
                    message: "No credentials".into(),
                    confirm: "Allow One Fill".into(),
                    destructive: false,
                },
                tag,
                window,
                cx,
                |_| true,
                |_, _, _| panic!("the expired dialog must not complete"),
            );
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(alerts::autofill_dialog_is_open(tag, window, cx));
            main.update(cx, |main, cx| main.clear_autofill(tag, window, cx));
            assert!(!alerts::autofill_dialog_is_open(tag, window, cx));
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected vault");
            };
            use gpui::Focusable;

            assert!(vault.read(cx).focus_handle(cx).is_focused(window));
        });
    }

    #[test]
    fn opening_the_second_duplicate_displays_the_second_accounts_details() {
        let fake = std::sync::Arc::new(FakeBackend::new());
        let accounts = fake.accounts().unwrap();
        for account in &accounts {
            fake.unlock_now(&account.id);
            fake.add_logins(&account.id, 1);
        }
        let accounts = fake.accounts().unwrap();
        let other_items = fake.items(&accounts[1].id).unwrap();
        let duplicate = fake
            .items(&accounts[0].id)
            .unwrap()
            .into_iter()
            .find(|a| other_items.iter().any(|b| a.id == b.id && a.name == b.name))
            .unwrap();
        for (account, marker) in accounts.iter().zip(["first-owner", "second-owner"]) {
            let mut item = fake.item(&account.id, &duplicate.id).unwrap();
            let ItemContent::Login(login) = &mut item.data.content else {
                panic!("expected login")
            };
            login.username = marker.into();
            fake.edit_item(&account.id, &item.id, &item.data).unwrap();
        }
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(accounts[0].id.clone(), window, cx)
            })
        });
        cx.run_until_parked();
        let first = cx.update(|_, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected first vault")
            };
            assert_eq!(vault.read(cx).account(), &accounts[0].id);
            vault.clone()
        });
        cx.update(|_, cx| first.update(cx, |vault, cx| vault.load_across(cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            first.update(cx, |vault, cx| {
                vault.select_test_result(&accounts[1].id, &duplicate.id, cx);
                vault.open_selected_across(window, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected second vault")
            };
            let vault = vault.read(cx);
            assert_eq!(vault.account(), &accounts[1].id);
            let item = vault.shown_item(cx).unwrap();
            assert_eq!(item.id, duplicate.id);
            let ItemContent::Login(login) = &item.data.content else {
                panic!("expected login")
            };
            assert_eq!(login.username, "second-owner");
        });
    }

    #[test]
    fn the_keys_of_an_account_switch_but_never_drop_an_edit() {
        let fake = std::sync::Arc::new(FakeBackend::new());
        for account in fake.accounts().unwrap() {
            fake.unlock_now(&account.id);
        }
        let ids: Vec<_> = fake.accounts().unwrap().into_iter().map(|a| a.id).collect();
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        let press = |cx: &mut gpui::VisualTestContext, index| {
            cx.update(|window, cx| {
                main.update(cx, |main, cx| {
                    main.show_account_action(&ShowAccount(index), window, cx)
                })
            });
            cx.run_until_parked();
        };
        let shown = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| match &main.read(cx).screen {
                Screen::Vault(vault) => vault.read(cx).account().clone(),
                _ => panic!("expected a vault"),
            })
        };
        press(cx, 1);
        assert_eq!(shown(cx), ids[1]);
        assert!(cx.update(|_, cx| main.read(cx).leaving.is_none()));
        press(cx, 0);
        assert_eq!(shown(cx), ids[0]);
        // No ninth account.
        press(cx, 8);
        assert_eq!(shown(cx), ids[0]);

        cx.update(|window, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected a vault")
            };
            vault
                .clone()
                .update(cx, |vault, cx| vault.start_new_item(window, cx));
        });
        press(cx, 1);
        assert_eq!(shown(cx), ids[0]);
        // As the panel switches.
        cx.update(|_, cx| {
            Accounts::global(cx).update(cx, |accounts, cx| {
                accounts.choose(Some(ids[1].clone()), cx);
                accounts.refresh(cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(shown(cx), ids[0]);
        // As the panel's Open Vault and Open in Vault do.
        let item = fake.items(&ids[1]).unwrap()[0].id.clone();
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(ids[1].clone(), window, cx);
                main.open_item(ids[1].clone(), item, window, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(shown(cx), ids[0]);
        assert!(cx.update(|_, cx| main.read(cx).reveal.is_none()));
        // Locked, it goes all the same, and at once.
        fake.lock(&ids[0]).unwrap();
        cx.update(|_, cx| accounts::refresh(cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), ids[1]);
        assert!(cx.update(|_, cx| main.read(cx).leaving.is_none()));
    }

    #[test]
    fn protected_cross_account_copy_stays_in_search_until_the_user_opens_the_entry() {
        let fake = std::sync::Arc::new(FakeBackend::new());
        for account in fake.accounts().unwrap() {
            fake.unlock_now(&account.id);
        }
        let accounts = fake.accounts().unwrap();
        let (owner, target) = accounts
            .iter()
            .find_map(|owner| {
                fake.items(&owner.id)
                    .unwrap()
                    .into_iter()
                    .find(|item| item.reprompt && item.has_code)
                    .map(|item| (owner, item.id))
            })
            .unwrap();
        let other = accounts.iter().find(|other| other.id != owner.id).unwrap();
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(other.id.clone(), window, cx)
            })
        });
        cx.run_until_parked();
        let start = cx.update(|_, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected starting vault")
            };
            assert_eq!(vault.read(cx).account(), &other.id);
            vault.clone()
        });
        cx.update(|window, cx| start.update(cx, |vault, cx| vault.show_across(window, cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            start.update(cx, |vault, cx| {
                vault.select_test_result(&owner.id, &target, cx)
            })
        });
        cx.dispatch_action(crate::vault::CopyCode);
        cx.run_until_parked();
        cx.update(|_, cx| {
            let Screen::Vault(view) = &main.read(cx).screen else {
                panic!("expected starting vault")
            };
            assert_eq!(view.entity_id(), start.entity_id());
            assert_eq!(view.read(cx).account(), &other.id);
            assert!(view.read(cx).in_account_search());
            assert_eq!(crate::clipboard::copy_count(cx), 0);
        });
        #[cfg(debug_assertions)]
        {
            assert!(
                cx.debug_bounds(
                    "toast: Confirmation required. Switch to this account using the account menu, then select the entry in its vault."
                )
                .is_some()
            );
            assert!(cx.debug_bounds("item-password-prompt").is_none());
        }
        // A protected result cannot initiate a password submission from either action.
        cx.update(|window, cx| {
            start.update(cx, |vault, cx| vault.open_selected_across(window, cx))
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(start.read(cx).in_account_search()));
        #[cfg(debug_assertions)]
        assert!(cx.debug_bounds("item-password-prompt").is_none());
    }

    #[test]
    fn combined_menu_offers_copy_code_only_for_a_selected_code() {
        let fake = std::sync::Arc::new(FakeBackend::new());
        let account = fake.accounts().unwrap().remove(0);
        fake.unlock_now(&account.id);
        let items = fake.items(&account.id).unwrap();
        let with_code = items.iter().find(|item| item.has_code).unwrap();
        let without_code = items.iter().find(|item| !item.has_code).unwrap();
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(account.id.clone(), window, cx)
            })
        });
        cx.run_until_parked();
        let vault = cx.update(|window, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected vault")
            };
            let vault = vault.clone();
            vault.update(cx, |vault, cx| vault.show_across(window, cx));
            vault
        });
        cx.run_until_parked();
        for (item, enabled) in [(without_code, false), (with_code, true)] {
            cx.update(|_, cx| {
                vault.update(cx, |vault, cx| {
                    vault.select_test_result(&account.id, &item.id, cx)
                })
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert_eq!(
                    window.is_action_available(&crate::vault::CopyCode, cx),
                    enabled
                )
            });
        }
        cx.simulate_keystrokes("q z q z q z");
        cx.run_until_parked();
        cx.update(|window, cx| assert!(!window.is_action_available(&crate::vault::CopyCode, cx)));
    }

    #[test]
    fn copying_a_duplicate_from_the_other_account_survives_down_and_clears_on_owner_lock() {
        check_copy_cleanup(false);
    }

    #[test]
    fn reassigning_an_unlocked_profile_discards_its_clipboard_and_old_vault() {
        check_copy_cleanup(true);
    }

    fn check_copy_cleanup(replace_profile: bool) {
        use rbw_desktop_core::Server;
        let fake = std::sync::Arc::new(FakeBackend::empty());
        let _first = fake
            .add_account(&Server::BitwardenCom, "first@example.invalid")
            .unwrap();
        let second = fake
            .add_account(&Server::BitwardenCom, "second@example.invalid")
            .unwrap();
        let accounts = fake.accounts().unwrap();
        for account in &accounts {
            fake.unlock_now(&account.id);
            fake.add_logins(&account.id, 1);
        }
        let other_items = fake.items(&accounts[1].id).unwrap();
        let duplicate = fake
            .items(&accounts[0].id)
            .unwrap()
            .into_iter()
            .find(|a| other_items.iter().any(|b| a.id == b.id && a.name == b.name))
            .unwrap()
            .id;
        for (account, name, seed) in [
            (&accounts[0], "first", "synthetic A"),
            (&accounts[1], "zqzfixture", "synthetic B"),
        ] {
            let mut item = fake.item(&account.id, &duplicate).unwrap();
            let ItemContent::Login(login) = &mut item.data.content else {
                panic!("expected login")
            };
            login.totp = seed.into();
            item.data.name = name.into();
            fake.edit_item(&account.id, &duplicate, &item.data).unwrap();
        }

        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(accounts[0].id.clone(), window, cx)
            })
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected vault")
            };
            vault
                .clone()
                .update(cx, |vault, cx| vault.show_across(window, cx));
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("z q z");
        cx.run_until_parked();
        let code = |index: usize| {
            fake.verification_code(&accounts[index].id, &duplicate)
                .unwrap()
                .code
        };
        let before = code(1);
        fake.set_latency_of(
            rbw_desktop_core::Operation::VerificationCode,
            Duration::from_millis(10),
        );
        // Queue Down in the same event turn, before the asynchronous copy can finish.
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::vault::CopyCode), cx);
            window.dispatch_action(Box::new(crate::vault::SelectNext), cx);
        });
        cx.run_until_parked();
        let after = code(1);
        let first = code(0);
        cx.update(|_, cx| {
            let held = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap();
            assert!(held == before.expose() || held == after.expose());
            assert!(held != first.expose());
            assert_eq!(crate::clipboard::copy_count(cx), 1);
        });
        assert_eq!(accounts[1].id, second);
        cx.update(|window, cx| {
            main.update(cx, |main, cx| main.show_account(second.clone(), window, cx))
        });
        cx.run_until_parked();
        let old = cx.update(|_, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected owner vault")
            };
            vault.entity_id()
        });
        let mut panel_app = cx.cx.clone();
        let mut panel_window = None;
        if replace_profile {
            panel_app.update(crate::panel::init);
            let (_, panel_cx) = panel_app.add_window_view(|window, cx| {
                let panel = cx.new(|cx| crate::panel::QuickPanel::new(window, cx));
                gpui::base::Root::new(panel, window, cx)
            });
            panel_cx.simulate_keystrokes("z q z");
            fake.fail(
                rbw_desktop_core::Operation::VerificationCode,
                Error::RepromptRequired,
            );
            panel_cx.simulate_keystrokes(crate::secondary!("alt-c"));
            panel_cx.run_until_parked();
            #[cfg(debug_assertions)]
            assert!(panel_cx.debug_bounds("item-password-prompt").is_some());
            panel_cx.simulate_keystrokes("a b");
            fake.succeed(rbw_desktop_core::Operation::VerificationCode);
            panel_window = Some(panel_cx);
        }
        if replace_profile {
            fake.remove_account(&second).unwrap();
            let replacement = fake
                .add_account(&Server::BitwardenEu, "second@example.invalid")
                .unwrap();
            assert_eq!(replacement, second);
            fake.unlock_now(&replacement);
        } else {
            fake.lock(&second).unwrap();
        }
        cx.update(|_, cx| accounts::refresh(cx));
        cx.run_until_parked();
        if let Some(panel_cx) = panel_window {
            panel_cx.run_until_parked();
            #[cfg(debug_assertions)]
            assert!(panel_cx.debug_bounds("item-password-prompt").is_none());
        }
        cx.update(|_, cx| {
            assert!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .is_none()
            );
            assert!(!crate::clipboard::has_pending_secret(cx));
            let main = main.read(cx);
            assert!(main.leaving.is_none());
            if replace_profile {
                let Screen::Vault(current) = &main.screen else {
                    panic!("expected replacement vault")
                };
                assert_ne!(current.entity_id(), old);
                assert!(
                    current
                        .read(cx)
                        .owns_profile(&fake.account(&second).unwrap())
                );
                assert!(current.read(cx).shown_item(cx).is_none());
            } else {
                assert!(matches!(main.screen, Screen::Lock(_)));
            }
        });
    }

    #[test]
    fn replacing_another_profile_requires_a_new_selection_even_for_the_same_item_id() {
        use rbw_desktop_core::Server;
        let fake = std::sync::Arc::new(FakeBackend::empty());
        let first = fake
            .add_account(&Server::BitwardenCom, "first@example.invalid")
            .unwrap();
        fake.unlock_now(&first);
        let add_owner = |server: Server| {
            let owner = fake.add_account(&server, "other@example.invalid").unwrap();
            fake.unlock_now(&owner);
            fake.add_logins(&owner, 1);
            let id = fake.items(&owner).unwrap().remove(0).id;
            let mut item = fake.item(&owner, &id).unwrap();
            let ItemContent::Login(login) = &mut item.data.content else {
                panic!("expected login")
            };
            login.totp = "synthetic seed".into();
            fake.edit_item(&owner, &id, &item.data).unwrap();
            (owner, id)
        };
        let original = add_owner(Server::BitwardenCom);
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        cx.update(|window, cx| main.update(cx, |main, cx| main.show_account(first, window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let Screen::Vault(vault) = &main.read(cx).screen else {
                panic!("expected vault")
            };
            vault
                .clone()
                .update(cx, |vault, cx| vault.show_across(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| assert!(window.is_action_available(&crate::vault::CopyCode, cx)));
        fake.remove_account(&original.0).unwrap();
        assert_eq!(add_owner(Server::BitwardenEu), original);
        cx.update(|_, cx| accounts::refresh(cx));
        cx.run_until_parked();
        cx.update(|window, cx| assert!(!window.is_action_available(&crate::vault::CopyCode, cx)));
        cx.dispatch_action(crate::vault::CopyCode);
        cx.update(|_, cx| assert_eq!(crate::clipboard::copy_count(cx), 0));
        cx.simulate_keystrokes("down");
        cx.update(|window, cx| assert!(window.is_action_available(&crate::vault::CopyCode, cx)));
    }

    #[test]
    fn removing_the_active_owner_drops_its_transition_and_ignores_a_late_list() {
        check_removed_owner(false);
    }

    #[test]
    fn removing_an_outgoing_owner_stops_an_existing_transition() {
        check_removed_owner(true);
    }

    fn check_removed_owner(already_switched: bool) {
        let fake = std::sync::Arc::new(FakeBackend::new());
        for account in fake.accounts().unwrap() {
            fake.unlock_now(&account.id);
        }
        let accounts = fake.accounts().unwrap();
        let mut test = test_app(&fake);
        let (main, cx) = open_test_window(&mut test);
        cx.update(|window, cx| {
            main.update(cx, |main, cx| {
                main.show_account(accounts[0].id.clone(), window, cx)
            })
        });
        cx.run_until_parked();
        let old = cx.update(|_, cx| {
            let Screen::Vault(old) = &main.read(cx).screen else {
                panic!("expected first vault")
            };
            assert!(crate::vault_cache::get(&accounts[0].id, cx).is_some());
            old.clone()
        });
        fake.set_latency_of(
            rbw_desktop_core::Operation::Items,
            Duration::from_millis(10),
        );
        cx.update(|window, cx| {
            old.update(cx, |vault, cx| vault.reload(cx));
            if already_switched {
                main.update(cx, |main, cx| {
                    // Add an account so the outgoing unlocked vault enters `leaving`.
                    main.add_account(window, cx);
                    assert!(main.leaving.is_some());
                });
            }
            // Deliver the removal poll before the already queued list reply. The
            // fake keeps its old list readable to reproduce a stale successful reply.
            Accounts::global(cx).update(cx, |state, cx| {
                state.deliver_test_snapshot(vec![accounts[1].clone()], cx)
            });
        });
        cx.update(|_, cx| assert!(main.read(cx).leaving.is_none()));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let main = main.read(cx);
            if already_switched {
                assert!(matches!(main.screen, Screen::Adding(_)));
            } else {
                let Screen::Vault(current) = &main.screen else {
                    panic!("expected remaining vault")
                };
                assert_eq!(current.read(cx).account(), &accounts[1].id);
            }
            assert!(main.leaving.is_none());
            assert!(crate::vault_cache::get(&accounts[0].id, cx).is_none());
        });
    }
}
