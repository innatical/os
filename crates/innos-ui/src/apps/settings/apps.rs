use std::{collections::HashMap, rc::Rc};

use api::{Access, ApiError, Service, FoundService, Server};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use serde_json::json;

use super::kit::{AMBER, GREEN, action, card, dot, line, more, named, nothing, quiet};
use crate::{
    color::Color,
    confirm::TypedName,
    data::{self, Query},
    dialog,
    dock::{DockIcon, icon_element},
    icon::Builtin,
    launch::installed_look,
    errors::error_text,
    jobs::{job_problem, spinner, step_text},
    menu,
    parts::{problem, section, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox},
};

const EXAMPLE: &str = "services:\n  web:\n    image: nginx\n    ports:\n      - \"8080:80\"";

fn status(status: &str) -> (&'static str, Option<Color>) {
    match status {
        "running" => ("Running", Some(Color::hex(GREEN))),
        "partial" => ("Partly running", Some(Color::hex(AMBER))),
        "stopped" => ("Stopped", None),
        _ => ("Not running", None),
    }
}

fn ports(app: &Service) -> Vec<u32> {
    let mut open: Vec<u32> = app
        .containers
        .iter()
        .flat_map(|c| &c.ports)
        .filter(|p| p.protocol == "tcp")
        .filter_map(|p| p.public)
        .collect();
    open.sort_unstable();
    open.dedup();
    open
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

fn label(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .child(text)
}

fn choice(
    id: &'static str,
    title: &'static str,
    detail: Option<&'static str>,
    on: bool,
    theme: &Theme,
    toggle: impl Fn(&mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .items_start()
        .gap_3()
        .text_size(px(14.))
        .cursor_pointer()
        .on_click(move |_, _, cx| toggle(cx))
        .child(
            checkbox(
                SharedString::from(format!("{id}-box")),
                on,
                theme.primary,
                theme,
            )
            .mt(px(2.)),
        )
        .child(
            div()
                .min_w_0()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .children(detail.map(|d| div().text_color(theme.mist).child(d))),
        )
        .into_any_element()
}

fn after_change(cx: &mut gpui::App) {
    data::refresh::<data::Apps>(cx);
    data::refresh::<data::Jobs>(cx);
}

trait Busy: Sized + 'static {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>);

    fn work(
        &mut self,
        cx: &mut Context<Self>,
        job: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        let (pending, trouble) = self.busy();
        *pending = true;
        *trouble = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = job(api).await;
            let _ = this.update(cx, |this, cx| {
                let (pending, trouble) = this.busy();
                *pending = false;
                match result {
                    Ok(()) => done(this, cx),
                    Err(error) => *trouble = Some(error_text(&error).into()),
                }
                after_change(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

pub struct RemoveApp {
    name: String,
    verb: &'static str,
    volumes: bool,
    typed: TypedName,
    on_remove: Rc<dyn Fn(bool, &mut gpui::App)>,
}

impl RemoveApp {
    pub fn new(
        name: impl Into<String>,
        cx: &mut Context<Self>,
        on_remove: impl Fn(bool, &mut gpui::App) + 'static,
    ) -> Self {
        let name = name.into();
        Self {
            typed: TypedName::new(name.clone(), cx),
            name,
            verb: "Remove",
            volumes: false,
            on_remove: Rc::new(on_remove),
        }
    }

    pub fn verb(mut self, verb: &'static str) -> Self {
        self.verb = verb;
        self
    }
}

impl Render for RemoveApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let this = cx.entity().downgrade();
        let ready = !self.volumes || self.typed.matches(cx);
        let typed = self.volumes.then(|| self.typed.field(&theme, window, cx));
        dialog::card(480., &theme)
            .child(dialog::header(format!("{} {}?", self.verb, self.name), "Its containers are deleted. Its data and backups are kept unless you choose to delete them.", &theme))
            .child(choice("volumes", "Delete its data and backups too", None, self.volumes, &theme, move |cx| {
                let _ = this.update(cx, |this, cx| {
                    this.volumes = !this.volumes;
                    cx.notify();
                });
            }))
            .children(typed)
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("remove", self.verb, Variant::Destructive, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let (remove, volumes) = (this.on_remove.clone(), this.volumes);
                            dialog::close(cx);
                            remove(volumes, cx);
                        }))
                    })
                    .into_any_element(),
            ]))
    }
}

