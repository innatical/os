use std::{collections::HashMap, time::Duration};

use api::{DeployPlan, DeployedItem, Deployment};
use gpui::{
    AnyElement, AppContext, Context, Entity, EntityId, FontWeight, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    logs::Logs,
    secrets::ServiceSecrets,
    shared::{
        Busy, Container, Done, Live, RESTING, Shown, ago, ask_move, ask_restart, card, dot, facts, gather, heading, health, hint,
        kind_badge, level_dot, level_text, loading, red_text, server_state, short, short_name, steps,
        totals,
    },
};
use crate::{
    DISPLAY, MONO,
    chart::sparkline,
    color::Color,
    dialog,
    format::bytes,
    parts::{problem, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon},
};

const KEEP: usize = 40;

fn priority(item: &DeployedItem) -> Option<String> {
    match item.priority.as_str() {
        "high" => Some("Others make way for it".into()),
        "low" => Some("It makes way for others".into()),
        _ => None,
    }
}

pub fn item_facts(item: &DeployedItem, view: &Deployment, theme: &Theme) -> AnyElement {
    let on = match item.on.as_str() {
        "any" => "Any server".to_owned(),
        "primary" => "The primary".to_owned(),
        other => other.to_owned(),
    };
    let heal = match item.heal_after {
        None => "It waits for it to come back".to_owned(),
        Some(after) => format!(
            "It moves after {} minutes",
            (after as f64 / 60.).round() as i64
        ),
    };
    let domains: Vec<String> = view
        .traffic
        .domains
        .iter()
        .filter(|d| d.service == item.name)
        .map(|d| d.domain.clone())
        .collect();
    let copies = match &item.scale {
        None if item.every => format!("{}, one on every server", item.copies),
        None => item.copies.to_string(),
        Some(scale) if scale.min == 0 && item.copies == 0 => {
            format!("Asleep until something needs it, then up to {}", scale.max)
        }
        Some(scale) => {
            let targets: Vec<String> = [("CPU", scale.cpu), ("memory", scale.memory)]
                .into_iter()
                .filter_map(|(what, target)| Some(format!("{what} near {}%", target?)))
                .chain(scale.requests.map(|n| format!("each copy near {n} requests a second")))
                .chain(scale.metric.as_ref().map(|m| format!("{} near {} for each copy", m.name, m.target)))
                .collect();
            format!(
                "{} now, {} to {} to keep {}",
                item.copies,
                scale.min,
                scale.max,
                targets.join(" and ")
            )
        }
    };
    let scaled = view
        .activity
        .as_ref()
        .and_then(|a| a.scaled.get(&item.name))
        .map(|s| {
            if s.to == 0 {
                return format!("It fell asleep {}, because nothing was using it", ago(Some(s.at)));
            }
            let mut at = format!("{}% CPU", (s.usage.cpu * 100.).round() as i64);
            if let Some(requests) = s.usage.requests {
                at += &format!(" and {} requests a second for each copy", requests.round() as i64);
            }
            if let (Some(value), Some(metric)) =
                (s.usage.metric, item.scale.as_ref().and_then(|s| s.metric.as_ref()))
            {
                at += &format!(" and {} {} for each copy", metric.name, value.round() as i64);
            }
            format!("From {} to {} copies {}, at {at}", s.from, s.to, ago(Some(s.at)))
        });
    let reach = if item.ports.is_empty() && item.udp.is_empty() {
        "No open ports yet".to_owned()
    } else {
        let udp = item.udp.iter().map(|p| format!("{}:{p} (UDP)", item.name));
        item.ports
            .iter()
            .map(|p| format!("{}:{p}", item.name))
            .chain(udp)
            .collect::<Vec<_>>()
            .join(", ")
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(heading("How it's deployed", None))
        .child(facts(
            vec![
                ("Runs on".into(), on),
                ("Copies".into(), copies),
                ("If a server goes offline".into(), heal),
                (
                    "Group".into(),
                    item.group.clone().unwrap_or_else(|| "None".into()),
                ),
                (
                    "Databases".into(),
                    if item.databases.is_empty() {
                        "None".into()
                    } else {
                        item.databases.join(", ")
                    },
                ),
                (
                    "Domains".into(),
                    if domains.is_empty() {
                        "None".into()
                    } else {
                        domains.join(", ")
                    },
                ),
                ("Other services reach it at".into(), reach),
            ]
            .into_iter()
            .chain(priority(item).map(|text| ("When servers are full".into(), text)))
            .chain(scaled.map(|s| ("Last scaled".into(), s)))
            .collect(),
            0,
            theme,
        ))
        .into_any_element()
}

pub struct ItemPage {
    pub name: String,
    live: Entity<Live>,
    containers: Vec<Container>,
    samples: HashMap<String, Vec<f64>>,
    loaded: bool,
    shown: bool,
    pub logs: Entity<Logs>,
    secrets: Entity<ServiceSecrets>,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

impl Busy for ItemPage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl Shown for ItemPage {
    fn show(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.problem = None;
        self.logs.update(cx, |logs, _| logs.rest(!shown));
    }
}

impl ItemPage {
    pub fn new(item: DeployedItem, live: Entity<Live>, owner: EntityId, cx: &mut Context<Self>) -> Self {
        crate::data::watch::<crate::data::Apps, _>(cx);
        cx.observe(&live, |this, live, cx| {
            if let Some(item) = live
                .read(cx)
                .view
                .as_ref()
                .and_then(|v| v.items.iter().find(|i| i.name == this.name))
                .cloned()
            {
                this.logs.update(cx, |logs, _| logs.set_item(item));
            }
            cx.notify();
        })
        .detach();
        let name = item.name.clone();
        let logs = cx.new(|cx| Logs::new(item.clone(), live.clone(), owner, cx));
        let secrets = cx.new(|cx| ServiceSecrets::new(name.clone(), live.clone(), cx));
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((shown, api, item)) = this.update(cx, |this, cx| {
                    (this.shown, cx.global::<Session>().api.clone(), this.item(cx))
                }) else {
                    break;
                };
                if !shown {
                    crate::poll::wait(RESTING, cx).await;
                    continue;
                }
                if let Some(item) = item {
                    let found = gather(&api, std::slice::from_ref(&item))
                        .await
                        .remove(&item.name)
                        .unwrap_or_default();
                    if this
                        .update(cx, |this, cx| this.measured(found, cx))
                        .is_err()
                    {
                        break;
                    }
                }
                crate::poll::wait(Duration::from_secs(5), cx).await;
            }
        });
        Self {
            name,
            live,
            containers: Vec::new(),
            samples: HashMap::new(),
            loaded: false,
            shown: true,
            logs,
            secrets,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    fn item(&self, cx: &gpui::App) -> Option<DeployedItem> {
        self.live
            .read(cx)
            .view
            .as_ref()?
            .items
            .iter()
            .find(|i| i.name == self.name)
            .cloned()
    }

    fn measured(&mut self, found: Vec<Container>, cx: &mut Context<Self>) {
        if !found.is_empty() {
            let mut servers: Vec<String> = found.iter().map(|c| c.server_id.clone()).collect();
            servers.sort();
            servers.dedup();
            for id in servers {
                let cpu: f64 = found
                    .iter()
                    .filter(|c| c.server_id == id)
                    .map(|c| c.stats.cpu_percent.unwrap_or(0.))
                    .sum();
                let list = self.samples.entry(id).or_default();
                list.push(cpu);
                if list.len() > KEEP {
                    list.remove(0);
                }
            }
        }
        self.containers = found;
        self.loaded = true;
        cx.notify();
    }

    fn header(
        &self,
        item: &DeployedItem,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (level, text) = health(item, view);
        let revision = item.servers.iter().find_map(|s| s.revision.clone());
        let version = item.servers.iter().find_map(|s| s.version.clone());
        let lost = item.servers.iter().any(|s| !s.up);
        let up = item.servers.iter().any(|s| s.up);
        let target = item.clone();
        let moving = item.name.clone();
        div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap_4()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .truncate()
                                    .font_family(DISPLAY)
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .text_size(px(30.))
                                    .line_height(px(38.))
                                    .child(short_name(item)),
                            )
                            .child(kind_badge(&item.kind, theme)),
                    )
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_3()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_color(level_text(level, theme))
                                    .child(dot(level_dot(level, theme)))
                                    .child(text),
                            )
                            .child(div().font_family(MONO).child(item.from.clone()))
                            .children(version)
                            .children(revision.map(|r| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(icon("code-commit").size_3().text_color(theme.mist))
                                    .child(div().font_family(MONO).child(short(&r)))
                            })),
                    ),
            )
            .children(crate::launch::deployed_url(&item.name, cx).map(|url| {
                button("open-page", "", Variant::Outline, Size::Small, theme)
                    .child(icon("arrow-up-right-from-square").size(px(12.)).text_color(theme.foreground))
                    .child("Open")
                    .on_click(move |_, _, cx| cx.open_url(&url))
            }))
            .children(crate::launch::may_in("operate", item.project.as_deref(), cx).then(|| {
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(lost && !item.moving_now, |el| {
                        el.child(
                            button("move-now", "Move now", Variant::Outline, Size::Small, theme)
                                .disabled(self.pending)
                                .when(!self.pending, |el| {
                                    el.on_click(cx.listener(move |_, _, _, cx| ask_move(&moving, cx)))
                                }),
                        )
                    })
                    .child(
                        button("restart", "", Variant::Outline, Size::Small, theme)
                            .disabled(self.pending || !up)
                            .child(
                                icon("rotate-right")
                                    .size(px(12.))
                                    .text_color(theme.foreground),
                            )
                            .child("Restart")
                            .when(!self.pending && up, |el| {
                                el.on_click(
                                    cx.listener(move |_, _, _, cx| ask_restart(&target, cx)),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    fn steer(&mut self, service: String, action: &'static str, cx: &mut Context<Self>) {
        self.act(cx, async move |api| api.steer_rollout(&service, action).await.map(Done::View));
    }

    fn rollout(&self, item: &DeployedItem,theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(service) = &item.next_of {
            let text = format!("This is the new version of {service}, while it's being tried out. It takes {service}'s place if all goes well.");
            return Some(card(theme).child(hint(text, theme)).into_any_element());
        }
        let rollout = item.rollout.as_ref()?;
        let minutes = (rollout.wait as f64 / 60.).ceil() as i64;
        let wait = match minutes {
            1 => "a minute".to_owned(),
            minutes => format!("{minutes} minutes"),
        };
        let reason = rollout.reason.clone().unwrap_or_default();
        let (title, text, actions): (String, String, &[(&str, &str)]) = match (rollout.phase.as_str(), rollout.since) {
            ("trying", Some(_)) => (
                format!("The new version gets {}% of visitors", rollout.share.unwrap_or_default()),
                format!("Step {} of {}. It moves on after {wait} if nothing goes wrong.", rollout.step, rollout.steps),
                &[("finish", "Give it to everyone"), ("stop", "Take it back")],
            ),
            ("trying", None) => (
                "The new version is starting".into(),
                "Everyone gets the version before it until this one is ready.".into(),
                &[("stop", "Take it back")],
            ),
            ("finishing", _) => (
                "The new version is going out to everyone".into(),
                "It did well, so it's replacing the version before it.".into(),
                &[("stop", "Take it back")],
            ),
            _ => (
                "The new version was taken back".into(),
                format!("{reason} Everyone gets the version before it. The next version you deploy is tried again."),
                &[("retry", "Try again")],
            ),
        };
        let allowed = crate::launch::may_in("deploy", item.project.as_deref(), cx);
        let buttons = actions.iter().filter(|_| allowed).map(|(action, label)| {
            let (service, action, label) = (item.name.clone(), *action, *label);
            let question = match action {
                "finish" => Some(("Give everyone the new version?", "It skips the steps that are left.")),
                "stop" => Some(("Take back the new version?", "Everyone gets the version before it.")),
                _ => None,
            };
            button(action, label, Variant::Outline, Size::Small, theme)
                .disabled(self.pending)
                .when(!self.pending, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let Some((title, about)) = question else {
                            return this.steer(service.clone(), action, cx);
                        };
                        let (weak, service) = (cx.entity().downgrade(), service.clone());
                        dialog::confirm(
                            title,
                            about,
                            label,
                            move |_, cx| {
                                let _ = weak.update(cx, |this, cx| this.steer(service.clone(), action, cx));
                            },
                            cx,
                        );
                    }))
                })
        });
        Some(
            card(theme)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .min_w_0()
                        .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(title))
                        .child(hint(text, theme)),
                )
                .child(div().flex().gap_2().children(buttons))
                .into_any_element(),
        )
    }

    fn servers(&self, item: &DeployedItem, theme: &Theme) -> Option<AnyElement> {
        if item.servers.is_empty() {
            return None;
        }
        let mut grid = div()
            .grid()
            .grid_cols(if item.servers.len() > 1 { 2 } else { 1 })
            .gap_x_10()
            .gap_y_8();
        for server in &item.servers {
            let here: Vec<&Container> = self
                .containers
                .iter()
                .filter(|c| c.server_id == server.id)
                .collect();
            let sum = totals(here.iter().copied());
            let values = self.samples.get(&server.id).cloned().unwrap_or_default();
            let scale = values.iter().cloned().fold(5., f64::max) * 1.25;
            let (text, color) = server_state(server);
            grid = grid.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(dot(color
                                .map(Color::hex)
                                .unwrap_or(theme.foreground.alpha(0.3))))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(server.name.clone()),
                            )
                            .child(
                                div()
                                    .ml_auto()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(text),
                            ),
                    )
                    .child(div().h(px(56.)).child(sparkline(
                        values.iter().map(|v| v / scale * 100.).collect(),
                        theme,
                    )))
                    .children((!self.loaded).then(|| {
                        loading(SharedString::from(format!("usage-{}", server.id)), theme)
                    }))
                    .children(self.loaded.then(|| {
                        div()
                            .flex()
                            .flex_wrap()
                            .justify_between()
                            .gap_x_4()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .font_features(tabular())
                            .child(if sum.measured {
                                format!("{:.1}% CPU", sum.cpu)
                            } else {
                                "\u{2014} CPU".into()
                            })
                            .child(if sum.measured {
                                format!(
                                    "{} of {}",
                                    bytes(sum.memory as f64),
                                    bytes(sum.limit as f64)
                                )
                            } else {
                                "\u{2014} memory".into()
                            })
                            .child(format!(
                                "{} {}",
                                here.len(),
                                if here.len() == 1 {
                                    "container"
                                } else {
                                    "containers"
                                }
                            ))
                    })),
            );
        }
        Some(grid.into_any_element())
    }

    fn containers(&self, theme: &Theme) -> AnyElement {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Containers", None));
        if !self.loaded {
            return section.child(loading("containers-loading", theme)).into_any_element();
        }
        if self.containers.is_empty() {
            return section
                .child(hint("No containers are running for it right now.", theme))
                .into_any_element();
        }
        let cell = |w: f32, end: bool| div().w(px(w)).flex_none().when(end, |el| el.text_right());
        let mut table = card(theme).p_0().text_size(px(14.)).child(
            div()
                .flex()
                .gap_4()
                .px_4()
                .py(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .child(div().flex_1().min_w_0().child("Container"))
                .child(cell(112., false).child("Server"))
                .child(cell(144., false).child("State"))
                .child(cell(64., true).child("CPU"))
                .child(cell(88., true).child("Memory"))
                .child(cell(72., true).child("Restarts")),
        );
        for c in &self.containers {
            let restarts = c.stats.restarts.unwrap_or(0);
            table = table.child(
                div()
                    .flex()
                    .gap_4()
                    .px_4()
                    .py(px(10.))
                    .border_t_1()
                    .border_color(theme.foreground.alpha(0.05))
                    .font_features(tabular())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(c.stats.service.clone()),
                    )
                    .child(
                        cell(112., false)
                            .truncate()
                            .text_color(theme.mist)
                            .child(c.server.clone()),
                    )
                    .child(
                        cell(144., false)
                            .truncate()
                            .text_color(theme.mist)
                            .child(c.stats.status.clone()),
                    )
                    .child(
                        cell(64., true).text_color(theme.mist).child(
                            c.stats
                                .cpu_percent
                                .map(|v| format!("{v:.1}%"))
                                .unwrap_or_else(|| "\u{2014}".into()),
                        ),
                    )
                    .child(
                        cell(88., true).text_color(theme.mist).child(
                            c.stats
                                .memory_bytes
                                .map(|v| bytes(v as f64))
                                .unwrap_or_else(|| "\u{2014}".into()),
                        ),
                    )
                    .child(
                        cell(72., true)
                            .text_color(if restarts > 0 {
                                super::shared::amber_text(theme)
                            } else {
                                theme.mist
                            })
                            .child(
                                c.stats
                                    .restarts
                                    .map(|r| r.to_string())
                                    .unwrap_or_else(|| "\u{2014}".into()),
                            ),
                    ),
            );
        }
        section = section.child(table);
        section.into_any_element()
    }
}

