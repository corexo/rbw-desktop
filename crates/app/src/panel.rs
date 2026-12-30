//! The menu bar item's panel: the items used last, with a search through
//! the whole vault, and the generator, with Open Vault and Lock under them.
//! On macOS it hangs from the menu bar and on Windows it is by the tray
//! item; elsewhere it is a small window near the pointer, or centred. It shows the account the main window shows,
//! and closes on Escape or when it loses the keyboard.

#[cfg(windows)]
mod auto_type;
#[cfg(windows)]
pub use auto_type::open_auto_type;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::Bounds;
use gpui::base::input::{InputEvent, InputState};
use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, DisplayId, Entity, FocusHandle,
    Focusable, FontWeight, Global, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Pixels, Point, Render, ScrollStrategy, SharedString, Styled as _,
    Subscription, Task, UniformListScrollHandle, Window, WindowOptions, actions, div, point,
    prelude::FluentBuilder as _, px, size, uniform_list,
};
use rbw_desktop_core::{
    APP_ID, APP_NAME, Account, AccountId, Error, Item, ItemContent, ItemId, ItemKind, ItemSummary,
    LockState, Secret,
};
use rbw_desktop_ui::{
    ActiveTheme as _, ButtonStyle, COMPACT_ROW_HEIGHT, Highlight, IconName, ListPointer, ListRows,
    Material, TileIcon, ToastSlot, backdrop, button, chrome, field_error, follow_pointer, icon,
    key_hint, list_row, loading_rows, motion, scroll_area, scrollbar, search_field, section_label,
    segmented_control, text_field, tile,
};

use crate::CloseWindow;
use crate::accounts::{self, Accounts, ShowAccount};
use crate::backend::{self, Load};
use crate::clipboard;
use crate::copied::CopiedSlot;
use crate::generator::Generator;
use crate::icons::{self, Icons};
use crate::recent;
use crate::reprompt::{Reprompt, Unlocked};
use crate::secondary;
use crate::vault::{self, Indexed};
use crate::vault_cache::{self, VaultSnapshot};
use crate::window;

actions!(
    quick_panel,
    [
        ClosePanel,
        SelectNext,
        SelectPrevious,
        /// Copies the selected login's username.
        CopyUsername,
        /// Copies the selected login's verification code, or a card's
        /// security code.
        CopyCode,
        /// Shows the selected item in the main window.
        OpenInVault,
        /// Locks the account.
        Lock,
        /// Goes back to the list from the master password an item asks for.
        CancelReprompt,
    ]
);

const CONTEXT: &str = "QuickPanel";
const PASSWORDS: &str = "PanelPasswords";
const REPROMPT: &str = "PanelReprompt";
/// The panel's size, without the frame Linux draws around it.
const SIZE: gpui::Size<Pixels> = size(px(306.), px(488.));
/// How many of the items used last it lists.
const RECENT: usize = 10;
/// A click on the menu bar item that closed the panel, by taking the
/// keyboard from it, doesn't open it again straight away.
const REOPEN_AFTER: Duration = Duration::from_millis(400);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", ClosePanel, Some(CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(PASSWORDS)),
        KeyBinding::new("up", SelectPrevious, Some(PASSWORDS)),
        // The search field keeps the arrow keys otherwise.
        KeyBinding::new("down", SelectNext, Some("PanelPasswords > Input")),
        KeyBinding::new("up", SelectPrevious, Some("PanelPasswords > Input")),
        KeyBinding::new(secondary!("shift-c"), CopyUsername, Some(PASSWORDS)),
        KeyBinding::new(secondary!("alt-c"), CopyCode, Some(PASSWORDS)),
        KeyBinding::new(secondary!("o"), OpenInVault, Some(PASSWORDS)),
        KeyBinding::new(secondary!("l"), Lock, Some(CONTEXT)),
        KeyBinding::new("escape", CancelReprompt, Some(REPROMPT)),
    ]);
    cx.set_global(PanelWindow::default());
}

/// Where the panel opens from.
#[derive(Clone, Copy, Debug)]
pub enum Anchor {
    /// The menu bar item and the display that shows it, both as AppKit
    /// counts on the whole desktop (`under_item`): the panel hangs under
    /// the item.
    #[cfg(target_os = "macos")]
    Item {
        item: Bounds<Pixels>,
        screen: Bounds<Pixels>,
        display: DisplayId,
    },
    /// Where the pointer was, on the whole screen: the panel opens next to
    /// it, above it in the bottom half.
    #[cfg(target_os = "linux")]
    Pointer(Point<Pixels>),
    /// By the tray item, placed as its display counts.
    #[cfg(windows)]
    Tray {
        item: Bounds<Pixels>,
        display: DisplayId,
    },
    Centered,
}

#[derive(Default)]
struct PanelWindow {
    window: Option<AnyWindowHandle>,
    closed_at: Option<Instant>,
}

impl Global for PanelWindow {}

/// The panel's window, while it is open.
pub fn window(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<PanelWindow>()
        .and_then(|state| state.window)
}

/// Opens the panel, or closes it if it is open.
pub fn toggle(anchor: Anchor, cx: &mut App) {
    let state = cx.global::<PanelWindow>();
    if let Some(handle) = state.window {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .ok();
        return;
    }
    if state
        .closed_at
        .is_some_and(|closed| closed.elapsed() < REOPEN_AFTER)
    {
        return;
    }
    open(anchor, cx);
}

pub fn open(anchor: Anchor, cx: &mut App) {
    open_with(anchor, cx, QuickPanel::new);
}

fn open_with(
    anchor: Anchor,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut Context<QuickPanel>) -> QuickPanel,
) {
    if !backend::ready(cx) || cx.global::<PanelWindow>().window.is_some() {
        return;
    }
    let options = WindowOptions {
        app_id: Some(APP_ID.into()),
        ..chrome::panel_options(APP_NAME, SIZE, origin(anchor, cx), cx)
    };
    match gpui::open_window(options, cx, |window, cx| cx.new(|cx| build(window, cx))) {
        Ok((handle, _)) => cx.global_mut::<PanelWindow>().window = Some(handle),
        Err(error) => log::error!("opening the panel: {error:#}"),
    }
}

/// Where the panel's top-left corner goes, kept on the display.
fn origin(anchor: Anchor, cx: &App) -> Option<(Point<Pixels>, Option<DisplayId>)> {
    let margin = px(8.);
    match anchor {
        #[cfg(target_os = "macos")]
        Anchor::Item {
            item,
            screen,
            display,
        } => {
            // centred instead on a display unplugged since
            let display = cx.find_display(display)?.id();
            Some((under_item(item, screen, margin), Some(display)))
        }
        #[cfg(target_os = "linux")]
        Anchor::Pointer(at) => {
            let display = cx
                .displays()
                .into_iter()
                .find(|display| display.bounds().contains(&at))?;
            let screen = display.bounds();
            let below = at.y < screen.center().y;
            let y = if below {
                at.y + margin
            } else {
                at.y - SIZE.height - margin
            };
            let at = point(at.x - SIZE.width / 2., y);
            Some((keep_on(at, screen, margin), None))
        }
        #[cfg(windows)]
        Anchor::Tray { item, display } => {
            // off the taskbar, which the display's free part leaves out
            let area = cx.find_display(display)?.visible_bounds();
            let above = item.top() - SIZE.height - margin;
            let y = if above >= area.top() {
                above
            } else {
                item.bottom() + margin
            };
            let at = point(item.center().x - SIZE.width / 2., y);
            Some((keep_on(at, area, margin), Some(display)))
        }
        Anchor::Centered => None,
    }
}

/// The panel's corner under the menu bar item, kept on its display.
///
/// `item` and `screen`, the display that shows it, are as AppKit counts on
/// the whole desktop: from the bottom-left corner of the primary display,
/// up, so a display left of it or below it has negative coordinates. The
/// corner is as GPUI places a window on `screen` on macOS: from that
/// display's own top-left corner, down. Everything is in points, whatever
/// each display's scale.
#[cfg(any(target_os = "macos", test))]
fn under_item(item: Bounds<Pixels>, screen: Bounds<Pixels>, margin: Pixels) -> Point<Pixels> {
    // AppKit's origins are bottom-left corners: the tops are above them.
    let top = |rect: Bounds<Pixels>| rect.origin.y + rect.size.height;
    let item_top = top(screen) - top(item);
    let item_left = item.origin.x - screen.origin.x;
    let at = point(
        item_left + item.size.width / 2. - SIZE.width / 2.,
        item_top + item.size.height + px(5.),
    );
    keep_on(at, Bounds::new(Point::default(), screen.size), margin)
}

