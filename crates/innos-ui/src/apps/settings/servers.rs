use std::{collections::BTreeMap, time::Duration};

use api::{ApiError, Cluster, ClusterServer, ClusterState, ServerLabels, Staying};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, div, prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    color::Color,
    dialog,
    errors::error_text,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

fn heading(title: impl Into<SharedString>, note: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(note)
}

pub(crate) fn tag(text: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .flex_none()
        .px_2()
        .rounded_full()
        .bg(theme.foreground.alpha(0.05))
        .text_size(px(12.))
        .text_color(theme.mist)
        .child(text)
}

fn input(cx: &mut Context<Servers>, placeholder: &'static str, mono: bool) -> Entity<TextInput> {
    let field = cx.new(|cx| {
        let field = TextInput::new(cx).placeholder(placeholder);
        if mono { field.mono() } else { field }
    });
    let this = cx.entity().downgrade();
    field.update(cx, |field, _| {
        field.on_change(move |_, cx| {
            let _ = this.update(cx, |_, cx| cx.notify());
        })
    });
    field
}

pub struct Servers {
    state: Option<Result<ClusterState, ApiError>>,
    staying: BTreeMap<String, Vec<Staying>>,
    token: Option<Result<String, ApiError>>,
    show_join: bool,
    name: Entity<TextInput>,
    join: Entity<TextInput>,
    address: Entity<TextInput>,
    code: Entity<TextInput>,
    added: Option<String>,
    zone: Entity<TextInput>,
    labels: Entity<TextInput>,
    labelling: Option<String>,
    copied: bool,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

fn written(labels: &BTreeMap<String, String>) -> String {
    let each = labels.iter().map(|(name, value)| format!("{name}={value}"));
    each.collect::<Vec<_>>().join(", ")
}

fn left(staying: &[Staying], theme: &Theme) -> gpui::Div {
    let lines = staying.iter().map(|s| hint(format!("{}: {}", s.service, s.why), theme));
    let title = match staying.is_empty() {
        true => "It's empty, so you can turn it off or remove it.",
        false => "Still on it:",
    };
    div().flex().flex_col().gap_1().px_4().pb_4().child(hint(title, theme)).children(lines)
}

/// Anything that isn't `name=value` is kept as a name without a value, so the server can refuse it.
fn read_labels(text: &str) -> BTreeMap<String, String> {
    text.split([',', ' '])
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(|label| label.split_once('=').unwrap_or((label, "")))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

impl Servers {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let api = cx.global::<Session>().api.clone();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let state = api.cluster().await;
                let cluster = state.as_ref().ok().and_then(|state| state.cluster.as_ref());
                let servers = cluster.map(|cluster| cluster.servers.as_slice()).unwrap_or_default();
                let mut staying = BTreeMap::new();
                for server in servers.iter().filter(|server| server.empty) {
                    if let Ok(found) = api.server_emptying(&server.id).await {
                        staying.insert(server.id.clone(), found.staying);
                    }
                }
                if this
                    .update(cx, |this, cx| {
                        this.state = Some(state);
                        this.staying = staying;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                crate::poll::wait(Duration::from_secs(3), cx).await;
            }
        });
        Self {
            state: None,
            staying: BTreeMap::new(),
            token: None,
            show_join: false,
            name: input(cx, "Name it, like Home lab", false),
            join: input(cx, "INNOS1…", true),
            address: input(cx, "192.168.1.20", true),
            code: input(cx, "XXXX-XXXX-XXXX-XXXX", true),
            added: None,
            zone: input(cx, "Zone, like garage", false),
            labels: input(cx, "Labels, like ssd=true, rack=2", false),
            labelling: None,
            copied: false,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<Option<ClusterState>, ApiError> + 'static,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(state) => {
                        if let Some(state) = state {
                            this.state = Some(Ok(state));
                        }
                        done(this, cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn text(&self, field: &Entity<TextInput>, cx: &gpui::App) -> String {
        field.read(cx).value().trim().to_owned()
    }

    fn load_token(&mut self, rotate: bool, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let token = if rotate {
                api.rotate_cluster_token().await
            } else {
                api.cluster_token().await
            };
            let _ = this.update(cx, |this, cx| {
                this.token = Some(token.map(|t| t.token));
                this.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let can_join = !self.text(&self.join, cx).is_empty() && !self.pending;
        div()
            .flex()
            .flex_col()
            .gap_10()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("Start a cluster", hint("Link this server with others so they work as one. The cluster keeps running if one of them goes down.", theme)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_3()
                            .child(div().flex_1().min_w(px(200.)).max_w(px(320.)).child(self.name.clone()))
                            .child(button("start-cluster", "Start a cluster", Variant::Primary, Size::Large, theme).disabled(self.pending).on_click(cx.listener(|this, _, _, cx| {
                                let name = this.text(&this.name, cx);
                                this.run(cx, async move |api| api.create_cluster(&name).await.map(Some), |_, _| {});
                            }))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("Join a cluster", hint("Paste the join token from Settings › Servers on a server that's already in the cluster.", theme)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_3()
                            .child(div().flex_1().min_w(px(200.)).max_w(px(448.)).child(self.join.clone()))
                            .child(
                                button("join-cluster", if self.pending { "Joining…" } else { "Join" }, Variant::Outline, Size::Large, theme)
                                    .disabled(!can_join)
                                    .when(can_join, |el| {
                                        el.on_click(cx.listener(|this, _, _, cx| {
                                            let token = this.text(&this.join, cx);
                                            this.run(cx, async move |api| api.join_cluster(&token).await.map(Some), |_, _| {});
                                        }))
                                    }),
                            ),
                    ),
            )
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .into_any_element()
    }

    fn row(
        &self,
        server: &ClusterServer,
        alone: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.pending;
        let guarded = server.primary && server.health == "up" && !alone;
        let dot = match server.health.as_str() {
            "up" => Color::hex(0x10b981),
            "down" => Color::hex(0xef4444),
            _ => theme.foreground.alpha(0.3),
        };
        let health = match server.health.as_str() {
            "up" => "Online",
            "down" => "Offline",
            _ => "Unknown",
        };
        let mut name = div().flex().min_w_0().items_center().gap_2().child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(server.name.clone()),
        );
        for (on, text) in [
            (server.primary, "Primary"),
            (server.witness, "Witness"),
            (server.me, "This server"),
            (server.leader, "Leader"),
            (server.role == "learner", "Standby"),
            (server.empty, "Being emptied"),
        ] {
            if on {
                name = name.child(tag(text, theme));
            }
        }
        let details = [
            server.about.zone.clone().map(|zone| format!("Zone {zone}")),
            server.arch.clone(),
            Some(written(&server.about.labels)).filter(|labels| !labels.is_empty()),
            server.disk.map(|disk| format!("Disk {}% full", disk.used_percent())),
        ];
        let labelling = self.labelling.as_ref() == Some(&server.id);
        let about = div()
            .flex()
            .flex_1()
            .min_w(px(260.))
            .items_center()
            .gap_3()
            .child(div().size(px(10.)).flex_none().rounded_full().bg(dot))
            .child(
                div().min_w_0().flex_1().child(name).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_3()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(health)
                        .child(div().font_family(MONO).child(server.address.clone()))
                        .children(details.into_iter().flatten().map(|text| div().child(text))),
                ),
            );
        let this = cx.entity().downgrade();
        let id = server.id.clone();
        let mut row = div().flex().flex_wrap().items_center().gap_3().child(
            button(SharedString::from(format!("labels-{id}")), "Labels", Variant::Ghost, Size::Small, theme)
                .text_color(theme.mist)
                .on_click(cx.listener({
                    let (id, set) = (id.clone(), server.set.clone());
                    move |this, _, _, cx| {
                        if this.labelling.take().as_ref() != Some(&id) {
                            this.labelling = Some(id.clone());
                            this.problem = None;
                            this.zone.update(cx, |f, cx| f.set_value(set.zone.clone().unwrap_or_default(), cx));
                            this.labels.update(cx, |f, cx| f.set_value(written(&set.labels), cx));
                        }
                        cx.notify();
                    }
                })),
        );
        if !alone {
            row = row.child(if server.primary {
                let this = this.clone();
                dialog::confirm_button(
                    format!("unset-{id}"),
                    "Unset primary",
                    format!("Stop preferring {}?", server.name),
                    "Every server becomes equal. Leadership and the Cloud address stay where they are until the leader goes offline, new services install on the server you pick, and this server can be removed.",
                    busy,
                    theme,
                    move |cx| {
                        let _ = this.update(cx, |this, cx| this.run(cx, async move |api| api.set_primary(None).await.map(Some), |_, _| {}));
                    },
                )
            } else if server.witness {
                let this = this.clone();
                let id = id.clone();
                dialog::confirm_button(
                    format!("unwitness-{id}"),
                    "Run services",
                    format!("Let {} run services?", server.name),
                    "It keeps voting and can run services, databases and backup copies again.",
                    busy,
                    theme,
                    move |cx| {
                        let id = id.clone();
                        let _ = this.update(cx, |this, cx| this.run(cx, async move |api| api.set_witness(&id, false).await.map(Some), |_, _| {}));
                    },
                )
            } else {
                let id = id.clone();
                button(SharedString::from(format!("primary-{id}")), "Make primary", Variant::Ghost, Size::Small, theme)
                    .text_color(theme.mist)
                    .disabled(busy)
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let id = id.clone();
                            this.run(cx, async move |api| api.set_primary(Some(&id)).await.map(Some), |_, _| {});
                        }))
                    })
                    .into_any_element()
            });
            if !server.primary && !server.witness {
                let this = this.clone();
                let id = id.clone();
                row = row.child(dialog::confirm_button(
                    format!("witness-{id}"),
                    "Make witness",
                    format!("Make {} a witness?", server.name),
                    "It keeps voting, so the cluster can still decide who takes over when another server goes offline, but it stops running services, databases and backup copies. They move to the other servers. Use this for a small server that only breaks ties.",
                    busy,
                    theme,
                    move |cx| {
                        let id = id.clone();
                        let _ = this.update(cx, |this, cx| this.run(cx, async move |api| api.set_witness(&id, true).await.map(Some), |_, _| {}));
                    },
                ));
            }
        }
        if !alone && !server.witness {
            let this = this.clone();
            let (id, empty) = (id.clone(), !server.empty);
            let (label, title, description) = if empty {
                (
                    "Empty",
                    format!("Move everything off {}?", server.name),
                    "Its services, databases and jobs move to the other servers, and nothing new starts on it. Services that are set to run on it stay, and so does anything that doesn't fit elsewhere. Do this before you work on the server or remove it.",
                )
            } else {
                (
                    "Use again",
                    format!("Let {} run services again?", server.name),
                    "New copies can start on it. What moved away stays where it is until something changes.",
                )
            };
            row = row.child(dialog::confirm_button(format!("empty-{id}"), label, title, description, busy, theme, move |cx| {
                let id = id.clone();
                let _ = this.update(cx, |this, cx| {
                    this.run(cx, async move |api| api.set_server_empty(&id, empty).await.map(Some), |_, _| {})
                });
            }));
        }
        if !guarded {
            row = row.child(if server.me {
                let description = if alone {
                    "This is the only server, so the cluster ends. This server keeps its services, files, people and Cloud address."
                } else {
                    "This server runs on its own again. It keeps its services and files, but stops sharing settings and no longer answers the cluster's Cloud address."
                };
                dialog::confirm_button("leave", "Leave", "Leave the cluster?", description, busy, theme, move |cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.run(cx, async move |api| api.leave_cluster().await.map(Some), |_, cx| {
                            crate::data::reset(cx);
                        })
                    });
                })
            } else {
                let description = if server.primary {
                    "This is your primary, and it's offline. The cluster picks a new leader and stops preferring one. It runs on its own if it comes back. To add it back, run the join command on it."
                } else {
                    "It stops sharing the cluster's settings and Cloud address, and runs on its own with its services and files. To add it back, run the join command on it."
                };
                dialog::confirm_button(format!("remove-{id}"), "Remove", format!("Remove {}?", server.name), description, busy, theme, move |cx| {
                    let id = id.clone();
                    let _ = this.update(cx, |this, cx| {
                        this.run(
                            cx,
                            async move |api| {
                                api.remove_cluster_server(&id).await?;
                                api.cluster().await.map(Some)
                            },
                            |_, _| {},
                        )
                    });
                })
            });
        }
        let staying = self.staying.get(&server.id).filter(|_| server.empty);
        div()
            .child(div().flex().flex_wrap().items_center().gap_x_3().gap_y_1().px_4().py_3().child(about).child(row))
            .children(staying.map(|staying| left(staying, theme)))
            .when(labelling, |el| el.child(self.label_editor(server, theme, cx)))
            .into_any_element()
    }

    fn label_editor(
        &self,
        server: &ClusterServer,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = server.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .pb_4()
            .child(hint("Services can ask for a zone or a label to choose where they run, and copies are spread over the zones. A zone is whatever tends to fail together, like a building or a room.", theme))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(div().w(px(200.)).child(self.zone.clone()))
                    .child(div().flex_1().min_w(px(200.)).max_w(px(448.)).child(self.labels.clone()))
                    .child(
                        button("save-labels", "Save", Variant::Primary, Size::Large, theme)
                            .disabled(self.pending)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let zone = Some(this.text(&this.zone, cx)).filter(|zone| !zone.is_empty());
                                let labels = read_labels(&this.text(&this.labels, cx));
                                let (id, set) = (id.clone(), ServerLabels { zone, labels });
                                this.run(
                                    cx,
                                    async move |api| api.set_server_labels(&id, &set).await.map(Some),
                                    |this, _| this.labelling = None,
                                );
                            })),
                    ),
            )
            .children(self.problem.clone().map(|p| problem(p, theme)))
    }

    fn add_server(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = !self.text(&self.address, cx).is_empty()
            && !self.text(&self.code, cx).is_empty()
            && !self.pending;
        let mut join = div().flex().flex_col().gap_3().child(
            div()
                .id("show-join")
                .text_size(px(14.))
                .text_color(theme.mist)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_join = !this.show_join;
                    if this.show_join && this.token.is_none() {
                        this.load_token(false, cx);
                    }
                    cx.notify();
                }))
                .child("Can't reach it from here? Run a command on it instead"),
        );
        if self.show_join {
            match &self.token {
                Some(Ok(token)) => {
                    let command = format!("sudo innos join {token}");
                    let copy = command.clone();
                    join = join.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .px_3()
                                    .py_2()
                                    .rounded_xl()
                                    .bg(theme.foreground.alpha(0.05))
                                    .font_family(MONO)
                                    .text_size(px(14.))
                                    .child(command),
                            )
                            .child(
                                button("copy-join", "", Variant::Outline, Size::Default, theme)
                                    .child(icon("copy").size(px(14.)).text_color(theme.foreground))
                                    .child(if self.copied { "Copied" } else { "Copy" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy.clone(),
                                        ));
                                        this.copied = true;
                                        cx.notify();
                                    })),
                            ),
                    );
                }
                Some(Err(error)) => join = join.child(problem(error_text(error), theme)),
                None => {}
            }
            join = join.child(
                div().flex().child(
                    button(
                        "rotate-token",
                        "Make a new token",
                        Variant::Ghost,
                        Size::Default,
                        theme,
                    )
                    .text_color(theme.mist)
                    .on_click(cx.listener(|this, _, _, cx| this.load_token(true, cx))),
                ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(
                "Add a server",
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_1()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(div().max_w_full().child("Install innaticalOS on it, then run"))
                    .child(
                        div()
                            .font_family(MONO)
                            .text_color(theme.foreground)
                            .child("sudo inn os setup"),
                    )
                    .child(div().max_w_full().child("there and enter its address and code here.")),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(div().w(px(224.)).child(self.address.clone()))
                    .child(div().w(px(224.)).child(self.code.clone()))
                    .child(
                        button(
                            "add-server",
                            if self.pending {
                                "Adding…"
                            } else {
                                "Add server"
                            },
                            Variant::Primary,
                            Size::Large,
                            theme,
                        )
                        .disabled(!ready)
                        .when(ready, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| {
                                let (address, code) =
                                    (this.text(&this.address, cx), this.text(&this.code, cx));
                                let shown = address.clone();
                                this.added = None;
                                this.run(
                                    cx,
                                    async move |api| {
                                        api.add_cluster_server(&address, &code).await.map(Some)
                                    },
                                    move |this, cx| {
                                        this.added = Some(shown);
                                        this.address.update(cx, |f, cx| f.clear(cx));
                                        this.code.update(cx, |f, cx| f.clear(cx));
                                    },
                                );
                            }))
                        }),
                    ),
            )
            .children(self.problem.clone().filter(|_| self.labelling.is_none()).map(|p| problem(p, theme)))
            .children(self.added.clone().map(|address| {
                div().text_size(px(14.)).child(format!(
                    "Added {address}. It shows up in the list as it connects."
                ))
            }))
            .child(join)
            .into_any_element()
    }

    fn members(&self, cluster: &Cluster, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let voters = cluster.servers.iter().filter(|s| s.role == "voter").count();
        let down = cluster
            .servers
            .iter()
            .filter(|s| s.role == "voter" && s.health == "down")
            .count();
        let leaderless = !cluster.servers.iter().any(|s| s.leader);
        let tolerance = voters.saturating_sub(1) / 2;
        let stuck = leaderless || down > tolerance;
        let mut summary = if voters == 1 {
            "One server decides for the cluster. Add two more so it keeps running if one goes down."
                .to_owned()
        } else {
            format!(
                "{voters} servers vote on changes, so the cluster keeps running with {tolerance} of them offline."
            )
        };
        if leaderless {
            summary.push_str(" Right now there's no leader, because too few voting servers can be reached, so changes are paused.");
        } else if stuck {
            summary.push_str(" Too many are offline right now, so changes are paused.");
        }
        let alone = cluster.servers.len() == 1;
        let mut list = div()
            .flex()
            .flex_col()
            .rounded_2xl()
            .border_1()
            .border_color(theme.foreground.alpha(0.1));
        for (i, server) in cluster.servers.iter().enumerate() {
            list = list.child(
                div()
                    .when(i > 0, |el| {
                        el.border_t_1().border_color(theme.foreground.alpha(0.1))
                    })
                    .child(self.row(server, alone, theme, cx)),
            );
        }
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(
                if cluster.name.is_empty() {
                    "Cluster".to_owned()
                } else {
                    cluster.name.clone()
                },
                hint(summary, theme),
            ))
            .child(list);
        if stuck {
            let this = cx.entity().downgrade();
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w_0()
                            .flex_1()
                            .child(div().font_weight(FontWeight::MEDIUM).child("Servers gone for good?"))
                            .child(hint("If the offline servers won't come back, carry on with just this server. It keeps the cluster's people and settings.", theme)),
                    )
                    .child(dialog::confirm_button(
                        "recover",
                        "Recover with only this server",
                        "Recover with only this server?",
                        "Only do this if the offline servers are gone for good. If one comes back, it sees the cluster carried on without it and runs on its own, keeping its services and files. You can add it again with the join command.",
                        self.pending,
                        theme,
                        move |cx| {
                            let _ = this.update(cx, |this, cx| this.run(cx, async move |api| api.recover_cluster().await.map(Some), |_, _| {}));
                        },
                    )),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_10()
            .child(section)
            .child(self.add_server(theme, cx))
            .into_any_element()
    }
}

impl Render for Servers {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        match self.state.clone() {
            None => div().into_any_element(),
            Some(Err(error)) => problem(error_text(&error), &theme).into_any_element(),
            Some(Ok(ClusterState {
                cluster: Some(cluster),
            })) => self.members(&cluster, &theme, cx),
            Some(Ok(ClusterState { cluster: None })) => self.start(&theme, cx),
        }
    }
}
