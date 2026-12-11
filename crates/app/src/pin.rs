//! The PIN that unlocks accounts in place of their master passwords, kept
//! by [`PinStore`]. Once the PIN is set or entered, its key stays in memory
//! until the app quits, so that an account unlocked with its password joins
//! it then. Accounts the PIN unlocks lock keeping their session.

use std::sync::Arc;

use gpui::{App, Global, Task};
use rbw_desktop_core::{AccountId, Backend, Error, LockState, PinKey, PinStore, Result, Secret};

use crate::accounts::{self, Accounts};
use crate::backend;

#[derive(Default)]
struct Pin {
    store: Option<Arc<PinStore>>,
    key: Option<Arc<PinKey>>,
    /// The profiles the PIN unlocks, as last read.
    covered: Vec<String>,
}

impl Global for Pin {}

/// Reads the PIN of this computer's account; the demo and the tests have
/// none, unless a test gives one with [`use_store`].
pub fn init(cx: &mut App) {
    let store = if cfg!(test) || crate::demo::words().is_some() {
        None
    } else {
        rbw_desktop_core::pin_store().ok()
    };
    if let Some(store) = store {
        use_store(store, cx);
    }
}

pub fn use_store(store: PinStore, cx: &mut App) {
    let covered = store.accounts();
    cx.set_global(Pin {
        store: Some(Arc::new(store)),
        key: None,
        covered,
    });
}

fn pin(cx: &mut App) -> &mut Pin {
    cx.default_global::<Pin>()
}

fn reread(cx: &mut App) {
    let pin = pin(cx);
    pin.covered = pin
        .store
        .as_ref()
        .map(|store| store.accounts())
        .unwrap_or_default();
    cx.refresh_windows();
}

/// Whether this computer can have a PIN.
pub fn available(cx: &App) -> bool {
    cx.try_global::<Pin>()
        .is_some_and(|pin| pin.store.is_some())
}

pub fn is_set(cx: &App) -> bool {
    cx.try_global::<Pin>()
        .and_then(|pin| pin.store.as_ref())
        .is_some_and(|store| store.is_set())
}

/// Whether the PIN unlocks the account.
pub fn covers(account: &AccountId, cx: &App) -> bool {
    cx.try_global::<Pin>().is_some_and(|pin| {
        pin.covered
            .iter()
            .any(|profile| profile == account.profile())
    })
}

/// How many accounts the PIN unlocks.
pub fn count(cx: &App) -> usize {
    cx.try_global::<Pin>().map_or(0, |pin| pin.covered.len())
}

/// Makes `secret` the PIN, for every account unlocked now.
pub fn set(secret: Secret, cx: &mut App) -> Task<Result<()>> {
    let Some(store) = pin(cx).store.clone() else {
        return Task::ready(Err(Error::NoPin));
    };
    let unlocked: Vec<AccountId> = Accounts::global(cx)
        .read(cx)
        .list()
        .iter()
        .filter(|account| account.state == LockState::Unlocked)
        .map(|account| account.id.clone())
        .collect();
    let call = backend::call(cx, move |backend| {
        let key = store.set(&secret)?;
        // one that can't join is unlocked with its password, as before
        for account in &unlocked {
            if let Err(error) = seal(backend, &store, &key, account) {
                log::warn!("the PIN can't unlock the account: {error}");
            }
        }
        Ok((key, ()))
    });
    finish(call, cx)
}

/// Unlocks every account the PIN unlocks, and says which failed and how.
/// Fails with the first error when none unlocks, and with
/// [`Error::WrongPin`] or [`Error::NoPin`] as [`PinStore::open`] does.
pub fn unlock(secret: Secret, cx: &mut App) -> Task<Result<Vec<(AccountId, Error)>>> {
    let Some(store) = pin(cx).store.clone() else {
        return Task::ready(Err(Error::NoPin));
    };
    let call = backend::call(cx, move |backend| {
        let key = store.open(&secret)?;
        let mut failed = vec![];
        let mut unlocked = false;
        for profile in store.accounts() {
            let account = AccountId::new(profile.clone());
            let result = match store.unseal(&key, &profile) {
                Some(session) => backend.unlock_with_session(&account, &session),
                None => Err(Error::SessionInvalid),
            };
            match result {
                Ok(()) => unlocked = true,
                // the password changed, or the account went
                Err(Error::SessionInvalid | Error::NotSignedIn | Error::AccountNotFound) => {
                    store.forget(&profile)?;
                }
                Err(error) => failed.push((account, error)),
            }
        }
        if unlocked {
            Ok((key, failed))
        } else {
            Err(failed
                .into_iter()
                .next()
                .map_or(Error::NoPin, |(_, error)| error))
        }
    });
    let task = finish(call, cx);
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(accounts::refresh);
        result
    })
}

