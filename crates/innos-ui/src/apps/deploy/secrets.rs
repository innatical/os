use api::{Deployment, ServiceVault};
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

struct SecretDialog {
    app: Option<String>,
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
        app: Option<String>,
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
            app,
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
        let (api, app, live) = (
            cx.global::<Session>().api.clone(),
            self.app.clone(),
            self.live.downgrade(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match &app {
                Some(app) => api
                    .set_service_secret(app, &name, &value)
                    .await
                    .map(Done::View),
                None => api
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
        let place = match &self.app {
            Some(app) => format!("{app}'s vault"),
            None => "the shared vault".into(),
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
        description.push_str(if self.app.is_some() { "Only this service gets it." } else { "Every service that lists it can use it, unless its own vault has one with the same name." });
        let label = |text: &'static str| {
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        dialog::card(448., &theme)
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

    fn edit(&self, name: Option<String>, used: bool, cx: &mut Context<Self>) {
        let (app, live) = (self.app.clone(), self.live.clone());
        let used_by = if used { vec![app.clone()] } else { Vec::new() };
        let view = cx.new(|cx| SecretDialog::new(Some(app), name, used_by, live, cx));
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
            .find(|v| v.app == self.app)
            .cloned();
        let needs = vault.as_ref().map(|v| v.needs.clone()).unwrap_or_default();
        let own = vault.as_ref().map(|v| v.own.clone()).unwrap_or_default();
        let extra: Vec<_> = own
            .iter()
            .filter(|o| !needs.iter().any(|n| n.name == o.name))
            .cloned()
            .collect();
        let add = button(
            "add-service-secret",
            "Add a secret",
            Variant::Ghost,
            Size::Small,
            &theme,
        )
        .text_color(theme.mist)
        .on_click(cx.listener(|this, _, _, cx| this.edit(None, false, cx)));
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Secrets", Some(add.into_any_element())));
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
                    .child("in the deploy file and use them in its compose file as")
                    .child(code("${NAME}", &theme))
                    .child("."),
            );
        } else {
            let mut rows = list(&theme);
            let mut first = true;
            for need in &needs {
                let (text, tone) = match need.from.as_deref() {
                    Some("service") => ("This service".to_owned(), theme.mist),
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
                let label = match need.from.as_deref() {
                    Some("service") => "Replace",
                    Some(_) => "Set for this service",
                    None => "Set",
                };
                let name = need.name.clone();
                let shared = view.vaults.shared.iter().any(|s| s.name == need.name);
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
                    .child(
                        button(
                            SharedString::from(format!("set-{}", need.name)),
                            label,
                            Variant::Outline,
                            Size::Small,
                            &theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit(Some(name.clone()), true, cx)
                        })),
                    );
                if need.from.as_deref() == Some("service") {
                    item = item.child(self.delete_button(
                        &need.name,
                        if shared { "It falls back to the shared vault's value and restarts." } else { "It keeps running with the old value, but can't be deployed again until it's set." },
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
                        .child(self.delete_button(
                            &own.name,
                            "Nothing uses it, so nothing changes.",
                            &theme,
                            cx,
                        )),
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
    let shared = vault
        .needs
        .iter()
        .filter(|n| n.from.as_deref() == Some("server"))
        .count();
    let own = vault.needs.len() - shared;
    let parts: Vec<String> = [
        (own > 0).then(|| format!("{own} of its own")),
        (shared > 0).then(|| format!("{shared} shared")),
    ]
    .into_iter()
    .flatten()
    .collect();
    (parts.join(" · "), theme.mist)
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
                        .child("in the deploy file and use them in compose files as")
                        .child(code("${NAME}", theme))
                        .child("."),
                )
                .into_any_element();
        }
        let mut rows = list(theme);
        for (i, vault) in services.into_iter().enumerate() {
            let (text, tone) = summary(vault, theme);
            let app = vault.app.clone();
            let action = if vault.removed {
                let this = cx.entity().downgrade();
                let count = vault.own.len();
                let description = format!(
                    "Its {} deleted for good. If you add {} back, you'll need to set them again.",
                    if count == 1 {
                        "secret is".to_owned()
                    } else {
                        format!("{count} secrets are")
                    },
                    vault.app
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
                                    .child(vault.app.clone()),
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
            let view = cx.new(|cx| SecretDialog::new(None, None, Vec::new(), live, cx));
            dialog::show(view, cx);
        });
        let mut shared = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Shared", Some(add.into_any_element())));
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
                    .map(|v| v.app.clone())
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
        shared = shared.child(hint(
            "Change or delete shared secrets in the Secrets app.",
            &theme,
        ));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hint("Each service has its own vault. When it needs a secret its vault doesn't have, it uses the shared one. Both are encrypted and kept on every server in the cluster.", &theme))
            .when(view.vaults.locked, |el| el.child(locked(&theme)))
            .child(self.services(&view, &theme, cx))
            .child(shared)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .into_any_element()
    }
}