/// The panel's corner at `at`, moved as little as needed for the panel to
/// stay `margin` inside the display.
fn keep_on(at: Point<Pixels>, display: Bounds<Pixels>, margin: Pixels) -> Point<Pixels> {
    // not clamp: on a display smaller than the panel it panics; the top left stays on it
    point(
        at.x.min(display.right() - SIZE.width - margin)
            .max(display.left() + margin),
        at.y.min(display.bottom() - SIZE.height - margin)
            .max(display.top() + margin),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Passwords,
    Generator,
}

pub struct QuickPanel {
    #[cfg(windows)]
    auto_type: Option<auto_type::Step>,
    tab: Tab,
    search: Entity<InputState>,
    /// The account the main window shows, which the panel follows.
    account: Option<Account>,
    several_accounts: bool,
    /// The account's items, for the search and to name the recent ones,
    /// ready for searching.
    items: Load<Arc<Vec<Indexed>>>,
    loaded: Option<(AccountId, Option<std::time::SystemTime>)>,
    /// The items used last, as indices into the items, most recent first.
    recent: Vec<usize>,
    /// Indices into the items of the rows shown, in order.
    shown: Vec<usize>,
    selection: Selection,
    /// Where the selection's highlight is drawn, in rows: it slides with
    /// the arrow keys, and follows the pointer at once, as a menu's does.
    highlight_at: f32,
    highlight_jumps: bool,
    /// The rows the list drew last, which its selection comes in from the
    /// edge of.
    drew: std::ops::Range<usize>,
    copied: CopiedSlot<ItemId>,
    /// The button under the pointer, which the line under the list names.
    pointed: Option<Pointed>,
    /// The master password of an item that asks for it before something
    /// of it is copied.
    asking: Option<Asking>,
    /// Touch ID is unlocking the account: until the account changes, if it
    /// does.
    unlocking: bool,
    unlock_task: Task<()>,
    /// The PIN of a locked account, entered here in place of opening the
    /// main window.
    pin: Entity<InputState>,
    /// What went wrong with the last PIN, shown under the field.
    pin_problem: Option<SharedString>,
    pin_busy: bool,
    pin_task: Task<()>,
    locking: bool,
    /// Made when its tab is first shown.
    generator: Option<Entity<Generator>>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    pointer: ListPointer,
    toast: ToastSlot,
    load_task: Task<()>,
    /// Fetches what is being copied; the account changing drops it.
    copy_task: Task<()>,
    /// Whether the panel has had the keyboard, after which losing it
    /// closes the panel.
    was_active: bool,
    _subscriptions: Vec<Subscription>,
}

impl QuickPanel {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A pop-up without traffic lights; Linux draws no title bar here.
        #[cfg(target_os = "macos")]
        window.set_native_titlebar_visibility(false);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let pin = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("PIN"));
        let accounts = Accounts::global(cx);
        let subscriptions = vec![
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.refilter(cx),
                    InputEvent::PressEnter { .. } => this.copy_main(window, cx),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ),
            cx.subscribe_in(
                &pin,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.submit_pin(window, cx),
                    InputEvent::Change => {
                        if this.pin_problem.take().is_some() {
                            cx.notify();
                        }
                    }
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ),
            cx.observe_in(&accounts, window, |this, _, window, cx| {
                this.follow_accounts(window, cx)
            }),
            cx.observe(&Icons::global(cx), |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |_, window, cx| {
                rbw_desktop_ui::Theme::follow_window_appearance(window, cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.was_active = true;
                } else if this.was_active {
                    this.close(window, cx);
                }
            }),
        ];
        cx.on_release(|_, cx| {
            let state = cx.global_mut::<PanelWindow>();
            state.window = None;
            state.closed_at = Some(Instant::now());
        })
        .detach();
        let mut this = Self {
            #[cfg(windows)]
            auto_type: None,
            tab: Tab::Passwords,
            search,
            account: None,
            several_accounts: false,
            items: Load::Loading,
            loaded: None,
            recent: vec![],
            shown: vec![],
            selection: Selection::new(window.mouse_position()),
            highlight_at: 0.,
            highlight_jumps: false,
            drew: 0..0,
            copied: CopiedSlot::new(),
            pointed: None,
            asking: None,
            unlocking: false,
            unlock_task: Task::ready(()),
            pin,
            pin_problem: None,
            pin_busy: false,
            pin_task: Task::ready(()),
            locking: false,
            generator: None,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            pointer: ListPointer::default(),
            toast: ToastSlot::default(),
            load_task: Task::ready(()),
            copy_task: Task::ready(()),
            was_active: false,
            _subscriptions: subscriptions,
        };
        window.focus(&this.focus, cx);
        accounts::refresh_if_idle(cx);
        this.follow_accounts(window, cx);
        this
    }

    fn is_auto_type(&self) -> bool {
        #[cfg(windows)]
        return self.auto_type.is_some();
        #[cfg(not(windows))]
        false
    }

    fn close(&mut self, window: &mut Window, _: &mut Context<Self>) {
        if self.is_auto_type() {
            self.copy_task = Task::ready(());
        }
        window.remove_window();
    }

    fn close_action(&mut self, _: &ClosePanel, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
    }

    /// Takes the current account's latest state, loading its items once it
    /// is unlocked and again after a sync. Locked, or another account in
    /// its place, everything of the account before goes: its items, what
    /// was searched, copied or being asked for.
    fn follow_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let accounts = Accounts::global(cx);
        let accounts = accounts.read(cx);
        let account = accounts.current().cloned();
        self.several_accounts = accounts.list().len() > 1;
        let unlocked = account
            .as_ref()
            .filter(|account| account.state == LockState::Unlocked)
            .map(|account| (account.id.clone(), account.last_sync));
        // Touch ID's spinner keeps going until the account changes.
        let state = |account: &Option<Account>| {
            account
                .as_ref()
                .map(|account| (account.id.clone(), account.state))
        };
        if state(&account) != state(&self.account) {
            self.unlocking = false;
        }
        let was_unlocked = self.loaded.is_some();
        let same_owner = self
            .account
            .as_ref()
            .zip(account.as_ref())
            .is_some_and(|(before, now)| crate::accounts::same_unlocked_profile(before, now));
        if self.is_auto_type() && (!same_owner || unlocked != self.loaded) {
            self.close(window, cx);
            return;
        }
        if unlocked != self.loaded || (was_unlocked && !same_owner) {
            if !same_owner || !was_unlocked {
                self.forget_account(window, cx);
            }
            self.loaded = unlocked.clone();
            if let Some((id, last_sync)) = unlocked {
                if let Some(cached) = vault_cache::get(&id, cx) {
                    let items = Arc::new(vault::index_shared(cached.items));
                    let recent = recent_indices(&items, &cached.recent);
                    self.items = Load::Ready(items);
                    self.recent = recent;
                    self.refilter(cx);
                    if cached.stale || cached.last_sync != last_sync {
                        self.load(id, last_sync, cx);
                    } else {
                        self.refresh_recent_and_icons(id, cx);
                    }
                } else {
                    self.load(id, last_sync, cx);
                }
            }
        }
        if self.loaded.is_some() && (!was_unlocked || !same_owner) && self.tab == Tab::Passwords {
            self.focus_search(window, cx);
        }
        // The field a locked account unlocks with goes with the account:
        // its PIN here, when one unlocks it, else the panel keeps the
        // keyboard for its keys.
        let owner_changed =
            self.account.as_ref().map(|account| &account.id) != account.as_ref().map(|a| &a.id);
        if self.loaded.is_none() && (was_unlocked || owner_changed) {
            self.focus_unlock(account.as_ref(), window, cx);
        }
        self.account = account;
        cx.notify();
    }

    /// Gives the keyboard to the PIN field when `account` is locked and
    /// its PIN unlocks it; otherwise to the panel itself.
    fn focus_unlock(&mut self, account: Option<&Account>, window: &mut Window, cx: &mut Context<Self>) {
        let with_pin = account.is_some_and(|account| {
            account.state == LockState::Locked && crate::pin::covers(&account.id, cx)
        });
        if with_pin {
            self.pin.update(cx, |pin, cx| pin.focus(window, cx));
        } else {
            window.focus(&self.focus, cx);
        }
    }

    /// Forgets the account shown, which locked or gave its place to another.
    fn forget_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unlock_task = Task::ready(());
        self.unlocking = false;
        self.locking = false;
        self.pointed = None;
        self.load_task = Task::ready(());
        self.copy_task = Task::ready(());
        if let Some(asking) = self.asking.take() {
            asking
                .reprompt
                .update(cx, |reprompt, cx| reprompt.clear(window, cx));
        }
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.pin_problem = None;
        self.pin_busy = false;
        self.pin
            .update(cx, |pin, cx| pin.set_value("", window, cx));
        self.items = Load::Loading;
        self.recent.clear();
        self.shown.clear();
        self.selection.reset(0);
        self.copied.clear();
    }

    /// Refreshes the recent-items list and disk-cached icons when the vault
    /// cache already has fresh summaries, sparing an `rbw item list` spawn.
    fn refresh_recent_and_icons(&mut self, account: AccountId, cx: &mut Context<Self>) {
        let Some(items) = self.items.ready().cloned() else {
            return;
        };
        self.load_task = backend::request(
            cx,
            move |backend| {
                let recent_ids = backend.recent_items(&account)?;
                let recent = recent_indices(&items, &recent_ids);
                let first = recent.iter().map(|&index| &*items[index].summary);
                let icons = icons::read_cached(backend, &account, first);
                Ok((recent, icons))
            },
            |this, result, cx| {
                if let Ok((recent, icons)) = result {
                    Icons::global(cx).update(cx, |known, cx| known.insert_cached(icons, cx));
                    this.recent = recent;
                    // Auto-Type never shows recents. Refiltering would move
                    // the selected login back to row 0.
                    if !this.is_auto_type() {
                        this.refilter(cx);
                    }
                }
            },
        );
    }

    /// Loads the account's items, with the icons of those used last. What
    /// a search looks through and which items were used last are worked
    /// out with them, off the main thread.
    fn load(
        &mut self,
        account: AccountId,
        last_sync: Option<std::time::SystemTime>,
        cx: &mut Context<Self>,
    ) {
        let for_cache = account.clone();
        self.load_task = backend::request(
            cx,
            move |backend| {
                let items = vault::index(backend.items(&account)?);
                let recent_ids = backend.recent_items(&account)?;
                let recent = recent_indices(&items, &recent_ids);
                let first = recent.iter().map(|&index| &*items[index].summary);
                let icons = icons::read_cached(backend, &account, first);
                Ok((items, recent_ids, recent, icons))
            },
            move |this, result, cx| {
                if !this.account.as_ref().is_some_and(|owner| {
                    owner.id == for_cache && crate::accounts::is_unlocked_profile(owner, cx)
                }) {
                    return;
                }
                match result {
                    Ok((items, recent_ids, recent, icons)) => {
                        Icons::global(cx).update(cx, |known, cx| known.insert_cached(icons, cx));
                        // Populate the shared cache only if the main window hasn't
                        // already stored a fresh snapshot with folders.
                        let keep_existing = vault_cache::get(&for_cache, cx)
                            .is_some_and(|cached| !cached.stale && cached.last_sync == last_sync);
                        if !keep_existing {
                            let folders = vault_cache::get(&for_cache, cx)
                                .map(|cached| cached.folders)
                                .unwrap_or_default();
                            let summaries = items.iter().map(|item| item.summary.clone()).collect();
                            vault_cache::put(
                                for_cache,
                                VaultSnapshot {
                                    last_sync,
                                    items: summaries,
                                    folders,
                                    recent: recent_ids,
                                    stale: true,
                                },
                                cx,
                            );
                        }
                        this.items = Load::Ready(Arc::new(items));
                        this.recent = recent;
                    }
                    Err(error) => this.items = Load::Failed(error),
                }
                this.refilter(cx);
            },
        );
    }
}

