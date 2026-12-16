//! Search across unlocked accounts, including the native autofill chooser.
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollStrategy, Styled as _, Task, UniformListScrollHandle, Window, div, px, uniform_list,
};
use rbw_desktop_core::{Account, AccountId, ItemId, LockState};
use rbw_desktop_ui::{
    ActiveTheme as _, ButtonStyle, IconName, button, chrome, list_row, search_field,
};

#[cfg(all(target_os = "macos", feature = "native-autofill"))]
use std::time::Instant;

use super::{VaultView, across_code::CodeAction, search_index};
use crate::accounts::{self, Accounts};
#[cfg(all(target_os = "macos", feature = "native-autofill"))]
use crate::autofill;
use crate::backend;

#[derive(Clone, Default)]
enum Selection {
    #[default]
    First,
    Item(AccountId, ItemId),
    Cleared,
}

pub(super) struct Across {
    pub(super) action: CodeAction,
    index: Option<search_index::SearchIndex>,
    visible: Vec<usize>,
    selected: Option<usize>,
    /// The selection to restore after a refresh, including a refresh superseding another.
    restore: Selection,
    scroll: UniformListScrollHandle,
    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    autofill: Option<Instant>,
    /// Dropping the old task cancels delivery when the account snapshot changes.
    _load: Task<()>,
}

impl Across {
    fn loading(restore: Selection, load: Task<()>, action: CodeAction) -> Self {
        Self {
            action,
            index: None,
            visible: Vec::new(),
            selected: None,
            restore,
            scroll: UniformListScrollHandle::new(),
            #[cfg(all(target_os = "macos", feature = "native-autofill"))]
            autofill: None,
            _load: load,
        }
    }

    fn selected_row(&self) -> Option<&search_index::SearchRow> {
        self.index
            .as_ref()?
            .rows
            .get(*self.visible.get(self.selected?)?)
    }

    fn selection_to_restore(&self) -> Selection {
        self.selected_row()
            .map(|row| Selection::Item(row.account.clone(), row.item.summary.id.clone()))
            .unwrap_or_else(|| self.restore.clone())
    }

    pub(super) fn accounts_changed(&mut self, before: &[Account], now: &[Account]) {
        if let Selection::Item(owner, _) = self.selection_to_restore()
            && !before
                .iter()
                .find(|account| account.id == owner)
                .is_some_and(|old| {
                    now.iter()
                        .any(|current| crate::accounts::same_unlocked_profile(old, current))
                })
        {
            // Profile names and item IDs can both recur after an account is replaced.
            self.selected = None;
            self.restore = Selection::Cleared;
        }
    }

    fn filter(&mut self, query: &str) {
        let Some(index) = &self.index else { return };
        self.visible = index
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                #[cfg(all(target_os = "macos", feature = "native-autofill"))]
                if self.autofill.is_some()
                    && (row.item.summary.kind != rbw_desktop_core::ItemKind::Login
                        || row.item.summary.reprompt)
                {
                    return None;
                }
                row.item.matches(query).then_some(i)
            })
            .collect();
        self.selected = match &self.restore {
            Selection::Item(owner, id) => self.visible.iter().position(|&i| {
                let row = &index.rows[i];
                &row.account == owner && &row.item.summary.id == id
            }),
            Selection::First => (!self.visible.is_empty()).then_some(0),
            Selection::Cleared => None,
        };
        if let Some(selected) = self.selected {
            self.scroll
                .scroll_to_item(selected, ScrollStrategy::Nearest);
        } else if matches!(self.restore, Selection::Item(..)) {
            self.restore = Selection::Cleared;
        }
    }
}

pub(super) const PROTECTED_OPEN_NOTICE: &str = "Confirmation required. Switch to this account using the account menu, then select the entry in its vault.";

