//! A single, explicitly confirmed Windows password-field replacement. The
//! destination is a specific native control, never the system input queue.
//!
//! Focus a masked, single-line Win32 Edit field, then choose Auto-Type
//! Password from the tray and confirm a login within 30 seconds. This does
//! not support web fields, protected items, username entry or submission.
//! Windows does not atomically bind the focus check to WM_SETTEXT. Addressing
//! the verified control avoids following focus elsewhere; it cannot protect
//! against a malicious recipient or handle reuse after the final check.

use std::time::{Duration, Instant};

use rbw_desktop_core::{Account, Backend, Error, ItemContent, ItemKind, ItemSummary, Secret};
use rbw_desktop_ui::ConfirmEvent;
use zeroize::Zeroizing;

#[cfg(windows)]
mod windows;

const LIFETIME: Duration = Duration::from_secs(30);

#[derive(PartialEq, Eq)]
struct Field {
    window: isize,
    control: isize,
    thread: u32,
    process: u32,
    created: u64,
    image: String,
}

pub struct Target {
    field: Field,
    captured: Instant,
}

impl Target {
    #[cfg(windows)]
    pub fn capture() -> Option<Self> {
        let captured = Instant::now();
        let field = windows::foreground()?;
        Some(Self { field, captured })
    }

    pub fn process(&self) -> &str {
        self.field.image.rsplit('\\').next().unwrap_or_default()
    }

    pub fn expired(&self) -> bool {
        self.captured.elapsed() >= LIFETIME
    }

    pub fn confirm(self, event: ConfirmEvent, active: bool) -> Option<Self> {
        (event == ConfirmEvent::Confirmed && active && !self.expired()).then_some(self)
    }

    #[cfg(windows)]
    pub fn fill(self, password: &Secret) -> bool {
        self.deliver(password, windows::restore, windows::replace)
    }

    fn deliver(
        self,
        password: &Secret,
        restore: impl FnOnce(&Field) -> Option<Field>,
        replace: impl FnOnce(isize, &[u16]) -> bool,
    ) -> bool {
        let text = password.expose();
        if self.expired() || text.is_empty() || text.chars().any(char::is_control) {
            return false;
        }
        // Preallocate so growing the buffer never frees an unwiped copy.
        let mut wide = Zeroizing::new(Vec::with_capacity(text.len() + 1));
        wide.extend(text.encode_utf16());
        wide.push(0);
        if restore(&self.field).as_ref() != Some(&self.field) || self.expired() {
            return false;
        }
        replace(self.field.control, &wide)
    }
}

pub fn password(
    backend: &dyn Backend,
    owner: &Account,
    item: &ItemSummary,
) -> rbw_desktop_core::Result<Secret> {
    if item.kind != ItemKind::Login || item.reprompt {
        return Err(Error::RepromptRequired);
    }
    let full = crate::accounts::read_from_unlocked_profile(backend, owner, |id| {
        backend.item(id, &item.id)
    })?;
    if full.id != item.id || full.data.name != item.name || full.reprompt {
        return Err(Error::Conflict);
    }
    match full.data.content {
        ItemContent::Login(login) if !login.password.expose().is_empty() => Ok(login.password),
        _ => Err(Error::NotFound),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbw_desktop_core::{FakeBackend, Server};

    fn field() -> Field {
        Field {
            window: 10,
            control: 11,
            thread: 12,
            process: 13,
            created: 14,
            image: r"C:\Synthetic\Example.exe".into(),
        }
    }

    fn target() -> Target {
        Target {
            field: field(),
            captured: Instant::now(),
        }
    }

    #[test]
    fn confirmation_needs_an_active_panel_and_a_fresh_request() {
        assert_eq!(target().process(), "Example.exe");
        assert!(target().confirm(ConfirmEvent::Cancelled, true).is_none());
        assert!(target().confirm(ConfirmEvent::Confirmed, false).is_none());
        let mut stale = target();
        stale.captured -= LIFETIME;
        assert!(stale.confirm(ConfirmEvent::Confirmed, true).is_none());
    }

    #[test]
    fn missing_or_changed_destination_never_receives_text() {
        for changed in [
            None,
            Some(Field {
                window: 20,
                ..field()
            }),
            Some(Field {
                control: 21,
                ..field()
            }),
            Some(Field {
                thread: 22,
                ..field()
            }),
            Some(Field {
                process: 23,
                ..field()
            }),
            Some(Field {
                created: 24,
                ..field()
            }),
            Some(Field {
                image: r"C:\Other\Example.exe".into(),
                ..field()
            }),
        ] {
            assert!(!target().deliver(
                &Secret::new("synthetic".to_string()),
                |_| changed,
                |_, _| panic!("changed target received text"),
            ));
        }
    }

    #[test]
    fn expired_or_invalid_input_never_activates_a_window() {
        for text in ["", "a\0b", "a\tb", "a\nb", "synthetic"] {
            let mut request = target();
            if text == "synthetic" {
                request.captured -= LIFETIME;
            }
            assert!(!request.deliver(
                &Secret::new(text.to_string()),
                |_| panic!("unexpected activation"),
                |_, _| panic!("unexpected write"),
            ));
        }
    }

    #[test]
    fn confirmed_unicode_replacement_is_bound_to_the_field_and_reports_failure() {
        for success in [true, false] {
            let request = target().confirm(ConfirmEvent::Confirmed, true).unwrap();
            let result = request.deliver(
                &Secret::new("synthetic 🦊".to_string()),
                |_| Some(field()),
                |control, wide| {
                    assert_eq!(control, field().control);
                    assert!(wide.iter().copied().eq("synthetic 🦊\0".encode_utf16()));
                    success
                },
            );
            assert_eq!(result, success);
        }
    }

    #[test]
    fn rejects_protected_changed_or_locked_logins() {
        let fake = FakeBackend::empty();
        let id = fake
            .add_account(&Server::BitwardenCom, "test@example.invalid")
            .unwrap();
        fake.unlock_now(&id);
        fake.add_logins(&id, 1);
        let owner = fake.account(&id).unwrap();
        let mut item = fake.items(&id).unwrap().remove(0);
        assert!(password(&fake, &owner, &item).is_ok());
        item.reprompt = true;
        assert!(password(&fake, &owner, &item).is_err());
        item.reprompt = false;
        item.name.push('x');
        assert!(password(&fake, &owner, &item).is_err());
        item.name.pop();
        fake.lock(&id).unwrap();
        assert!(password(&fake, &owner, &item).is_err());
    }
}
