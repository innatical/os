use api::{Deployment, ProjectVault, ServiceVault};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    shared::{Busy, Done, Live, ago, amber_text, code, heading, hint, land, list, row},
};
use crate::{
    MONO, dialog,
    errors::error_text,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

#[derive(Clone)]
pub enum Target {
    Shared,
    Service(String),
    Project(String),
}

/// Asks for a secret's value, and its name too when there's none yet.
pub fn ask(target: Target, name: Option<String>, used_by: Vec<String>, live: &Entity<Live>, cx: &mut gpui::App) {
    let live = live.clone();
    let view = cx.new(|cx| SecretDialog::new(target, name, used_by, live, cx));
    dialog::show(view, cx);
}

struct SecretDialog {
    target: Target,
    name: Option<String>,
    used_by: Vec<String>,
    name_input: Entity<TextInput>,
    value: Entity<TextInput>,
    live: Entity<Live>,
    pending: bool,
    problem: Option<SharedString>,
}

impl SecretDialog {
    fn new(
        target: Target,
        name: Option<String>,
        used_by: Vec<String>,
        live: Entity<Live>,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| TextInput::new(cx).placeholder("DB_PASSWORD").mono());
        let value = cx.new(|cx| TextInput::new(cx).secret());
        let this = cx.entity().downgrade();
        let upper = name_input.clone();
        name_input.update(cx, |field, _| {
            let this = this.clone();
            field.on_change(move |_, cx| {
                let now = upper.read(cx).value().to_owned();
                let big = now.to_uppercase();
                if big != now {
                    upper.update(cx, |f, cx| f.set_value(big, cx));
                }
                let _ = this.update(cx, |_, cx| cx.notify());
            });
        });
        value.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            target,
            name,
            used_by,
            name_input,
            value,
            live,
            pending: false,
            problem: None,
        }
    }

    fn chosen(&self, cx: &gpui::App) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| self.name_input.read(cx).value().trim().to_owned())
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let (name, value) = (self.chosen(cx), self.value.read(cx).value().to_owned());
        if name.is_empty() || value.is_empty() || self.pending {
            return;
        }
        let (api, target, live) = (
            cx.global::<Session>().api.clone(),
            self.target.clone(),
            self.live.downgrade(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match &target {
                Target::Service(app) => api
                    .set_service_secret(app, &name, &value)
                    .await
                    .map(Done::View),
                Target::Project(project) => api
                    .set_project_secret(project, &name, &value)
                    .await
                    .map(Done::View),
                Target::Shared => api
                    .create_secret(
                        "server",
                        &api::Secret {
                            name,
                            value,
                            note: String::new(),
                        },
                    )
                    .await
                    .map(|_| Done::Refresh),
            };
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(done) => {
                        land(&live, done, cx);
                        dialog::close(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SecretDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready =
            !self.chosen(cx).is_empty() && !self.value.read(cx).value().is_empty() && !self.pending;
        let place = match &self.target {
            Target::Service(app) => format!("{app}'s vault"),
            Target::Project(project) => format!("the {project} project's vault"),
            Target::Shared => "the shared vault".into(),
        };
        let title = match &self.name {
            None => format!("Add a secret to {place}"),
            Some(name) => format!("Set {name}"),
        };
        let mut description = String::new();
        if !self.used_by.is_empty() {
            description.push_str(&format!(
                "{} {} with the new value. ",
                self.used_by.join(", "),
                if self.used_by.len() == 1 {
                    "restarts"
                } else {
                    "restart"
                }
            ));
        }
        description.push_str(match self.target {
            Target::Service(_) => "Only this service gets it.",
            Target::Project(_) => "Every service in the project that lists it can use it, unless its own vault has one with the same name.",
            Target::Shared => "Every service that lists it can use it, unless its own vault or project has one with the same name.",
        });
        let label = |text: &'static str| {
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        dialog::card(528., &theme)
            .child(dialog::header(title, description, &theme))
            .when(self.name.is_none(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(label("Name"))
                        .child(self.name_input.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Value"))
                    .child(self.value.clone()),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .disabled(self.pending)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "save",
                    if self.pending { "Saving…" } else { "Save" },
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .when(ready, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                })
                .into_any_element(),
            ]))
    }
}

fn locked(theme: &Theme) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(14.))
        .text_color(amber_text(theme))
        .child(icon("lock").size_3().text_color(amber_text(theme)))
        .child("This server can't open the vault yet. Unlock it in the Secrets app.")
        .into_any_element()
}