struct AccessDialog {
    app: Service,
    address: String,
    port: Option<u32>,
    port_input: Entity<TextInput>,
    public: bool,
    local: bool,
    embed: bool,
    menu: bool,
    on_save: Rc<dyn Fn(Access, &mut gpui::App)>,
}

impl Render for AccessDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let open = ports(&self.app);
        let app = &self.app;
        let mut body = div().flex().flex_col().gap_5();
        if open.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Web port"))
                    .child(self.port_input.clone())
                    .child(hint(
                        "The port its web page is on.",
                        &theme,
                    )),
            );
        } else if open.len() > 1 {
            let mut select = Select::new(
                "access-port",
                open.iter()
                    .map(|p| {
                        (
                            SharedString::from(p.to_string()),
                            SharedString::from(p.to_string()),
                        )
                    })
                    .collect(),
                self.port.map(|p| p.to_string()).unwrap_or_default(),
            );
            select.open = self.menu;
            select.width = 336.;
            let toggle = cx.entity().downgrade();
            let pick = toggle.clone();
            body = body.child(div().flex().flex_col().gap_2().child(label("Port")).child(
                select.render(
                    &theme,
                    move |open, _, cx| {
                        let _ = toggle.update(cx, |this, cx| {
                            this.menu = open;
                            cx.notify();
                        });
                    },
                    move |value, _, cx| {
                        let _ = pick.update(cx, |this, cx| {
                            this.port = value.parse().ok();
                            cx.notify();
                        });
                    },
                ),
            ));
        }
        let flip = |cx: &mut Context<Self>, field: fn(&mut Self) -> &mut bool| {
            let this = cx.entity().downgrade();
            move |cx: &mut gpui::App| {
                let _ = this.update(cx, |this, cx| {
                    let value = field(this);
                    *value = !*value;
                    cx.notify();
                });
            }
        };
        if app.port.is_some() && app.screen.is_none() {
            let detail = if self.public {
                "Only the service's own sign-in protects it."
            } else {
                "Off: only you, signed in to innaticalCloud."
            };
            body = body.child(choice(
                "public",
                "Open to anyone",
                Some(detail),
                self.public,
                &theme,
                flip(cx, |this| &mut this.public),
            ));
        }
        if app.screen.is_none() {
            let detail = if self.local {
                "Anyone on your network can reach it, without innaticalCloud."
            } else {
                "For TVs, casting and other devices at home."
            };
            body = body.child(choice(
                "local",
                "Allow on my home network",
                Some(detail),
                self.local,
                &theme,
                flip(cx, |this| &mut this.local),
            ));
        }
        if app.screen.as_deref() != Some("windows") {
            body = body.child(choice(
                "embed",
                "Open in a window",
                Some("Some services only work in a new tab."),
                self.embed,
                &theme,
                flip(cx, |this| &mut this.embed),
            ));
        }
        let address = if app.port.is_some() {
            format!("{}.{}", app.name, self.address)
        } else {
            "No web address".into()
        };
        dialog::card(480., &theme)
            .child(dialog::header(
                format!("Access to {}", app.name),
                address,
                &theme,
            ))
            .child(body)
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button("save", "Save", Variant::Primary, Size::Default, &theme)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let port = if ports(&this.app).is_empty() {
                            this.port_input.read(cx).value().trim().parse().ok()
                        } else {
                            this.port
                        };
                        let access = Access {
                            port,
                            public: this.public,
                            local: this.local,
                            embed: this.embed,
                        };
                        let save = this.on_save.clone();
                        dialog::close(cx);
                        save(access, cx);
                    }))
                    .into_any_element(),
            ]))
    }
}

