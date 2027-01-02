use api::{ApiError, Grant, NewPerson, OrganizationRole, Person};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    kit::{action, avatar, card, line, more, named, quiet},
    roles::{GiveRoles, Receiver, RoleList},
};
use crate::{
    place::pick,
    confirm::TypedName,
    data::{self, Query},
    dialog,
    errors::error_text,
    menu,
    parts::{problem, section},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox},
};

fn roles() -> Vec<(&'static str, &'static str, &'static str)> {
    let mut roles = vec![
        (
            "standard",
            "Standard",
            "Their own files and your apps.",
        ),
        ("admin", "Admin", full_control()),
    ];
    if !crate::place::desktop() {
        roles.insert(
            1,
            (
                "limited",
                "Limited",
                "Only what their roles allow. Give them one next.",
            ),
        );
    }
    roles
}

fn full_control() -> &'static str {
    pick(
        "Full control of this server, like you.",
        "Full control of this computer, like you.",
    )
}

pub fn suggest_name(email: &str) -> String {
    let name: String = email
        .split('@')
        .next()
        .unwrap_or("")
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let name = match name.chars().next() {
        Some(c) if c.is_ascii_lowercase() || c == '_' => name,
        Some(_) => format!("u{name}"),
        None => name,
    };
    name.chars().take(32).collect()
}