/// Maps recently used item IDs to their indices in `items`, keeping at most
/// [`RECENT`].
fn recent_indices(items: &[Indexed], recent_ids: &[ItemId]) -> Vec<usize> {
    let rows: HashMap<&ItemId, usize> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (&item.summary.id, index))
        .collect();
    recent_ids
        .iter()
        .filter_map(|id| rows.get(id).copied())
        .take(RECENT)
        .collect()
}

impl QuickPanel {
    fn account_id(&self) -> Option<AccountId> {
        self.account.as_ref().map(|account| account.id.clone())
    }

    /// The items used last, or those matching the search.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_lowercase();
        let query = query.trim();
        let items = self
            .items
            .ready()
            .map(|items| items.as_slice())
            .unwrap_or_default();
        let auto_type = self.is_auto_type();
        self.shown = if query.is_empty() && !auto_type {
            self.recent.clone()
        } else {
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| !auto_type || item.summary.kind == ItemKind::Login)
                .filter(|(_, item)| query.is_empty() || item.matches(query))
                .map(|(index, _)| index)
                .collect()
        };
        self.selection.reset(self.shown.len());
        self.highlight_jumps = true;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn indexed(&self, position: usize) -> Option<&Indexed> {
        let index = *self.shown.get(position)?;
        self.items.ready()?.get(index)
    }

    fn item(&self, position: usize) -> Option<&Arc<ItemSummary>> {
        self.indexed(position).map(|item| &item.summary)
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if self.selection.next() {
            self.selection_moved(false, cx);
        }
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        if self.selection.previous() {
            self.selection_moved(false, cx);
        }
    }

    /// The pointer is on `row`, which it selects if it moved there.
    fn pointer_on_row(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = row
            && self.selection.pointer_at(row, window.mouse_position())
        {
            self.selection_moved(true, cx);
        }
    }

    /// The selection moved: with the arrow keys it slides there and is
    /// scrolled into view; under the pointer it is there at once, as a
    /// menu's.
    fn selection_moved(&mut self, by_pointer: bool, cx: &mut Context<Self>) {
        if matches!(self.pointed, Some(Pointed::Row(_))) {
            self.pointed = None;
        }
        self.highlight_jumps |= by_pointer;
        if !by_pointer {
            self.scroll
                .scroll_to_item(self.selection.row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn copy_username(&mut self, _: &CopyUsername, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_selected(
            |kind| (kind == ItemKind::Login).then_some(Part::Username),
            window,
            cx,
        );
    }

    fn copy_code(&mut self, _: &CopyCode, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_selected(
            |kind| match kind {
                ItemKind::Login => Some(Part::Code),
                ItemKind::Card => Some(Part::SecurityCode),
                _ => None,
            },
            window,
            cx,
        );
    }

    /// Return: copies what the selected item is for.
    fn copy_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_selected(|kind| Some(Part::main(kind)), window, cx);
    }

    fn open_in_vault(&mut self, _: &OpenInVault, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.selection.target().and_then(|row| self.item(row)) {
            self.open_item(item.id.clone(), cx);
        }
    }

    /// Copies what `part` picks of the selected item's kind, if anything.
    fn copy_selected(
        &mut self,
        part: impl Fn(ItemKind) -> Option<Part>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(item) = self
            .selection
            .target()
            .and_then(|row| self.item(row))
            .cloned()
            && let Some(part) = part(item.kind)
        {
            self.copy(item, part, window, cx);
        }
    }

    /// Copies something of an item. An item that asks for the master
    /// password again asks for it here first. Nothing is copied once the
    /// account has locked, or another has taken its place.
    fn copy(
        &mut self,
        item: Arc<ItemSummary>,
        part: Part,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.account_id().filter(|_| self.loaded.is_some()) else {
            return;
        };
        #[cfg(windows)]
        if self.is_auto_type() {
            if part == Part::Password {
                self.confirm_auto_type(item, window, cx);
            }
            return;
        }
        let (requested, asked) = (item.id.clone(), account.clone());
        self.copy_task = backend::request_in(
            window,
            cx,
            move |backend| match part {
                Part::Code => Ok(backend.verification_code(&asked, &requested)?.code),
                _ => Ok(part.value(&backend.item(&asked, &requested)?)),
            },
            move |this, result, window, cx| {
                let still = this.account_id().as_ref() == Some(&account)
                    && this.loaded.as_ref().is_some_and(|(id, _)| *id == account);
                if !still {
                    return;
                }
                match result {
                    Ok(value) if value.expose().is_empty() => this.say(part.missing(), cx),
                    Ok(value) => this.copied(item.id.clone(), &value, part.secret(), &account, cx),
                    Err(Error::RepromptRequired) => this.ask_password(item, part, window, cx),
                    Err(error) => this.say(backend::describe(&error), cx),
                }
            },
        );
    }

    /// Asks for the master password in place of the list, then copies what
    /// was asked for.
    fn ask_password(
        &mut self,
        item: Arc<ItemSummary>,
        part: Part,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.account_id() else {
            return;
        };
        let reprompt = cx.new(|cx| Reprompt::new(account, item.id.clone(), window, cx));
        reprompt.update(cx, |reprompt, cx| reprompt.focus(window, cx));
        let unlocked = cx.subscribe_in(&reprompt, window, |this, _, _: &Unlocked, window, cx| {
            // The field that had the keyboard goes with the prompt.
            this.focus_search(window, cx);
            if let Some(asking) = this.asking.take() {
                this.copy(asking.item, asking.part, window, cx);
            }
            cx.notify();
        });
        self.asking = Some(Asking {
            item,
            part,
            reprompt,
            _unlocked: unlocked,
        });
        cx.notify();
    }

    fn cancel_reprompt(&mut self, _: &CancelReprompt, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_search(window, cx);
        if let Some(asking) = self.asking.take() {
            asking
                .reprompt
                .update(cx, |reprompt, cx| reprompt.clear(window, cx));
        }
        cx.notify();
    }

    fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
    }

    fn copied(
        &mut self,
        item: ItemId,
        value: &Secret,
        secret: bool,
        account: &AccountId,
        cx: &mut Context<Self>,
    ) {
        if secret {
            clipboard::copy_secret(value, Some(account), cx);
        } else {
            clipboard::copy_text(value.expose(), cx);
        }
        recent::used(account, &item, cx);
        self.copied.set(item, cx, |this| &mut this.copied);
    }

    fn say(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.toast
            .show(message, |this: &mut Self| &mut this.toast, cx);
    }

    /// Shows the item in the main window, which asks for the master
    /// password if the item wants it.
    fn open_item(&mut self, item: ItemId, cx: &mut Context<Self>) {
        let Some(account) = self.account_id() else {
            return;
        };
        cx.defer(move |cx| {
            window::with_main_window(cx, move |main, window, cx| {
                main.open_item(account, item, window, cx)
            });
            cx.activate(true);
        });
        self.close_later(cx);
    }

    fn open_vault(&mut self, cx: &mut Context<Self>) {
        let account = self.account_id();
        cx.defer(move |cx| {
            window::with_main_window(cx, move |main, window, cx| {
                if let Some(account) = account {
                    main.show_account(account, window, cx);
                }
            });
            cx.activate(true);
        });
        self.close_later(cx);
    }

    /// Closes the panel once the current update is over.
    fn close_later(&self, cx: &mut Context<Self>) {
        let panel = cx.global::<PanelWindow>().window;
        cx.defer(move |cx| {
            if let Some(panel) = panel {
                panel.update(cx, |_, window, _| window.remove_window()).ok();
            }
        });
    }

    fn lock(&mut self, _: &Lock, _: &mut Window, cx: &mut Context<Self>) {
        if self.locking {
            return;
        }
        let Some(account) = self.account_id().filter(|_| self.loaded.is_some()) else {
            return;
        };
        self.locking = true;
        let owner = self.account.clone().expect("unlocked panel account");
        let lock = crate::pin::lock(account, cx);
        let work = backend::call(cx, lock);
        let panel = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let result = work.await;
            cx.update(|cx| {
                if result.is_ok() {
                    clipboard::account_closed(&owner.id, cx);
                    vault_cache::clear_account(&owner.id, cx);
                    accounts::refresh(cx);
                }
                panel
                    .update(cx, |panel, cx| {
                        if panel
                            .account
                            .as_ref()
                            .is_some_and(|current| accounts::same_unlocked_profile(&owner, current))
                        {
                            panel.locking = false;
                            if let Err(error) = result {
                                panel.say(backend::describe(&error), cx);
                            }
                            cx.notify();
                        }
                    })
                    .ok();
            });
        })
        .detach();
    }

    /// Unlocks with Touch ID, once at a time; the spinner keeps going until
    /// the account shows unlocked, as on the lock screen.
    fn unlock_with_touch_id(&mut self, cx: &mut Context<Self>) {
        if self.unlocking {
            return;
        }
        let Some(account) = self.account_id() else {
            return;
        };
        self.unlocking = true;
        cx.notify();
        self.unlock_task = backend::request_network(
            cx,
            move |backend| backend.unlock_with_touch_id(&account),
            |this, result, cx| {
                match result {
                    Ok(()) => accounts::refresh(cx),
                    Err(error) => {
                        this.unlocking = false;
                        this.say(backend::describe(&error), cx);
                    }
                }
                cx.notify();
            },
        );
    }

    /// Unlocks the shown account with the PIN typed here, in place of
    /// opening the main window. A wrong PIN or an error empties the field
    /// for the next try and says so under it.
    fn submit_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pin_busy {
            return;
        }
        let Some(account) = self.account_id().filter(|id| {
            self.account
                .as_ref()
                .is_some_and(|account| account.state == LockState::Locked)
                && crate::pin::covers(id, cx)
        }) else {
            return;
        };
        let secret = Secret::new(self.pin.read(cx).value().to_string());
        if secret.is_empty() {
            return;
        }
        self.pin_busy = true;
        self.pin_problem = None;
        cx.notify();
        let unlocking = crate::pin::unlock(secret, cx);
        self.pin_task = cx.spawn_in(window, async move |this, cx| {
            let result = unlocking.await;
            this.update_in(cx, |this, window, cx| {
                this.pin_busy = false;
                let covered = crate::pin::covers(&account, cx);
                let outcome = crate::lock::unlock_outcome(result, &account, covered);
                // A wrong PIN or an error empties the field; the accounts
                // refresh on success replaces this screen either way.
                this.pin
                    .update(cx, |pin, cx| pin.set_value("", window, cx));
                this.pin_problem = outcome.err().and_then(|error| crate::lock::unlock_problem(&error));
                this.pin
                    .update(cx, |pin, cx| pin.focus(window, cx));
                cx.notify();
            })
            .ok();
        });
    }

    /// Shows another account, here and in the main window.
    fn show_account(&mut self, id: AccountId, cx: &mut Context<Self>) {
        Accounts::global(cx).update(cx, |accounts, cx| {
            accounts.choose(Some(id), cx);
            // The main window follows the next answer.
            accounts.refresh(cx);
        });
    }

    fn show_account_action(
        &mut self,
        action: &ShowAccount,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let account = Accounts::global(cx).read(cx).list().get(action.0).cloned();
        if let Some(account) = account {
            self.show_account(account.id, cx);
        }
    }

    fn show_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        match tab {
            Tab::Passwords if self.loaded.is_some() => self.focus_search(window, cx),
            Tab::Passwords => window.focus(&self.focus, cx),
            Tab::Generator => {
                let generator = self
                    .generator
                    .get_or_insert_with(|| cx.new(|cx| Generator::new(true, cx)));
                window.focus(&generator.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    fn render_passwords(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let account = self.account.clone();
        let known = !matches!(Accounts::global(cx).read(cx).load(), Load::Loading);
        if let Some(asking) = self.asking.as_ref().filter(|_| self.loaded.is_some()) {
            return self.render_asking(asking, cx);
        }
        let body = match account.as_ref().map(|account| account.state) {
            _ if !known => loading("panel-loading-accounts"),
            Some(LockState::Unlocked) => self.render_items(window, cx),
            Some(LockState::Locked) => self.render_locked(cx),
            Some(LockState::SignedOut) | None => self.render_signed_out(cx),
        };
        // Unlocked, the accounts come after the search field, which
        // Shift-Tab leaves for the tabs.
        let switcher = self
            .loaded
            .is_none()
            .then(|| self.render_switcher(cx))
            .flatten()
            .map(|switcher| switcher.pb(px(8.)));
        div()
            .key_context(PASSWORDS)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::copy_username))
            .on_action(cx.listener(Self::copy_code))
            .on_action(cx.listener(Self::open_in_vault))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(switcher)
            .child(body)
            .into_any_element()
    }

    /// Every account, a click away, when there are several.
    fn render_switcher(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let view = cx.entity().downgrade();
        let all = Accounts::global(cx).read(cx).list().to_vec();
        let shown = self.account.as_ref().map(|account| &account.id);
        let switcher = accounts::switcher(&all, shown, true, cx, move |id, _, cx| {
            view.update(cx, |this, cx| this.show_account(id.clone(), cx))
                .ok();
        });
        (!switcher.is_empty()).then(|| {
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .gap(px(4.))
                .children(switcher)
        })
    }

    fn render_items(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let jump = std::mem::take(&mut self.highlight_jumps);
        let on_screen = motion::rows_on_screen(&self.drew, self.selection.row);
        self.highlight_at = motion::slide(
            "panel-selection",
            self.selection.row as f32,
            jump,
            on_screen,
            window,
            cx,
        );
        let theme = cx.theme();
        let dim = theme.colors.text_secondary;
        let searching = !self.search.read(cx).value().trim().is_empty();
        let heading = if self.is_auto_type() {
            "Logins"
        } else if searching {
            "Results"
        } else {
            "Recently used"
        };
        let account_name = self
            .account
            .as_ref()
            .filter(|_| self.several_accounts)
            .map(|account| accounts::display_name(account, cx));
        let empty = match (&self.items, searching) {
            (Load::Failed(error), _) => Some(backend::describe(error)),
            (Load::Ready(_), true) if self.shown.is_empty() => Some("No Results"),
            (Load::Ready(_), false) if self.shown.is_empty() => Some(if self.is_auto_type() {
                "No logins"
            } else {
                "The items you copy or open show here."
            }),
            _ => None,
        };
        let hint = self.render_hint(cx);
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(div().flex().child(search_field(&self.search)))
            .when(!self.is_auto_type(), |d| {
                d.children(self.render_switcher(cx).map(|switcher| switcher.pt(px(8.))))
            })
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(8.))
                    .child(div().flex_1().child(section_label(heading, cx)))
                    .children(account_name.map(|name| {
                        div()
                            .max_w(px(160.))
                            .truncate()
                            .pb(px(4.))
                            .px(px(7.))
                            .text_size(px(11.5))
                            .text_color(dim)
                            .child(name)
                    })),
            )
            .child(match empty {
                // Rows standing in for the items, once the wait shows.
                _ if matches!(self.items, Load::Loading) => loading("panel-loading-items"),
                Some(message) => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(16.))
                    .text_center()
                    .text_color(dim)
                    .child(message)
                    .into_any_element(),
                // Only the rows on screen are built, however many match.
                None => div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(
                        follow_pointer(
                            div()
                                .id("panel-rows-pointer")
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .flex_col(),
                            &self.pointer,
                            &self.scroll,
                            ListRows {
                                count: self.shown.len(),
                                height: COMPACT_ROW_HEIGHT,
                                pitch: COMPACT_ROW_HEIGHT,
                            },
                            Self::pointer_on_row,
                            cx,
                        )
                        .child(
                            uniform_list(
                                "panel-rows",
                                self.shown.len(),
                                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                    this.drew = range.clone();
                                    range
                                        .filter_map(|position| this.render_row(position, cx))
                                        .collect()
                                }),
                            )
                            .track_scroll(&self.scroll)
                            .flex_1(),
                        ),
                    )
                    .child(scrollbar("panel-rows-bar", &self.scroll, cx))
                    .into_any_element(),
            })
            .child(hint)
            .into_any_element()
    }

    /// A row: a click copies what the item is for, such as a login's
    /// password, as Return does; the selected row also has a button for
    /// each thing it can copy, and one that opens the item in the vault.
    /// The pointer moving onto a row selects it (`follow_pointer`).
    fn render_row(&self, position: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let indexed = self.indexed(position)?;
        let (item, key) = (&indexed.summary, indexed.key);
        let account = &self.account.as_ref()?.id;
        let selected = position == self.selection.row;
        let icon = icons::icon(account, item, cx);
        let copied = self.copied.is(&item.id);
        // They fade in with the selection, rather than pop.
        let actions = (selected && !self.is_auto_type()).then(|| {
            motion::appear(
                ("panel-actions", key),
                div().flex().child(self.render_row_actions(item, cx)),
            )
        });
        let clicked = item.clone();
        let main = Part::main(item.kind);
        // A block the list's width, which the row fills.
        Some(
            div()
                .child(
                    list_row(
                        ("panel-item", key),
                        item.name.clone(),
                        item.subtitle.clone().map(Into::into),
                        selected,
                    )
                    .compact()
                    .icon(icon)
                    .highlight(Highlight::at(
                        self.highlight_at - position as f32,
                        COMPACT_ROW_HEIGHT,
                    ))
                    .accessibility_label(format!(
                        "{}, {}",
                        item.name,
                        if self.is_auto_type() {
                            "Review Auto-Type"
                        } else {
                            main.label()
                        }
                    ))
                    .copied(copied)
                    .trailing(div().flex().items_center().children(actions))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.copy(clicked.clone(), main, window, cx)
                    })),
                )
                .into_any_element(),
        )
    }

    /// Notes the button the pointer is on, or that it left it: the line
    /// under the list is drawn again only when that changes.
    fn point_at(
        &self,
        pointed: Pointed,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovered: &bool, _, cx| {
            let now = if *hovered {
                Some(pointed)
            } else if this.pointed == Some(pointed) {
                None
            } else {
                this.pointed
            };
            if now != this.pointed {
                this.pointed = now;
                cx.notify();
            }
        })
    }

    /// The line under the list, which says what Return does to the
    /// selected row, or what the button under the pointer does, with its
    /// key: the buttons are icons, and a tooltip waits a second.
    fn render_hint(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self
            .selection
            .target()
            .and_then(|row| self.item(row))
            .map(|item| item.kind);
        let hint = if self.is_auto_type() {
            selected.map(|_| ("Review Auto-Type", Some("enter")))
        } else {
            hint(self.pointed, selected)
        }
        .map(|(label, keys)| motion::replace(SharedString::from(label), key_hint(label, keys, cx)));
        div()
            .flex_none()
            .h(px(22.))
            .flex()
            .items_end()
            .justify_center()
            .children(hint)
            .into_any_element()
    }

    /// The selected row's buttons: one for each thing of the item there is
    /// to copy, then one that opens it in the vault. The list says whether
    /// a login has a username or a code; it doesn't say whether a password,
    /// a card's number or a note is empty, so those buttons always show and
    /// say so when it is. They leave the keyboard in the search field.
    fn render_row_actions(&self, item: &Arc<ItemSummary>, cx: &mut Context<Self>) -> AnyElement {
        let parts = Part::of(item);
        let id = item.id.clone();
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .children(parts.into_iter().map(|part| {
                let item = item.clone();
                button(("panel-copy", part as usize))
                    .icon(part.icon())
                    .style(ButtonStyle::Flat)
                    .size(px(26.))
                    .focusable(false)
                    .without_tooltip()
                    .accessibility_label(part.label())
                    .on_hover(self.point_at(Pointed::Row(RowAction::Copy(part)), cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.copy(item.clone(), part, window, cx);
                    }))
            }))
            .child(
                button("panel-open")
                    .icon(IconName::Window)
                    .style(ButtonStyle::Flat)
                    .size(px(26.))
                    .focusable(false)
                    .without_tooltip()
                    .accessibility_label("Open in Vault")
                    .on_hover(self.point_at(Pointed::Row(RowAction::Open), cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_item(id.clone(), cx);
                    })),
            )
            .into_any_element()
    }

    /// In place of the list, the master password of an item that asks for
    /// it before something of it is copied; Escape goes back to the list.
    fn render_asking(&self, asking: &Asking, cx: &mut Context<Self>) -> AnyElement {
        let dim = cx.theme().colors.text_secondary;
        let item = &asking.item;
        let icon = self.account.as_ref().map_or(TileIcon::Letter, |account| {
            icons::icon(&account.id, item, cx)
        });
        motion::appear(
            SharedString::from(format!("panel-asking-{}", item.id.0)),
            div()
                .key_context(REPROMPT)
                .on_action(cx.listener(Self::cancel_reprompt))
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .px(px(16.))
                .child(tile(&item.name).size(px(44.)).icon(
                    SharedString::from(format!("panel-asking-tile-{}", item.id.0)),
                    icon,
                ))
                .child(
                    div()
                        .mt(px(10.))
                        .max_w_full()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(item.name.clone()),
                )
                .child(
                    div()
                        .mt(px(2.))
                        .mb(px(14.))
                        .text_center()
                        .text_size(px(12.))
                        .text_color(dim)
                        .child(format!(
                            "Enter your master password to copy its {}.",
                            asking.part.noun()
                        )),
                )
                .child(div().w_full().child(asking.reprompt.clone()))
                .child(
                    button("panel-reprompt-cancel")
                        .label("Cancel")
                        .style(ButtonStyle::Flat)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_reprompt(&CancelReprompt, window, cx)
                        })),
                ),
        )
        .into_any_element()
    }

    /// The account is locked: unlock it with its PIN here, with Touch ID
    /// here, or in the main window with its master password.
    fn render_locked(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let account = self.account.clone();
        let touch_id = account
            .as_ref()
            .is_some_and(|account| account.touch_id_ready);
        let with_pin = account.as_ref().is_some_and(|account| {
            account.state == LockState::Locked && crate::pin::covers(&account.id, cx)
        });
        let name = account
            .as_ref()
            .map(|account| accounts::display_name(account, cx));
        let unlock = button("panel-unlock")
            .label("Unlock…")
            .style(if touch_id || with_pin {
                ButtonStyle::Normal
            } else {
                ButtonStyle::Primary
            })
            .on_click(cx.listener(|this, _, _, cx| this.open_vault(cx)));
        let touch_id = touch_id.then(|| {
            button("panel-touch-id")
                .label("Unlock with Touch ID")
                .icon(IconName::TouchId)
                .style(ButtonStyle::Primary)
                .busy(self.unlocking)
                .on_click(cx.listener(|this, _, _, cx| this.unlock_with_touch_id(cx)))
        });
        // The PIN unlocks the account here, without the main window: its
        // field has the keyboard, and Return submits it.
        let field = with_pin.then(|| {
            let field = text_field("panel-pin", &self.pin, "PIN").trailing(
                button("panel-pin-unlock")
                    .icon(IconName::ArrowRight)
                    .style(ButtonStyle::Primary)
                    .size(px(28.))
                    .busy(self.pin_busy)
                    .accessibility_label("Unlock")
                    .on_click(cx.listener(|this, _, window, cx| this.submit_pin(window, cx))),
            );
            div()
                .debug_selector(|| "panel-pin-field".into())
                .w_full()
                .flex()
                .flex_col()
                .child(field)
                // The message has a line of its own, so that it moves
                // nothing when it appears.
                .child(
                    div()
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .children(self.pin_problem.clone().map(|problem| field_error(problem, cx))),
                )
        });
        message(
            IconName::Lock,
            "Your vault is locked",
            name.map(Into::into),
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .children(field)
                .children(touch_id)
                .child(unlock),
            cx,
        )
    }

    fn render_signed_out(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let name = self
            .account
            .as_ref()
            .map(|account| accounts::display_name(account, cx));
        message(
            IconName::Identity,
            "You aren’t signed in",
            name.map(Into::into),
            button("panel-sign-in")
                .label("Sign In…")
                .style(ButtonStyle::Primary)
                .on_click(cx.listener(|this, _, _, cx| this.open_vault(cx))),
            cx,
        )
    }

    /// Open Vault and Lock, buttons of a kind, each named in the line
    /// under the list when the pointer is on it.
    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let unlocked = self.loaded.is_some();
        div()
            .mt(px(12.))
            .flex()
            .gap(px(8.))
            .child(
                div().flex_1().child(
                    button("open-vault")
                        .label("Open Vault")
                        .icon(IconName::Window)
                        .wide()
                        .on_hover(self.point_at(Pointed::OpenVault, cx))
                        .on_click(cx.listener(|this, _, _, cx| this.open_vault(cx))),
                ),
            )
            .child(
                button("panel-lock")
                    .label("Lock")
                    .icon(IconName::Lock)
                    .without_tooltip()
                    .disabled(!unlocked)
                    .on_hover(self.point_at(Pointed::Lock, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.lock(&Lock, window, cx))),
            )
            .into_any_element()
    }
}