struct MoveDialog {
    app: Service,
    choices: Vec<Server>,
    to: Option<String>,
    menu: bool,
    on_move: Rc<dyn Fn(String, &mut gpui::App)>,
}

impl Render for MoveDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let target = self
            .choices
            .iter()
            .find(|s| Some(&s.id) == self.to.as_ref())
            .cloned();
        let mut select = Select::new(
            "move-to",
            self.choices
                .iter()
                .map(|s| {
                    (
                        SharedString::from(s.id.clone()),
                        SharedString::from(s.label()),
                    )
                })
                .collect(),
            self.to.clone().unwrap_or_default(),
        );
        select.open = self.menu;
        select.width = 336.;
        let toggle = cx.entity().downgrade();
        let pick = toggle.clone();
        let go = target.clone();
        dialog::card(480., &theme)
            .child(dialog::header(
                format!("Move {}", self.app.name),
                "It's away while its data is copied.",
                &theme,
            ))
            .child(div().flex().flex_col().gap_2().child(label("To")).child(select.render(
                &theme,
                move |open, _, cx| {
                    let _ = toggle.update(cx, |this, cx| {
                        this.menu = open;
                        cx.notify();
                    });
                },
                move |value, _, cx| {
                    let _ = pick.update(cx, |this, cx| {
                        this.to = Some(value.to_string());
                        cx.notify();
                    });
                },
            )))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("move", target.as_ref().map(|t| format!("Move to {}", t.name)).unwrap_or_else(|| "Move".into()), Variant::Primary, Size::Default, &theme)
                    .disabled(target.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(target) = go.clone() else { return };
                        let on_move = this.on_move.clone();
                        dialog::close(cx);
                        on_move(target.id, cx);
                    }))
                    .into_any_element(),
            ]))
    }
}

struct AppRow {
    app: Service,
    jobs: Entity<Query<data::Jobs>>,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for AppRow {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl AppRow {
    fn act(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let name = self.app.name.clone();
        self.work(
            cx,
            async move |api| api.act(&name, action).await.map(drop),
            |_, _| {},
        );
    }

    fn ask(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let (this, (name, _)) = (cx.entity().downgrade(), installed_look(&self.app.name, cx));
        let (title, about, label) = match action {
            "stop" => (format!("Stop {name}?"), "Nobody can use it until you start it again.", "Stop"),
            _ => (format!("Restart {name}?"), "It can be unreachable for a moment.", "Restart"),
        };
        dialog::confirm(
            title,
            about,
            label,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.act(action, cx));
            },
            cx,
        );
    }

    fn access(&mut self, address: String, cx: &mut Context<Self>) {
        let app = self.app.clone();
        let this = cx.entity().downgrade();
        let open = ports(&app);
        let view = cx.new(|cx| {
            let port_input = cx.new(|cx| TextInput::new(cx).placeholder("8080"));
            if let Some(port) = app.port {
                port_input.update(cx, |input, cx| input.set_value(port.to_string(), cx));
            }
            AccessDialog {
                port: app.port.or(open.first().copied()),
                public: app.public,
                local: app.local,
                embed: app.embed,
                app,
                address,
                port_input,
                menu: false,
                on_save: Rc::new(move |access, cx| {
                    let _ = this.update(cx, |this, cx| {
                        let name = this.app.name.clone();
                        this.work(
                            cx,
                            async move |api| api.set_access(&name, &access).await.map(drop),
                            |_, _| {},
                        );
                    });
                }),
            }
        });
        dialog::show(view, cx);
    }