pub struct ServiceSecrets {
    pub app: String,
    live: Entity<Live>,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for ServiceSecrets {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl ServiceSecrets {
    pub fn new(app: String, live: Entity<Live>, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        Self {
            app,
            live,
            pending: false,
            problem: None,
        }
    }

    fn edit(
        &self,
        name: Option<String>,
        target: Option<Target>,
        used_by: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let target = target.unwrap_or_else(|| Target::Service(self.app.clone()));
        let live = self.live.clone();
        let view = cx.new(|cx| SecretDialog::new(target, name, used_by, live, cx));
        dialog::show(view, cx);
    }

    fn delete_button(
        &self,
        name: &str,
        description: &'static str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        let (app, target) = (self.app.clone(), name.to_owned());
        dialog::confirm_button(
            format!("delete-{name}"),
            "Delete",
            format!("Delete {name} from {app}?"),
            description,
            self.pending,
            theme,
            move |cx| {
                let (app, name) = (app.clone(), target.clone());
                let _ = this.update(cx, |this, cx| {
                    this.act(cx, async move |api| {
                        api.delete_service_secret(&app, &name).await.map(Done::View)
                    })
                });
            },
        )
    }
}

impl Render for ServiceSecrets {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let vault = view
            .vaults
            .services
            .iter()
            .find(|v| v.service == self.app)
            .cloned();
        let needs = vault.as_ref().map(|v| v.needs.clone()).unwrap_or_default();
        let own = vault.as_ref().map(|v| v.own.clone()).unwrap_or_default();
        let extra: Vec<_> = own
            .iter()
            .filter(|o| !needs.iter().any(|n| n.name == o.name))
            .cloned()
            .collect();
        let within = vault.as_ref().and_then(|v| v.project.clone());
        let sets = crate::launch::may_in("secrets", within.as_deref(), cx);
        let add = button(
            "add-service-secret",
            "Add a secret",
            Variant::Ghost,
            Size::Small,
            &theme,
        )
        .text_color(theme.mist)
        .on_click(cx.listener(|this, _, _, cx| this.edit(None, None, Vec::new(), cx)));
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Secrets", sets.then(|| add.into_any_element())));
        if vault.as_ref().is_some_and(|v| v.locked)
            || (view.vaults.locked && needs.iter().any(|n| n.from.is_none()))
        {
            section = section.child(locked(&theme));
        }
        if needs.is_empty() && extra.is_empty() {
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_1()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("None. List names under")
                    .child(code("secrets", &theme))
                    .child("in the deploy file, and the service gets each one as an environment variable."),
            );
        } else {
            let mut rows = list(&theme);
            let mut first = true;
            let project = vault.as_ref().and_then(|v| v.project.clone());
            for need in &needs {
                let from = |place: &str| need.vault.clone().unwrap_or_else(|| place.to_owned());
                let (text, tone) = match need.from.as_deref() {
                    Some("service") => ("This service".to_owned(), theme.mist),
                    Some("inherited") => (format!("From {}", from("its service")), theme.mist),
                    Some("project") => (format!("The {} project", from("its")), theme.mist),
                    Some("vault") => (format!("From the {} vault", from("other")), theme.mist),
                    None if need.name.contains('/') => (
                        "Not set, or its vault isn't open to deploys, so it waits".to_owned(),
                        amber_text(&theme),
                    ),
                    Some(_) => ("Shared".to_owned(), theme.mist),
                    None => ("Not set, so it waits".to_owned(), amber_text(&theme)),
                };
                let updated = own
                    .iter()
                    .find(|o| o.name == need.name)
                    .map(|o| o.updated_at);
                let text = match (need.from.as_deref(), updated) {
                    (Some("service"), Some(at)) => format!("{text} · set {}", ago(Some(at))),
                    _ => text,
                };
                let label = match (need.from.as_deref(), &project) {
                    (Some("service"), _) => "Replace".to_owned(),
                    (Some(_), _) => "Set for this service".to_owned(),
                    (None, Some(project)) => format!("Set for {project}"),
                    (None, None) => "Set".to_owned(),
                };
                let target = match (need.from.as_deref(), &project) {
                    (None, Some(project)) => Some(Target::Project(project.clone())),
                    _ => None,
                };
                let used_by = match &target {
                    Some(Target::Project(project)) => waiting_in(&view, project, &need.name),
                    _ => vec![self.app.clone()],
                };
                let name = need.name.clone();
                let fallback = project
                    .as_ref()
                    .and_then(|p| view.vaults.projects.iter().find(|v| &v.project == p))
                    .is_some_and(|v| v.own.iter().any(|s| s.name == need.name))
                    || view.vaults.shared.iter().any(|s| s.name == need.name);
                let elsewhere = need.name.contains('/');
                let mut item = row(first, &theme)
                    .child(
                        icon("key")
                            .size(px(13.))
                            .text_color(if need.from.is_some() {
                                theme.mist
                            } else {
                                crate::color::Color::hex(super::shared::AMBER)
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(need.name.clone()),
                            )
                            .child(div().text_size(px(14.)).text_color(tone).child(text)),
                    )
                    .when(!elsewhere && sets, |el| {
                        el.child(
                            button(
                                SharedString::from(format!("set-{}", need.name)),
                                label,
                                Variant::Outline,
                                Size::Small,
                                &theme,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit(Some(name.clone()), target.clone(), used_by.clone(), cx)
                            })),
                        )
                    });
                if need.from.as_deref() == Some("service") && sets {
                    item = item.child(self.delete_button(
                        &need.name,
                        if fallback { "It falls back to the project's or shared vault's value and restarts." } else { "It keeps running with the old value, but can't be deployed again until it's set." },
                        &theme,
                        cx,
                    ));
                }
                rows = rows.child(item);
                first = false;
            }
            for own in &extra {
                rows = rows.child(
                    row(first, &theme)
                        .child(icon("key").size(px(13.)).text_color(theme.mist))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .font_family(MONO)
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(own.name.clone()),
                                )
                                .child(hint(
                                    "Not listed in the deploy file, so it isn't used",
                                    &theme,
                                )),
                        )
                        .when(sets, |el| {
                            el.child(self.delete_button(
                                &own.name,
                                "Nothing uses it, so nothing changes.",
                                &theme,
                                cx,
                            ))
                        }),
                );
                first = false;
            }
            section = section.child(rows);
        }
        section
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .into_any_element()
    }
}

