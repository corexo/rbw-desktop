//! Accounts: each account on this computer with its server and state, to
//! sign in or out of, and Touch ID for each on a Mac that has it; adding
//! another, which the main window does; and the PIN that unlocks them.

use gpui::base::input::{InputEvent, InputState};
use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Task, Window, div, px, relative,
};
use rbw_desktop_core::{Account, LockState, Secret, pin::MIN_LENGTH};
use rbw_desktop_ui::{
    ActiveTheme as _, ButtonStyle, IconName, avatar, button, card, field_error, setting_row,
    switch, text_field,
};

use super::store::Store;
use crate::accounts::server_name;
use crate::accounts::{self, Accounts};
use crate::alerts;
use crate::backend;
use crate::pin;
use crate::window;

pub struct AccountsPage {
    store: Entity<Store>,
    new_pin: Entity<InputState>,
    repeat_pin: Entity<InputState>,
    pin_problem: Option<SharedString>,
    setting_pin: Task<()>,
    busy: bool,
    _subscriptions: [Subscription; 2],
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
                        InputEvent::PressEnter { .. } => this.set_pin(window, cx),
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
        let new_pin = field("New PIN", cx);
        let repeat_pin = field("Repeat PIN", cx);
        Self {
            _subscriptions: [
                cx.observe(&Accounts::global(cx), |_, _, cx| cx.notify()),
                cx.observe(&store, |_, _, cx| cx.notify()),
            ],
            store,
            new_pin,
            repeat_pin,
            pin_problem: None,
            setting_pin: Task::ready(()),
            busy: false,
        }
    }

    fn set_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = self.new_pin.read(cx).value().to_string();
        let repeated = self.repeat_pin.read(cx).value().to_string();
        if self.busy || new.is_empty() {
            return;
        }
        self.pin_problem = if new.chars().count() < MIN_LENGTH {
            Some(format!("A PIN has at least {MIN_LENGTH} characters.").into())
        } else if new != repeated {
            Some("The PINs don't match.".into())
        } else {
            None
        };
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

    fn render_pin(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !pin::available(cx) {
            return None;
        }
        let title = "Unlock with a PIN";
        if pin::is_set(cx) {
            let count = pin::count(cx);
            let unlocks = match count {
                0 => "It unlocks no account yet.".to_string(),
                1 => "It unlocks 1 account.".to_string(),
                count => format!("It unlocks {count} accounts."),
            };
            return Some(
                card()
                    .row(setting_row(
                        title,
                        Some(
                            format!(
                                "{unlocks} An account unlocked with its password joins it. \
                                 Five wrong PINs remove it."
                            )
                            .into(),
                        ),
                        button("remove-pin")
                            .label("Remove PIN")
                            .size(px(26.))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Err(error) = pin::remove(cx) {
                                    alerts::toast(backend::describe(&error), window, cx);
                                }
                                this.pin_problem = None;
                                cx.notify();
                            })),
                        cx,
                    ))
                    .into_any_element(),
            );
        }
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
                .row(setting_row(
                    title,
                    Some(
                        format!(
                            "One PIN for the accounts unlocked now, in place of their master \
                             passwords, also after a restart. At least {MIN_LENGTH} characters."
                        )
                        .into(),
                    ),
                    div(),
                    cx,
                ))
                .row(fields)
                .into_any_element(),
        )
    }

    fn render_account(&self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let dim = theme.colors.text_secondary;
        let small = theme.metrics.small_text_size;
        let name = accounts::name(account);
        let state = match account.state {
            LockState::Unlocked => "Unlocked",
            LockState::Locked => "Locked",
            LockState::SignedOut => "Signed out",
        };
        let id = account.id.profile().to_string();
        let signed_out = account.state == LockState::SignedOut;
        let (shown, removed) = (account.id.clone(), account.clone());
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .min_h(px(54.))
            .px(px(13.))
            .py(px(8.))
            .child(avatar(&name, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.35))
                    .child(div().truncate().child(name.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(small)
                            .text_color(dim)
                            .child(format!("{} · {state}", server_name(&account.server))),
                    ),
            )
            .children(signed_out.then(|| {
                button(ElementId::Name(format!("sign-in-{id}").into()))
                    .label("Sign In…")
                    .size(px(26.))
                    .accessibility_label(format!("Sign in to {name}"))
                    .on_click(move |_, _, cx| {
                        let id = shown.clone();
                        window::with_main_window(cx, move |main, window, cx| {
                            main.show_account(id, window, cx)
                        });
                    })
            }))
            .child(
                button(ElementId::Name(format!("sign-out-{id}").into()))
                    .label("Sign Out…")
                    .size(px(26.))
                    .disabled(accounts::signing_out(&account.id, cx))
                    .accessibility_label(format!("Sign out of {name}"))
                    .on_click(move |_, window, cx| {
                        accounts::sign_out(&removed, window, cx, |error, window, cx| {
                            alerts::toast(backend::describe(&error), window, cx);
                        });
                    }),
            );
        let touch_id = self
            .store
            .read(cx)
            .get(&account.id)
            .and_then(|settings| settings.touch_id)
            .filter(|_| !signed_out);
        let mut card = card().row(header);
        if let Some(on) = touch_id {
            let (store, account) = (self.store.clone(), account.id.clone());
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
                        store.update(&account, |settings| settings.touch_id = Some(on), cx)
                    });
                }),
                cx,
            ));
        }
        card.into_any_element()
    }
}

fn add_account(cx: &mut App) {
    window::with_main_window(cx, |main, window, cx| main.add_account(window, cx));
}

impl Render for AccountsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accounts = Accounts::global(cx).read(cx).list().to_vec();
        let cards: Vec<AnyElement> = accounts
            .iter()
            .map(|account| self.render_account(account, cx))
            .collect();
        let pin = self.render_pin(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .children(cards)
            .child(
                div().flex().child(
                    button("add-account")
                        .label("Add Account…")
                        .icon(IconName::Plus)
                        .style(ButtonStyle::Normal)
                        .on_click(|_, _, cx| add_account(cx)),
                ),
            )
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
}