    fn relocate(&mut self, servers: Vec<Server>, cx: &mut Context<Self>) {
        let Some(from) = self.app.server.clone() else {
            return;
        };
        let mut choices: Vec<Server> = servers
            .into_iter()
            .filter(|s| s.id != from && s.health != "down" && !s.witness)
            .collect();
        choices.sort_by_key(|s| !s.primary);
        let to = choices.first().map(|s| s.id.clone());
        let this = cx.entity().downgrade();
        let view = cx.new(|_| MoveDialog {
            app: self.app.clone(),
            choices,
            to,
            menu: false,
            on_move: Rc::new(move |to, cx| {
                let from = from.clone();
                let _ = this.update(cx, |this, cx| {
                    let name = this.app.name.clone();
                    this.work(
                        cx,
                        async move |api| api.move_service(&name, &from, &to).await.map(drop),
                        |_, _| {},
                    );
                });
            }),
        });
        dialog::show(view, cx);
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let (shown, _) = installed_look(&self.app.name, cx);
        let view = cx.new(|cx| {
            RemoveApp::new(shown.to_string(), cx, move |volumes, cx| {
                let _ = this.update(cx, |this, cx| {
                    let name = this.app.name.clone();
                    this.work(
                        cx,
                        async move |api| api.remove_service(&name, volumes).await.map(drop),
                        |_, _| {},
                    );
                });
            })
        });
        dialog::show(view, cx);
    }
}

impl Render for AppRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let app = self.app.clone();
        let job = self
            .jobs
            .read(cx)
            .data
            .iter()
            .flatten()
            .find(|j| j.name == app.name)
            .cloned();
        let busy = job.as_ref().is_some_and(|j| !j.done);
        let failed = job
            .as_ref()
            .filter(|j| j.done && j.error.is_some())
            .cloned();
        let pending = self.pending || busy;
        let remote = data::query::<data::Remote>(cx).read(cx).data.clone();
        let address = remote
            .as_ref()
            .and_then(|r| r.link.as_ref())
            .map(|l| l.address.clone());
        let servers = data::query::<data::Servers>(cx)
            .read(cx)
            .data
            .clone()
            .unwrap_or_default();
        let up = app.status == "running";
        let (text, color) = status(&app.status);
        let id = |what: &str| SharedString::from(format!("{what}-{}", app.name));
        let state = match (&job, busy) {
            (Some(job), true) => doing(id("ring"), step_text(job), &theme),
            _ => state_of(text, color, &theme),
        };
        let mut about: Vec<String> = app.version.iter().cloned().collect();
        about.extend(app.server_name.as_ref().map(|name| format!("on {name}")));
        about.extend((app.port.is_some() && app.public).then(|| "open to anyone".to_owned()));
        about.extend(app.local.then(|| "on your home network".to_owned()));

        let (shown, look) = installed_look(&app.name, cx);
        let toggle = action(id("toggle"), if up { "Stop" } else { "Start" }, &theme)
            .disabled(pending)
            .when(!pending, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| if up { this.ask("stop", cx) } else { this.act("start", cx) }))
            });
        let this = cx.entity().downgrade();
        let created = app.status != "not_created";
        let moves = servers.len() > 1 && app.server.is_some();
        let choices = more(id("more"), &theme, move |_| {
            let entry = |label: &'static str, run: Rc<dyn Fn(&mut Self, &mut Context<Self>)>| {
                let this = this.clone();
                menu::item(label, move |_, cx| {
                    let _ = this.update(cx, |this, cx| run(this, cx));
                })
            };
            let mut items = Vec::new();
            if created {
                items.push(entry("Restart…", Rc::new(|this, cx| this.ask("restart", cx))));
            }
            if let Some(address) = address.clone() {
                items.push(entry("Access…", Rc::new(move |this, cx| this.access(address.clone(), cx))));
            }
            if moves {
                let servers = servers.clone();
                items.push(entry("Move…", Rc::new(move |this, cx| this.relocate(servers.clone(), cx))));
            }
            items.push(menu::Item::Separator);
            items.push(entry("Remove…", Rc::new(|this, cx| this.remove(cx))).destructive());
            items
        });
        let problems = self.problem.is_some() || (failed.is_some() && !pending);

        div()
            .child(
                line()
                    .gap_x_3()
                    .child(icon_element(&look, 36., &theme, cx))
                    .child(named(shown, (!about.is_empty()).then(|| about.join(", ").into()), &theme))
                    .child(state)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .child(toggle)
                            .when(!pending, |el| el.child(choices))
                            .when(pending, |el| el.child(div().size_8().flex_none())),
                    ),
            )
            .when(problems, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .px_4()
                        .pb_3()
                        .children(self.problem.clone().map(|p| problem(p, &theme)))
                        .children(failed.filter(|_| !pending).map(|job| job_problem(&job, &theme))),
                )
            })
    }
}

