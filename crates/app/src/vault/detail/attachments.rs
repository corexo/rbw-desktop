//! Attachments are requested explicitly, never during list prefetch. The
//! detail drops names and in-flight callbacks on selection change or lock.
use std::path::PathBuf;

use gpui::{
    AnyElement, Context, ElementId, IntoElement, ParentElement as _,
    PathPromptOptions, Styled as _, Task, Window, div, prelude::FluentBuilder as _, px,
};
use rbw_desktop_core::{Attachment, Error};
use rbw_desktop_ui::{ActiveTheme as _, ButtonStyle, Confirmation, button, card};

use super::ItemDetail;
use crate::{accounts, alerts, backend, vault_cache};

#[derive(Default)]
pub(super) struct State {
    files: Option<Vec<Attachment>>,
    error: Option<&'static str>,
    busy: bool,
    task: Option<Task<()>>,
}

enum Action {
    List,
    Upload(PathBuf),
    Download(String, PathBuf),
    Delete(String),
}

fn label(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|&c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(255)
        .collect();
    if clean.trim().is_empty() {
        "Unnamed file".into()
    } else {
        clean
    }
}

impl ItemDetail {
    fn attachment_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.item() else { return };
        let write = matches!(action, Action::Upload(_) | Action::Delete(_));
        if self.attachments.busy || (write && !item.editable) {
            return;
        }
        let id = item.id.clone();
        let Some(vault) = self.vault.upgrade() else { return };
        let owner = vault.read(cx).account.clone();
        if owner.id != self.account || !accounts::is_unlocked_profile(&owner, cx)
            || accounts::signing_out(&owner.id, cx)
        {
            self.attachments = State::default();
            cx.notify();
            return;
        }
        let expected = owner.clone();
        let request = id.clone();
        let message = match &action {
            Action::List => None,
            Action::Upload(_) => Some("Attachment uploaded."),
            Action::Download(..) => Some("Attachment saved."),
            Action::Delete(_) => Some("Attachment deleted."),
        };
        self.attachments.busy = true;
        self.attachments.error = None;
        self.attachments.task = Some(backend::request_network_in(
            window,
            cx,
            move |backend| {
                let files = backend.attachments().ok_or(Error::RbwNotFound)?;
                let account = &expected.id;
                if !matches!(action, Action::List)
                    && !accounts::same_unlocked_profile(&expected, &backend.account(account)?)
                {
                    return Err(Error::Locked);
                }
                match action {
                    Action::List => return accounts::read_from_unlocked_profile(
                        backend, &expected, |id| files.list(id, &request).map(Some),
                    ),
                    Action::Upload(path) => files.upload(account, &request, &path)?,
                    Action::Download(file, path) => files.download(account, &request, &file, &path)?,
                    Action::Delete(file) => files.delete_confirmed(account, &request, &file)?,
                }
                Ok(None)
            },
            move |this, result, window, cx| {
                if this.selected_id() != Some(&id) {
                    return;
                }
                if !accounts::is_unlocked_profile(&owner, cx) || accounts::signing_out(&owner.id, cx) {
                    this.attachments = State::default();
                    cx.notify();
                    return;
                }
                this.attachments.busy = false;
                match result {
                    Ok(files) => {
                        this.touched(cx);
                        if let Some(message) = message {
                            alerts::toast(message, window, cx);
                        }
                        if write {
                            this.attachments.files = None;
                            vault_cache::invalidate(&this.account, cx);
                            this.reload(cx);
                            this.attachment_action(Action::List, window, cx);
                        } else if files.is_some() {
                            this.attachments.files = files;
                        }
                    }
                    Err(Error::RepromptRequired) => this.relocked(id, cx),
                    Err(Error::Locked | Error::NotSignedIn) => {
                        this.attachments = State::default();
                        crate::accounts::refresh(cx);
                    }
                    Err(error) => {
                        if message.is_none() || matches!(error, Error::NotFound | Error::Conflict) {
                            this.attachments.files = None;
                        }
                        this.attachments.error = Some(match error {
                            Error::InvalidItem(_) if message.is_none() => "Update rbw and its agent to use attachments.",
                            Error::InvalidItem(_) => "Use a regular file up to 16 MiB or a new destination.",
                            Error::Other(_) => "Attachment unavailable. Check your server and rbw version.",
                            _ => backend::describe(&error),
                        });
                    }
                }
                cx.notify();
            },
        ));
        cx.notify();
    }

    fn choose_attachment_path(
        &mut self,
        file: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.item() else { return };
        if self.attachments.busy || (file.is_none() && !item.editable) { return; }
        let id = item.id.clone();
        // Never feed an untrusted name or extension into the system picker.
        let save = file.as_ref().map(|_| {
            let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
            cx.prompt_for_new_path(&home, Some("attachment.bin"))
        });
        let open = file.is_none().then(|| cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Attach File".into()),
        }));
        self.attachments.busy = true;
        self.attachments.task = Some(cx.spawn_in(window, async move |detail, cx| {
            let chosen = match (file, save, open) {
                (Some(file), Some(save), _) => save.await.ok().and_then(Result::ok)
                    .map(|path| path.map(|path| Action::Download(file, path))),
                (_, _, Some(open)) => open.await.ok().and_then(Result::ok)
                    .map(|paths| paths.and_then(|mut paths| paths.pop()).map(Action::Upload)),
                _ => None,
            };
            detail.update_in(cx, |this, window, cx| {
                if this.selected_id() != Some(&id) { return; }
                this.attachments.busy = false;
                match chosen {
                    Some(Some(action)) => this.attachment_action(action, window, cx),
                    Some(None) => (),
                    None => alerts::toast("Couldn’t open the file picker.", window, cx),
                }
                cx.notify();
            }).ok();
        }));
        cx.notify();
    }

    fn confirm_attachment_delete(
        &self,
        file: Attachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.item().filter(|item| item.editable) else { return };
        let id = item.id.clone();
        let detail = cx.entity().downgrade();
        let confirmation = Confirmation {
            title: "Delete this attachment?".into(),
            message: format!(
                "“{}” will be permanently deleted. This can’t be undone.",
                label(&file.file_name),
            ).into(),
            confirm: "Delete".into(),
            destructive: true,
        };
        alerts::confirm(confirmation, window, cx, move |window, cx| {
            detail.update(cx, |this, cx| {
                if this.selected_id() == Some(&id)
                    && this.attachments.files.as_ref().is_some_and(|files| files.contains(&file))
                {
                    this.attachment_action(Action::Delete(file.id), window, cx);
                }
            }).ok();
        });
    }

    pub(super) fn render_attachments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.item()?;
        if !backend::supports_attachments(cx) { return None; }
        let busy = self.attachments.busy;
        let dim = cx.theme().colors.text_secondary;
        let small = cx.theme().metrics.small_text_size;
        let mut group = card().row(
            div().p(px(8.)).flex().flex_col().gap(px(4.))
                .child(div().flex().flex_wrap().items_center().justify_between()
                    .child(button("attachment-list")
                        .label(if self.attachments.files.is_none() { "Show Attachments" } else { "Refresh Attachments" })
                        .style(ButtonStyle::Flat).busy(busy)
                        .on_click(cx.listener(|this, _, window, cx| this.attachment_action(Action::List, window, cx))))
                    .when(item.editable && self.attachments.files.is_some(), |row| row.child(
                        button("attachment-upload").label("Add File…").disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| this.choose_attachment_path(None, window, cx)))
                    )))
                .when_some(self.attachments.error, |d, error| d.child(div().child(error)))
                .when(self.attachments.files.as_ref().is_some_and(Vec::is_empty), |d| {
                    d.child(div().text_color(dim).child("No attachments."))
                }),
        );
        for file in self.attachments.files.iter().flatten() {
            let id = file.id.clone();
            let target = file.clone();
            let info = if file.downloadable {
                file.size.map_or_else(|| "Attachment".into(), |size| format!("{size} bytes encrypted"))
            } else {
                "Download unavailable (legacy file or over 16 MiB).".into()
            };
            group = group.row(div().p(px(12.)).flex().flex_col().min_w_0()
                .child(div().truncate().child(label(&file.file_name)))
                .child(div().text_size(small).text_color(dim).child(info))
                .child(div().flex().flex_wrap().gap(px(4.))
                    .when(file.downloadable, |row| row.child(
                        button(ElementId::Name(format!("attachment-save-{}", file.id).into()))
                            .label("Save As…").style(ButtonStyle::Flat).disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_attachment_path(Some(id.clone()), window, cx);
                            }))
                    ))
                    .when(item.editable, |row| row.child(
                        button(ElementId::Name(format!("attachment-delete-{}", file.id).into()))
                            .label("Delete…").style(ButtonStyle::Flat).disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_attachment_delete(target.clone(), window, cx);
                            }))
                    ))));
        }
        Some(group.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn attachment_labels_exclude_controls_and_direction_overrides() {
        assert_eq!(super::label("sample\n\u{202e}.txt"), "sample.txt");
        assert_eq!(super::label("\r\n"), "Unnamed file");
    }
}
