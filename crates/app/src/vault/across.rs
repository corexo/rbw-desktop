//! Search across unlocked accounts. Choosing a result opens its owning vault.
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, ScrollStrategy,
    Styled as _, Task, UniformListScrollHandle, Window, div, px, uniform_list,
};
use rbw_desktop_core::{Account, LockState};
use rbw_desktop_ui::{ActiveTheme as _, chrome, list_row, search_field};

use super::{VaultView, across_code::CodeAction, search_index};
use crate::accounts::{self, Accounts};
use crate::backend;

pub(super) struct Across {
    pub(super) action: CodeAction,
    index: Option<search_index::SearchIndex>,
    visible: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
    /// Dropping the old task cancels delivery when the account snapshot changes.
    _load: Task<()>,
}

impl VaultView {
    pub(super) fn load_across(&mut self, cx: &mut Context<Self>) {
        self.select(None, cx);
        let accounts = self.accounts.clone();
        let load = backend::request(
            cx,
            move |backend| Ok(search_index::load(backend, &accounts)),
            |this, result, cx| {
                if let Some(across) = &mut this.across {
                    if let Ok(index) = &result {
                        across.action.validate_prompt(index, cx);
                    }
                    across.index = result.ok();
                    this.filter_across(cx);
                }
            },
        );
        let action = self
            .across
            .as_mut()
            .map(|across| across.action.on_refresh(&self.accounts))
            .unwrap_or_default();
        self.across = Some(Across {
            action,
            index: None,
            visible: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            _load: load,
        });
        cx.notify();
    }

    pub(super) fn filter_across(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if let Some(across) = &mut self.across
            && let Some(index) = &across.index
        {
            across.selected = 0;
            across.scroll.scroll_to_item(0, ScrollStrategy::Top);
            across.visible = index
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| row.item.matches(&query).then_some(i))
                .collect();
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
        let across = self.across.as_ref()?;
        let index = across.index.as_ref()?;
        index.rows.get(*across.visible.get(across.selected)?)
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