struct Install {
    name: Entity<TextInput>,
    compose: Entity<TextInput>,
    local: bool,
    embed: bool,
    pending: bool,
    problem: Option<SharedString>,
}

impl Busy for Install {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl Install {
    fn new(cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextInput::new(cx).placeholder("jellyfin"));
        let compose = cx.new(|cx| TextInput::new(cx).placeholder(EXAMPLE).rows(10).mono());
        for input in [&name, &compose] {
            let this = cx.entity().downgrade();
            input.update(cx, |input, _| {
                input.on_change(move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
        }
        Self {
            name,
            compose,
            local: false,
            embed: false,
            pending: false,
            problem: None,
        }
    }

    fn ready(&self, cx: &gpui::App) -> bool {
        valid_name(self.name.read(cx).value())
            && !self.compose.read(cx).value().trim().is_empty()
            && !self.pending
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let body = json!({ "name": self.name.read(cx).value(), "compose": self.compose.read(cx).value(), "local": self.local, "embed": self.embed });
        self.work(
            cx,
            async move |api| api.install(body, None).await.map(drop),
            |_, cx| dialog::close(cx),
        );
    }
}

impl Render for Install {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.ready(cx);
        let local = cx.entity().downgrade();
        let embed = local.clone();
        dialog::card(576., &theme)
            .child(dialog::header(
                "Install service",
                "From a Docker Compose file.",
                &theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .children(self.problem.clone().map(|p| problem(p, &theme)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(label("Name"))
                            .child(self.name.clone())
                            .child(hint("Lowercase letters, numbers and hyphens.", &theme)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(label("Compose file"))
                            .child(self.compose.clone()),
                    )
                    .child(choice(
                        "install-local",
                        "Allow on my home network",
                        None,
                        self.local,
                        &theme,
                        move |cx| {
                            let _ = local.update(cx, |this, cx| {
                                this.local = !this.local;
                                cx.notify();
                            });
                        },
                    ))
                    .child(choice(
                        "install-embed",
                        "Open in a window",
                        None,
                        self.embed,
                        &theme,
                        move |cx| {
                            let _ = embed.update(cx, |this, cx| {
                                this.embed = !this.embed;
                                cx.notify();
                            });
                        },
                    ))
                    .child(
                        button(
                            "install",
                            if self.pending {
                                "Installing…"
                            } else {
                                "Install"
                            },
                            Variant::Primary,
                            Size::Large,
                            &theme,
                        )
                        .w_full()
                        .disabled(!ready)
                        .when(ready, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
                        }),
                    ),
            )
    }
}

struct BringIn {
    found: FoundService,
    name: Entity<TextInput>,
    embed: bool,
    pending: bool,
    problem: Option<SharedString>,
    on_started: Rc<dyn Fn(String, &mut gpui::App)>,
}

impl Busy for BringIn {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }
}

impl Render for BringIn {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = valid_name(self.name.read(cx).value()) && !self.pending;
        let this = cx.entity().downgrade();
        dialog::card(480., &theme)
            .child(dialog::header(
                format!("Bring in {}?", self.found.project),
                "It restarts under innaticalOS and keeps its data. If it doesn't start, the original comes back.",
                &theme,
            ))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(div().flex().flex_col().gap_2().child(label("Name")).child(self.name.clone()))
            .child(choice("bring-embed", "Open in a window", Some("Some services only work in a new tab."), self.embed, &theme, move |cx| {
                let _ = this.update(cx, |this, cx| {
                    this.embed = !this.embed;
                    cx.notify();
                });
            }))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).disabled(self.pending).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("bring-in", if self.pending { "Bringing in…" } else { "Bring in" }, Variant::Primary, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| {
                            let (project, name, embed) = (this.found.project.clone(), this.name.read(cx).value().to_owned(), this.embed);
                            let started = this.on_started.clone();
                            let picked = name.clone();
                            this.work(cx, async move |api| api.bring_in(&project, &name, embed).await.map(drop), move |_, cx| {
                                started(picked, cx);
                                data::refresh::<data::Found>(cx);
                                dialog::close(cx);
                            });
                        }))
                    })
                    .into_any_element(),
            ]))
    }
}

