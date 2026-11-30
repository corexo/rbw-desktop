//! The master password again, for an item that asks for it before its
//! secrets are shown or changed (Bitwarden's "master password re-prompt").
//! It looks and behaves like the lock screen's field: Return or the arrow
//! unlocks, a wrong password shakes the field and says so.

use gpui::base::input::{InputEvent, InputState};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, Styled as _, Task, Window, div, px,
};
use rbw_desktop_core::{Account, AccountId, Error, ItemId, Secret};
use rbw_desktop_ui::{ButtonStyle, IconName, button, field_error, motion, text_field};

use crate::backend;

/// The item is unlocked: ask for it again.
pub struct Unlocked;

/// The bound profile or item is no longer available.
pub struct Unavailable;

pub struct Reprompt {
    account: AccountId,
    expected: Option<Account>,
    item: ItemId,
    password: Entity<InputState>,
    problem: Option<&'static str>,
    /// Counts wrong passwords, each of which shakes the field.
    wrong: usize,
    busy: bool,
    task: Task<()>,
}

impl EventEmitter<Unlocked> for Reprompt {}
impl EventEmitter<Unavailable> for Reprompt {}

impl Reprompt {
    pub fn new(
        account: AccountId,
        item: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Master password")
        });
        cx.subscribe_in(
            &password,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.unlock(window, cx),
                InputEvent::Change => {
                    if this.problem.take().is_some() {
                        cx.notify();
                    }
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        )
        .detach();
        Self {
            account,
            expected: None,
            item,
            password,
            problem: None,
            wrong: 0,
            busy: false,
            task: Task::ready(()),
        }
    }

    pub fn for_profile(
        owner: Account,
        item: ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut prompt = Self::new(owner.id.clone(), item, window, cx);
        prompt.expected = Some(owner);
        prompt
    }

    pub fn item(&self) -> &ItemId {
        &self.item
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.password
            .update(cx, |password, cx| password.focus(window, cx));
    }

    /// Clears any typed password and stops an in-flight unlock, as when the
    /// prompt is dismissed or the account locks.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = Task::ready(());
        self.busy = false;
        self.problem = None;
        self.password
            .update(cx, |password, cx| password.set_value("", window, cx));
    }

    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = Secret::new(self.password.read(cx).value().to_string());
        if self.busy || password.is_empty() {
            return;
        }
        self.busy = true;
        self.problem = None;
        cx.notify();
        let (account, item) = (self.account.clone(), self.item.clone());
        let expected = self.expected.clone();
        self.task = backend::request_in(
            window,
            cx,
            move |backend| unlock_item(backend, expected.as_ref(), &account, &item, &password),
            |this, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.password
                            .update(cx, |password, cx| password.set_value("", window, cx));
                        cx.emit(Unlocked);
                    }
                    Err(
                        Error::Locked
                        | Error::NotFound
                        | Error::NotSignedIn
                        | Error::AccountNotFound,
                    ) if this.expected.is_some() => {
                        this.clear(window, cx);
                        cx.emit(Unavailable);
                    }
                    Err(error) => {
                        this.problem = Some(backend::describe(&error));
                        if error == Error::WrongPassword {
                            this.wrong += 1;
                            this.password.update(cx, |password, cx| {
                                password.focus(window, cx);
                                password.select_all(window, cx);
                            });
                        }
                    }
                }
                cx.notify();
            },
        );
    }
}

fn unlock_item(
    backend: &dyn rbw_desktop_core::Backend,
    expected: Option<&Account>,
    account: &AccountId,
    item: &ItemId,
    password: &Secret,
) -> rbw_desktop_core::Result<()> {
    match expected {
        Some(owner) => crate::accounts::with_unlocked_profile(backend, owner, |profile| {
            backend.unlock_item(profile, item, password)
        }),
        None => backend.unlock_item(account, item, password),
    }
}

impl Focusable for Reprompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.password.focus_handle(cx)
    }
}

impl Render for Reprompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shake = motion::shake(
            gpui::ElementId::Name(format!("reprompt-{}", self.item.0).into()),
            self.wrong,
            window,
            cx,
        );
        let field = text_field("reprompt-password", &self.password, "Master password").trailing(
            button("reprompt-unlock")
                .icon(IconName::ArrowRight)
                .style(ButtonStyle::Primary)
                .size(px(28.))
                .busy(self.busy)
                .accessibility_label("Unlock Item")
                .on_click(cx.listener(|this, _, window, cx| this.unlock(window, cx))),
        );
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(div().relative().left(shake).child(field))
            // The message has a line of its own, so that it moves nothing
            // when it appears.
            .child(
                div()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(self.problem.map(|problem| field_error(problem, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbw_desktop_core::{Backend, FakeBackend};

    #[test]
    fn replaced_profile_never_receives_the_item_password() {
        let backend = FakeBackend::new();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        let (owner, item) = backend
            .accounts()
            .unwrap()
            .into_iter()
            .find_map(|owner| {
                backend
                    .items(&owner.id)
                    .unwrap()
                    .into_iter()
                    .find(|item| item.reprompt && item.has_code)
                    .map(|item| (owner, item.id))
            })
            .unwrap();
        let mut replaced = owner.clone();
        replaced.email = Some("replaced@example.invalid".into());
        let password = FakeBackend::PASSWORD.into();
        assert_eq!(
            unlock_item(&backend, Some(&replaced), &owner.id, &item, &password),
            Err(Error::Locked)
        );
        assert!(matches!(
            backend.verification_code(&owner.id, &item),
            Err(Error::RepromptRequired)
        ));
        unlock_item(&backend, Some(&owner), &owner.id, &item, &password).unwrap();
        assert!(backend.verification_code(&owner.id, &item).is_ok());
    }
}
