//! Choose the owner and destination explicitly before transferring between vaults.
use super::{VaultView, across::account_label};
use crate::{accounts::Accounts, backend, vault_cache};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
    div, px,
};
use rbw_desktop_core::{Account, Error, Folder, FolderId, ItemId, LockState, TransferMode};
use rbw_desktop_ui::{ActiveTheme as _, ButtonStyle, Select, Selected, button};

#[derive(Clone)]
pub(super) enum Source {
    Item(ItemId, String),
    Folder(Folder),
}

impl Source {
    fn name(&self) -> &str {
        match self {
            Self::Item(_, name) => name,
            Self::Folder(folder) => &folder.name,
        }
    }
}

fn same_owner(expected: &Account, current: &Account) -> bool {
    expected.id == current.id
        && expected.email == current.email
        && expected.server == current.server
}

fn available(expected: &Account, cx: &App) -> bool {
    Accounts::global(cx)
        .read(cx)
        .get(&expected.id)
        .is_some_and(|current| {
            current.state == LockState::Unlocked && same_owner(expected, current)
        })
}

fn current_source(
    backend: &dyn rbw_desktop_core::Backend,
    expected: &Account,
    source: &Source,
) -> rbw_desktop_core::Result<(Account, Source)> {
    let owner = backend.account(&expected.id)?;
    if owner.state != LockState::Unlocked || !same_owner(expected, &owner) {
        return Err(Error::Conflict);
    }
    let source = match source {
        Source::Item(id, _) => {
            let item = backend
                .items(&owner.id)?
                .into_iter()
                .find(|item| item.id == *id)
                .ok_or(Error::NotFound)?;
            if !item.editable || item.organization.is_some() {
                return Err(Error::ReadOnly);
            }
            if item.reprompt {
                return Err(Error::RepromptRequired);
            }
            Source::Item(item.id, item.name)
        }
        Source::Folder(folder) => Source::Folder(
            backend
                .folders(&owner.id)?
                .into_iter()
                .find(|f| f.id == folder.id)
                .ok_or(Error::NotFound)?,
        ),
    };
    let current = backend.account(&owner.id)?;
    if !same_owner(&owner, &current)
        || current.state != LockState::Unlocked
        || owner.last_sync != current.last_sync
    {
        return Err(Error::Conflict);
    }
    Ok((current, source))
}

struct Closed;
struct TransferForm {
    owner: Account,
    source: Source,
    source_ready: bool,
    candidates: Vec<Account>,
    mode_choice: Entity<Select>,
    account_choice: Entity<Select>,
    folder_choice: Entity<Select>,
    folders: Option<Vec<Folder>>,
    read: Task<()>,
    busy: bool,
    completed: bool,
    message: Option<&'static str>,
    focus: FocusHandle,
}

impl EventEmitter<Closed> for TransferForm {}

impl VaultView {
    pub(super) fn choose_transfer_destination(
        &mut self,
        owner: Account,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet.is_open()
            || self.locking
            || self.autofill_active()
            || !backend::supports_account_copy(cx)
            || !available(&owner, cx)
        {
            return;
        }
        let accounts = Accounts::global(cx).read(cx).list().to_vec();
        let form = cx.new(|cx| TransferForm::new(owner, source, &accounts, cx));
        window.focus(&form.read(cx).focus.clone(), cx);
        cx.subscribe_in(&form, window, |vault, _, _: &Closed, window, cx| {
            vault.sheet.dismiss();
            window.focus(&vault.focus_handle(cx), cx);
            vault.reload(cx);
            cx.notify();
        })
        .detach();
        self.sheet.present(form);
        cx.notify();
    }
}

