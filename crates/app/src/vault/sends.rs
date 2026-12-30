//! Account-scoped online Send management. No bearer links in the list or view state.
use std::path::PathBuf;

use gpui::base::FocusTrapElement as _;
use gpui::base::input::{InputState, Textarea, TextareaState};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _, FontWeight,
    IntoElement, ParentElement as _, PathPromptOptions, Render, Styled as _, Task, Window, div, px,
};
use rbw_desktop_core::{Account, Error, LockState, NewSend, Secret, SendContent, SendSummary};
use rbw_desktop_ui::{
    ActiveTheme as _, ButtonStyle, Select, button, scroll_area, sheet_title, text_field,
};

use super::{VaultView, across::account_label};
use crate::{accounts::Accounts, backend, clipboard};

fn owner_matches(owner: &Account, current: &Account) -> bool {
    current.state == LockState::Unlocked && current.id == owner.id
        && current.email == owner.email && current.server == owner.server
}

fn available(owner: &Account, cx: &App) -> bool {
    !crate::accounts::signing_out(&owner.id, cx)
        && Accounts::global(cx).read(cx).get(&owner.id).is_some_and(|a| owner_matches(owner, a))
}

struct Closed;
impl EventEmitter<Closed> for Sends {}

impl VaultView {
    pub(super) fn show_sends(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sheet.is_open() || self.locking || self.across.is_some()
            || self.autofill_active() || !available(&self.account, cx)
        {
            return;
        }
        let form = cx.new(|cx| Sends::new(self.account.clone(), cx));
        window.focus(&form.read(cx).focus.clone(), cx);
        cx.subscribe_in(&form, window, |vault, _, _: &Closed, window, cx| {
            vault.sheet.dismiss();
            window.focus(&vault.focus_handle(cx), cx);
            cx.notify();
        }).detach();
        self.sheet.present(form);
        cx.notify();
    }
}

struct Editor {
    name: Entity<InputState>,
    password: Entity<InputState>,
    text: Entity<TextareaState>,
    file: Option<PathBuf>,
    lifetime: Entity<Select>,
    limit: Entity<Select>,
}

impl Editor {
    fn new(file: Option<PathBuf>, window: &mut Window, cx: &mut Context<Sends>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Send name"));
        window.focus(&name.focus_handle(cx), cx);
        Self {
            name,
            password: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Optional password")),
            text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 7).placeholder("Text to share")),
            file,
            lifetime: cx.new(|cx| Select::new("Expires in", ["1 hour", "24 hours", "7 days"], 1, cx)),
            limit: cx.new(|cx| Select::new("Access limit", ["Once", "5 times", "10 times"], 0, cx)),
        }
    }

    fn draft(&self, cx: &App) -> Result<NewSend, &'static str> {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return Err("Name this Send before creating it.");
        }
        let content = match &self.file {
            Some(path) => SendContent::File(path.clone()),
            None => {
                let text = Secret::new(self.text.read(cx).value().to_string());
                if text.expose().is_empty() || text.expose().len() > 1000 {
                    return Err("Enter between 1 and 1,000 bytes of text.");
                }
                SendContent::Text(text)
            }
        };
        let password = Secret::new(self.password.read(cx).value().to_string());
        Ok(NewSend {
            name, content,
            password: (!password.expose().is_empty()).then_some(password),
            hours: [1, 24, 168][self.lifetime.read(cx).selected()],
            max_access_count: [1, 5, 10][self.limit.read(cx).selected()],
        })
    }

    fn fields(&self, cx: &App) -> gpui::Div {
        let mut fields = div().flex_none().flex().flex_col().gap(px(10.))
            .child(text_field("send-name", &self.name, "Send name"));
        fields = match &self.file {
            Some(path) => fields.child(format!("File: {}", path.display()))
                .child("Up to 32 MiB. Requires direct uploads and file Send support on your account."),
            None => fields.child(div().rounded(px(8.)).p(px(10.)).bg(cx.theme().colors.field)
                .child(Textarea::new(&self.text))),
        };
        fields.child(text_field("send-password", &self.password, "Optional password"))
            .child(div().flex().items_center().gap(px(8.)).child("Expires in")
                .child(self.lifetime.clone()).child("Access limit").child(self.limit.clone()))
            .child("Without a password, anyone with the link can open this Send. Share the password separately. Deletion is scheduled five minutes after expiry.")
    }
}

enum Action {
    List,
    Create(NewSend),
    Link(String),
    Disable(String),
    Enable(String),
    Delete(String),
}