fn state_of(text: impl Into<SharedString>, color: Option<Color>, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .child(dot(color.unwrap_or(theme.foreground.alpha(0.25))))
        .child(quiet(text, theme).font_features(tabular()))
}

fn doing(id: SharedString, text: String, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .child(spinner(id, 14., theme.primary))
        .child(quiet(text, theme).font_features(tabular()))
}

fn running(found: &FoundService) -> (String, bool) {
    let total = found.containers.len();
    let up = found
        .containers
        .iter()
        .filter(|c| c.state == "running")
        .count();
    let text = match up {
        0 => "Stopped".into(),
        up if up == total => "Running".into(),
        up => format!("{up} of {total} running"),
    };
    (text, up > 0 && up == total)
}

pub struct Apps {
    apps: Entity<Query<data::Apps>>,
    found: Entity<Query<data::Found>>,
    rows: HashMap<String, Entity<AppRow>>,
    bringing: HashMap<String, String>,
}

impl Apps {
    pub fn new(cx: &mut Context<Self>) -> Self {
        data::refresh::<data::Apps>(cx);
        data::refresh::<data::Found>(cx);
        data::watch::<data::Jobs, _>(cx);
        data::watch::<data::Store, _>(cx);
        data::watch::<data::Remote, _>(cx);
        data::watch::<data::Servers, _>(cx);
        Self {
            apps: data::watch::<data::Apps, _>(cx),
            found: data::watch::<data::Found, _>(cx),
            rows: HashMap::new(),
            bringing: HashMap::new(),
        }
    }

    fn found_row(&self, found: &FoundService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (shown, look) = match found.role.as_deref() {
            Some(role) => (
                SharedString::from(match role {
                    "tailscale" => "Tailscale".to_owned(),
                    "tunnel" => "Cloudflare Tunnel".to_owned(),
                    "mesh" => match found.project.strip_prefix("innos-mesh-") {
                        Some(service) => format!("App mesh for {service}"),
                        None => "App mesh".to_owned(),
                    },
                    _ => found.project.clone(),
                }),
                DockIcon::Builtin(Builtin::Settings),
            ),
            None => installed_look(found.name.as_deref().unwrap_or(&found.project), cx),
        };
        let managed = found.problem.as_deref() == Some("managed");
        let blocked = match found.problem.as_deref() {
            Some("compose_file_missing") => Some("Can't be brought in, its Compose file is missing"),
            Some("not_compose") => Some("Can't be brought in, it wasn't started with Docker Compose"),
            _ => None,
        };
        let bringing = self.bringing.get(&found.project).cloned();
        let job = bringing.as_ref().and_then(|name| {
            data::query::<data::Jobs>(cx)
                .read(cx)
                .data
                .iter()
                .flatten()
                .find(|j| &j.name == name)
                .cloned()
        });
        let working = bringing.is_some() && !job.as_ref().is_some_and(|j| j.done);
        let failed = job
            .as_ref()
            .filter(|j| j.done && j.error.is_some())
            .cloned();
        let from = match found.from.as_str() {
            "casaos" => Some("From CasaOS"),
            "compose" => Some("From Docker Compose"),
            _ => None,
        };
        let state = if working {
            let text = job.as_ref().map(step_text).unwrap_or_else(|| "Starting…".into());
            doing(SharedString::from(format!("bring-{}", found.project)), text, theme)
        } else {
            let (text, up) = running(found);
            state_of(text, up.then(|| Color::hex(GREEN)), theme)
        };
        let item = found.clone();
        div()
            .child(
                line()
                    .gap_x_3()
                    .child(icon_element(&look, 36., theme, cx))
                    .child(named(shown, blocked.or(from).map(SharedString::from), theme))
                    .child(state)
                    .when(blocked.is_none() && !managed, |el| {
                        el.child(
                            action(
                                SharedString::from(format!("bring-in-{}", found.project)),
                                if working { "Bringing in…" } else { "Bring in" },
                                theme,
                            )
                            .disabled(working)
                            .when(!working, |el| {
                                el.on_click(cx.listener(move |_, _, _, cx| {
                                    let found = item.clone();
                                    let page = cx.entity().downgrade();
                                    let project = found.project.clone();
                                    let view = cx.new(|cx| {
                                        let name =
                                            cx.new(|cx| TextInput::new(cx).placeholder("Name"));
                                        let suggested =
                                            if found.problem.as_deref() == Some("app_exists") {
                                                String::new()
                                            } else {
                                                found.name.clone().unwrap_or_default()
                                            };
                                        name.update(cx, |input, cx| input.set_value(suggested, cx));
                                        let me = cx.entity().downgrade();
                                        name.update(cx, |input, _| {
                                            input.on_change(move |_, cx| {
                                                let _ = me.update(cx, |_, cx| cx.notify());
                                            })
                                        });
                                        BringIn {
                                            found,
                                            name,
                                            embed: false,
                                            pending: false,
                                            problem: None,
                                            on_started: Rc::new(move |name, cx| {
                                                let project = project.clone();
                                                let _ = page.update(cx, |this, cx| {
                                                    this.bringing.insert(project, name);
                                                    cx.notify();
                                                });
                                            }),
                                        }
                                    });
                                    dialog::show(view, cx);
                                }))
                            }),
                        )
                    }),
            )
            .children(failed.map(|job| div().px_4().pb_3().child(job_problem(&job, theme))))
            .into_any_element()
    }
}