pub(super) fn hint(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

pub(super) fn field(input: &Entity<TextInput>, note: Option<&'static str>, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(input.clone())
        .children(note.map(|n| hint(n, theme)))
        .into_any_element()
}

fn admin_warning(
    sure: bool,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
    theme: &Theme,
) -> AnyElement {
    div()
        .id("admin-warning")
        .flex()
        .items_start()
        .gap_3()
        .px_4()
        .py_3()
        .rounded_2xl()
        .border_1()
        .border_color(theme.destructive.alpha(0.4))
        .bg(theme.destructive.alpha(0.05))
        .text_size(px(14.))
        .cursor_pointer()
        .on_click(move |_, window, cx| on_toggle(window, cx))
        .child(checkbox("sure", sure, theme.destructive, theme).mt(px(2.)))
        .child(div().min_w_0().child(
            pick(
                "I understand admins can delete anything on this server and run commands as root.",
                "I understand admins can delete anything on this computer and run commands as root.",
            ),
        ))
        .into_any_element()
}

fn role_picker(
    value: &str,
    on_pick: impl Fn(&'static str, &mut Window, &mut App) + 'static,
    theme: &Theme,
) -> AnyElement {
    let on_pick = std::rc::Rc::new(on_pick);
    let mut list = div().flex().flex_col().gap_2();
    for (role, name, note) in roles() {
        let on_pick = on_pick.clone();
        list = list.child(
            div()
                .id(role)
                .flex()
                .flex_col()
                .w_full()
                .px_4()
                .py_3()
                .rounded_2xl()
                .border_1()
                .border_color(if value == role {
                    theme.primary
                } else {
                    theme.foreground.alpha(0.1)
                })
                .cursor_pointer()
                .on_click(move |_, window, cx| on_pick(role, window, cx))
                .child(div().font_weight(FontWeight::MEDIUM).child(name))
                .child(hint(note, theme)),
        );
    }
    list.into_any_element()
}

struct Confirm {
    local: bool,
    password: Entity<TextInput>,
}

impl Confirm {
    fn new<V: 'static>(cloud: bool, cx: &mut Context<V>) -> Self {
        let password = cx.new(|cx| TextInput::new(cx).secret().placeholder("Your password"));
        let this = cx.entity().downgrade();
        password.update(cx, |input, _| {
            input.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            local: !cloud,
            password,
        }
    }

    fn ready(&self, cx: &App) -> bool {
        !self.local || !self.password.read(cx).value().is_empty()
    }

    fn element(&self, theme: &Theme) -> AnyElement {
        if self.local {
            field(
                &self.password,
                Some("Enter your own sign-in password to confirm."),
                theme,
            )
        } else {
            hint("You'll sign in to innaticalID again to confirm.", theme).into_any_element()
        }
    }

    fn secret(&self, cx: &App) -> Option<String> {
        self.local
            .then(|| self.password.read(cx).value().to_owned())
    }
}

pub(super) trait Action: Sized + 'static {
    fn state(&mut self) -> (&mut bool, &mut Option<SharedString>);

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        reauth: bool,
        work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        let check = if reauth {
            cx.try_global::<Session>().and_then(|s| s.reauth.clone())
        } else {
            None
        };
        let (pending, trouble) = self.state();
        *pending = true;
        *trouble = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let confirmed = match check {
                Some(check) => check().await,
                None => true,
            };
            let result = if confirmed {
                work(api).await.map(Some)
            } else {
                Ok(None)
            };
            let _ = this.update(cx, |this, cx| {
                let (pending, trouble) = this.state();
                *pending = false;
                match result {
                    Ok(Some(())) => {
                        data::refresh::<data::People>(cx);
                        if !crate::place::desktop() {
                            data::refresh::<data::Roles>(cx);
                        }
                        dialog::close(cx);
                    }
                    Ok(None) => {}
                    Err(error) => *trouble = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

struct AddPerson {
    cloud: bool,
    role: &'static str,
    sure: bool,
    username: Entity<TextInput>,
    password: Entity<TextInput>,
    email: Entity<TextInput>,
    account: Entity<TextInput>,
    edited: bool,
    confirm: Confirm,
    pending: bool,
    problem: Option<SharedString>,
}

impl Action for AddPerson {
    fn state(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl AddPerson {
    fn new(cloud: bool, cx: &mut Context<Self>) -> Self {
        let username = cx.new(|cx| TextInput::new(cx).placeholder("Username"));
        let password = cx.new(|cx| TextInput::new(cx).secret().placeholder("Password"));
        let email = cx.new(|cx| TextInput::new(cx).placeholder("Email"));
        let account = cx.new(|cx| TextInput::new(cx).placeholder("Account name"));
        let this = cx.entity().downgrade();
        for (input, kind) in [(&username, 0), (&password, 1), (&email, 2), (&account, 3)] {
            let change = this.clone();
            let submit = this.clone();
            input.update(cx, |input, _| {
                input.on_change(move |_, cx| {
                    let _ = change.update(cx, |this, cx| this.changed(kind, cx));
                });
                input.on_submit(move |_, cx| {
                    let _ = submit.update(cx, |this, cx| this.submit(cx));
                });
            });
        }
        let confirm = Confirm::new(cloud, cx);
        Self {
            cloud,
            role: "standard",
            sure: false,
            username,
            password,
            email,
            account,
            edited: false,
            confirm,
            pending: false,
            problem: None,
        }
    }

    fn changed(&mut self, kind: u8, cx: &mut Context<Self>) {
        let lower = |input: &Entity<TextInput>, cx: &mut Context<Self>| {
            let value = input.read(cx).value().to_owned();
            let next: String = value.to_lowercase().chars().take(32).collect();
            if next != value {
                input.update(cx, |input, cx| input.set_value(next, cx));
            }
        };
        match kind {
            0 => lower(&self.username, cx),
            2 if !self.edited => {
                let name = suggest_name(self.email.read(cx).value());
                self.account
                    .update(cx, |input, cx| input.set_value(name, cx));
            }
            3 => {
                self.edited = true;
                lower(&self.account, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn ready(&self, cx: &App) -> bool {
        let filled = if self.cloud {
            self.email.read(cx).value().contains('@') && !self.account.read(cx).value().is_empty()
        } else {
            !self.username.read(cx).value().is_empty()
                && self.password.read(cx).value().chars().count() >= 12
        };
        self.confirm.ready(cx) && (self.role != "admin" || self.sure) && filled
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.ready(cx) || self.pending {
            return;
        }
        let role = self.role.to_owned();
        let person = if self.cloud {
            NewPerson::Cloud {
                role,
                email: self.email.read(cx).value().trim().to_owned(),
                account: self.account.read(cx).value().to_owned(),
            }
        } else {
            NewPerson::Local {
                role,
                username: self.username.read(cx).value().to_owned(),
                password: self.password.read(cx).value().to_owned(),
                confirm: self.confirm.secret(cx),
            }
        };
        let cloud = self.cloud;
        self.act(cx, cloud, async move |api| {
            api.add_person(&person).await.map(drop)
        });
    }
}

impl Render for AddPerson {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.ready(cx);
        let mut form = div().flex().flex_col().gap_4();
        if self.cloud {
            form = form.child(field(&self.email, None, &theme)).child(field(
                &self.account,
                Some("Their account on the server."),
                &theme,
            ));
        } else {
            form = form
                .child(field(
                    &self.username,
                    Some("Lowercase letters, numbers, - and _."),
                    &theme,
                ))
                .child(field(
                    &self.password,
                    Some("At least 12 characters. Give it to them yourself."),
                    &theme,
                ));
        }
        let this = cx.entity().downgrade();
        form = form.child(role_picker(
            self.role,
            move |role, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.role = role;
                    cx.notify();
                });
            },
            &theme,
        ));
        if self.role == "admin" {
            let this = cx.entity().downgrade();
            form = form.child(admin_warning(
                self.sure,
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.sure = !this.sure;
                        cx.notify();
                    });
                },
                &theme,
            ));
        }
        form = form
            .child(self.confirm.element(&theme))
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        dialog::card(528., &theme)
            .child(dialog::header(
                if self.cloud { "Invite a person" } else { "Add a person" },
                if self.cloud {
                    "They sign in with the innaticalID for this email."
                } else {
                    "They sign in with this username and password."
                },
                &theme,
            ))
            .child(form)
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("add", if self.cloud { "Send invite" } else { "Add" }, Variant::Primary, Size::Default, &theme)
                    .disabled(!ready || self.pending)
                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
                    .into_any_element(),
            ]))
    }
}

struct MakeAdmin {
    person: Person,
    cloud: bool,
    sure: bool,
    confirm: Confirm,
    pending: bool,
    problem: Option<SharedString>,
}

impl Action for MakeAdmin {
    fn state(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl Render for MakeAdmin {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.sure && self.confirm.ready(cx) && !self.pending;
        let this = cx.entity().downgrade();
        dialog::card(528., &theme)
            .child(dialog::header(
                format!("Make {} an admin?", self.person.name),
                pick(
                    "They get full control of this server, like you.",
                    "They get full control of this computer, like you.",
                ),
                &theme,
            ))
            .child(admin_warning(
                self.sure,
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.sure = !this.sure;
                        cx.notify();
                    });
                },
                &theme,
            ))
            .child(self.confirm.element(&theme))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "promote",
                    "Make admin",
                    Variant::Destructive,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !ready {
                        return;
                    }
                    let id = this.person.id.clone();
                    let secret = this.confirm.secret(cx);
                    let cloud = this.cloud;
                    this.act(cx, cloud, async move |api| {
                        api.set_role(&id, "admin", secret.as_deref())
                            .await
                            .map(drop)
                    });
                }))
                .into_any_element(),
            ]))
    }
}

