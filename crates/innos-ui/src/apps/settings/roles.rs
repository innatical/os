use std::collections::BTreeSet;

use api::{Grant, OrganizationRole, Person, Role};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::people::{Action, field, hint};
use crate::{
    data::{self, Query},
    dialog,
    errors::error_text,
    parts::problem,
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon, icon_button},
};

fn explain(permission: &str) -> (&str, &'static str) {
    match permission {
        "see" => ("See", "What's running, how it's doing, and past deploys."),
        "logs" => ("Read logs", "What services and jobs print."),
        "deploy" => ("Deploy", "Plan, deploy, roll back and approve."),
        "operate" => (
            "Operate",
            "Start, stop, restart and move services, run jobs, and dismiss alerts.",
        ),
        "secrets" => ("Set secrets", "Set and delete secrets, without reading them."),
        "reveal" => ("Read passwords", "Database addresses with their passwords."),
        "query" => ("Query databases", "Browse and change what's in databases."),
        "backups" => ("Back up", "See backups and make new ones."),
        "restore" => ("Restore", "Go back to a backup or an earlier moment."),
        "exec" => ("Run commands", "Open a shell inside a service."),
        "traffic" => ("Manage traffic", "Entry servers, tunnels and certificates."),
        "servers" => ("Manage servers", "Updates, packages, disks and restarts."),
        "people" => ("Manage people", "Add people and give out roles they have themselves."),
        "audit" => ("Read the audit log", "Who did what, on every server."),
        other => (other, ""),
    }
}

pub(super) fn describe(grants: &[Grant]) -> String {
    grants
        .iter()
        .map(|grant| match &grant.project {
            Some(project) => format!("{} on {project}", grant.role),
            None => grant.role.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

const EVERYWHERE: &str = "";

/// The role and project someone is about to give.
pub(super) struct Choice {
    pub role: SharedString,
    project: SharedString,
    open: Option<&'static str>,
}

impl Choice {
    pub fn new(role: &'static str) -> Self {
        Self {
            role: role.into(),
            project: EVERYWHERE.into(),
            open: None,
        }
    }

    pub fn grant(&self) -> Grant {
        Grant {
            role: self.role.to_string(),
            project: (self.project != EVERYWHERE).then(|| self.project.to_string()),
        }
    }
}

pub(super) trait Chooses: Sized + 'static {
    fn choice(&mut self) -> &mut Choice;

    fn selects(
        &mut self,
        first: Option<(&'static str, &'static str)>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let text = |text: &str| SharedString::from(text.to_owned());
        let roles = data::query::<data::Roles>(cx).read(cx).data.clone();
        let projects = data::query::<data::Projects>(cx).read(cx).data.clone();
        let mut names: Vec<(SharedString, SharedString)> =
            first.iter().map(|(value, label)| (text(value), text(label))).collect();
        names.extend(
            roles
                .iter()
                .flat_map(|known| &known.roles)
                .map(|role| (text(&role.name), text(&role.name))),
        );
        let mut places = vec![(text(EVERYWHERE), text("Whole cluster"))];
        places.extend(projects.iter().flatten().map(|name| (text(name), text(name))));
        let choice = self.choice();
        let mut row = div().flex().flex_wrap().items_center().gap_2();
        for (id, options, value) in [
            ("choose-role", names, choice.role.clone()),
            ("choose-project", places, choice.project.clone()),
        ] {
            let mut select = Select::new(id, options, value);
            select.open = choice.open == Some(id);
            select.width = 180.;
            select.height = 36.;
            let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
            row = row.child(select.render(
                theme,
                move |open, _, cx| {
                    let _ = toggle.update(cx, |this, cx| {
                        this.choice().open = open.then_some(id);
                        cx.notify();
                    });
                },
                move |value, _, cx| {
                    let _ = pick.update(cx, |this, cx| {
                        let choice = this.choice();
                        choice.open = None;
                        match id {
                            "choose-role" => choice.role = value,
                            _ => choice.project = value,
                        }
                        cx.notify();
                    });
                },
            ));
        }
        row.into_any_element()
    }
}

#[derive(Clone)]
pub(super) enum Receiver {
    Person(Person),
    Organization(OrganizationRole),
}

pub(super) struct GiveRoles {
    to: Receiver,
    grants: Vec<Grant>,
    choice: Choice,
    pending: bool,
    problem: Option<SharedString>,
}

impl GiveRoles {
    pub fn new(to: Receiver, grants: Vec<Grant>, cx: &mut Context<Self>) -> Self {
        data::watch::<data::Roles, _>(cx);
        data::watch::<data::Projects, _>(cx);
        Self {
            to,
            grants,
            choice: Choice::new("viewer"),
            pending: false,
            problem: None,
        }
    }
}

impl Action for GiveRoles {
    fn state(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl Chooses for GiveRoles {
    fn choice(&mut self) -> &mut Choice {
        &mut self.choice
    }
}

impl Render for GiveRoles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut rows = div()
            .flex()
            .flex_col()
            .rounded_2xl()
            .border_1()
            .border_color(theme.foreground.alpha(0.1));
        for (i, grant) in self.grants.iter().enumerate() {
            let gone = grant.clone();
            let place = grant.project.clone().unwrap_or_else(|| "Whole cluster".into());
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .when(i > 0, |el| {
                        el.border_t_1().border_color(theme.foreground.alpha(0.1))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(div().font_weight(FontWeight::MEDIUM).child(grant.role.clone()))
                            .child(hint(place, &theme)),
                    )
                    .child(
                        icon_button(SharedString::from(format!("take-{i}")), "trash", &theme)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.grants.retain(|grant| *grant != gone);
                                cx.notify();
                            })),
                    ),
            );
        }
        let add = button("add-role", "Add", Variant::Outline, Size::Small, &theme).on_click(
            cx.listener(|this, _, _, cx| {
                let grant = this.choice.grant();
                if !this.grants.contains(&grant) {
                    this.grants.push(grant);
                }
                cx.notify();
            }),
        );
        let list = match self.grants.is_empty() {
            true => hint("No roles yet.", &theme).into_any_element(),
            false => rows.into_any_element(),
        };
        let selects = self.selects(None, &theme, cx);
        let (name, lead) = match &self.to {
            Receiver::Person(person) => (
                &person.name,
                "A role can count for the whole cluster or for one project.",
            ),
            Receiver::Organization(role) => (
                &role.name,
                "Everyone with this role on innaticalCloud gets these here, and loses them when they lose it.",
            ),
        };
        dialog::card(528., &theme)
            .child(dialog::header(format!("Roles for {name}"), lead, &theme))
            .child(list)
            .child(div().flex().flex_wrap().items_center().gap_2().child(selects).child(add))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button("save-roles", "Save", Variant::Primary, Size::Default, &theme)
                    .disabled(self.pending)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.pending {
                            return;
                        }
                        let (to, grants) = (this.to.clone(), this.grants.clone());
                        this.act(cx, false, async move |api| {
                            match to {
                                Receiver::Person(person) => api.give_roles(&person.id, &grants).await,
                                Receiver::Organization(role) => {
                                    api.give_organization_roles(&role.id, &grants).await
                                }
                            }
                            .map(drop)
                        });
                    }))
                    .into_any_element(),
            ]))
    }
}