impl Render for ItemPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let Some(item) = view.items.iter().find(|i| i.name == self.name).cloned() else {
            return div().into_any_element();
        };
        let reads = crate::launch::may_in("logs", item.project.as_deref(), cx);
        if reads && self.logs.read(cx).full {
            return self.logs.clone().into_any_element();
        }
        let failure = view
            .activity
            .as_ref()
            .and_then(|a| a.failures.get(&item.name).cloned());
        let plan = DeployPlan {
            steps: view
                .plan
                .steps
                .iter()
                .filter(|s| s.service == item.name)
                .cloned()
                .collect(),
            notes: view
                .plan
                .notes
                .iter()
                .filter(|n| n.service == item.name)
                .cloned()
                .collect(),
        };
        let busy = failure.is_some()
            || !plan.steps.is_empty()
            || !plan.notes.is_empty()
            || item.moving_now;
        let header = self.header(&item, &view, &theme, cx);
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(header)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .when(busy, |el| {
                el.child(
                    card(&theme)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .children(failure.map(|f| {
                            div()
                                .text_size(px(14.))
                                .text_color(red_text(&theme))
                                .child(format!("Couldn't finish: {f}. It's tried again shortly."))
                        }))
                        .when(item.moving_now, |el| {
                            el.child(
                                div().text_size(px(14.)).child(
                                    "Moving it off the offline server now, without waiting.",
                                ),
                            )
                        })
                        .children(steps(&plan, None, &theme)),
                )
            })
            .children(self.rollout(&item, &theme, cx))
            .children(self.servers(&item, &theme))
            .children(reads.then(|| self.logs.clone()))
            .child(self.containers(&theme))
            .child(self.secrets.clone())
            .child(item_facts(&item, &view, &theme))
            .into_any_element()
    }
}
