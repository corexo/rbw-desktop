//! An on-demand directory inside each unlocked account's settings card.

use gpui::{
    AnyElement, App, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Task, Window, div, px,
};
use rbw_desktop_core::{
    Account, Error,
    organizations::{Access, AccessChange, Collection, Member, Organization, Profile},
};
use rbw_desktop_ui::{ButtonStyle, button, setting_row};

use crate::{accounts, alerts, backend};

pub struct Organizations {
    account: Account,
    view: View,
    task: Task<()>,
}

enum View {
    Closed,
    Loading,
    Failed(&'static str),
    List(Profile),
    Members(String, Organization, Vec<Member>),
    Collections(Organization, Vec<Collection>),
    Confirm(String, Organization, String, AccessChange),
}

enum Query {
    List,
    Members(String, Organization),
    Collections(Organization),
}

impl Organizations {
    pub fn new(account: Account) -> Self {
        Self {
            account,
            view: View::Closed,
            task: Task::ready(()),
        }
    }

    pub fn current(&self, cx: &App) -> bool {
        accounts::is_unlocked_profile(&self.account, cx)
            && !accounts::signing_out(&self.account.id, cx)
    }

    fn load(&mut self, query: Query, cx: &mut Context<Self>) {
        if !self.current(cx) {
            return;
        }
        self.view = View::Loading;
        cx.notify();
        let account = self.account.clone();
        self.task = backend::request_network(
            cx,
            move |backend| {
                let admin = backend.organization_admin().ok_or(Error::ReadOnly)?;
                accounts::read_from_unlocked_profile(backend, &account, |id| match query {
                    Query::List => admin.organizations(id).map(View::List),
                    Query::Members(actor, org) => {
                        let rows = admin.members(id, &org.id)?;
                        Ok(View::Members(actor, org, rows))
                    }
                    Query::Collections(org) => {
                        let rows = admin.collections(id, &org.id)?;
                        Ok(View::Collections(org, rows))
                    }
                })
            },
            |this, result, cx| {
                this.view = if this.current(cx) {
                    result.unwrap_or_else(|error| View::Failed(problem(&error)))
                } else {
                    View::Closed
                };
                cx.notify();
            },
        );
    }

    fn confirm(&mut self, expected: &AccessChange, window: &mut Window, cx: &mut Context<Self>) {
        let View::Confirm(actor, org, _, pending) = &self.view else {
            return;
        };
        if pending != expected || !self.current(cx) {
            return;
        }
        let (actor, org, confirmed) = (actor.clone(), org.clone(), pending.clone());
        let account = self.account.clone();
        self.view = View::Loading;
        cx.notify();
        self.task = backend::request_network_in(
            window,
            cx,
            move |backend| {
                backend
                    .organization_admin()
                    .ok_or(Error::ReadOnly)?
                    .change_access(&account, &confirmed)
            },
            move |this, result, window, cx| {
                if !this.current(cx) {
                    this.view = View::Closed;
                } else if let Err(error) = result {
                    this.view = View::Failed(match error {
                        Error::ReadOnly | Error::NotFound | Error::Locked => problem(&error),
                        _ => "Change not verified. Check the member list before trying again.",
                    });
                } else {
                    alerts::toast("Member access updated.", window, cx);
                    this.load(Query::Members(actor, org), cx);
                }
                cx.notify();
            },
        );
    }

    fn list(&self, profile: &Profile, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![setting_row(
            "Organizations",
            profile.organizations.is_empty().then(|| "No organizations on this account.".into()),
            button("hide-organizations").label("Hide").on_click(cx.listener(|this, _, _, cx| {
                this.view = View::Closed;
                cx.notify();
            })),
            cx,
        )];
        for org in &profile.organizations {
            let mut controls = div().flex().gap(px(6.));
            let mut details = format!("{} · {}", role(org.role), status(org.status));
            if org.can_administer() {
                let actor = profile.id.clone();
                let members = org.clone();
                let collections = org.clone();
                controls = controls
                    .child(button(ElementId::Name(format!("members-{}", org.id).into()))
                        .label("Members")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.load(Query::Members(actor.clone(), members.clone()), cx);
                        })))
                    .child(button(ElementId::Name(format!("collections-{}", org.id).into()))
                        .label("Collections")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.load(Query::Collections(collections.clone()), cx);
                        })));
            } else if !org.enabled {
                details.push_str(" · Disabled");
            } else {
                details.push_str(" · Only confirmed owners and admins can manage members here.");
            }
            rows.push(setting_row(org.name.clone(), Some(details.into()), controls, cx));
        }
        rows
    }

    fn members(
        &self,
        actor: &str,
        org: &Organization,
        members: &[Member],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = vec![self.heading(org, "Members", members.len(), cx)];
        for member in members {
            let label = member.email.as_ref()
                .or(member.name.as_ref())
                .unwrap_or(&member.id)
                .clone();
            let details = format!("{} · {}", role(member.role), status(member.status));
            let mut control = div();
            if let Some(change) = org.change_for(actor, member) {
                let actor = actor.to_owned();
                let org = org.clone();
                let target = label.clone();
                control = control.child(button(ElementId::Name(format!("access-{}", member.id).into()))
                    .label(format!("{}…", verb(change.access())))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.view = View::Confirm(actor.clone(), org.clone(), target.clone(), change.clone());
                        cx.notify();
                    })));
            }
            rows.push(setting_row(label, Some(details.into()), control, cx));
        }
        rows
    }

    fn heading(
        &self,
        org: &Organization,
        section: &str,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        setting_row(
            org.name.clone(),
            Some(format!("{section} ({count})").into()),
            button("back-to-organizations").label("Organizations").on_click(cx.listener(|this, _, _, cx| {
                this.load(Query::List, cx);
            })),
            cx,
        )
    }
}