enum Reply {
    Listed(Vec<SendSummary>),
    Link(Secret),
    Changed(&'static str),
}

struct Sends {
    owner: Account,
    focus: FocusHandle,
    rows: Option<Vec<SendSummary>>,
    editor: Option<Editor>,
    confirm: Option<(String, bool)>, // id, true for permanent deletion
    busy: bool,
    message: Option<&'static str>,
    task: Task<()>,
}

impl Sends {
    fn new(owner: Account, cx: &mut Context<Self>) -> Self {
        let mut form = Self {
            owner, focus: cx.focus_handle(), rows: None, editor: None,
            confirm: None, busy: false, message: None, task: Task::ready(()),
        };
        cx.observe(&Accounts::global(cx), |form, _, cx| {
            if !available(&form.owner, cx) {
                form.close(cx);
            }
        }).detach();
        form.request(Action::List, cx);
        form
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.task = Task::ready(());
        self.rows = None;
        self.editor = None;
        self.confirm = None;
        cx.emit(Closed);
    }

    fn request(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.busy || !available(&self.owner, cx) {
            return;
        }
        self.busy = true;
        self.confirm = None;
        self.message = None;
        let owner = self.owner.clone();
        let listing = matches!(action, Action::List);
        let creating = matches!(action, Action::Create(_));
        self.task = backend::request_network(cx, move |backend| {
            let id = &owner.id;
            if !matches!(action, Action::List | Action::Link(_))
                && !owner_matches(&owner, &backend.account(id)?)
            {
                return Err(Error::Locked);
            }
            let sends = backend.sends().ok_or(Error::ReadOnly)?;
            match action {
                Action::List => crate::accounts::read_from_unlocked_profile(
                    backend, &owner, |id| sends.list(id).map(Reply::Listed),
                ),
                Action::Link(send) => crate::accounts::read_from_unlocked_profile(
                    backend, &owner, |id| sends.link(id, &send).map(Reply::Link),
                ),
                Action::Create(draft) => {
                    sends.create(id, &draft)?;
                    Ok(Reply::Changed("Send created. Copy its link when ready."))
                }
                Action::Disable(send) => {
                    sends.set_disabled(id, &send, true)?;
                    Ok(Reply::Changed("Send disabled."))
                }
                Action::Enable(send) => {
                    sends.set_disabled(id, &send, false)?;
                    Ok(Reply::Changed("Send enabled."))
                }
                Action::Delete(send) => {
                    sends.delete(id, &send)?;
                    Ok(Reply::Changed("Send deleted."))
                }
            }
        }, move |form, result, cx| {
            form.busy = false;
            if !available(&form.owner, cx) || matches!(result, Err(Error::Locked | Error::NotSignedIn)) {
                form.close(cx);
                return;
            }
            match result {
                Ok(Reply::Listed(rows)) => form.rows = Some(rows),
                Ok(Reply::Link(link)) => {
                    clipboard::copy_secret(&link, Some(&form.owner.id), cx);
                    form.message = Some("Secret link copied.");
                }
                Ok(Reply::Changed(message)) => {
                    form.editor = None;
                    form.rows = None;
                    form.request(Action::List, cx);
                    form.message = Some(message);
                }
                Err(error) => {
                    if listing {
                        form.rows = None;
                    }
                    form.message = Some(match error {
                        Error::Offline | Error::AgentIncompatible => backend::describe(&error),
                        _ if listing => "Could not load Sends. Check server support and the installed rbw and agent.",
                        _ if creating => "Creation not confirmed. Check the Send list before retrying. Check limits, file and server support.",
                        _ => "Request failed. Refresh to check the Send and its protection settings.",
                    });
                }
            }
            cx.notify();
        });
        cx.notify();
    }