/// The panel's one selection, which the arrow keys and the pointer move
/// alike, as in Spotlight: the row a pointer moves onto is selected, and
/// Return acts on the selected row. A pointer that only rests, as when the
/// panel opens under it or the list scrolls under it, selects nothing.
#[derive(Debug)]
struct Selection {
    row: usize,
    rows: usize,
    /// Where the pointer was last seen, in the window.
    pointer: Point<Pixels>,
}

impl Selection {
    /// `pointer` is where the pointer is as the panel opens.
    fn new(pointer: Point<Pixels>) -> Self {
        Self {
            row: 0,
            rows: 0,
            pointer,
        }
    }

    /// The list changed: its first row.
    fn reset(&mut self, rows: usize) {
        self.rows = rows;
        self.row = 0;
    }

    fn next(&mut self) -> bool {
        let moves = self.row + 1 < self.rows;
        self.row += usize::from(moves);
        moves
    }

    fn previous(&mut self) -> bool {
        let moves = self.row > 0;
        self.row -= usize::from(moves);
        moves
    }

    /// The pointer is `at` a place over `row`: if it moved there, the row
    /// is selected. Whether the selection changed.
    fn pointer_at(&mut self, row: usize, at: Point<Pixels>) -> bool {
        let moved = std::mem::replace(&mut self.pointer, at) != at;
        let changes = moved && row < self.rows && row != self.row;
        if changes {
            self.row = row;
        }
        changes
    }