impl TransferForm {
    fn new(owner: Account, source: Source, accounts: &[Account], cx: &mut Context<Self>) -> Self {
        let mode_choice = cx.new(|cx| Select::new("Operation", ["Copy", "Move"], 0, cx));
        cx.subscribe(&mode_choice, |_, _, _: &Selected, cx| cx.notify())
            .detach();
        let account_choice =
            cx.new(|cx| Select::new("Destination account", ["Choose an account"], 0, cx));
        let folder_choice =
            cx.new(|cx| Select::new("Destination folder", ["Choose a folder"], 0, cx));
        cx.subscribe(&account_choice, |form, _, _: &Selected, cx| {
            form.choose_account(cx)
        })
        .detach();
        cx.subscribe(&folder_choice, |_, _, _: &Selected, cx| cx.notify())
            .detach();
        cx.observe(&Accounts::global(cx), |form, accounts, cx| {
            let known = accounts.read(cx).list().to_vec();
            form.update_candidates(&known, cx);
            cx.notify();
        })
        .detach();
        let requested_owner = owner.clone();
        let requested_source = source.clone();
        backend::request(
            cx,
            move |backend| current_source(backend, &requested_owner, &requested_source),
            |form, result, cx| {
                match result {
                    Ok((owner, source)) => {
                        form.owner = owner;
                        form.source = source;
                        form.source_ready = true;
                    }
                    Err(error) => form.message = Some(backend::describe(&error)),
                }
                cx.notify();
            },
        )
        .detach();
        let mut form = Self {
            owner,
            source,
            source_ready: false,
            candidates: Vec::new(),
            mode_choice,
            account_choice,
            folder_choice,
            folders: None,
            read: Task::ready(()),
            busy: false,
            completed: false,
            message: None,
            focus: cx.focus_handle(),
        };
        form.update_candidates(accounts, cx);
        form
    }

    fn update_candidates(&mut self, accounts: &[Account], cx: &mut Context<Self>) {
        if self.busy || self.completed {
            return;
        }
        let candidates: Vec<_> = accounts
            .iter()
            .filter(|a| a.id != self.owner.id && a.state == LockState::Unlocked)
            .cloned()
            .collect();
        if self.candidates.len() == candidates.len()
            && self
                .candidates
                .iter()
                .zip(&candidates)
                .all(|(a, b)| same_owner(a, b))
        {
            return;
        }
        let previous = self.destination(cx).cloned();
        let selected = previous
            .as_ref()
            .and_then(|old| candidates.iter().position(|a| same_owner(old, a)))
            .map_or(0, |i| i + 1);
        let labels: Vec<String> = std::iter::once("Choose an account".to_owned())
            .chain(candidates.iter().map(|a| account_label(a, accounts, cx)))
            .collect();
        self.account_choice
            .update(cx, |choice, cx| choice.set_options(labels, selected, cx));
        self.candidates = candidates;
        if previous.is_some() && selected == 0 {
            self.choose_account(cx);
        }
    }

    fn destination(&self, cx: &App) -> Option<&Account> {
        self.account_choice
            .read(cx)
            .selected()
            .checked_sub(1)
            .and_then(|i| self.candidates.get(i))
    }