    fn choose_file(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.busy { return; }
        self.confirm = None;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true, directories: false, multiple: false, prompt: Some("Choose file".into()),
        });
        self.busy = true;
        self.message = None;
        self.task = cx.spawn_in(window, async move |form, cx| {
            let selected = paths.await;
            form.update_in(cx, |form, window, cx| {
                form.busy = false;
                match selected {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => {
                        form.editor = Some(Editor::new(paths.pop(), window, cx));
                    }
                    Ok(Ok(None)) => {}
                    _ => form.message = Some("Could not choose a file."),
                }
                cx.notify();
            }).ok();
        });
        cx.notify();
    }

    fn row(&self, i: usize, item: &SendSummary, cx: &mut Context<Self>) -> gpui::Div {
        let kind = match item.kind { 0 => "Text", 1 => "File", _ => "Other" };
        let expires = item.expiration_date.as_ref().unwrap_or(&item.deletion_date);
        let limit = item.max_access_count.map_or(String::new(), |n| format!(" / {n}"));
        let unavailable = item.unavailable();
        let mut row = div().flex_none().flex().flex_col().gap(px(6.)).p(px(10.)).rounded(px(10.))
            .bg(cx.theme().colors.field)
            .child(div().font_weight(FontWeight::MEDIUM).child(item.name.clone()))
            .child(format!("{kind} · {}{} accesses · {}{}", item.access_count, limit,
                if item.protected { "Protected" } else { "Link access" },
                if item.disabled { " · Disabled" } else if unavailable { " · Expired or used up" } else { "" }))
            .child(format!("Expires: {expires}"));
        let mut actions = div().flex().gap(px(8.));
        if let Some((id, delete)) = &self.confirm && id == &item.id {
            row = row.child(if *delete { "Delete this Send permanently?" } else { "Restore access for holders of the original link?" });
            let delete = *delete;
            let id = id.clone();
            actions = actions.child(button(("send-cancel", i)).label("Cancel")
                .on_click(cx.listener(|form, _, _, cx| { form.confirm = None; cx.notify(); })))
                .child(button(("send-confirm", i)).label(if delete { "Delete permanently" } else { "Restore access" })
                    .style(if delete { ButtonStyle::Destructive } else { ButtonStyle::Primary })
                    .on_click(cx.listener(move |form, _, _, cx| {
                        form.request(if delete { Action::Delete(id.clone()) } else { Action::Enable(id.clone()) }, cx);
                    })));
        } else {
            let link = item.id.clone();
            let toggle = item.id.clone();
            let delete = item.id.clone();
            let disabled = item.disabled;
            actions = actions.child(button(("send-link", i)).label("Copy link").disabled(unavailable)
                .on_click(cx.listener(move |form, _, _, cx| form.request(Action::Link(link.clone()), cx))))
                .child(button(("send-toggle", i)).label(if disabled { "Enable…" } else { "Disable" })
                    .on_click(cx.listener(move |form, _, _, cx| {
                        if disabled { form.confirm = Some((toggle.clone(), false)); cx.notify(); }
                        else { form.request(Action::Disable(toggle.clone()), cx); }
                    })))
                .child(button(("send-delete", i)).label("Delete…").style(ButtonStyle::Flat)
                    .on_click(cx.listener(move |form, _, _, cx| { form.confirm = Some((delete.clone(), true)); cx.notify(); })));
        }
        row.child(actions)
    }
}

impl Render for Sends {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = account_label(&self.owner, Accounts::global(cx).read(cx).list(), cx);
        let mut body = scroll_area("send-content").min_h_0().flex_1().flex().flex_col().gap(px(10.));
        let mut actions = div().flex_none().flex().justify_end().gap(px(8.));
        if self.busy {
            body = body.child("Working…");
        } else if let Some(editor) = &self.editor {
            body = body.child(editor.fields(cx));
            actions = actions.child(button("send-back").label("Cancel").on_click(cx.listener(|form, _, window, cx| {
                form.editor = None;
                form.message = None;
                window.focus(&form.focus, cx);
                cx.notify();
            }))).child(button("send-create").label("Create Send").style(ButtonStyle::Primary)
                .on_click(cx.listener(|form, _, _, cx| {
                    if let Some(editor) = &form.editor {
                        match editor.draft(cx) {
                            Ok(draft) => form.request(Action::Create(draft), cx),
                            Err(message) => { form.message = Some(message); cx.notify(); }
                        }
                    }
                })));
        } else {
            if let Some(rows) = &self.rows {
                if rows.is_empty() { body = body.child("No Sends for this account."); }
                for (i, item) in rows.iter().enumerate() {
                    body = body.child(self.row(i, item, cx));
                }
                actions = actions.child(button("send-text").label("New text").style(ButtonStyle::Primary)
                    .on_click(cx.listener(|form, _, window, cx| {
                        form.message = None;
                        form.confirm = None;
                        form.editor = Some(Editor::new(None, window, cx));
                        cx.notify();
                    }))).child(button("send-file").label("New file…")
                        .on_click(cx.listener(|form, _, window, cx| form.choose_file(window, cx))));
            }
            actions = actions.child(button("send-refresh").label("Refresh")
                .on_click(cx.listener(|form, _, _, cx| form.request(Action::List, cx))))
                .child(button("send-done").label("Done").on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))));
        }
        div().min_h_0().flex().flex_col().gap(px(10.))
            .child(sheet_title("Bitwarden Send"))
            .child(div().text_color(cx.theme().colors.text_secondary).child(owner))
            .child(body).children(self.message).child(actions)
            .focus_trap("sends", &self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbw_desktop_core::{AccountId, Server};

    #[test]
    fn send_results_belong_to_the_same_unlocked_owner() {
        let owner = Account {
            id: AccountId::new("example"),
            email: Some("owner@example.invalid".into()),
            server: Server::BitwardenEu,
            state: LockState::Unlocked,
            touch_id_ready: false,
            last_sync: None,
        };
        assert!(owner_matches(&owner, &owner));
        let mut current = owner.clone();
        current.state = LockState::Locked;
        assert!(!owner_matches(&owner, &current));
        current.state = LockState::Unlocked;
        current.server = Server::BitwardenCom;
        assert!(!owner_matches(&owner, &current));
        current.server = owner.server.clone();
        current.email = Some("other@example.invalid".into());
        assert!(!owner_matches(&owner, &current));
    }
}