    /// The row Return acts on.
    fn target(&self) -> Option<usize> {
        (self.row < self.rows).then_some(self.row)
    }
}

/// What the pointer is on that the line under the list names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pointed {
    /// A button of the selected row.
    Row(RowAction),
    OpenVault,
    Lock,
}

/// What the line under the list says: what the button under the pointer
/// does, or else what Return does to the selected item, with its key, if
/// it has one.
fn hint(
    pointed: Option<Pointed>,
    selected: Option<ItemKind>,
) -> Option<(&'static str, Option<&'static str>)> {
    let row = |action: RowAction, kind: ItemKind| match action {
        RowAction::Copy(part) => (part.label(), Some(part.keys(kind))),
        RowAction::Open => ("Open in Vault", Some(secondary!("o"))),
    };
    match (pointed, selected) {
        (Some(Pointed::OpenVault), _) => Some(("Open Vault", None)),
        (Some(Pointed::Lock), _) => Some(("Lock", Some(secondary!("l")))),
        (Some(Pointed::Row(action)), Some(kind)) => Some(row(action, kind)),
        (_, Some(kind)) => Some(row(RowAction::Copy(Part::main(kind)), kind)),
        (_, None) => None,
    }
}

/// An item asking for the master password before `part` of it is copied.
struct Asking {
    item: Arc<ItemSummary>,
    part: Part,
    reprompt: Entity<Reprompt>,
    _unlocked: Subscription,
}