struct RemovePerson {
    person: Person,
    cloud: bool,
    typed: TypedName,
    pending: bool,
    problem: Option<SharedString>,
}

impl Action for RemovePerson {
    fn state(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl Render for RemovePerson {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.typed.matches(cx) && !self.pending;
        let typed = self.typed.field(&theme, window, cx);
        let lead = if self.cloud {
            "They lose access to this server right away."
        } else {
            "They can't sign in anymore."
        };
        dialog::card(480., &theme)
            .child(dialog::header(
                format!("Remove {}?", self.person.name),
                format!(
                    "{lead} {}",
                    pick(
                        "Their saved passwords are deleted. Their account and files on the server are kept.",
                        "Their saved passwords are deleted. Their files on this computer are kept.",
                    )
                ),
                &theme,
            ))
            .child(typed)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "remove",
                    "Remove",
                    Variant::Destructive,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !ready {
                        return;
                    }
                    let id = this.person.id.clone();
                    this.act(cx, false, async move |api| {
                        api.remove_person(&id).await.map(drop)
                    });
                }))
                .into_any_element(),
            ]))
    }
}

fn describe(person: &Person, grants: &[Grant], through: &[&OrganizationRole]) -> String {
    let mut parts = Vec::new();
    if let Some(account) = person.account.as_ref().filter(|a| **a != person.name) {
        parts.push(account.clone());
    }
    if !person.owner && person.role != "admin" {
        match (grants, person.role.as_str()) {
            ([], "limited") if through.is_empty() => parts.push("No roles yet".into()),
            ([], _) => {}
            (grants, _) => parts.push(super::roles::describe(grants)),
        }
        parts.extend(through.iter().map(|role| {
            format!("{} through {}", super::roles::describe(&role.grants), role.name)
        }));
    }
    parts.join(", ")
}

fn role_name(person: &Person) -> &'static str {
    match person.role.as_str() {
        _ if person.owner => "Owner",
        "admin" => "Admin",
        "limited" => "Limited",
        _ => "Standard",
    }
}

pub struct People {
    query: Entity<Query<data::People>>,
    given: Option<Entity<Query<data::Roles>>>,
    roles: Option<Entity<RoleList>>,
    menu: Option<String>,
    pending: bool,
    problem: Option<SharedString>,
}