/// The roles of the server's innaticalCloud organization, with what each one gives here.
pub(super) fn organization(known: &api::Organization, theme: &Theme) -> AnyElement {
    let mut list = div()
        .flex()
        .flex_col()
        .rounded_2xl()
        .border_1()
        .border_color(theme.foreground.alpha(0.1));
    for (i, role) in known.roles.iter().enumerate() {
        let gives = match role.grants.is_empty() {
            true => "Nothing here yet".to_owned(),
            false => describe(&role.grants),
        };
        let target = role.clone();
        list = list.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .when(i > 0, |el| {
                    el.border_t_1().border_color(theme.foreground.alpha(0.1))
                })
                .child(icon("users").size_4().flex_none().text_color(theme.mist))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(div().font_weight(FontWeight::MEDIUM).child(role.name.clone()))
                        .child(hint(gives, theme)),
                )
                .child(
                    button(
                        SharedString::from(format!("organization-{}", role.id)),
                        "Roles",
                        Variant::Outline,
                        Size::Small,
                        theme,
                    )
                    .on_click(move |_, _, cx| {
                        let role = target.clone();
                        let grants = role.grants.clone();
                        let view = cx.new(|cx| {
                            GiveRoles::new(Receiver::Organization(role), grants, cx)
                        });
                        dialog::show(view, cx);
                    }),
                ),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{} on innaticalCloud", known.name)),
                )
                .child(hint(
                    "Give roles here to everyone who has a role in your organization. Who has them is managed on innaticalCloud.",
                    theme,
                )),
        )
        .child(list)
        .into_any_element()
}

struct SaveRole {
    editing: bool,
    name: Entity<TextInput>,
    note: Entity<TextInput>,
    allowed: BTreeSet<String>,
    pending: bool,
    problem: Option<SharedString>,
}

impl SaveRole {
    fn new(role: Option<Role>, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(cx).placeholder("Name, like release-manager"));
        let note = cx.new(|cx| TextInput::new(cx).placeholder("What it's for"));
        if let Some(role) = &role {
            name.update(cx, |input, cx| input.set_value(role.name.clone(), cx));
            note.update(cx, |input, cx| input.set_value(role.note.clone(), cx));
        }
        let this = cx.entity().downgrade();
        name.update(cx, |input, _| {
            input.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            editing: role.is_some(),
            name,
            note,
            allowed: role
                .map(|role| role.permissions.into_iter().collect())
                .unwrap_or_else(|| BTreeSet::from(["see".to_owned()])),
            pending: false,
            problem: None,
        }
    }
}