/// What a button of the selected row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowAction {
    Copy(Part),
    Open,
}

/// Something of an item that the panel copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Username,
    Password,
    Code,
    Number,
    SecurityCode,
    Note,
    Name,
    PublicKey,
}

impl Part {
    /// What a click or Return copies of an item of `kind`.
    fn main(kind: ItemKind) -> Self {
        match kind {
            ItemKind::Login => Part::Password,
            ItemKind::Card => Part::Number,
            ItemKind::SecureNote => Part::Note,
            ItemKind::Identity => Part::Name,
            ItemKind::SshKey => Part::PublicKey,
        }
    }

    /// The things to copy of an item, leaving out those the list knows it
    /// hasn't got.
    fn of(item: &ItemSummary) -> Vec<Self> {
        let named = item.subtitle.is_some();
        match item.kind {
            ItemKind::Login => [
                (Part::Username, named),
                (Part::Password, true),
                (Part::Code, item.has_code),
            ]
            .into_iter()
            .filter_map(|(part, has)| has.then_some(part))
            .collect(),
            ItemKind::Card => vec![Part::Number, Part::SecurityCode],
            ItemKind::SecureNote => vec![Part::Note],
            ItemKind::Identity | ItemKind::SshKey if !named => vec![],
            ItemKind::Identity => vec![Part::Name],
            ItemKind::SshKey => vec![Part::PublicKey],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Part::Username => "Copy Username",
            Part::Password => "Copy Password",
            Part::Code => "Copy Verification Code",
            Part::Number => "Copy Number",
            Part::SecurityCode => "Copy Security Code",
            Part::Note => "Copy Note",
            Part::Name => "Copy Name",
            Part::PublicKey => "Copy Public Key",
        }
    }

