//! The allowlisted JSON returned by `rbw organization`. No local directory cache.

use super::{RbwBackend, Wait};
use crate::{Account, AccountId, Backend as _, Error, LockState, Result};
use serde::Deserialize;

pub trait OrganizationAdmin {
    fn organizations(&self, account: &AccountId) -> Result<Profile>;
    fn members(&self, account: &AccountId, organization: &str) -> Result<Vec<Member>>;
    fn collections(&self, account: &AccountId, organization: &str) -> Result<Vec<Collection>>;
    fn change_access(&self, account: &Account, confirmed: &AccessChange) -> Result<()>;
}

#[derive(Deserialize)]
pub struct Profile {
    pub id: String,
    pub organizations: Vec<Organization>,
}

#[derive(Clone, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub role: i32,
    pub status: i32,
    pub enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: String,
    pub user_id: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub role: i32,
    pub status: i32,
}

#[derive(Deserialize)]
pub struct Collection {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Revoke,
    Restore,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AccessChange {
    actor: String,
    organization: String,
    membership: String,
    user: String,
    access: Access,
}

impl Organization {
    pub fn can_administer(&self) -> bool {
        self.enabled && self.status == 2 && matches!(self.role, 0 | 1)
    }

    /// The CLI checks fresh server data again after confirmation.
    pub fn change_for(&self, actor: &str, member: &Member) -> Option<AccessChange> {
        let user = member.user_id.as_ref()?;
        if !self.can_administer()
            || member.role != 2
            || user.eq_ignore_ascii_case(actor)
            || member.email.as_deref().is_none_or(|email| email.trim().is_empty())
        {
            return None;
        }
        let access = match member.status {
            2 => Access::Revoke,
            -1 => Access::Restore,
            _ => return None,
        };
        Some(AccessChange {
            actor: actor.to_owned(),
            organization: self.id.clone(),
            membership: member.id.clone(),
            user: user.clone(),
            access,
        })
    }
}

impl AccessChange {
    pub fn access(&self) -> Access {
        self.access
    }

    fn arguments(&self) -> [&str; 9] {
        let verb = match self.access {
            Access::Revoke => "revoke",
            Access::Restore => "restore",
        };
        [
            "organization", verb, &self.organization, &self.membership,
            "--user-id", &self.user, "--actor-id", &self.actor, "--confirm",
        ]
    }
}

impl OrganizationAdmin for RbwBackend {
    fn organizations(&self, account: &AccountId) -> Result<Profile> {
        self.json(account, &["organization", "list"], None, Wait::Network)
    }

    fn members(&self, account: &AccountId, organization: &str) -> Result<Vec<Member>> {
        self.json(account, &["organization", "members", "--", organization], None, Wait::Network)
    }

    fn collections(&self, account: &AccountId, organization: &str) -> Result<Vec<Collection>> {
        self.json(account, &["organization", "collections", "--", organization], None, Wait::Network)
    }

    fn change_access(&self, account: &Account, confirmed: &AccessChange) -> Result<()> {
        let now = self.account(&account.id)?;
        if now.state != LockState::Unlocked || now.email != account.email || now.server != account.server {
            return Err(Error::Locked);
        }
        self.run(&account.id, &confirmed.arguments(), Wait::Network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_is_scoped_to_the_shown_actor_and_ordinary_member() {
        let mut org: Organization = serde_json::from_str(
            r#"{"id":"org","name":"Example","type":1,"status":2,"enabled":true}"#,
        ).unwrap();
        let mut member: Member = serde_json::from_str(
            r#"{"id":"membership","userId":"other","email":"a@example.invalid","type":2,"status":2}"#,
        ).unwrap();
        let change = org.change_for("actor", &member).unwrap();
        assert_eq!(change.arguments(), [
            "organization", "revoke", "org", "membership", "--user-id", "other",
            "--actor-id", "actor", "--confirm",
        ]);
        assert!(org.change_for("OTHER", &member).is_none());
        member.status = 1;
        assert!(org.change_for("actor", &member).is_none());
        member.status = -1;
        assert_eq!(org.change_for("actor", &member).unwrap().arguments()[1], "restore");
        member.role = 0;
        assert!(org.change_for("actor", &member).is_none());
        member.role = 2;
        org.enabled = false;
        assert!(org.change_for("actor", &member).is_none());
    }
}