fn summary(vault: &ServiceVault, theme: &Theme) -> (String, crate::color::Color) {
    let missing: Vec<&str> = vault
        .needs
        .iter()
        .filter(|n| n.from.is_none())
        .map(|n| n.name.as_str())
        .collect();
    if vault.removed {
        return ("Not in the deploy file anymore".into(), theme.mist);
    }
    if !missing.is_empty() {
        return (format!("Needs {}", missing.join(", ")), amber_text(theme));
    }
    if vault.needs.is_empty() {
        return (format!("{} unused", vault.own.len()), theme.mist);
    }
    let count = |place: &str| {
        vault
            .needs
            .iter()
            .filter(|n| n.from.as_deref() == Some(place))
            .count()
    };
    let (shared, project, inherited) = (
        count("server") + count("vault"),
        count("project"),
        count("inherited"),
    );
    let own = vault.needs.len() - shared - project - inherited;
    let parts: Vec<String> = [
        (own > 0).then(|| format!("{own} of its own")),
        (inherited > 0).then(|| format!("{inherited} from its service")),
        vault
            .project
            .as_ref()
            .filter(|_| project > 0)
            .map(|p| format!("{project} from {p}")),
        (shared > 0).then(|| format!("{shared} shared")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (parts.join(" · "), theme.mist)
}

pub fn waiting_in(view:&Deployment, project: &str, name: &str) -> Vec<String> {
    view.vaults
        .services
        .iter()
        .filter(|v| v.project.as_deref() == Some(project))
        .filter(|v| {
            v.needs.iter().any(|n| {
                n.name == name && matches!(n.from.as_deref(), None | Some("project"))
            })
        })
        .map(|v| v.service.clone())
        .collect()
}

pub struct SecretsPage {
    live: Entity<Live>,
    go: Go,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for SecretsPage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl SecretsPage {
    pub fn new(live: Entity<Live>, go: Go, cx: &mut Context<Self>) -> Self {
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        Self {
            live,
            go,
            pending: false,
            problem: None,
        }
    }

    fn project(
        &self,
        vault: &ProjectVault,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let project = vault.project.clone();
        let mut names: Vec<String> = view
            .vaults
            .services
            .iter()
            .filter(|v| v.project.as_deref() == Some(project.as_str()))
            .flat_map(|v| {
                v.needs
                    .iter()
                    .filter(|n| {
                        !n.name.contains('/') && matches!(n.from.as_deref(), None | Some("project"))
                    })
                    .map(|n| n.name.clone())
            })
            .chain(vault.own.iter().map(|s| s.name.clone()))
            .collect();
        names.sort();
        names.dedup();
        let live = self.live.clone();
        let target = project.clone();
        let sets = crate::launch::may_in("secrets", Some(&project), cx);
        let add = button(
            SharedString::from(format!("add-{project}")),
            "Add a secret",
            Variant::Ghost,
            Size::Small,
            theme,
        )
        .text_color(theme.mist)
        .on_click(move |_, _, cx| {
            let live = live.clone();
            let target = Target::Project(target.clone());
            let view = cx.new(|cx| SecretDialog::new(target, None, Vec::new(), live, cx));
            dialog::show(view, cx);
        });
        let mut section = div().flex().flex_col().gap_3().child(heading(
            format!("The {project} project"),
            sets.then(|| add.into_any_element()),
        ));
        if vault.locked {
            section = section.child(locked(theme));
        }
        if names.is_empty() {
            return section
                .child(hint(
                    if vault.removed {
                        "Nothing here, and the project isn't in the deploy file anymore."
                    } else {
                        "Nothing here yet. A secret you add here reaches every service in the project that lists it."
                    },
                    theme,
                ))
                .into_any_element();
        }
        let mut rows = list(theme);
        for (i, name) in names.into_iter().enumerate() {
            let set = vault.own.iter().find(|s| s.name == name).map(|s| s.updated_at);
            let users = waiting_in(view, &project, &name);
            let (text, tone) = match (set, users.is_empty()) {
                (Some(at), true) => (format!("Set {} · not used", ago(Some(at))), theme.mist),
                (Some(at), false) => (
                    format!("Set {} · used by {}", ago(Some(at)), users.join(", ")),
                    theme.mist,
                ),
                (None, _) => (
                    format!(
                        "Not set, so {} {}",
                        users.join(", "),
                        if users.len() == 1 { "waits" } else { "wait" }
                    ),
                    amber_text(theme),
                ),
            };
            let live = self.live.clone();
            let (target, secret, used_by) = (project.clone(), name.clone(), users.clone());
            let mut item = row(i == 0, theme)
                .child(icon("key").size(px(13.)).text_color(if set.is_some() {
                    theme.mist
                } else {
                    crate::color::Color::hex(super::shared::AMBER)
                }))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .font_family(MONO)
                                .text_size(px(14.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(name.clone()),
                        )
                        .child(div().text_size(px(14.)).text_color(tone).child(text)),
                )
                .children(sets.then(|| {
                    button(
                        SharedString::from(format!("set-{project}-{name}")),
                        if set.is_some() { "Replace" } else { "Set" },
                        Variant::Outline,
                        Size::Small,
                        theme,
                    )
                    .on_click(move |_, _, cx| {
                        let live = live.clone();
                        let target = Target::Project(target.clone());
                        let (secret, used_by) = (secret.clone(), used_by.clone());
                        let view = cx.new(|cx| {
                            SecretDialog::new(target, Some(secret), used_by, live, cx)
                        });
                        dialog::show(view, cx);
                    })
                }));
            if set.is_some() && sets {
                let this = cx.entity().downgrade();
                let (target, secret) = (project.clone(), name.clone());
                item = item.child(dialog::confirm_button(
                    format!("delete-{project}-{name}"),
                    "Delete",
                    format!("Delete {name} from {project}?"),
                    if users.is_empty() {
                        "Nothing uses it, so nothing changes."
                    } else {
                        "Services that use it fall back to the shared vault, or keep running until they're deployed again."
                    },
                    self.pending,
                    theme,
                    move |cx| {
                        let (project, name) = (target.clone(), secret.clone());
                        let _ = this.update(cx, |this, cx| {
                            this.act(cx, async move |api| {
                                api.delete_project_secret(&project, &name).await.map(Done::View)
                            })
                        });
                    },
                ));
            }
            rows = rows.child(item);
        }
        section.child(rows).into_any_element()
    }

    fn services(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let services: Vec<&ServiceVault> = view
            .vaults
            .services
            .iter()
            .filter(|v| !v.needs.is_empty() || !v.own.is_empty())
            .collect();
        let section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("By service", None));
        if services.is_empty() {
            return section
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_1()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child("No service uses secrets yet. List names under")
                        .child(code("secrets", theme))
                        .child("in the deploy file, and the service gets each one as an environment variable."),
                )
                .into_any_element();
        }
        let mut rows = list(theme);
        for (i, vault) in services.into_iter().enumerate() {
            let (text, tone) = summary(vault, theme);
            let app = vault.service.clone();
            let sets = crate::launch::may_in("secrets", vault.project.as_deref(), cx);
            let action = if vault.removed && !sets {
                div().into_any_element()
            } else if vault.removed {
                let this = cx.entity().downgrade();
                let count = vault.own.len();
                let description = format!(
                    "Its {} deleted for good. If you add {} back, you'll need to set them again.",
                    if count == 1 {
                        "secret is".to_owned()
                    } else {
                        format!("{count} secrets are")
                    },
                    vault.service
                );
                dialog::confirm_button(
                    format!("forget-{app}"),
                    "Delete its vault",
                    format!("Delete {app}'s vault?"),
                    description,
                    self.pending,
                    theme,
                    move |cx| {
                        let app = app.clone();
                        let _ = this.update(cx, |this, cx| {
                            this.act(cx, async move |api| {
                                api.forget_service_vault(&app).await.map(Done::View)
                            })
                        });
                    },
                )
            } else {
                let go = self.go.clone();
                button(
                    SharedString::from(format!("open-{app}")),
                    "",
                    Variant::Ghost,
                    Size::Small,
                    theme,
                )
                .text_color(theme.mist)
                .child("Open")
                .child(icon("chevron-right").size(px(11.)).text_color(theme.mist))
                .on_click(move |_, _, cx| go(Route::Item(app.clone()), cx))
                .into_any_element()
            };
            rows = rows.child(
                row(i == 0, theme)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(vault.service.clone()),
                            )
                            .child(div().text_size(px(14.)).text_color(tone).child(text)),
                    )
                    .child(action),
            );
        }
        section.child(rows).into_any_element()
    }
}

