//! Search across unlocked accounts. Choosing a result opens its owning vault.
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, ScrollStrategy,
    Styled as _, Task, UniformListScrollHandle, Window, div, px, uniform_list,
};
use rbw_desktop_core::{Account, AccountId, ItemId, LockState};
use rbw_desktop_ui::{ActiveTheme as _, chrome, list_row, search_field};

use super::{VaultView, across_code::CodeAction, search_index};
use crate::accounts::{self, Accounts};
use crate::backend;

pub(super) struct Across {
    pub(super) action: CodeAction,
    index: Option<search_index::SearchIndex>,
    visible: Vec<usize>,
    selected: usize,
    /// The selection to restore after a refresh, including a refresh superseding another.
    restore: Option<(AccountId, ItemId)>,
    scroll: UniformListScrollHandle,
    /// Dropping the old task cancels delivery when the account snapshot changes.
    _load: Task<()>,
}

impl Across {
    fn loading(restore: Option<(AccountId, ItemId)>, load: Task<()>, action: CodeAction) -> Self {
        Self {
            action,
            index: None,
            visible: Vec::new(),
            selected: 0,
            restore,
            scroll: UniformListScrollHandle::new(),
            _load: load,
        }
    }

    fn selected_row(&self) -> Option<&search_index::SearchRow> {
        self.index
            .as_ref()?
            .rows
            .get(*self.visible.get(self.selected)?)
    }

    fn selection_to_restore(&self) -> Option<(AccountId, ItemId)> {
        self.selected_row()
            .map(|row| (row.account.clone(), row.item.summary.id.clone()))
            .or_else(|| self.restore.clone())
    }

    fn filter(&mut self, query: &str) {
        let Some(index) = &self.index else { return };
        self.visible = index
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.item.matches(query).then_some(i))
            .collect();
        self.selected = self
            .restore
            .take()
            .and_then(|(owner, id)| {
                self.visible.iter().position(|&i| {
                    let row = &index.rows[i];
                    row.account == owner && row.item.summary.id == id
                })
            })
            .unwrap_or(0);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }
}

impl VaultView {
    pub(super) fn load_across(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restore = self.across.as_ref().and_then(Across::selection_to_restore);
        // A pending local item action must not open an editor or reprompt here.
        self.menu_task = Task::ready(());
        self.select(None, cx);
        let accounts = self.accounts.clone();
        let load = backend::request_in(
            window,
            cx,
            move |backend| Ok(search_index::load(backend, &accounts)),
            |this, result, window, cx| {
                let query = this.query(cx);
                if let Some(across) = &mut this.across {
                    let closed_prompt = result
                        .as_ref()
                        .is_ok_and(|index| across.action.validate(index));
                    across.index = result.ok();
                    across.filter(&query);
                    if closed_prompt {
                        this.find(&super::Find, window, cx);
                    }
                    cx.notify();
                }
            },
        );
        let (action, closed_prompt) = self
            .across
            .as_mut()
            .map(|across| across.action.on_refresh(&self.accounts))
            .unwrap_or_default();
        self.across = Some(Across::loading(restore, load, action));
        if closed_prompt {
            self.find(&super::Find, window, cx);
        }
        cx.notify();
    }

    pub(super) fn filter_across(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if let Some(across) = &mut self.across {
            // A new query starts at its first match, even if a refresh is pending.
            across.restore = None;
            across.filter(&query);
        }
        cx.notify();
    }

    pub(crate) fn leave_across(&mut self, cx: &mut Context<Self>) {
        if self.across.take().is_some() {
            self.refilter(cx);
            cx.notify();
        }
    }

    pub(super) fn step_across(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.cancel_across_code();
        if let Some(across) = &mut self.across {
            across.selected = if forward {
                (across.selected + 1).min(across.visible.len().saturating_sub(1))
            } else {
                across.selected.saturating_sub(1)
            };
            across
                .scroll
                .scroll_to_item(across.selected, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    pub(super) fn selected_across_row(&self) -> Option<&search_index::SearchRow> {
        self.across.as_ref()?.selected_row()
    }

    pub(super) fn open_selected_across(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_across_row() {
            self.open_across(row, cx);
        }
    }

    fn open_across(&self, row: &search_index::SearchRow, cx: &mut Context<Self>) {
        if let Some(request) = row.open_request(Accounts::global(cx).read(cx).list()) {
            cx.emit(request);
        }
    }

    pub(super) fn render_across(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(prompt) = self.render_code_prompt(cx) {
            return prompt;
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
                let label = account_label(account, &self.accounts);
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
                            let name = account_label(account, &this.accounts);
                            let item = &row.item.summary;
                            let subtitle = item
                                .subtitle
                                .as_ref()
                                .map_or_else(|| name.clone(), |user| format!("{user} · {name}"));
                            let accessible = format!("{}, {subtitle}", item.name);
                            let target = row.clone();
                            let open = list_row(
                                ("all-accounts-result", pos),
                                item.name.clone(),
                                Some(subtitle.into()),
                                pos == across.selected,
                            )
                            .accessibility_label(accessible)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open_across(&target, cx)),
                            );
                            let code = item
                                .has_code
                                .then(|| super::across_code::copy_button(row, &name, pos, cx));
                            Some(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(div().min_w_0().flex_1().child(open))
                                    .children(code),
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
        div()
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
            .child(body)
            .into_any_element()
    }
}

pub(super) fn account_label(account: &Account, accounts: &[Account]) -> String {
    let name = accounts::name(account);
    let server = accounts::server_name(&account.server);
    let ambiguous = accounts.iter().any(|other| {
        other.id != account.id
            && accounts::name(other) == name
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
        let mut across = Across::loading(None, Task::ready(()), CodeAction::default());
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
        let mut before = Across::loading(None, Task::ready(()), CodeAction::default());
        before.index = Some(index());
        before.filter("shared");
        before.selected = 1;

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
            Some(Request::OpenItem(accounts[1].id.clone(), shared.id))
        );
    }
}