/// Has the PIN unlock an account just unlocked with its password, once
/// the PIN was set or entered while the app runs.
pub fn join(account: &AccountId, cx: &mut App) {
    let pin = pin(cx);
    let (Some(store), Some(key)) = (pin.store.clone(), pin.key.clone()) else {
        return;
    };
    let account = account.clone();
    let call = backend::call(cx, move |backend| seal(backend, &store, &key, &account));
    cx.spawn(async move |cx| {
        if let Err(error) = call.await {
            log::warn!("the PIN can't unlock the account: {error}");
        }
        cx.update(reread);
    })
    .detach();
}

/// Locks the account, keeping its session where the PIN unlocks it.
pub fn lock(
    account: AccountId,
    cx: &App,
) -> impl FnOnce(&dyn Backend) -> Result<()> + Send + use<> {
    let keep = covers(&account, cx);
    move |backend| {
        // an rbw without --keep-session still locks
        if keep && backend.lock_keeping_session(&account).is_ok() {
            return Ok(());
        }
        backend.lock(&account)
    }
}

/// Forgets an account signed out of.
pub fn forget(account: &AccountId, cx: &mut App) {
    if let Some(store) = pin(cx).store.clone() {
        if let Err(error) = store.forget(account.profile()) {
            log::warn!("{error}");
        }
        reread(cx);
    }
}

/// Removes the PIN; the master passwords unlock again.
pub fn remove(cx: &mut App) -> Result<()> {
    let pin = pin(cx);
    pin.key = None;
    let removed = pin.store.as_ref().map_or(Ok(()), |store| store.remove());
    reread(cx);
    removed
}

fn seal(backend: &dyn Backend, store: &PinStore, key: &PinKey, account: &AccountId) -> Result<()> {
    let session = backend.new_session(account)?;
    store.seal(key, account.profile(), &session)
}

/// Keeps the key once `call` gives it.
fn finish<T: 'static>(call: Task<Result<(PinKey, T)>>, cx: &mut App) -> Task<Result<T>> {
    cx.spawn(async move |cx| {
        let result = call.await;
        cx.update(|cx| {
            let result = result.map(|(opened, done)| {
                pin(cx).key = Some(Arc::new(opened));
                done
            });
            // too many wrong ones removed it
            if matches!(result, Err(Error::NoPin)) {
                pin(cx).key = None;
            }
            reread(cx);
            result
        })
    })
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use rbw_desktop_core::FakeBackend;

    use super::*;

    #[gpui::test]
    async fn the_pin_unlocks_what_it_joined(cx: &mut gpui::TestAppContext) {
        let fake = Arc::new(FakeBackend::new());
        let ids: Vec<AccountId> = fake.accounts().unwrap().into_iter().map(|a| a.id).collect();
        fake.unlock_now(&ids[0]);
        let dir = std::env::temp_dir().join(format!("rbw-desktop-app-pin-{}", rand_suffix()));
        cx.update(|cx| {
            crate::backend::init(fake.clone(), cx);
            crate::accounts::init(cx);
            use_store(PinStore::new(&dir), cx);
        });
        cx.run_until_parked();

        cx.update(|cx| set(Secret::new("123456"), cx))
            .await
            .unwrap();
        assert!(cx.update(|cx| covers(&ids[0], cx) && !covers(&ids[1], cx)));

        // One unlocked with its password joins.
        fake.unlock(&ids[1], &Secret::new(FakeBackend::PASSWORD))
            .unwrap();
        cx.update(|cx| join(&ids[1], cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| covers(&ids[1], cx)));

        for id in &ids {
            let lock = cx.update(|cx| lock(id.clone(), cx));
            lock(fake.as_ref()).unwrap();
        }
        assert_eq!(
            cx.update(|cx| unlock(Secret::new("654321"), cx)).await,
            Err(Error::WrongPin { left: 4 })
        );
        cx.update(|cx| unlock(Secret::new("123456"), cx))
            .await
            .unwrap();
        for account in fake.accounts().unwrap() {
            assert_eq!(account.state, LockState::Unlocked);
        }

        // Locked without keeping its session, an account drops out.
        fake.lock(&ids[1]).unwrap();
        fake.lock_keeping_session(&ids[0]).unwrap();
        cx.update(|cx| unlock(Secret::new("123456"), cx))
            .await
            .unwrap();
        assert!(cx.update(|cx| covers(&ids[0], cx) && !covers(&ids[1], cx)));

        cx.update(remove).unwrap();
        assert!(!cx.update(|cx| is_set(cx)));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn rand_suffix() -> String {
        format!(
            "{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
    }
}