    /// What it is, in a sentence.
    fn noun(self) -> &'static str {
        match self {
            Part::Username => "username",
            Part::Password => "password",
            Part::Code => "verification code",
            Part::Number => "number",
            Part::SecurityCode => "security code",
            Part::Note => "note",
            Part::Name => "name",
            Part::PublicKey => "public key",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Part::Username | Part::Name => IconName::Identity,
            Part::Password | Part::PublicKey => IconName::Key,
            Part::Code => IconName::Clock,
            Part::Number => IconName::Card,
            Part::SecurityCode => IconName::Shield,
            Part::Note => IconName::Note,
        }
    }

    /// The keys that copy it from the search field.
    fn keys(self, kind: ItemKind) -> &'static str {
        match self {
            _ if self == Part::main(kind) => "enter",
            Part::Username => secondary!("shift-c"),
            _ => secondary!("alt-c"),
        }
    }

    /// Whether it is a secret, which the clipboard forgets after a while.
    fn secret(self) -> bool {
        !matches!(self, Part::Username | Part::Name | Part::PublicKey)
    }

    /// The value in an item; empty when the item has none.
    fn value(self, item: &Item) -> Secret {
        let text = |text: &str| Secret::new(text.to_string());
        match (self, &item.data.content) {
            (Part::Username, ItemContent::Login(login)) => text(&login.username),
            (Part::Password, ItemContent::Login(login)) => login.password.clone(),
            (Part::Number, ItemContent::Card(card)) => card.number.clone(),
            (Part::SecurityCode, ItemContent::Card(card)) => card.code.clone(),
            (Part::Name, ItemContent::Identity(identity)) => text(&identity.full_name()),
            (Part::PublicKey, ItemContent::SshKey(key)) => text(&key.public_key),
            (Part::Note, _) => item.data.notes.clone(),
            _ => Secret::default(),
        }
    }

    /// What to say when the item has none.
    fn missing(self) -> &'static str {
        match self {
            Part::Username => "This login has no username.",
            Part::Password => "This login has no password.",
            Part::Code => "This login has no verification code.",
            Part::Number => "This card has no number.",
            Part::SecurityCode => "This card has no security code.",
            Part::Note => "This note is empty.",
            Part::Name => "This identity has no name.",
            Part::PublicKey => "This SSH key has no public key.",
        }
    }
}

/// Rows standing in for the panel's list while it loads, once the wait
/// shows; `id` names what loads.
fn loading(id: &'static str) -> AnyElement {
    motion::appear_late(
        id,
        div()
            .flex_1()
            .min_h_0()
            .child(loading_rows((id, 0usize), 6).compact()),
    )
    .into_any_element()
}

/// A state in place of the items, such as a locked vault: an icon, what is
/// the matter, whose account, and what to do.
fn message(
    name: IconName,
    title: &'static str,
    detail: Option<SharedString>,
    actions: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let dim = theme.colors.text_secondary;
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px(16.))
        .child(icon(name).size(px(28.)).text_color(dim))
        .child(
            div()
                .mt(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(detail.map(|detail| {
            div()
                .mt(px(2.))
                .max_w_full()
                .truncate()
                .text_size(px(12.))
                .text_color(dim)
                .child(detail)
        }))
        .child(div().mt(px(14.)).child(actions))
        .into_any_element()
}

impl Focusable for QuickPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for QuickPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(windows)]
        if self.is_auto_type() {
            return chrome::window_frame(self.render_auto_type(window, cx), window, cx);
        }
        let tab = match self.tab {
            Tab::Passwords => self.render_passwords(window, cx),
            // Room at the sides for the buttons' shadows, which the
            // scrolling would clip.
            Tab::Generator => scroll_area("panel-generator")
                .flex_1()
                .min_h_0()
                .mx(px(-8.))
                .px(px(8.))
                .children(self.generator.clone())
                .into_any_element(),
        };
        let this = cx.entity().downgrade();
        let tabs = segmented_control(
            "panel-tab",
            ["Passwords", "Generator"],
            match self.tab {
                Tab::Passwords => 0,
                Tab::Generator => 1,
            },
        )
        .on_select(move |index, window, cx| {
            let tab = if index == 0 {
                Tab::Passwords
            } else {
                Tab::Generator
            };
            this.update(cx, |this, cx| this.show_tab(tab, window, cx))
                .ok();
        });
        // Locked or signed out, the Passwords tab's own button opens the
        // vault: the footer would say it twice.
        let footer =
            (self.tab == Tab::Generator || self.loaded.is_some()).then(|| self.render_footer(cx));
        let toast = self.toast.render(window, cx);
        let content = div()
            .id("quick-panel")
            .key_context(CONTEXT)
            // While the search field is there it holds the keyboard; a
            // click on an empty part of the panel mustn't take it.
            .when(self.loaded.is_none() || self.tab == Tab::Generator, |d| {
                d.track_focus(&self.focus)
            })
            .on_action(cx.listener(Self::close_action))
            .on_action(cx.listener(Self::lock))
            .on_action(cx.listener(Self::show_account_action))
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .p(px(12.))
            .rounded(chrome::corner_radius(window, cx))
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .mt(px(10.))
                    .flex()
                    .flex_col()
                    // From the side of its tab.
                    .child(motion::enter(
                        ("panel-tab-content", self.tab as usize),
                        div().flex_1().min_h_0().flex().flex_col().child(tab),
                        point(
                            match self.tab {
                                Tab::Passwords => px(-12.),
                                Tab::Generator => px(12.),
                            },
                            px(0.),
                        ),
                    )),
            )
            .children(footer)
            .children(toast);
        // On macOS the system's popover material, as under the menu bar's
        // own panels; elsewhere the colour of popovers.
        let content = match backdrop("panel-material", Material::Popover, window, cx) {
            Some(material) => content.child(material),
            None => content.bg(cx.theme().colors.frost),
        };
        chrome::window_frame(content, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_smaller_than_the_panel_keeps_its_top_left() {
        let small = Bounds::new(point(px(0.), px(0.)), gpui::size(px(300.), px(300.)));
        assert_eq!(
            keep_on(point(px(100.), px(100.)), small, px(8.)),
            point(px(8.), px(8.))
        );
    }

    #[test]
    fn rows_offer_what_their_items_have() {
        let item = |kind, subtitle: Option<&str>, has_code| ItemSummary {
            id: ItemId("a".into()),
            kind,
            name: "A".into(),
            subtitle: subtitle.map(Into::into),
            websites: vec![],
            folder: None,
            organization: None,
            favorite: false,
            has_code,
            reprompt: false,
            editable: true,
            modified: None,
            passkeys: vec![],
        };
        let login = item(ItemKind::Login, Some("alex"), true);
        assert_eq!(
            Part::of(&login),
            [Part::Username, Part::Password, Part::Code]
        );
        assert_eq!(
            Part::of(&item(ItemKind::Login, None, false)),
            [Part::Password]
        );
        assert_eq!(
            Part::of(&item(ItemKind::Card, Some("Visa"), false)),
            [Part::Number, Part::SecurityCode]
        );
        assert_eq!(Part::of(&item(ItemKind::Identity, None, false)), []);
        // Return copies the main thing; the others have keys of their own.
        assert_eq!(Part::Password.keys(ItemKind::Login), "enter");
        assert_eq!(Part::Number.keys(ItemKind::Card), "enter");
        assert_ne!(Part::SecurityCode.keys(ItemKind::Card), "enter");
    }

    #[test]
    fn the_pointer_and_the_keys_move_one_selection() {
        let resting = point(px(100.), px(80.));
        let mut selection = Selection::new(resting);
        selection.reset(5);
        assert_eq!(selection.target(), Some(0));
        // The panel opened under the pointer, or the list scrolled under
        // it: a row it rests on isn't selected.
        assert!(!selection.pointer_at(2, resting));
        assert_eq!(selection.target(), Some(0));
        // It moves onto a row: that row.
        assert!(selection.pointer_at(2, point(px(100.), px(84.))));
        assert_eq!(selection.target(), Some(2));
        // The keys move on from there, and stop at the ends.
        assert!(selection.next() && selection.next());
        assert!(!selection.next());
        assert_eq!(selection.target(), Some(4));
        // The list scrolls under the resting pointer: still the keys' row.
        assert!(!selection.pointer_at(1, point(px(100.), px(84.))));
        assert_eq!(selection.target(), Some(4));
        assert!(selection.previous());
        assert_eq!(selection.target(), Some(3));
        // A new search starts at its first row; an empty one has none.
        selection.reset(0);
        assert_eq!(selection.target(), None);
        assert!(!selection.previous());
    }

    #[test]
    fn the_line_under_the_list_says_what_return_does() {
        // What Return copies of the selected item, with ↵.
        assert_eq!(
            hint(None, Some(ItemKind::Login)),
            Some(("Copy Password", Some("enter")))
        );
        // The pointer on a button of the row: that button, with its keys.
        assert_eq!(
            hint(
                Some(Pointed::Row(RowAction::Copy(Part::Username))),
                Some(ItemKind::Login)
            ),
            Some(("Copy Username", Some(secondary!("shift-c"))))
        );
        assert_eq!(
            hint(
                Some(Pointed::Row(RowAction::Copy(Part::Password))),
                Some(ItemKind::Login)
            ),
            Some(("Copy Password", Some("enter")))
        );
        // On a footer button, that button, though nothing is selected.
        assert_eq!(
            hint(Some(Pointed::Lock), None),
            Some(("Lock", Some(secondary!("l"))))
        );
        assert_eq!(
            hint(Some(Pointed::OpenVault), None),
            Some(("Open Vault", None))
        );
        assert_eq!(hint(None, None), None);
    }

    /// The menu bar item, 24 points high at the top of `screen`, `x`
    /// points from its left edge, as AppKit counts.
    fn item_on(screen: Bounds<Pixels>, x: f32) -> Bounds<Pixels> {
        Bounds::new(
            point(
                screen.origin.x + px(x),
                screen.origin.y + screen.size.height - px(24.),
            ),
            size(px(30.), px(24.)),
        )
    }

    #[test]
    fn the_panel_hangs_under_the_item_on_its_display() {
        let margin = px(8.);
        let under = point(px(1000.) + px(15.) - SIZE.width / 2., px(24. + 5.));
        // The built-in display alone, its bottom-left corner at AppKit's origin.
        let primary = Bounds::new(point(px(0.), px(0.)), size(px(1512.), px(982.)));
        let item = item_on(primary, 1000.);
        assert_eq!(under_item(item, primary, margin), under);
        // Each other display, wherever it is arranged and whatever its
        // size, gives the same corner, counted from its own top-left.
        let displays = [
            // right of the built-in one, taller
            Bounds::new(point(px(1512.), px(-200.)), size(px(2560.), px(1440.))),
            // left of it: negative x
            Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1080.))),
            // above it, which is negative y for GPUI: positive for AppKit
            Bounds::new(point(px(-300.), px(982.)), size(px(1920.), px(1080.))),
            // below it, negative for AppKit
            Bounds::new(point(px(100.), px(-1080.)), size(px(1920.), px(1080.))),
        ];
        for screen in displays {
            assert_eq!(under_item(item_on(screen, 1000.), screen, margin), under);
        }
    }

    #[test]
    fn the_panel_under_an_item_near_an_edge_stays_on_the_display() {
        let margin = px(8.);
        let screen = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1080.)));
        let right = under_item(item_on(screen, 1900.), screen, margin);
        assert_eq!(right.x, px(1920.) - SIZE.width - margin);
        assert_eq!(right.y, px(29.));
        let left = under_item(item_on(screen, 0.), screen, margin);
        assert_eq!(left.x, margin);
    }

    #[test]
    fn the_panel_stays_on_its_display() {
        let display = Bounds::new(point(px(1920.), px(0.)), size(px(1280.), px(800.)));
        let margin = px(8.);
        // Inside, it stays.
        let at = point(px(2400.), px(100.));
        assert_eq!(keep_on(at, display, margin), at);
        // Past a corner, it comes back inside.
        let corner = keep_on(point(px(3190.), px(790.)), display, margin);
        assert_eq!(corner.x, px(3200.) - SIZE.width - margin);
        assert_eq!(corner.y, px(800.) - SIZE.height - margin);
        let start = keep_on(point(px(1900.), px(-20.)), display, margin);
        assert_eq!(start, point(px(1928.), px(8.)));
    }
}