impl Render for Apps {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let query = self.apps.read(cx);
        let error = query.error.as_ref().map(error_text);
        let apps: Option<Vec<Service>> = query
            .data
            .as_ref()
            .map(|all| all.iter().filter(|a| !a.background).cloned().collect());
        let install = action("install-app", "Install service", &theme)
            .on_click(|_, _, cx| {
                let view = cx.new(Install::new);
                dialog::show(view, cx);
            })
            .into_any_element();
        let mut services = None;
        if let Some(mut apps) = apps {
            apps.sort_by_key(|app| app.name.clone());
            let jobs = data::query::<data::Jobs>(cx);
            let mut rows = Vec::new();
            for app in apps {
                let row = self
                    .rows
                    .entry(app.name.clone())
                    .or_insert_with(|| {
                        cx.new(|cx| {
                            cx.observe(&jobs, |_, _, cx| cx.notify()).detach();
                            AppRow {
                                app: app.clone(),
                                jobs: jobs.clone(),
                                pending: false,
                                problem: None,
                            }
                        })
                    })
                    .clone();
                row.update(cx, |row, _| row.app = app);
                rows.push(row.into_any_element());
            }
            services = Some(if rows.is_empty() {
                nothing("cube", "No services installed yet", &theme)
            } else {
                card(rows, &theme)
            });
        }
        let page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(error.map(|e| problem(e, &theme)))
            .child(section("Installed", Some(install), div().children(services)));
        let found = self
            .found
            .read(cx)
            .data
            .as_ref()
            .map(|f| f.found.clone())
            .unwrap_or_default();
        let (ours, others): (Vec<_>, Vec<_>) = found.iter().partition(|found| found.role.is_some());
        let others: Vec<_> = others.into_iter().map(|item| self.found_row(item, &theme, cx)).collect();
        let ours: Vec<_> = ours.into_iter().map(|item| self.found_row(item, &theme, cx)).collect();
        page.when(!others.is_empty(), |el| {
            el.child(section("Found on this server", None, card(others, &theme)))
        })
        .when(!ours.is_empty(), |el| el.child(section("Run by innaticalOS", None, card(ours, &theme))))
    }
}