    fn choose_account(&mut self, cx: &mut Context<Self>) {
        self.read = Task::ready(());
        self.message = None;
        self.folders = None;
        if let Some(target) = self.destination(cx).cloned()
            && matches!(self.source, Source::Item(..))
            && available(&target, cx)
        {
            self.read = backend::request(
                cx,
                move |backend| backend.folders(&target.id),
                |form, result, cx| {
                    match result {
                        Ok(mut folders) => {
                            folders.sort_by_cached_key(|f| f.name.to_lowercase());
                            let options = ["Choose a folder".to_owned(), "No folder".to_owned()]
                                .into_iter()
                                .chain(folders.iter().map(|f| f.name.clone()));
                            form.folder_choice
                                .update(cx, |choice, cx| choice.set_options(options, 0, cx));
                            form.folders = Some(folders);
                        }
                        Err(error) => form.message = Some(backend::describe(&error)),
                    }
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    // The outer Option distinguishes an explicit root choice from no selection.
    fn folder(&self, cx: &App) -> Option<Option<FolderId>> {
        if matches!(self.source, Source::Folder(_)) {
            return Some(None);
        }
        let folders = self.folders.as_ref()?;
        match self.folder_choice.read(cx).selected() {
            0 => None,
            1 => Some(None),
            n => folders.get(n - 2).map(|folder| Some(folder.id.clone())),
        }
    }

    fn mode(&self, cx: &App) -> TransferMode {
        if self.mode_choice.read(cx).selected() == 1 {
            TransferMode::Move
        } else {
            TransferMode::Copy
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.destination(cx).cloned() else {
            return;
        };
        let Some(folder) = self.folder(cx) else {
            return;
        };
        if !self.source_ready
            || self.busy
            || self.completed
            || !available(&self.owner, cx)
            || !available(&target, cx)
        {
            return;
        }
        self.busy = true;
        self.message = None;
        let source = self.source.clone();
        let owner = self.owner.clone();
        let target_id = target.id.clone();
        let source_id = owner.id.clone();
        let mode = self.mode(cx);
        let write = backend::call(cx, move |backend| match source {
            Source::Item(id, _) => backend
                .transfer_item_between_accounts(mode, &owner, &id, &target, folder.as_ref())
                .map(|_| ()),
            Source::Folder(folder) => backend
                .transfer_folder_between_accounts(mode, &owner, &folder.id, &target)
                .map(|_| ()),
        });
        cx.spawn(async move |form, cx| {
            let result = write.await;
            cx.update(|cx| {
                if result.is_ok() {
                    vault_cache::invalidate(&target_id, cx);
                    if mode == TransferMode::Move {
                        vault_cache::invalidate(&source_id, cx);
                    }
                    crate::accounts::refresh(cx);
                }
                form.update(cx, |form, cx| {
                    form.busy = false;
                    form.completed = result.is_ok();
                    form.message = Some(match result {
                        Ok(()) if mode == TransferMode::Move => "Move complete.",
                        Ok(()) => "Copy complete. The original remains in its account.",
                        Err(Error::ReadOnly | Error::RepromptRequired) => {
                            "Shared or password-protected entries cannot be transferred."
                        }
                        Err(error) => backend::describe(&error),
                    });
                    cx.notify();
                })
                .ok();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for TransferForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let known = Accounts::global(cx);
        let accounts = known.read(cx).list();
        let owner_valid = available(&self.owner, cx);
        let target = self.destination(cx);
        let target_valid = target.is_some_and(|a| available(a, cx));
        let mode = self.mode(cx);
        let ready = owner_valid && target_valid && self.folder(cx).is_some();
        let source_label = account_label(&self.owner, accounts, cx);
        let foreground = cx.theme().colors.text;
        let mut content = div()
            .track_focus(&self.focus)
            .w_full()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_color(foreground)
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .child(match self.source {
                        Source::Item(..) => "Transfer item",
                        Source::Folder(_) => "Transfer folder",
                    }),
            );
        if !owner_valid || !self.source_ready {
            let problem = if owner_valid {
                self.message.unwrap_or("Loading source…")
            } else {
                "The source account is no longer available."
            };
            return content.child(problem).child(
                button("close-copy")
                    .label("Close")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))),
            );
        }
        content = content
            .child(format!("From {source_label}"))
            .child(self.source.name().to_owned());
        if self.busy || self.completed {
            if let Some(target) = target {
                content = content.child(format!(
                    "Destination: {}",
                    account_label(target, accounts, cx)
                ));
            }
        } else {
            content = content
                .child("Operation")
                .child(self.mode_choice.clone())
                .child("Destination account")
                .child(self.account_choice.clone());
            if target_valid && matches!(self.source, Source::Item(..)) {
                if self.folders.is_some() {
                    content = content
                        .child("Destination folder")
                        .child(self.folder_choice.clone());
                } else if self.message.is_none() {
                    content = content.child("Loading folders…");
                }
            }
            if self.candidates.is_empty() {
                content = content.child("Unlock another account to choose a destination.");
            } else if target.is_some() && !target_valid {
                content = content.child("The selected destination is no longer available.");
            }
            content = content.child(match (mode, &self.source) {
                (TransferMode::Copy, _) => "The original stays in the source account.",
                (TransferMode::Move, Source::Item(..)) => "Moving removes this item from the source account after the destination copy is verified.",
                (TransferMode::Move, Source::Folder(_)) => "Moving removes this folder and its entries from the source account after the destination copy is verified.",
            });
        }
        if let Some(message) = self.message {
            content = content.child(message);
        }
        let mut actions = div().flex().gap(px(8.)).justify_end();
        if !self.busy {
            actions = actions.child(
                button("cancel-copy")
                    .label(if self.completed { "Done" } else { "Cancel" })
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Closed))),
            );
        }
        if !self.completed {
            actions = actions.child(
                button("confirm-copy")
                    .label(if mode == TransferMode::Move {
                        "Move"
                    } else {
                        "Copy"
                    })
                    .style(ButtonStyle::Primary)
                    .busy(self.busy)
                    .disabled(!ready)
                    .on_click(cx.listener(|form, _, _, cx| form.submit(cx))),
            );
        }
        content.child(actions)
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use rbw_desktop_core::{Backend, FakeBackend, ItemData, ItemKind, Server};
    use std::sync::Arc;

    fn select(control: Entity<Select>, index: usize, cx: &mut App) {
        control.update(cx, |control, cx| {
            control.set_selected(index, cx);
            cx.emit(Selected(index));
        });
    }

    #[test]
    fn move_uses_the_selected_account_and_requires_an_explicit_destination_folder() {
        let fake = Arc::new(FakeBackend::empty());
        let accounts: Vec<_> = (0..3)
            .map(|i| {
                let id = fake
                    .add_account(&Server::BitwardenEu, &format!("demo{i}@example.invalid"))
                    .unwrap();
                fake.unlock_now(&id);
                id
            })
            .collect();
        let folder = fake.create_folder(&accounts[2], "Destination").unwrap();
        let mut data = ItemData::new(ItemKind::SecureNote);
        data.name = "Transfer test".into();
        let item = fake.create_item(&accounts[1], &data).unwrap();
        let owner = fake.account(&accounts[1]).unwrap();
        // The sidebar still holds the pre-edit account revision.
        let mut edit = fake.item(&accounts[1], &item.id).unwrap().data;
        edit.name = "Edited before opening".into();
        fake.edit_item(&accounts[1], &item.id, &edit).unwrap();
        fake.lock(&accounts[2]).unwrap();
        let known = fake.accounts().unwrap();
        let mut test = gpui::TestAppContext::single();
        test.update(|cx| {
            rbw_desktop_ui::init(cx);
            crate::backend::init(fake.clone(), cx);
            crate::clipboard::init(cx);
            crate::vault_cache::init(cx);
            crate::accounts::init(cx);
            crate::accounts::refresh(cx);
        });
        let mut form = None;
        let (_root, cx) = test.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                TransferForm::new(
                    owner,
                    Source::Item(item.id.clone(), item.name.clone()),
                    &known,
                    cx,
                )
            });
            form = Some(view.clone());
            gpui::base::Root::new(view, window, cx)
        });
        let form = form.unwrap();
        cx.run_until_parked();
        cx.update(|_, cx| {
            let view = form.read(cx);
            assert!(view.destination(cx).is_none());
            assert_eq!(view.source.name(), "Edited before opening");
            assert_eq!(
                view.owner.last_sync,
                fake.account(&accounts[1]).unwrap().last_sync
            );
            assert_eq!(view.candidates.len(), 1);
            let choice = view.account_choice.clone();
            select(choice, 1, cx);
        });
        fake.unlock_now(&accounts[2]);
        cx.update(|_, cx| crate::accounts::refresh(cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let view = form.read(cx);
            assert_eq!(view.candidates.len(), 2);
            assert_eq!(view.destination(cx).unwrap().id, accounts[0]);
            let mode = view.mode_choice.clone();
            let account = view.account_choice.clone();
            let target = view
                .candidates
                .iter()
                .position(|a| a.id == accounts[2])
                .unwrap()
                + 1;
            select(mode, 1, cx);
            select(account, target, cx);
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            form.update(cx, |view, cx| view.submit(cx));
            assert!(!form.read(cx).busy);
            assert!(fake.item(&accounts[1], &item.id).is_ok());
            let view = form.read(cx);
            let folder_index = view
                .folders
                .as_ref()
                .unwrap()
                .iter()
                .position(|f| f.id == folder.id)
                .unwrap()
                + 2;
            let choice = view.folder_choice.clone();
            select(choice, folder_index, cx);
            form.update(cx, |view, cx| {
                view.submit(cx);
                view.submit(cx);
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| assert!(form.read(cx).completed));
        let result = fake.items(&accounts[2]).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].folder.as_ref(), Some(&folder.id));
        assert!(fake.items(&accounts[0]).unwrap().is_empty());
        assert!(fake.items(&accounts[1]).unwrap().is_empty());
    }
}