impl VaultView {
    #[cfg(all(test, feature = "headless-tests"))]
    pub(crate) fn select_test_result(
        &mut self,
        owner: &AccountId,
        item: &ItemId,
        cx: &mut Context<Self>,
    ) {
        let across = self.across.as_mut().unwrap();
        let index = across.index.as_ref().unwrap();
        across.selected = Some(
            across
                .visible
                .iter()
                .position(|&i| {
                    let row = &index.rows[i];
                    row.account == *owner && row.item.summary.id == *item
                })
                .unwrap(),
        );
        cx.notify();
    }

    pub(crate) fn show_across(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        self.dismiss_autofill(cx);
        self.cancel_across_code();
        self.load_across(cx);
        self.find(&super::Find, window, cx);
    }

    pub(crate) fn load_across(&mut self, cx: &mut Context<Self>) {
        let restore = self
            .across
            .as_ref()
            .map(Across::selection_to_restore)
            .unwrap_or_default();
        // A pending local item action must not open an editor or reprompt here.
        self.menu_task = Task::ready(());
        self.select(None, cx);
        let accounts = self.accounts.clone();
        let load = backend::request(
            cx,
            move |backend| Ok(search_index::load(backend, &accounts)),
            |this, result, cx| {
                let query = this.query(cx);
                if let Some(across) = &mut this.across {
                    if let Ok(index) = &result {
                        across.action.validate(index);
                    }
                    across.index = result.ok();
                    across.filter(&query);
                    cx.notify();
                }
            },
        );
        let action = self
            .across
            .as_mut()
            .map(|across| across.action.on_refresh(&self.accounts))
            .unwrap_or_default();
        let next = Across::loading(restore, load, action);
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        let next = Across {
            autofill: self.across.as_ref().and_then(|across| across.autofill),
            ..next
        };
        self.across = Some(next);
        cx.notify();
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(crate) fn show_autofill(
        &mut self,
        expires: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_across_code();
        self.load_across(cx);
        if let Some(across) = &mut self.across {
            across.autofill = Some(expires);
            across.restore = Selection::First;
        }
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
            search.focus(window, cx);
        });
    }

    pub(super) fn filter_across(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if let Some(across) = &mut self.across {
            // A new query starts at its first match, even if a refresh is pending.
            across.restore = Selection::First;
            across.filter(&query);
        }
        cx.notify();
    }

    pub(crate) fn leave_across(&mut self, cx: &mut Context<Self>) {
        if self.discard_across(cx) {
            self.refilter(cx);
            cx.notify();
        }
    }

    pub(super) fn discard_across(&mut self, _cx: &mut gpui::App) -> bool {
        let Some(across) = self.across.take() else {
            return false;
        };
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        if let Some(expires) = across.autofill {
            autofill::cancel(expires, _cx);
        }
        drop(across);
        true
    }

    pub(super) fn autofill_active(&self) -> bool {
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        {
            self.across
                .as_ref()
                .is_some_and(|across| across.autofill.is_some())
        }
        #[cfg(not(all(target_os = "macos", feature = "native-autofill")))]
        false
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(crate) fn dismiss_autofill(&mut self, cx: &mut Context<Self>) {
        if let Some(expires) = self.across.as_ref().and_then(|across| across.autofill) {
            autofill::cancel(expires, cx);
            self.clear_autofill(expires, cx);
        }
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    fn clear_autofill(&mut self, expires: Instant, cx: &mut Context<Self>) -> bool {
        if let Some(across) = &mut self.across
            && across.autofill == Some(expires)
        {
            across.autofill = None;
            self.filter_across(cx);
            true
        } else {
            false
        }
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(crate) fn finish_autofill(
        &mut self,
        expires: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.clear_autofill(expires, cx) {
            self.find(&super::Find, window, cx);
        }
    }

    pub(super) fn step_across(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(across) = &mut self.across
            && let Some(last) = across.visible.len().checked_sub(1)
        {
            let selected = match (across.selected, forward) {
                (Some(i), true) => (i + 1).min(last),
                (Some(i), false) => i.saturating_sub(1),
                (None, true) => 0,
                (None, false) => last,
            };
            if across.selected == Some(selected) {
                return;
            }
            across.action = CodeAction::default();
            across.selected = Some(selected);
            across
                .scroll
                .scroll_to_item(selected, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    pub(super) fn selected_across_row(&self) -> Option<&search_index::SearchRow> {
        self.across.as_ref()?.selected_row()
    }

    pub(crate) fn open_selected_across(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_across_row().cloned() {
            self.open_across(&row, window, cx);
        }
    }

    fn open_across(
        &mut self,
        row: &search_index::SearchRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        if let Some(expires) = self.across.as_ref().and_then(|across| across.autofill) {
            if row
                .open_request(Accounts::global(cx).read(cx).list())
                .is_some()
                && let Some(owner) = self
                    .accounts
                    .iter()
                    .find(|account| account.id == row.account)
                && crate::accounts::is_unlocked_profile(owner, cx)
                && row.item.summary.kind == rbw_desktop_core::ItemKind::Login
                && !row.item.summary.reprompt
            {
                autofill::choose(
                    expires,
                    autofill::Selection {
                        account: owner.clone(),
                        item: row.item.summary.id.clone(),
                        name: row.item.summary.name.to_string(),
                        owner: account_label(owner, &self.accounts, cx),
                    },
                    self.list_focus.clone(),
                    window,
                    cx,
                );
            }
            return;
        }
        let Some(owner) = self
            .accounts
            .iter()
            .find(|owner| owner.id == row.account)
            .cloned()
        else {
            return;
        };
        let row = row.clone();
        let expected = owner.clone();
        let requested_item = row.item.summary.id.clone();
        self.menu_task = backend::request_in(
            window,
            cx,
            move |backend| {
                crate::accounts::read_from_unlocked_profile(backend, &expected, |id| {
                    backend
                        .items(id)?
                        .into_iter()
                        .find(|item| item.id == requested_item)
                        .map(|item| item.reprompt)
                        .ok_or(rbw_desktop_core::Error::NotFound)
                })
            },
            move |this, result, window, cx| {
                if this.across.is_none()
                    || this.autofill_active()
                    || !crate::accounts::is_unlocked_profile(&owner, cx)
                {
                    return;
                }
                match result {
                    Ok(false) => {
                        if let Some(request) =
                            row.open_request(Accounts::global(cx).read(cx).list())
                        {
                            cx.emit(request);
                        }
                    }
                    Ok(true) => crate::alerts::toast(PROTECTED_OPEN_NOTICE, window, cx),
                    Err(error) => {
                        crate::accounts::refresh(cx);
                        this.show_error(&error, cx);
                    }
                }
            },
        );
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    fn render_prepared_autofill(
        &self,
        entry: String,
        target: String,
        checking: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (height, fill) = (theme.metrics.toolbar_height, theme.colors.list);
        let title = if checking {
            "Checking Target"
        } else {
            "Target Check Ready"
        };
        let instruction = if checking {
            "The preview checks the same window and field again."
        } else {
            "Return to the same password field and press ⌘⇧⌥F again. The preview does not read or fill the password."
        };
        let toolbar = chrome::drag_region(
            "prepared-autofill-toolbar",
            div()
                .h(height)
                .flex()
                .items_center()
                .px(px(12.))
                .child(div().flex_1().child(title))
                .children(chrome::window_buttons(chrome::Side::End, window, cx)),
            window,
            cx,
        );
        div()
            .key_context("AccountSearch")
            .track_focus(&self.list_focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(fill)
            .child(toolbar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(12.))
                    .child(entry)
                    .child(target)
                    .child(instruction)
                    .child(
                        button("cancel-prepared-autofill")
                            .label("Cancel Target Check")
                            .style(ButtonStyle::Normal)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_autofill(cx);
                                this.find(&super::Find, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_across(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        if let Some(expires) = self.across.as_ref().and_then(|across| across.autofill)
            && let Some((entry, checking)) = autofill::confirmed_label(expires, cx)
            && let Some(target) = autofill::target_name(expires, cx)
        {
            return self.render_prepared_autofill(entry, target, checking, window, cx);
        }
        let theme = cx.theme();
        let (height, fill, secondary) = (
            theme.metrics.toolbar_height,
            theme.colors.list,
            theme.colors.text_secondary,
        );
        let toolbar = chrome::drag_region(
            "all-accounts-toolbar",
            div()
                .h(height)
                .flex_none()
                .flex()
                .items_center()
                .px(px(12.))
                .gap(px(8.))
                .child(div().flex_1().min_w_0().child(search_field(&self.search)))
                .children(chrome::window_buttons(chrome::Side::End, window, cx)),
            window,
            cx,
        );
        let across = self.across.as_ref().expect("rendering all accounts");
        let account_status = self
            .accounts
            .iter()
            .map(|account| {
                let label = account_label(account, &self.accounts, cx);
                match account.state {
                    LockState::Locked => format!("{label} (locked)"),
                    LockState::SignedOut => format!("{label} (signed out)"),
                    LockState::Unlocked
                        if across
                            .index
                            .as_ref()
                            .is_some_and(|index| index.failed.contains(&account.id)) =>
                    {
                        format!("{label} (unavailable)")
                    }
                    LockState::Unlocked => label,
                }
            })
            .collect::<Vec<_>>()
            .join("  ·  ");
        let body = if across.index.is_none() {
            div()
                .p(px(12.))
                .child("Loading accounts…")
                .into_any_element()
        } else if across.visible.is_empty() {
            div().p(px(12.)).child("No Results").into_any_element()
        } else {
            uniform_list(
                "all-accounts-results",
                across.visible.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let Some(across) = &this.across else {
                        return Vec::new();
                    };
                    let Some(index) = &across.index else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|pos| {
                            let row = index.rows.get(*across.visible.get(pos)?)?;
                            let account = this
                                .accounts
                                .iter()
                                .find(|a| a.id == row.account && a.state == LockState::Unlocked)?;
                            let name = account_label(account, &this.accounts, cx);
                            let item = &row.item.summary;
                            let subtitle = item
                                .subtitle
                                .as_ref()
                                .map_or_else(|| name.clone(), |user| format!("{name} · {user}"));
                            let accessible = format!("{}, {subtitle}", item.name);
                            let target = row.clone();
                            let open = list_row(
                                ("all-accounts-result", pos),
                                item.name.clone(),
                                Some(subtitle.into()),
                                Some(pos) == across.selected,
                            )
                            .accessibility_label(accessible)
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.open_across(&target, window, cx),
                            ));
                            let code = (item.has_code && !this.autofill_active()).then(|| {
                                super::across_code::copy_button(row, account, &name, pos, cx)
                            });
                            let transfer = (!this.autofill_active()
                                && backend::supports_account_copy(cx)
                                && item.editable
                                && item.organization.is_none()
                                && !item.reprompt)
                                .then(|| {
                                    let owner = account.clone();
                                    let source = super::transfer::Source::Item(
                                        item.id.clone(),
                                        item.name.clone(),
                                    );
                                    button(("copy-between-accounts", pos))
                                        .icon(IconName::Copy)
                                        .style(ButtonStyle::Flat)
                                        .accessibility_label(format!(
                                            "Copy or move {} from {} to another account",
                                            item.name, name
                                        ))
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.choose_transfer_destination(
                                                owner.clone(),
                                                source.clone(),
                                                window,
                                                cx,
                                            )
                                        }))
                                });
                            Some(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(div().min_w_0().flex_1().child(open))
                                    .children(code)
                                    .children(transfer),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&across.scroll)
            .flex_1()
            .min_h_0()
            .into_any_element()
        };
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        let destination = across.autofill.and_then(|expires| {
            let target = autofill::target_name(expires, cx)?;
            Some(
                div()
                    .px(px(12.))
                    .py(px(6.))
                    .child(format!("Preview Autofill in {target}")),
            )
        });
        let result = div()
            .key_context("AccountSearch")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(fill)
            .flex()
            .flex_col()
            .child(toolbar)
            .child(
                div()
                    .px(px(12.))
                    .py(px(6.))
                    .text_color(secondary)
                    .child(account_status),
            )
            .child(body);
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        let result = result.children(destination);
        result.into_any_element()
    }
}

pub(super) fn account_label(account: &Account, accounts: &[Account], cx: &App) -> String {
    let name = accounts::display_name(account, cx);
    let server = accounts::server_name(&account.server);
    let ambiguous = accounts.iter().any(|other| {
        other.id != account.id
            && accounts::display_name(other, cx) == name
            && accounts::server_name(&other.server) == server
    });
    if ambiguous {
        format!("{name} · {server} · {}", account.id)
    } else {
        format!("{name} · {server}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Request;
    use rbw_desktop_core::{Backend, FakeBackend, ItemKind};

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    #[test]
    fn leaving_the_autofill_chooser_restores_every_search_item_kind() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let mut across = Across::loading(Selection::First, Task::ready(()), CodeAction::default());
        across.index = Some(search_index::load(&backend, &backend.accounts().unwrap()));
        across.autofill = Some(Instant::now());
        across.filter("");
        let count = across.visible.len();
        let index = across.index.as_ref().unwrap();
        assert!(count > 0);
        assert!(across.visible.iter().all(|&row| {
            let item = &index.rows[row].item.summary;
            item.kind == ItemKind::Login && !item.reprompt
        }));

        across.autofill = None;
        across.filter("");
        assert!(across.visible.len() > count);
    }

    #[test]
    fn clearing_the_combined_query_restores_hidden_matches() {
        let backend = FakeBackend::new();
        let accounts = backend.accounts().unwrap();
        for account in &accounts {
            backend.unlock_now(&account.id);
        }
        let accounts = backend.accounts().unwrap();
        let index = search_index::load(&backend, &accounts);
        let full_count = index.rows.len();
        let mut across = Across::loading(Selection::First, Task::ready(()), CodeAction::default());
        across.index = Some(index);
        across.filter("grafana");
        assert_eq!(across.visible.len(), 1);
        across.filter("");
        assert_eq!(across.visible.len(), full_count);
        assert!(full_count > 1);
    }

    #[test]
    fn reloading_keeps_the_owner_of_a_selected_duplicate() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let accounts = backend.accounts().unwrap();
        let shared = super::super::tests::item("Shared", ItemKind::Login);
        let row = |account: &Account| search_index::SearchRow {
            account: account.id.clone(),
            item: super::super::Indexed::new(shared.clone()),
        };
        let index = || search_index::SearchIndex {
            rows: accounts.iter().map(row).collect(),
            failed: vec![],
        };
        let mut before = Across::loading(Selection::First, Task::ready(()), CodeAction::default());
        before.index = Some(index());
        before.filter("shared");
        before.selected = Some(1);

        // A second reload can replace one that has not finished yet.
        let pending = Across::loading(
            before.selection_to_restore(),
            Task::ready(()),
            CodeAction::default(),
        );
        let mut after = Across::loading(
            pending.selection_to_restore(),
            Task::ready(()),
            CodeAction::default(),
        );
        after.index = Some(index());
        after.filter("shared");
        assert_eq!(
            after.selected_row().unwrap().open_request(&accounts),
            Some(Request::OpenItem(accounts[1].id.clone(), shared.id.clone()))
        );

        // The selected owner locks. A surviving duplicate cannot take its place,
        // even after another account update or when only unrelated items remain.
        for remaining_name in ["Shared", "Different"] {
            let mut next = Across::loading(
                after.selection_to_restore(),
                Task::ready(()),
                CodeAction::default(),
            );
            let remaining = super::super::tests::item(remaining_name, ItemKind::Login);
            next.index = Some(search_index::SearchIndex {
                rows: vec![search_index::SearchRow {
                    account: accounts[0].id.clone(),
                    item: super::super::Indexed::new(remaining),
                }],
                failed: vec![],
            });
            next.filter("");
            assert!(next.selected_row().is_none());
            after = next;
        }
        let mut unlocked = Across::loading(
            after.selection_to_restore(),
            Task::ready(()),
            CodeAction::default(),
        );
        unlocked.index = Some(index());
        unlocked.filter("");
        assert!(unlocked.selected_row().is_none());
    }
}
