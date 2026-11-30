//! Search across unlocked accounts. Choosing a result opens its owning vault.
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, ScrollStrategy,
    Styled as _, Task, UniformListScrollHandle, Window, div, px, uniform_list,
};
use rbw_desktop_core::{Account, AccountId, ItemId, LockState};
use rbw_desktop_ui::{ActiveTheme as _, chrome, list_row, search_field};

#[cfg(all(target_os = "macos", feature = "native-autofill"))]
use std::time::Instant;

use super::{VaultView, search_index};
use crate::accounts::{self, Accounts, Request};
#[cfg(all(target_os = "macos", feature = "native-autofill"))]
use crate::autofill;
use crate::backend;

pub(super) struct Across {
    index: Option<search_index::SearchIndex>,
    visible: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    autofill: Option<Instant>,
    /// Dropping the old task cancels delivery when the account snapshot changes.
    _load: Task<()>,
}

impl VaultView {
    pub(super) fn load_across(&mut self, cx: &mut Context<Self>) {
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        let autofill = self.across.as_ref().and_then(|across| across.autofill);
        self.select(None, cx);
        let accounts = self.accounts.clone();
        let load = backend::request(
            cx,
            move |backend| Ok(search_index::load(backend, &accounts)),
            |this, result, cx| {
                if let Some(across) = &mut this.across {
                    across.index = result.ok();
                    this.filter_across(cx);
                }
            },
        );
        self.across = Some(Across {
            index: None,
            visible: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            #[cfg(all(target_os = "macos", feature = "native-autofill"))]
            autofill,
            _load: load,
        });
        cx.notify();
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(crate) fn show_autofill(
        &mut self,
        expires: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_across(cx);
        if let Some(across) = &mut self.across {
            across.autofill = Some(expires);
        }
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
            search.focus(window, cx);
        });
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
                .filter_map(|(i, row)| {
                    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
                    if across.autofill.is_some()
                        && row.item.summary.kind != rbw_desktop_core::ItemKind::Login
                    {
                        return None;
                    }
                    row.item.matches(&query).then_some(i)
                })
                .collect();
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

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(super) fn autofill_active(&self) -> bool {
        self.across
            .as_ref()
            .is_some_and(|across| across.autofill.is_some())
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(crate) fn dismiss_autofill(&mut self, cx: &mut Context<Self>) {
        if let Some(expires) = self.across.as_ref().and_then(|across| across.autofill) {
            autofill::cancel(expires, cx);
            self.clear_autofill(expires, cx);
        }
    }

    #[cfg(all(target_os = "macos", feature = "native-autofill"))]
    pub(crate) fn clear_autofill(&mut self, expires: Instant, cx: &mut Context<Self>) {
        if let Some(across) = &mut self.across
            && across.autofill == Some(expires)
        {
            across.autofill = None;
            self.filter_across(cx);
        }
    }

    pub(super) fn step_across(&mut self, forward: bool, cx: &mut Context<Self>) {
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

    pub(super) fn open_selected_across(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(across) = &self.across
            && let Some(index) = &across.index
            && let Some(&position) = across.visible.get(across.selected)
        {
            let row = &index.rows[position];
            self.open_across(&row.account, &row.item.summary.id, window, cx);
        }
    }

    fn open_across(
        &self,
        account: &AccountId,
        item: &ItemId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = Accounts::global(cx)
            .read(cx)
            .get(account)
            .filter(|owner| owner.state == LockState::Unlocked)
        else {
            return;
        };
        #[cfg(all(target_os = "macos", feature = "native-autofill"))]
        if let Some(across) = &self.across
            && let Some(expires) = across.autofill
        {
            if let Some(row) = across.index.as_ref().and_then(|index| {
                index
                    .rows
                    .iter()
                    .find(|row| row.account == *account && row.item.summary.id == *item)
            }) && row.item.summary.kind == rbw_desktop_core::ItemKind::Login
            {
                autofill::choose(
                    expires,
                    account.clone(),
                    item.clone(),
                    row.item.summary.name.to_string(),
                    account_label(owner, &self.accounts),
                    _window,
                    cx,
                );
            }
            return;
        }
        let _ = owner;
        cx.emit(Request::OpenItem(account.clone(), item.clone()));
    }

    pub(super) fn render_across(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                .child(search_field(&self.search)),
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
                            let (owner, id) = (account.id.clone(), item.id.clone());
                            Some(
                                list_row(
                                    ("all-accounts-result", pos),
                                    item.name.clone(),
                                    Some(subtitle.into()),
                                    pos == across.selected,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.open_across(&owner, &id, window, cx)
                                    },
                                )),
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
        let destination = across.autofill.map(|expires| {
            let text = autofill::target_name(expires, cx).map_or_else(
                || "Return to the target field and use the shortcut, or start again.".into(),
                |target| format!("Fill Password in {target}"),
            );
            div().px(px(12.)).py(px(6.)).child(text)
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

fn account_label(account: &Account, accounts: &[Account]) -> String {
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
