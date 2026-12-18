use std::{collections::HashMap, rc::Rc};

use api::{Access, ApiError, Service, FoundService, Server};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use serde_json::json;

use crate::{
    color::Color,
    data::{self, Query},
    dialog,
    dock::{DockIcon, icon_element},
    icon::Builtin,
    launch::installed_look,
    errors::error_text,
    jobs::{job_problem, spinner, step_text},
    parts::{problem, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, checkbox, icon, icon_button},
};

const EXAMPLE: &str = "services:\n  web:\n    image: nginx\n    ports:\n      - \"8080:80\"";

fn status(status: &str) -> (&'static str, Option<Color>) {
    match status {
        "running" => ("Running", Some(Color::hex(0x10b981))),
        "partial" => ("Partly running", Some(Color::hex(0xf59e0b))),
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
    on_remove: Rc<dyn Fn(bool, &mut gpui::App)>,
}

impl RemoveApp {
    pub fn new(
        name: impl Into<String>,
        on_remove: impl Fn(bool, &mut gpui::App) + 'static,
    ) -> Self {
        Self {
            name: name.into(),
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let this = cx.entity().downgrade();
        dialog::card(480., &theme)
            .child(dialog::header(format!("{} {}?", self.verb, self.name), "Its containers are deleted. Its data and backups are kept unless you choose to delete them.", &theme))
            .child(choice("volumes", "Delete its data and backups too", None, self.volumes, &theme, move |cx| {
                let _ = this.update(cx, |this, cx| {
                    this.volumes = !this.volumes;
                    cx.notify();
                });
            }))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("remove", self.verb, Variant::Destructive, Size::Default, &theme)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let (remove, volumes) = (this.on_remove.clone(), this.volumes);
                        dialog::close(cx);
                        remove(volumes, cx);
                    }))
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
                        "It uses the server's own network. Enter the port its web page is on.",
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
                "Off: only you, signed in to innatical Cloud."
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
                "Anyone on your network can reach it, without innatical Cloud."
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
                Some("Show it on the desktop instead of a new tab. Some services don't work this way."),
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
                        SharedString::from(if s.primary {
                            format!("{} · Primary", s.name)
                        } else {
                            s.name.clone()
                        }),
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
                "It stops while its data is copied, then starts on the other server. The copy here is removed once it's running there.",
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
            .filter(|s| s.id != from && s.health != "down")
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
        let view = cx.new(|_| {
            RemoveApp::new(self.app.name.clone(), move |volumes, cx| {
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
        let (text, dot) = status(&app.status);

        let mut meta = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_1()
            .text_size(px(14.))
            .text_color(theme.mist)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(if busy {
                        spinner(
                            SharedString::from(format!("ring-{}", app.name)),
                            14.,
                            theme.primary,
                        )
                        .into_any_element()
                    } else {
                        div()
                            .size_2()
                            .rounded_full()
                            .bg(dot.unwrap_or(theme.mist))
                            .into_any_element()
                    })
                    .child(div().font_features(tabular()).child(match (&job, busy) {
                        (Some(job), true) => step_text(job),
                        _ => text.to_owned(),
                    })),
            );
        if let (Some(address), Some(_), true) =
            (&address, app.port, remote.as_ref().is_some_and(|r| r.local))
        {
            let url = format!("https://{}.local.{address}", app.name);
            meta = meta.child(
                div()
                    .id("at-home")
                    .text_color(theme.primary)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .child("At home"),
            );
        }
        if let Some(version) = &app.version {
            meta = meta.child(format!("Version {version}"));
        }
        if app.port.is_some() && app.public {
            meta = meta.child("Open to anyone");
        }
        if app.local {
            meta = meta.child("On your home network");
        }

        let (shown, look) = installed_look(&app.name, cx);
        let id = |what: &str| SharedString::from(format!("{what}-{}", app.name));
        let mut actions = div()
            .flex()
            .gap_1()
            .child(
                button(id("toggle"), "", Variant::Ghost, Size::Default, &theme)
                    .disabled(pending)
                    .child(
                        icon(if up { "stop" } else { "play" })
                            .size(px(14.))
                            .text_color(theme.foreground),
                    )
                    .child(if up { "Stop" } else { "Start" })
                    .when(!pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.act(if up { "stop" } else { "start" }, cx)
                        }))
                    }),
            )
            .child({
                let off = pending || app.status == "not_created";
                button(id("restart"), "", Variant::Ghost, Size::Default, &theme)
                    .disabled(off)
                    .child(
                        icon("rotate-right")
                            .size(px(14.))
                            .text_color(theme.foreground),
                    )
                    .child("Restart")
                    .when(!off, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.act("restart", cx)))
                    })
            })
            .child({
                let off = pending || address.is_none();
                let address = address.clone().unwrap_or_default();
                icon_button(id("access"), "globe", &theme)
                    .disabled(off)
                    .when(!off, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.access(address.clone(), cx)),
                        )
                    })
            });
        if servers.len() > 1 && app.server.is_some() {
            actions = actions.child(
                icon_button(id("move"), "right-left", &theme)
                    .disabled(pending)
                    .when(!pending, |el| {
                        el.on_click(
                            cx.listener(move |this, _, _, cx| this.relocate(servers.clone(), cx)),
                        )
                    }),
            );
        }
        actions = actions.child(
            icon_button(id("remove"), "trash", &theme)
                .disabled(pending)
                .when(!pending, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.remove(cx)))
                }),
        );

        div()
            .flex()
            .flex_col()
            .gap_3()
            .py_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .min_w(px(240.))
                            .flex_1()
                            .items_center()
                            .gap_4()
                            .child(icon_element(&look, 44., &theme, cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(shown),
                                            )
                                            .children(app.server_name.clone().map(|name| {
                                                div()
                                                    .flex_none()
                                                    .px_2()
                                                    .rounded_full()
                                                    .bg(theme.foreground.alpha(0.05))
                                                    .text_size(px(12.))
                                                    .text_color(theme.mist)
                                                    .child(name)
                                            })),
                                    )
                                    .child(meta),
                            ),
                    )
                    .child(actions),
            )
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(
                failed
                    .filter(|_| !pending)
                    .map(|job| job_problem(&job, &theme)),
            )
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
                "Its containers stop and start again under innatical OS, usually within seconds. Its data stays where it is. If it doesn't start, the original comes back.",
                &theme,
            ))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(div().flex().flex_col().gap_2().child(label("Name")).child(self.name.clone()))
            .child(choice("bring-embed", "Open in a window", Some("Show it on the desktop instead of a new tab. Some services don't work this way."), self.embed, &theme, move |cx| {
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

fn running(found: &FoundService) -> String {
    let total = found.containers.len();
    let up = found
        .containers
        .iter()
        .filter(|c| c.state == "running")
        .count();
    if up == total {
        if total > 1 {
            format!("All {up} running")
        } else {
            "Running".into()
        }
    } else if up == 0 {
        "Stopped".into()
    } else {
        format!("{up} of {total} running")
    }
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
        let blocked = match found.problem.as_deref() {
            Some("managed") => Some(match found.role.as_deref() {
                Some("tailscale") => "It gives this server Tailscale access, so it can't be managed here.",
                Some("tunnel") => "It connects this server to the Cloudflare Tunnel, so it can't be managed here.",
                Some("mesh") => "It lets apps reach apps on your other servers, so it can't be managed here.",
                _ => "It can't be managed here.",
            }),
            Some("compose_file_missing") => {
                Some("Its Compose file isn't on this server, so it can't be brought in.")
            }
            Some("not_compose") => {
                Some("It wasn't started with Docker Compose, so it can't be brought in.")
            }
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
            "casaos" => "From CasaOS",
            "compose" => "From Docker Compose",
            "innos" => "Run by innatical OS",
            _ => "Started without Docker Compose",
        };
        let meta = if working {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(spinner(
                    SharedString::from(format!("bring-{}", found.project)),
                    14.,
                    theme.primary,
                ))
                .child(
                    job.as_ref()
                        .map(step_text)
                        .unwrap_or_else(|| "Starting…".into()),
                )
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap_x_3()
                .child(from)
                .child(running(found))
                .children(blocked)
        };
        let item = found.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .py_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .min_w(px(240.))
                            .flex_1()
                            .items_center()
                            .gap_4()
                            .child(icon_element(&look, 44., theme, cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(shown),
                                    )
                                    .child(meta.text_size(px(14.)).text_color(theme.mist)),
                            ),
                    )
                    .when(blocked.is_none(), |el| {
                        el.child(
                            button(
                                SharedString::from(format!("bring-in-{}", found.project)),
                                if working {
                                    "Bringing in…"
                                } else {
                                    "Bring in"
                                },
                                Variant::Outline,
                                Size::Default,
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
            .children(failed.map(|job| job_problem(&job, theme)))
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
            .map(|all| all.iter().filter(|a| !a.service).cloned().collect());
        let mut page = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div().flex().child(
                    button("install-app", "", Variant::Primary, Size::Default, &theme)
                        .child(icon("plus").size(px(14.)).text_color(Color::WHITE))
                        .child("Install service")
                        .on_click(|_, _, cx| {
                            let view = cx.new(Install::new);
                            dialog::show(view, cx);
                        }),
                ),
            )
            .children(error.map(|e| problem(e, &theme)));
        if let Some(apps) = apps {
            if apps.is_empty() {
                page = page.child(div().text_color(theme.mist).child("No services installed yet."));
            }
            let jobs = data::query::<data::Jobs>(cx);
            let mut list = div().flex().flex_col();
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
                list = list.child(row);
            }
            page = page.child(list);
        }
        let found = self
            .found
            .read(cx)
            .data
            .as_ref()
            .map(|f| f.found.clone())
            .unwrap_or_default();
        if !found.is_empty() {
            let mut list = div().flex().flex_col();
            for item in &found {
                list = list.child(self.found_row(item, &theme, cx));
            }
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .pt_6()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Found on this server"))
                            .child(hint("Other containers on this server. Bring them in to manage them here.", &theme)),
                    )
                    .child(list),
            );
        }
        page
    }
}
