use std::{collections::BTreeMap, time::Duration};

use api::{ApiError, Cluster, ClusterServer, ClusterState, ServerLabels, Staying};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, WeakEntity, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{GREEN, RED, TEXT, action, badge, card, copy, dot, hero, item, line, mono, more, quiet};
use crate::{
    MONO,
    color::Color,
    confirm, dialog,
    errors::error_text,
    menu,
    parts::{meter, problem, section, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

const SETUP: &str = "sudo inn os setup";

fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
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

#[derive(Clone)]
enum Work {
    Primary(Option<String>),
    Witness(String, bool),
    Empty(String, bool),
    Remove(String),
    Leave,
    Recover,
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
        true => "Empty, safe to turn off or remove",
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

    fn change(&mut self, work: Work, cx: &mut Context<Self>) {
        let leaving = matches!(work, Work::Leave);
        self.run(
            cx,
            async move |api| {
                match work {
                    Work::Primary(id) => api.set_primary(id.as_deref()).await,
                    Work::Witness(id, on) => api.set_witness(&id, on).await,
                    Work::Empty(id, on) => api.set_server_empty(&id, on).await,
                    Work::Leave => api.leave_cluster().await,
                    Work::Recover => api.recover_cluster().await,
                    Work::Remove(id) => {
                        api.remove_cluster_server(&id).await?;
                        api.cluster().await
                    }
                }
                .map(Some)
            },
            move |_, cx| {
                if leaving {
                    crate::data::reset(cx);
                }
            },
        );
    }

    fn text(&self, field: &Entity<TextInput>, cx: &App) -> String {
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
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let can_join = !self.text(&self.join, cx).is_empty() && !self.pending;
        let create = button("start-cluster", "Start a cluster", Variant::Primary, Size::Default, theme)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| {
                let name = this.text(&this.name, cx);
                this.run(cx, async move |api| api.create_cluster(&name).await.map(Some), |_, _| {});
            }));
        let label = if self.pending { "Joining…" } else { "Join" };
        let join = button("join-cluster", label, Variant::Outline, Size::Default, theme)
            .disabled(!can_join)
            .when(can_join, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    let token = this.text(&this.join, cx);
                    this.run(cx, async move |api| api.join_cluster(&token).await.map(Some), |_, _| {});
                }))
            });
        let field = |input: &Entity<TextInput>| div().flex_1().min_w(px(200.)).child(input.clone());
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hero(badge("server", 64., theme), "One server", "Link more so they keep each other running", theme))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(section(
                "Start a cluster",
                None,
                card(vec![line().gap_x_2().child(field(&self.name)).child(create).into_any_element()], theme),
            ))
            .child(section(
                "Join one with its token",
                None,
                card(vec![line().gap_x_2().child(field(&self.join)).child(join).into_any_element()], theme),
            ))
            .into_any_element()
    }

    fn edit_labels(&mut self, server: &ClusterServer, cx: &mut Context<Self>) {
        self.labelling = Some(server.id.clone());
        self.problem = None;
        let set = server.set.clone();
        self.zone.update(cx, |f, cx| f.set_value(set.zone.unwrap_or_default(), cx));
        self.labels.update(cx, |f, cx| f.set_value(written(&set.labels), cx));
        cx.notify();
    }

    fn actions(this: &WeakEntity<Self>, server: &ClusterServer, alone: bool) -> Vec<menu::Item> {
        let (name, id) = (&server.name, &server.id);
        let mut items = vec![menu::item("Labels and zone", {
            let (this, server) = (this.clone(), server.clone());
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.edit_labels(&server, cx));
            }
        })];
        let change = |label: &'static str, title: String, text: &'static str, work: Work| {
            let (this, name) = (this.clone(), name.clone());
            menu::item(label, move |_, cx| {
                let (this, work) = (this.clone(), work.clone());
                let leaves = matches!(work, Work::Leave | Work::Remove(_));
                let run = move |_: &mut Window, cx: &mut App| {
                    let work = work.clone();
                    let _ = this.update(cx, |this, cx| this.change(work, cx));
                };
                if leaves {
                    confirm::typed(title.clone(), text, name.clone(), label, run, cx);
                } else {
                    dialog::confirm(title.clone(), text, label, run, cx);
                }
            })
        };
        if !alone {
            items.push(if server.primary {
                change(
                    "Unset primary",
                    format!("Stop preferring {name}?"),
                    "Every server becomes equal. Nothing moves until the leader goes offline, and this server can be removed.",
                    Work::Primary(None),
                )
            } else if server.witness {
                change(
                    "Let it run services",
                    format!("Let {name} run services?"),
                    "It keeps voting and can run services, databases and backup copies again.",
                    Work::Witness(id.clone(), false),
                )
            } else {
                change(
                    "Make primary",
                    format!("Make {name} the primary?"),
                    "The cluster is led from it whenever it's online, and it can't be removed until you unset it.",
                    Work::Primary(Some(id.clone())),
                )
            });
            if !server.primary && !server.witness {
                items.push(change(
                    "Make witness",
                    format!("Make {name} a witness?"),
                    "It only votes on who takes over. Its services, databases and backup copies move to the other servers.",
                    Work::Witness(id.clone(), true),
                ));
            }
            if !server.witness {
                items.push(if server.empty {
                    change(
                        "Use again",
                        format!("Let {name} run services again?"),
                        "New copies can start on it. What moved away stays where it is until something changes.",
                        Work::Empty(id.clone(), false),
                    )
                } else {
                    change(
                        "Empty",
                        format!("Move everything off {name}?"),
                        "Its services, databases and jobs move to the other servers. What's set to run on it stays, and so does anything that doesn't fit elsewhere.",
                        Work::Empty(id.clone(), true),
                    )
                });
            }
        }
        if server.primary && server.health == "up" && !alone {
            return items;
        }
        items.push(menu::Item::Separator);
        let gone = if server.me {
            let text = if alone {
                "This is the only server, so the cluster ends. This server keeps its services, files, people and Cloud address."
            } else {
                "This server runs on its own again. It keeps its services and files, but stops sharing settings and no longer answers the cluster's Cloud address."
            };
            change("Leave", "Leave the cluster?".into(), text, Work::Leave)
        } else {
            let text = if server.primary {
                "This is your primary, and it's offline. The cluster picks a new leader and stops preferring one. It runs on its own if it comes back. To add it back, run the join command on it."
            } else {
                "It stops sharing the cluster's settings and Cloud address, and runs on its own with its services and files. To add it back, run the join command on it."
            };
            change("Remove", format!("Remove {name}?"), text, Work::Remove(id.clone()))
        };
        items.push(gone.destructive());
        items
    }

    fn row(&self, server: &ClusterServer, alone: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let light = match server.health.as_str() {
            "up" => Color::hex(GREEN),
            "down" => Color::hex(RED),
            _ => theme.foreground.alpha(0.3),
        };
        let mut name = div().flex().flex_wrap().min_w_0().items_center().gap_2().child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(server.name.clone()),
        );
        for (on, text) in [
            (server.health == "down", "Offline"),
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
            server.about.zone.clone(),
            server.arch.clone(),
            Some(written(&server.about.labels)).filter(|labels| !labels.is_empty()),
        ];
        let disk = server.disk.map(|disk| {
            let full = disk.used_percent();
            let id = SharedString::from(format!("disk-{}", server.id));
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .child(icon("hard-drive").size(px(14.)).text_color(theme.mist))
                .child(div().w(px(80.)).child(meter(id, full as f64, 6., theme)))
                .child(quiet(format!("{full}%"), theme).w(px(36.)).text_right().font_features(tabular()))
        });
        let (this, shown) = (cx.entity().downgrade(), server.clone());
        let staying = self.staying.get(&server.id).filter(|_| server.empty);
        let row = line()
            .gap_x_3()
            .child(dot(light))
            .child(
                div().flex_1().min_w(px(TEXT)).child(name).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_3()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(div().font_family(MONO).child(server.address.clone()))
                        .children(details.into_iter().flatten().map(|text| div().child(text))),
                ),
            )
            .children(disk)
            .child(more(format!("server-{}", server.id), theme, move |_| Self::actions(&this, &shown, alone)));
        div()
            .child(row)
            .children(staying.map(|staying| left(staying, theme)))
            .when(self.labelling.as_ref() == Some(&server.id), |el| el.child(self.label_editor(server, theme, cx)))
            .into_any_element()
    }

    fn label_editor(&self, server: &ClusterServer, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let id = server.id.clone();
        let cancel = button("cancel-labels", "Cancel", Variant::Outline, Size::Default, theme).on_click(cx.listener(
            |this, _, _, cx| {
                this.labelling = None;
                cx.notify();
            },
        ));
        let save = button("save-labels", "Save", Variant::Primary, Size::Default, theme)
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
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .pb_4()
            .child(div().w(px(200.)).child(self.zone.clone()))
            .child(div().flex_1().min_w(px(200.)).child(self.labels.clone()))
            .child(cancel)
            .child(save)
    }

    fn add_server(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let ready = !self.text(&self.address, cx).is_empty()
            && !self.text(&self.code, cx).is_empty()
            && !self.pending;
        let label = if self.pending { "Adding…" } else { "Add" };
        let add = button("add-server", label, Variant::Primary, Size::Default, theme)
            .disabled(!ready)
            .when(ready, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    let (address, code) = (this.text(&this.address, cx), this.text(&this.code, cx));
                    let shown = address.clone();
                    this.added = None;
                    this.run(
                        cx,
                        async move |api| api.add_cluster_server(&address, &code).await.map(Some),
                        move |this, cx| {
                            this.added = Some(shown);
                            this.address.update(cx, |f, cx| f.clear(cx));
                            this.code.update(cx, |f, cx| f.clear(cx));
                        },
                    );
                }))
            });
        let step = |number: &'static str, text: &'static str| {
            div()
                .flex()
                .flex_none()
                .w(px(190.))
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .size(px(22.))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.primary.alpha(0.15))
                        .text_color(theme.primary)
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(number),
                )
                .child(div().font_weight(FontWeight::MEDIUM).child(text))
        };
        let toggle = action("show-join", if self.show_join { "Hide" } else { "Use a command" }, theme).on_click(
            cx.listener(|this, _, _, cx| {
                this.show_join = !this.show_join;
                if this.show_join && this.token.is_none() {
                    this.load_token(false, cx);
                }
                cx.notify();
            }),
        );
        let mut rows = vec![
            line()
                .gap_x_2()
                .child(step("1", "Run this on it"))
                .child(mono(SETUP, theme))
                .child(copy("copy-setup", "Copy", SETUP, theme, cx))
                .into_any_element(),
            line()
                .gap_x_2()
                .child(step("2", "Enter what it shows"))
                .child(div().flex_1().min_w(px(150.)).child(self.address.clone()))
                .child(div().flex_1().min_w(px(200.)).child(self.code.clone()))
                .child(add)
                .into_any_element(),
            item("Can't reach it from here?", None, toggle, theme),
        ];
        if self.show_join {
            match &self.token {
                Some(Ok(token)) => {
                    let command = format!("sudo innos join {token}");
                    let renew = action("rotate-token", "New token", theme)
                        .on_click(cx.listener(|_, _, _, cx| {
                            let this = cx.entity().downgrade();
                            dialog::confirm(
                                "Make a new token?",
                                "The one shown now stops working. Servers that already joined stay.",
                                "New token",
                                move |_, cx| {
                                    let _ = this.update(cx, |this, cx| this.load_token(true, cx));
                                },
                                cx,
                            );
                        }));
                    rows.push(
                        line()
                            .gap_x_2()
                            .child(mono(command.clone(), theme))
                            .child(copy("copy-join", "Copy", command, theme, cx))
                            .child(renew)
                            .into_any_element(),
                    );
                }
                Some(Err(error)) => rows.push(line().child(problem(error_text(error), theme)).into_any_element()),
                None => {}
            }
        }
        let added = self.added.clone().map(|address| quiet(format!("Added {address}"), theme).into_any_element());
        section("Add a server", added, card(rows, theme)).into_any_element()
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
        let (all, up) = (cluster.servers.len(), cluster.servers.iter().filter(|s| s.health == "up").count());
        let summary = match tolerance.saturating_sub(down) {
            _ if all == 1 => "Add two more so it keeps running when one goes offline".to_owned(),
            _ if stuck => format!("{up} of {all} online"),
            0 => format!("{up} of {all} online, none can go offline"),
            spare => format!("{up} of {all} online, {spare} can go offline"),
        };
        let alone = all == 1;
        let rows = cluster.servers.iter().map(|server| self.row(server, alone, theme, cx)).collect();
        let name = if cluster.name.is_empty() { "Cluster".to_owned() } else { cluster.name.clone() };
        let here = cluster.servers.iter().find(|s| s.me).map(|s| s.name.clone()).unwrap_or_default();
        let recover = stuck.then(|| {
            let this = cx.entity().downgrade();
            let only = action("recover", "Use only this server", theme).disabled(self.pending).on_click(move |_, _, cx| {
                let this = this.clone();
                confirm::typed(
                    "Recover with only this server?",
                    "Only do this if the offline servers are gone for good. If one comes back, it sees the cluster carried on without it and runs on its own, keeping its services and files. You can add it again with the join command.",
                    here.clone(),
                    "Recover",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.change(Work::Recover, cx));
                    },
                    cx,
                );
            });
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(problem("Too few servers can be reached, so changes are paused.", theme))
                .child(card(vec![item("Are the offline servers gone for good?", None, only, theme)], theme))
        });
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(hero(badge("server", 64., theme), name, summary, theme))
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(recover)
            .child(card(rows, theme))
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