impl Action for SaveRole {
    fn state(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl Render for SaveRole {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let known = data::query_ref::<data::Roles>(cx)
            .map(|known| known.permissions)
            .unwrap_or_default();
        let mut grid = div().grid().grid_cols(2).gap_x_6().gap_y_3();
        for permission in known {
            let (title, detail) = explain(&permission.name);
            let on = self.allowed.contains(&permission.name);
            let always = permission.name == "see";
            let name = permission.name.clone();
            let detail = match permission.per_project {
                true => detail.to_owned(),
                false => format!("{detail} Only for the whole cluster."),
            };
            grid = grid.child(
                div()
                    .id(SharedString::from(format!("allow-{name}")))
                    .flex()
                    .items_start()
                    .gap_3()
                    .when(always, |el| el.opacity(0.5))
                    .when(!always, |el| {
                        el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                            if !this.allowed.remove(&name) {
                                this.allowed.insert(name.clone());
                            }
                            cx.notify();
                        }))
                    })
                    .child(
                        checkbox(
                            SharedString::from(format!("allow-box-{}", permission.name)),
                            on,
                            theme.primary,
                            &theme,
                        )
                        .mt(px(2.)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .child(
                                div().font_weight(FontWeight::MEDIUM).child(title.to_owned()),
                            )
                            .child(hint(detail, &theme)),
                    ),
            );
        }
        let ready = !self.name.read(cx).value().trim().is_empty() && !self.pending;
        let name = match self.editing {
            true => None,
            false => Some(field(&self.name, Some("Lowercase letters, numbers and dashes."), &theme)),
        };
        let title = match self.editing {
            true => format!("Change {}", self.name.read(cx).value()),
            false => "New role".to_owned(),
        };
        let lead = match self.editing {
            true => "Everyone and every token with this role changes right away.",
            false => "Pick what people and tokens with this role can do.",
        };
        dialog::card(640., &theme)
            .child(dialog::header(title, lead, &theme))
            .children(name)
            .child(field(&self.note, None, &theme))
            .child(grid)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button("save-role", "Save", Variant::Primary, Size::Default, &theme)
                    .disabled(!ready)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !ready {
                            return;
                        }
                        let name = this.name.read(cx).value().trim().to_owned();
                        let note = this.note.read(cx).value().trim().to_owned();
                        let allowed: Vec<String> = this.allowed.iter().cloned().collect();
                        this.act(cx, false, async move |api| {
                            api.save_role(&name, &allowed, &note).await.map(drop)
                        });
                    }))
                    .into_any_element(),
            ]))
    }
}

/// The roles there are, with the ones an admin made open to change.
pub(super) struct RoleList {
    query: Entity<Query<data::Roles>>,
    pending: bool,
    problem: Option<SharedString>,
}

impl RoleList {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            query: data::watch::<data::Roles, _>(cx),
            pending: false,
            problem: None,
        }
    }

    fn delete(&mut self, name: String, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.delete_role(&name).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                this.problem = result.err().map(|error| error_text(&error).into());
                data::refresh::<data::Roles>(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn edit(role: Option<Role>, cx: &mut App) {
    let view = cx.new(|cx| SaveRole::new(role, cx));
    dialog::show(view, cx);
}

impl Render for RoleList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(known) = self.query.read(cx).data.clone() else {
            return div().into_any_element();
        };
        let mut list = div()
            .flex()
            .flex_col()
            .rounded_2xl()
            .border_1()
            .border_color(theme.foreground.alpha(0.1));
        for (i, role) in known.roles.into_iter().enumerate() {
            let allows = role
                .permissions
                .iter()
                .map(|permission| explain(permission).0)
                .collect::<Vec<_>>()
                .join(" · ");
            let changes = (!role.built_in).then(|| {
                let (target, gone) = (role.clone(), role.name.clone());
                let this = cx.entity().downgrade();
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            SharedString::from(format!("edit-{}", role.name)),
                            "Edit",
                            Variant::Ghost,
                            Size::Small,
                            &theme,
                        )
                        .text_color(theme.mist)
                        .on_click(move |_, _, cx| edit(Some(target.clone()), cx)),
                    )
                    .child(dialog::confirm_button(
                        format!("delete-role-{}", role.name),
                        "Delete",
                        format!("Delete the {} role?", role.name),
                        "Take it away from everyone who has it first.",
                        self.pending,
                        &theme,
                        move |cx| {
                            let name = gone.clone();
                            let _ = this.update(cx, |this, cx| this.delete(name, cx));
                        },
                    ))
            });
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .when(i > 0, |el| {
                        el.border_t_1().border_color(theme.foreground.alpha(0.1))
                    })
                    .child(icon("shield-check").size_4().flex_none().text_color(theme.mist))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(div().font_weight(FontWeight::MEDIUM).child(role.name.clone()))
                            .children((!role.note.is_empty()).then(|| hint(role.note.clone(), &theme)))
                            .child(hint(allows, &theme)),
                    )
                    .children(changes),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Roles"),
                            )
                            .child(hint(
                                "What people and developer tokens can do, for the whole cluster or one project.",
                                &theme,
                            )),
                    )
                    .child(
                        button("new-role", "New role", Variant::Outline, Size::Default, &theme)
                            .on_click(|_, _, cx| edit(None, cx)),
                    ),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(list)
            .into_any_element()
    }
}