impl People {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let query = data::watch::<data::People, _>(cx);
        data::refresh::<data::People>(cx);
        let server = !crate::place::desktop();
        Self {
            query,
            given: server.then(|| data::watch::<data::Roles, _>(cx)),
            roles: server.then(|| cx.new(RoleList::new)),
            menu: None,
            pending: false,
            problem: None,
        }
    }

    fn set_role(
        &mut self,
        person: Person,
        role: SharedString,
        cloud: bool,
        cx: &mut Context<Self>,
    ) {
        if role.as_ref() == person.role {
            return;
        }
        if role.as_ref() == "admin" {
            let view = cx.new(|cx| MakeAdmin {
                person,
                cloud,
                sure: false,
                confirm: Confirm::new(cloud, cx),
                pending: false,
                problem: None,
            });
            dialog::show(view, cx);
            return;
        }
        if person.role != "admin" {
            return self.give_role(person, role, cx);
        }
        let this = cx.entity().downgrade();
        dialog::confirm(
            format!("Stop {} being an admin?", person.name),
            pick(
                "They lose control of this server right away.",
                "They lose control of this computer right away.",
            ),
            "Change role",
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.give_role(person.clone(), role.clone(), cx));
            },
            cx,
        );
    }

    fn give_role(&mut self, person: Person, role: SharedString, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.spawn(async move |this, cx| {
            let result = api.set_role(&person.id, &role, None).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                data::refresh::<data::People>(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for People {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let given = self.given.as_ref().and_then(|given| given.read(cx).data.clone());
        let query = self.query.read(cx);
        let data = query.data.clone();
        let trouble = self
            .problem
            .clone()
            .or_else(|| query.error.as_ref().map(|e| error_text(e).into()));
        let cloud = data.as_ref().is_some_and(|d| d.cloud);
        let add = action("add-person", if cloud { "Invite person" } else { "Add person" }, &theme)
            .disabled(data.is_none())
            .when(data.is_some(), |el| {
                el.on_click(move |_, _, cx| {
                    let view = cx.new(|cx| AddPerson::new(cloud, cx));
                    dialog::show(view, cx);
                })
            })
            .into_any_element();
        let mut page = div().flex().flex_col().gap_3().children(trouble.map(|p| problem(p, &theme)));
        if let Some(data) = data {
            let mut rows = Vec::new();
            for person in data.people {
                let fixed = person.me || person.owner;
                let grants = given
                    .as_ref()
                    .map(|given| given.of(&person.name).to_vec())
                    .unwrap_or_default();
                let through = given
                    .as_ref()
                    .map(|given| given.through(&person.name))
                    .unwrap_or_default();
                let about = describe(&person, &grants, &through);
                let name = if person.me { format!("{} (you)", person.name) } else { person.name.clone() };
                let mut row = line()
                    .gap_x_3()
                    .child(avatar(&person.name, 36., &theme).when(person.pending, |el| el.opacity(0.5)))
                    .child(named(name, (!about.is_empty()).then(|| about.into()), &theme).truncate())
                    .when(person.pending, |el| el.child(quiet("Invited", &theme)));
                if fixed {
                    row = row.child(quiet(role_name(&person), &theme));
                } else {
                    let id = person.id.clone();
                    let mut select = Select::new(
                        SharedString::from(format!("role-{}", person.id)),
                        roles()
                            .iter()
                            .map(|(r, n, _)| (SharedString::from(*r), SharedString::from(*n)))
                            .collect(),
                        person.role.clone(),
                    );
                    select.open = self.menu.as_deref() == Some(&id);
                    select.width = 128.;
                    select.height = 36.;
                    select.disabled = self.pending;
                    let this = cx.entity().downgrade();
                    let pick_this = this.clone();
                    let picked = person.clone();
                    let gone = person.clone();
                    let ruled = given.is_some() && person.role != "admin";
                    let choices = more(format!("more-{}", person.id), &theme, move |_| {
                        let mut items = Vec::new();
                        if ruled {
                            let (person, grants) = (gone.clone(), grants.clone());
                            items.push(menu::item("Roles…", move |_, cx| {
                                let to = Receiver::Person(person.clone());
                                let grants = grants.clone();
                                let view = cx.new(|cx| GiveRoles::new(to, grants, cx));
                                dialog::show(view, cx);
                            }));
                            items.push(menu::Item::Separator);
                        }
                        let person = gone.clone();
                        items.push(
                            menu::item("Remove…", move |_, cx| {
                                let person = person.clone();
                                let view = cx.new(|cx| {
                                    let typed = TypedName::new(person.name.clone(), cx);
                                    RemovePerson { person, cloud, typed, pending: false, problem: None }
                                });
                                dialog::show(view, cx);
                            })
                            .destructive(),
                        );
                        items
                    });
                    let controls = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(select.render(
                            &theme,
                            move |open, _, cx| {
                                let id = id.clone();
                                let _ = this.update(cx, |this, cx| {
                                    this.menu = open.then_some(id);
                                    cx.notify();
                                });
                            },
                            move |role, _, cx| {
                                let person = picked.clone();
                                let _ = pick_this
                                    .update(cx, |this, cx| this.set_role(person, role, cloud, cx));
                            },
                        ))
                        .child(choices);
                    row = row.child(controls);
                }
                rows.push(row.into_any_element());
            }
            page = page.child(card(rows, &theme));
        }
        let roles = self.roles.clone().filter(|_| crate::launch::admin(cx));
        let organization = given
            .as_ref()
            .and_then(|given| given.organization.as_ref())
            .map(|known| super::roles::organization(known, &theme));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(section("People", Some(add), page))
            .children(organization)
            .children(roles)
    }
}