impl Render for Organizations {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = match &self.view {
            View::Closed => vec![setting_row(
                "Organizations",
                None,
                button("show-organizations").label("Show").on_click(cx.listener(|this, _, _, cx| {
                    this.load(Query::List, cx);
                })),
                cx,
            )],
            View::Loading => vec![setting_row("Organizations", Some("Contacting server…".into()), div(), cx)],
            View::Failed(message) => vec![setting_row(
                "Organizations",
                Some((*message).into()),
                button("reload-organizations").label("Reload").on_click(cx.listener(|this, _, _, cx| {
                    this.load(Query::List, cx);
                })),
                cx,
            )],
            View::List(profile) => self.list(profile, cx),
            View::Members(actor, org, members) => self.members(actor, org, members, cx),
            View::Collections(org, collections) => {
                let mut rows = vec![self.heading(org, "Collections", collections.len(), cx)];
                for collection in collections {
                    rows.push(setting_row(collection.name.clone(), None, div(), cx));
                }
                rows
            }
            View::Confirm(actor, org, email, change) => {
                let action = verb(change.access());
                let effect = match change.access() {
                    Access::Revoke => "This blocks access without removing the member.",
                    Access::Restore => "This gives the member organization access again.",
                };
                let (actor, org, change) = (actor.clone(), org.clone(), change.clone());
                let style = match change.access() {
                    Access::Revoke => ButtonStyle::Destructive,
                    Access::Restore => ButtonStyle::Primary,
                };
                vec![
                    setting_row(
                        format!("{action} access for {email} in {}?", org.name),
                        Some(effect.into()),
                        div(),
                        cx,
                    ),
                    div().flex().justify_end().px(px(13.)).pb(px(10.)).gap(px(8.))
                        .child(button("confirm-access").label(format!("Confirm {action}"))
                            .style(style)
                            .on_click(cx.listener(move |this, _, window, cx| this.confirm(&change, window, cx))))
                        .child(button("cancel-access").label("Cancel")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load(Query::Members(actor.clone(), org.clone()), cx);
                            })))
                        .into_any_element(),
                ]
            }
        };
        let id = format!("organizations-{}", self.account.id.profile());
        div()
            .id(ElementId::Name(id.into()))
            .flex()
            .flex_col()
            .children(rows)
    }
}

fn problem(error: &Error) -> &'static str {
    match error {
        Error::ReadOnly => "Permission denied or membership changed. Reload the directory.",
        Error::NotFound => "The organization, member or server endpoint was not found.",
        Error::InvalidItem(_) => "Update rbw-ng to a version with organization commands.",
        Error::AgentIncompatible | Error::Offline | Error::Locked | Error::NotSignedIn
        | Error::Timeout => backend::describe(error),
        _ => "Directory unavailable. Check server support, sync and unlock again.",
    }
}

fn role(value: i32) -> &'static str {
    match value {
        0 => "Owner",
        1 => "Admin",
        2 => "User",
        3 => "Manager",
        4 => "Custom",
        _ => "Unknown role",
    }
}

fn status(value: i32) -> &'static str {
    match value {
        -1 => "Revoked",
        0 => "Invited",
        1 => "Accepted",
        2 => "Confirmed",
        _ => "Unknown status",
    }
}

fn verb(access: Access) -> &'static str {
    match access {
        Access::Revoke => "Revoke",
        Access::Restore => "Restore",
    }
}