/// The menu bar panel unlocks a locked account with its PIN in place,
/// without the main window: a wrong PIN empties the field and says so,
/// and the right one unlocks it.
#[cfg(all(test, feature = "headless-tests"))]
mod locked_pin_tests {
    use super::*;
    use rbw_desktop_core::{Backend as _, FakeBackend, PinStore};

    fn rand_suffix() -> String {
        format!(
            "{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
    }

    #[test]
    fn the_panel_unlocks_a_locked_account_with_its_pin() {
        let fake = std::sync::Arc::new(FakeBackend::new());
        let id = fake.accounts().unwrap()[0].id.clone();
        fake.unlock_now(&id);
        let dir =
            std::env::temp_dir().join(format!("rbw-desktop-panel-pin-{}", rand_suffix()));
        let mut cx = gpui::TestAppContext::single();
        cx.update(|cx| {
            rbw_desktop_ui::init(cx);
            crate::backend::init(fake.clone(), cx);
            crate::clipboard::init(cx);
            crate::icons::init(cx);
            crate::preferences::init(cx);
            crate::vault_cache::init(cx);
            crate::accounts::init(cx);
            crate::vault::init(cx);
            crate::panel::init(cx);
            crate::pin::use_store(PinStore::new(&dir), cx);
        });
        cx.run_until_parked();
        // The PIN joins the account while it is unlocked.
        let loaded = cx.update(|cx| {
            !matches!(
                Accounts::global(cx).read(cx).load(),
                crate::backend::Load::Loading
            )
        });
        assert!(loaded, "the account list must load first");
        let outcome = cx.update(|cx| crate::pin::set(Secret::new("123456"), cx));
        cx.run_until_parked();
        let _ = outcome;
        assert!(
            cx.update(|cx| crate::pin::covers(&id, cx)),
            "the PIN must cover the account"
        );
        // Locked, keeping its session, as locking with the PIN does.
        fake.lock_keeping_session(&id).unwrap();
        cx.update(|cx| crate::accounts::refresh(cx));
        cx.run_until_parked();

        let mut panel = None;
        let (_root, panel_cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| QuickPanel::new(window, cx));
            panel = Some(view.clone());
            gpui::base::Root::new(view, window, cx)
        });
        panel_cx.run_until_parked();
        // The locked account's PIN field has the keyboard.
        panel_cx.update(|window, cx| {
            use gpui::Focusable as _;
            let focused = panel
                .clone()
                .unwrap()
                .read(cx)
                .pin
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
            assert!(focused, "the PIN field must take the keyboard");
        });

        // A wrong PIN empties the field and says how many tries are left.
        panel_cx.simulate_keystrokes("9 9 9 9 9 9 enter");
        panel_cx.run_until_parked();
        let (value, problem) = panel_cx.update(|_, cx| {
            let panel = panel.clone().unwrap().read(cx);
            (
                panel.pin.read(cx).value().to_string(),
                panel.pin_problem.clone(),
            )
        });
        assert!(value.is_empty(), "a wrong PIN must empty the field");
        assert_eq!(
            problem.as_deref(),
            Some("Incorrect PIN. 4 tries left.".as_ref()),
        );
        assert_eq!(
            fake.accounts().unwrap().into_iter().find(|a| a.id == id).unwrap().state,
            LockState::Locked
        );

        // The right PIN unlocks it, in the panel, without the main window.
        panel_cx.simulate_keystrokes("1 2 3 4 5 6 enter");
        panel_cx.run_until_parked();
        assert_eq!(
            fake.accounts().unwrap().into_iter().find(|a| a.id == id).unwrap().state,
            LockState::Unlocked
        );
        let value = panel_cx.update(|_, cx| {
            panel.clone().unwrap().read(cx).pin.read(cx).value().to_string()
        });
        assert!(value.is_empty(), "the field empties after unlocking");
        let _ = std::fs::remove_dir_all(dir);
    }
}
