//! The tray's one-shot chooser. It never becomes a clipboard panel, even
//! if the target is missing or the backend refuses the selected item.
use super::*;
use crate::autotype::{self, Target};
use rbw_desktop_ui::{ConfirmDialog, Confirmation};

pub(super) enum Step {
    Choose(Target),
    Confirm(Entity<ConfirmDialog>, Subscription),
    Fetching,
    Failed(&'static str),
}

pub fn open_auto_type(target: Option<Target>, cx: &mut App) {
    // Never leave an ordinary copy panel in place of the chooser.
    if let Some(handle) = window(cx) {
        handle.update(cx, |_, window, _| window.remove_window()).ok();
        return;
    }
    open_with(Anchor::Centered, cx, |window, cx| {
        let mut panel = QuickPanel::new(window, cx);
        panel.start_auto_type(target, window, cx);
        panel
    });
}

fn current_owner(owner: &Account, cx: &App) -> bool {
    Accounts::global(cx)
        .read(cx)
        .current()
        .is_some_and(|current| {
            accounts::same_unlocked_profile(owner, current) && owner.last_sync == current.last_sync
        })
}

impl QuickPanel {
    fn start_auto_type(
        &mut self,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.auto_type = Some(match target {
            None => Step::Failed("Focus a native Windows password field first."),
            Some(_) if self.loaded.is_none() => Step::Failed("Unlock the vault first."),
            Some(target) => Step::Choose(target),
        });
        if matches!(self.auto_type, Some(Step::Failed(_))) {
            window.focus(&self.focus, cx);
        }
        self.refilter(cx);
    }

    pub(super) fn confirm_auto_type(
        &mut self,
        item: Arc<ItemSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Step::Choose(target)) = &self.auto_type else {
            return;
        };
        if item.kind != ItemKind::Login || item.reprompt {
            self.say(
                "Auto-Type needs a login without a master password prompt.",
                cx,
            );
            return;
        }
        let Some(owner) = self.account.clone() else {
            return;
        };
        if target.expired() || !current_owner(&owner, cx) {
            self.close(window, cx);
            return;
        }
        let confirmation = Confirmation {
            title: format!("Replace the password in {}?", target.process()).into(),
            message: format!(
                "Send the password for “{}” ({}) from {} to this app only if you trust it.",
                item.name,
                item.subtitle.as_deref().unwrap_or("no username"),
                accounts::display_name(&owner, cx)
            )
            .into(),
            confirm: "Auto-Type".into(),
            // Replaces the field's contents. Cancel takes Return by default.
            destructive: true,
        };
        let dialog = cx.new(|cx| ConfirmDialog::new(confirmation, cx));
        window.focus(&dialog.focus_handle(cx), cx);
        let mut request = self.auto_type.take();
        let events = cx.subscribe_in(&dialog, window, move |this, _, event, window, cx| {
            let Some(Step::Choose(target)) = request.take() else {
                return;
            };
            let Some(target) = target.confirm(*event, window.is_window_active()) else {
                this.close(window, cx);
                return;
            };
            if !current_owner(&owner, cx) {
                this.close(window, cx);
                return;
            }
            this.auto_type = Some(Step::Fetching);
            window.focus(&this.focus, cx);
            cx.notify();
            let expected = owner.clone();
            let confirmed_owner = owner.clone();
            let selected = item.clone();
            this.copy_task = backend::request_in(
                window,
                cx,
                move |backend| autotype::password(backend, &expected, &selected),
                move |this, result, window, cx| {
                    if !window.is_window_active()
                        || !matches!(this.auto_type, Some(Step::Fetching))
                        || !current_owner(&confirmed_owner, cx)
                    {
                        this.close(window, cx);
                        return;
                    }
                    let failure = match result {
                        Ok(password) => {
                            if target.fill(&password) {
                                this.close(window, cx);
                                return;
                            }
                            "Could not confirm delivery. Check the target field."
                        }
                        Err(_) => "This password is unavailable for Auto-Type.",
                    };
                    this.auto_type = Some(Step::Failed(failure));
                    cx.notify();
                },
            );
        });
        self.auto_type = Some(Step::Confirm(dialog, events));
        cx.notify();
    }

    pub(super) fn render_auto_type(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let mut content = div()
            .id("auto-type")
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::close_action))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| this.close(window, cx)))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .justify_center()
            .p(px(12.))
            .rounded(chrome::corner_radius(window, cx))
            .bg(cx.theme().colors.frost);
        match self.auto_type.as_ref().expect("auto-type panel") {
            Step::Choose(target) => {
                let title = format!("Auto-Type to {}", target.process());
                let items = div()
                    .key_context(PASSWORDS)
                    .on_action(cx.listener(Self::select_next))
                    .on_action(cx.listener(Self::select_previous))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_items(window, cx));
                content = content
                    .child(
                        div()
                            .mb(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(items);
            }
            Step::Confirm(dialog, _events) => return content.child(dialog.clone()),
            Step::Fetching => {
                content = content.track_focus(&self.focus).child("Checking password…")
            }
            Step::Failed(reason) => content = content.track_focus(&self.focus).child(*reason),
        }
        content
            .child(
                button("auto-type-cancel")
                    .label("Close")
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
            .children(self.toast.render(window, cx))
    }
}
