//! All reads, validation and writes run under the same demo state lock.
use super::{FakeAccount, State, summary};
use crate::{
    Account, Error, Folder, FolderId, Item, ItemId, ItemSummary, LockState, Result, TransferMode,
};
use std::time::SystemTime;

impl State {
    fn transfer_accounts(&mut self, source: &Account, destination: &Account) -> Result<()> {
        if source.id == destination.id
            || (source.server == destination.server
                && source
                    .email
                    .as_deref()
                    .zip(destination.email.as_deref())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
        {
            return Err(Error::Conflict);
        }
        for snapshot in [source, destination] {
            let current = self.unlocked(&snapshot.id)?;
            if snapshot.state != LockState::Unlocked
                || Some(current.email.as_str()) != snapshot.email.as_deref()
                || current.server != snapshot.server
            {
                return Err(Error::Conflict);
            }
        }
        // The confirmation holds the source snapshot. All demo mutations advance
        // last_sync. Only the confirmed version may cross the account boundary.
        if self.account_mut(&source.id)?.last_sync != source.last_sync {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) fn transfer_item(
        &mut self,
        mode: TransferMode,
        source: &Account,
        id: &ItemId,
        destination: &Account,
        folder: Option<&FolderId>,
    ) -> Result<ItemSummary> {
        self.transfer_accounts(source, destination)?;
        let item = transferable(self.account_mut(&source.id)?.item_mut(id)?)?;
        let target = self.account_mut(&destination.id)?;
        if let Some(id) = folder
            && !target.folders.iter().any(|folder| folder.id == *id)
        {
            return Err(Error::NotFound);
        }
        let target_id = ItemId(self.new_id());
        let saved = self
            .account_mut(&destination.id)?
            .insert_copy(item, target_id, folder);
        if mode == TransferMode::Move {
            self.account_mut(&source.id)?
                .remove_transferred_items(|item| item.id == *id);
        }
        Ok(saved)
    }

    pub(super) fn transfer_folder(
        &mut self,
        mode: TransferMode,
        source: &Account,
        id: &FolderId,
        destination: &Account,
    ) -> Result<Folder> {
        self.transfer_accounts(source, destination)?;
        let origin = self.account_mut(&source.id)?;
        let name = origin
            .folders
            .iter()
            .find(|folder| &folder.id == id)
            .ok_or(Error::NotFound)?
            .name
            .clone();
        let items = origin
            .items
            .iter()
            .filter(|item| item.data.folder.as_ref() == Some(id))
            .map(transferable)
            .collect::<Result<Vec<_>>>()?;
        if self
            .account_mut(&destination.id)?
            .folders
            .iter()
            .any(|folder| folder.name == name)
        {
            return Err(Error::FolderExists);
        }
        let folder = Folder {
            id: FolderId(self.new_id()),
            name,
        };
        let copies: Vec<_> = items
            .into_iter()
            .map(|item| (ItemId(self.new_id()), item))
            .collect();
        let target = self.account_mut(&destination.id)?;
        target.folders.push(folder.clone());
        target.mark_changed();
        for (id, item) in copies {
            target.insert_copy(item, id, Some(&folder.id));
        }
        if mode == TransferMode::Move {
            let origin = self.account_mut(&source.id)?;
            origin.remove_transferred_items(|item| item.data.folder.as_ref() == Some(id));
            origin.folders.retain(|folder| folder.id != *id);
        }
        Ok(folder)
    }
}

fn transferable(item: &Item) -> Result<Item> {
    if !item.editable || item.organization.is_some() {
        return Err(Error::ReadOnly);
    }
    if item.reprompt {
        return Err(Error::RepromptRequired);
    }
    Ok(item.clone())
}

impl FakeAccount {
    fn remove_transferred_items(&mut self, remove: impl Fn(&Item) -> bool) {
        self.items.retain(|item| {
            if remove(item) {
                self.modified.remove(&item.id);
                self.unlocked_items.remove(&item.id);
                self.recent.retain(|id| id != &item.id);
                false
            } else {
                true
            }
        });
        self.mark_changed();
    }

    fn insert_copy(
        &mut self,
        mut item: Item,
        id: ItemId,
        folder: Option<&FolderId>,
    ) -> ItemSummary {
        let now = SystemTime::now();
        item.id = id.clone();
        item.data.revision = None;
        item.data.folder = folder.cloned();
        let saved = summary(&item, now);
        self.items.push(item);
        self.modified.insert(id, now);
        self.mark_changed();
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Backend, FakeBackend, ItemContent, ItemData, ItemKind, Login, Operation, Passkey, Secret,
        Server,
    };

    fn accounts(backend: &FakeBackend) -> Vec<Account> {
        backend
            .add_account(&Server::BitwardenEu, "third@example.test")
            .unwrap();
        for account in backend.accounts().unwrap() {
            backend.unlock_now(&account.id);
        }
        backend.accounts().unwrap()
    }

    fn note(backend: &FakeBackend, owner: &Account, folder: Option<&FolderId>) -> ItemSummary {
        let mut data = ItemData::new(ItemKind::SecureNote);
        data.name = "same name".into();
        data.folder = folder.cloned();
        backend.create_item(&owner.id, &data).unwrap()
    }

    #[test]
    fn both_modes_preserve_private_data_favorite_and_chosen_target_folder() {
        for mode in [TransferMode::Copy, TransferMode::Move] {
            let backend = FakeBackend::new();
            let accounts = accounts(&backend);
            let source = &accounts[0];
            let destination = &accounts[2];
            let folder = backend
                .create_folder(&destination.id, "Destination")
                .unwrap();
            let entry = note(&backend, source, None);
            backend.set_favorite(&source.id, &entry.id, true).unwrap();
            let unrelated = note(&backend, &accounts[1], None);
            let snapshot = backend
                .prepare_transfer(source, crate::TransferSelection::Item(&entry.id.0))
                .unwrap();
            let mut expected = backend.item(&source.id, &entry.id).unwrap();
            let saved = backend
                .transfer_item_between_accounts(
                    mode,
                    &snapshot,
                    &entry.id,
                    destination,
                    Some(&folder.id),
                )
                .unwrap();
            assert_ne!(saved.id, entry.id);
            expected.id = saved.id.clone();
            expected.data.folder = Some(folder.id);
            expected.data.revision = None;
            assert_eq!(backend.item(&destination.id, &saved.id).unwrap(), expected);
            assert!(backend.item(&accounts[1].id, &unrelated.id).is_ok());
            assert_eq!(
                backend.item(&source.id, &entry.id).is_ok(),
                mode == TransferMode::Copy
            );
        }
    }

    #[test]
    fn copying_an_item_rejects_an_edit_after_confirmation() {
        let backend = FakeBackend::new();
        let accounts = accounts(&backend);
        let source = &accounts[0];
        let destination = &accounts[2];
        let entry = note(&backend, source, None);
        let confirmed = backend
            .prepare_transfer(source, crate::TransferSelection::Item(&entry.id.0))
            .unwrap();
        let mut edited = backend.item(&source.id, &entry.id).unwrap().data;
        edited.name = "edited after confirmation".into();
        backend.edit_item(&source.id, &entry.id, &edited).unwrap();

        assert_eq!(
            backend.transfer_item_between_accounts(
                TransferMode::Copy,
                &confirmed,
                &entry.id,
                destination,
                None
            ),
            Err(Error::Conflict)
        );
        assert!(backend.items(&destination.id).unwrap().is_empty());
        assert_eq!(backend.item(&source.id, &entry.id).unwrap().data, edited);
    }

    #[test]
    fn copying_a_folder_rejects_a_member_added_after_confirmation() {
        let backend = FakeBackend::new();
        let accounts = accounts(&backend);
        let source = &accounts[0];
        let destination = &accounts[2];
        let folder = backend.create_folder(&source.id, "Synthetic").unwrap();
        note(&backend, source, Some(&folder.id));
        let confirmed = backend
            .prepare_transfer(source, crate::TransferSelection::Folder(&folder.id.0))
            .unwrap();
        let added = note(&backend, source, Some(&folder.id));

        assert_eq!(
            backend.transfer_folder_between_accounts(
                TransferMode::Copy,
                &confirmed,
                &folder.id,
                destination
            ),
            Err(Error::Conflict)
        );
        assert!(backend.folders(&destination.id).unwrap().is_empty());
        assert!(backend.items(&destination.id).unwrap().is_empty());
        assert!(backend.item(&source.id, &added.id).is_ok());
    }

    #[test]
    fn folder_move_aborts_before_creating_target_on_error_or_changed_membership() {
        let backend = FakeBackend::new();
        let accounts = accounts(&backend);
        let source = &accounts[0];
        let destination = &accounts[1];
        let folder = backend.create_folder(&source.id, "Synthetic").unwrap();
        let first = note(&backend, source, Some(&folder.id));
        let stale = backend
            .prepare_transfer(source, crate::TransferSelection::Folder(&folder.id.0))
            .unwrap();
        let second = note(&backend, source, Some(&folder.id));
        let move_folder = |snapshot: &crate::TransferSnapshot| {
            backend.transfer_folder_between_accounts(
                TransferMode::Move,
                snapshot,
                &folder.id,
                destination,
            )
        };
        assert_eq!(move_folder(&stale), Err(Error::Conflict));
        let snapshot = backend
            .prepare_transfer(source, crate::TransferSelection::Folder(&folder.id.0))
            .unwrap();
        backend.fail(Operation::TransferBetweenAccounts, Error::Offline);
        assert_eq!(move_folder(&snapshot), Err(Error::Offline));
        backend.succeed(Operation::TransferBetweenAccounts);
        backend
            .state()
            .account_mut(&source.id)
            .unwrap()
            .item_mut(&second.id)
            .unwrap()
            .reprompt = true;
        assert_eq!(move_folder(&snapshot), Err(Error::RepromptRequired));
        assert!(
            backend
                .folders(&destination.id)
                .unwrap()
                .iter()
                .all(|f| f.name != folder.name)
        );
        assert!(backend.item(&source.id, &first.id).is_ok());
        assert_eq!(
            backend
                .items(&source.id)
                .unwrap()
                .iter()
                .filter(|i| i.folder.as_ref() == Some(&folder.id))
                .count(),
            2
        );
    }

    #[test]
    fn copied_folder_has_distinct_ids_and_collision_keeps_source() {
        let backend = FakeBackend::new();
        let accounts = accounts(&backend);
        let source = &accounts[0];
        let destination = &accounts[2];
        let folder = backend.create_folder(&source.id, "Synthetic").unwrap();
        let entry = note(&backend, source, Some(&folder.id));
        let snapshot = backend
            .prepare_transfer(source, crate::TransferSelection::Folder(&folder.id.0))
            .unwrap();
        let copied = backend
            .transfer_folder_between_accounts(
                TransferMode::Copy,
                &snapshot,
                &folder.id,
                destination,
            )
            .unwrap();
        assert_ne!(copied.id, folder.id);
        let target_items = backend.items(&destination.id).unwrap();
        assert!(
            target_items
                .iter()
                .any(|i| i.folder.as_ref() == Some(&copied.id) && i.id != entry.id)
        );
        assert_eq!(
            backend.transfer_folder_between_accounts(
                TransferMode::Move,
                &snapshot,
                &folder.id,
                destination
            ),
            Err(Error::FolderExists)
        );
        assert!(backend.item(&source.id, &entry.id).is_ok());
        let third = &accounts[1];
        let moved = backend
            .transfer_folder_between_accounts(TransferMode::Move, &snapshot, &folder.id, third)
            .unwrap();
        assert!(
            backend
                .items(&third.id)
                .unwrap()
                .iter()
                .any(|i| i.folder.as_ref() == Some(&moved.id))
        );
        assert_eq!(backend.item(&source.id, &entry.id), Err(Error::NotFound));
        assert!(!backend.folders(&source.id).unwrap().contains(&folder));
    }

    #[test]
    fn changed_account_identity_locked_destination_and_shared_records_are_rejected() {
        let backend = FakeBackend::new();
        let accounts = accounts(&backend);
        let source = &accounts[0];
        let destination = &accounts[2];
        let entry = note(&backend, source, None);
        let snapshot = backend
            .prepare_transfer(source, crate::TransferSelection::Item(&entry.id.0))
            .unwrap();
        let copy = |target: &Account| {
            backend.transfer_item_between_accounts(
                TransferMode::Copy,
                &snapshot,
                &entry.id,
                target,
                None,
            )
        };
        let mut changed = destination.clone();
        changed.email = source.email.clone();
        assert_eq!(copy(&changed), Err(Error::Conflict));
        backend.lock(&destination.id).unwrap();
        assert_eq!(copy(destination), Err(Error::Locked));
        backend.unlock_now(&destination.id);
        backend
            .state()
            .account_mut(&source.id)
            .unwrap()
            .item_mut(&entry.id)
            .unwrap()
            .organization = Some("shared".into());
        assert_eq!(copy(destination), Err(Error::ReadOnly));
        assert!(backend.items(&destination.id).unwrap().is_empty());
    }

    #[test]
    fn both_modes_preserve_login_passkeys() {
        for mode in [TransferMode::Copy, TransferMode::Move] {
            let backend = FakeBackend::new();
            let accounts = accounts(&backend);
            let source = &accounts[0];
            let destination = &accounts[2];
            let passkey = Passkey {
                credential_id: "b64.credential-id".into(),
                key_type: "public-key".into(),
                key_algorithm: "ECDSA".into(),
                key_curve: "P-256".into(),
                private_key: Secret::new("pk-secret"),
                rp_id: "example.test".into(),
                user_handle: Some("dXNlcg".into()),
                user_name: Some("alice@example.test".into()),
                counter: "1".into(),
                rp_name: Some("Example".into()),
                user_display_name: Some("Alice".into()),
                discoverable: "true".into(),
                creation_date: "2026-01-01T00:00:00Z".into(),
            };
            let mut data = ItemData::new(ItemKind::Login);
            data.name = "Passkey login".into();
            data.content = ItemContent::Login(Login {
                username: "alice@example.test".into(),
                password: Secret::new("hunter2"),
                passkeys: Some(vec![passkey.clone()]),
                ..Login::default()
            });
            let entry = backend.create_item(&source.id, &data).unwrap();
            let snapshot = backend
                .prepare_transfer(source, crate::TransferSelection::Item(&entry.id.0))
                .unwrap();
            let mut expected = backend.item(&source.id, &entry.id).unwrap();
            let saved = backend
                .transfer_item_between_accounts(mode, &snapshot, &entry.id, destination, None)
                .unwrap();

            assert_eq!(
                saved.passkeys,
                vec![Passkey {
                    private_key: Secret::default(),
                    ..passkey.clone()
                }]
            );
            assert!(saved.passkeys[0].private_key.is_empty());

            expected.id = saved.id.clone();
            expected.data.revision = None;
            let transferred = backend.item(&destination.id, &saved.id).unwrap();
            assert_eq!(transferred, expected);
            let ItemContent::Login(login) = &transferred.data.content else {
                panic!("expected login item");
            };
            assert_eq!(
                login.passkeys.as_deref(),
                Some(std::slice::from_ref(&passkey))
            );
            assert!(!login.passkeys.as_ref().unwrap()[0].private_key.is_empty());
            assert_eq!(
                backend.item(&source.id, &entry.id).is_ok(),
                mode == TransferMode::Copy
            );
        }
    }
}