impl Render for SecretsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let live = self.live.clone();
        let sets = crate::launch::admin(cx);
        let add = button(
            "add-shared",
            "Add a shared secret",
            Variant::Ghost,
            Size::Small,
            &theme,
        )
        .text_color(theme.mist)
        .on_click(move |_, _, cx| {
            let live = live.clone();
            let view = cx.new(|cx| SecretDialog::new(Target::Shared, None, Vec::new(), live, cx));
            dialog::show(view, cx);
        });
        let mut shared = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Shared", sets.then(|| add.into_any_element())));
        if view.vaults.shared.is_empty() {
            shared = shared.child(hint("Nothing shared yet.", &theme));
        } else {
            let mut rows = list(&theme);
            for (i, secret) in view.vaults.shared.iter().enumerate() {
                let users: Vec<String> = view
                    .vaults
                    .services
                    .iter()
                    .filter(|v| {
                        v.needs
                            .iter()
                            .any(|n| n.name == secret.name && n.from.as_deref() == Some("server"))
                    })
                    .map(|v| v.service.clone())
                    .collect();
                rows = rows.child(
                    row(i == 0, &theme)
                        .child(icon("key").size(px(13.)).text_color(theme.mist))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .font_family(MONO)
                                        .text_size(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(secret.name.clone()),
                                )
                                .child(hint(
                                    format!(
                                        "Set {} · {}",
                                        ago(Some(secret.updated_at)),
                                        if users.is_empty() {
                                            "not used here".into()
                                        } else {
                                            format!("used by {}", users.join(", "))
                                        }
                                    ),
                                    &theme,
                                )),
                        ),
                );
            }
            shared = shared.child(rows);
        }
        shared = shared.when(sets, |el| {
            el.child(hint(
                "Change or delete shared secrets in the Secrets app.",
                &theme,
            ))
        });
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hint("Each service has its own vault. When it needs a secret its vault doesn't have, it uses its project's vault and then the shared one. They're all encrypted and kept on every server in the cluster.", &theme))
            .when(view.vaults.locked, |el| el.child(locked(&theme)))
            .children(
                view.vaults
                    .projects
                    .iter()
                    .map(|vault| self.project(vault, &view, &theme, cx))
                    .collect::<Vec<_>>(),
            )
            .child(self.services(&view, &theme, cx))
            .child(shared)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .into_any_element()
    }
}
