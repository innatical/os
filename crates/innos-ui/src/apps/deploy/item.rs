use std::{collections::HashMap, time::Duration};

use api::{DeployPlan, DeployedItem, Deployment, LogLine};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div,
    prelude::FluentBuilder, px,
};

use super::{
    secrets::ServiceSecrets,
    shared::{
        Busy, Container, Done, Live, ago, card, dot, facts, gather, heading, health, hint,
        kind_badge, level_dot, level_text, red_text, server_state, short, steps, totals,
    },
};
use crate::{
    DISPLAY, MONO,
    chart::sparkline,
    color::Color,
    errors::error_text,
    format::bytes,
    parts::{problem, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

const KEEP: usize = 40;
const LOG_LINES: usize = 2000;
const TINTS: [u32; 3] = [0, 0x7c3aed, 0x0d9488];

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

type Found = HashMap<String, Result<Vec<LogLine>, api::ApiError>>;

pub struct Logs {
    item: DeployedItem,
    live: Entity<Live>,
    lines: Found,
    history: Option<Result<Vec<LogLine>, api::ApiError>>,
    paused: bool,
    showing_history: bool,
    filter: Entity<TextInput>,
    _poll: Task<()>,
}

fn newest(lines: &[LogLine]) -> Option<String> {
    lines.iter().map(|l| &l.at).max().cloned()
}

fn merged(
    had: Option<Result<Vec<LogLine>, api::ApiError>>,
    found: Result<Vec<LogLine>, api::ApiError>,
) -> Result<Vec<LogLine>, api::ApiError> {
    match (had, found) {
        (Some(Ok(old)), Ok(new)) => Ok(appended(old, new)),
        (Some(Ok(old)), Err(_)) if !old.is_empty() => Ok(old),
        (_, found) => found,
    }
}

fn appended(mut old: Vec<LogLine>, new: Vec<LogLine>) -> Vec<LogLine> {
    let newest = old.iter().map(|l| l.at.clone()).max();
    for line in new {
        let fresh = match &newest {
            Some(newest) => line.at > *newest || (line.at == *newest && !old.contains(&line)),
            None => true,
        };
        if fresh {
            old.push(line);
        }
    }
    old.sort_by(|a, b| a.at.cmp(&b.at));
    old.drain(..old.len().saturating_sub(LOG_LINES));
    old
}

impl Logs {
    pub fn new(item: DeployedItem, live: Entity<Live>, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Filter")
                .leading("magnifying-glass")
                .height(32.)
        });
        let this = cx.entity().downgrade();
        filter.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((api, item, paused, history, live)) = this.update(cx, |this, cx| {
                    let history = this.showing_history.then(|| {
                        this.history
                            .as_ref()
                            .and_then(|found| found.as_ref().ok())
                            .and_then(|lines| newest(lines))
                    });
                    let live: HashMap<String, String> = this
                        .lines
                        .iter()
                        .filter_map(|(id, found)| Some((id.clone(), newest(found.as_ref().ok()?)?)))
                        .collect();
                    let may = crate::launch::may_in("logs", this.item.project.as_deref(), cx);
                    (
                        cx.global::<Session>().api.clone(),
                        this.item.clone(),
                        this.paused || !may,
                        history,
                        live,
                    )
                }) else {
                    break;
                };
                let updated = match (paused, history) {
                    (true, _) => Ok(()),
                    (false, Some(since)) => {
                        let tail = if since.is_some() { 2000 } else { 500 };
                        let found = api.service_history(&item.name, tail, since.as_deref()).await;
                        this.update(cx, |this, cx| {
                            if this.showing_history {
                                this.history = Some(merged(this.history.take(), found));
                                cx.notify();
                            }
                        })
                    }
                    (false, None) => {
                        let up: Vec<_> = item.servers.iter().filter(|s| s.up).cloned().collect();
                        let results = futures::future::join_all(up.iter().map(|s| {
                            let since = live.get(&s.id).map(String::as_str);
                            let tail = if since.is_some() { 1000 } else { 200 };
                            api.service_logs(&item.name, &s.id, tail, since)
                        }))
                        .await;
                        this.update(cx, |this, cx| {
                            let mut had = std::mem::take(&mut this.lines);
                            this.lines = up
                                .into_iter()
                                .zip(results)
                                .map(|(server, found)| {
                                    let lines = merged(had.remove(&server.id), found);
                                    (server.id, lines)
                                })
                                .collect();
                            cx.notify();
                        })
                    }
                };
                if updated.is_err() {
                    break;
                }
                crate::poll::wait(Duration::from_secs(3), cx).await;
            }
        });
        Self {
            item,
            live,
            lines: HashMap::new(),
            history: None,
            paused: false,
            showing_history: false,
            filter,
            _poll: poll,
        }
    }

    pub fn set_item(&mut self, item: DeployedItem) {
        self.item = item;
    }
}

impl Render for Logs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let history = self.showing_history;
        let tint = |index: usize| {
            if TINTS[index % 3] == 0 {
                theme.primary
            } else {
                Color::hex(TINTS[index % 3])
            }
        };
        let up: Vec<_> = self.item.servers.iter().filter(|s| s.up).cloned().collect();
        let mut lines: Vec<(LogLine, String, Color)> = Vec::new();
        let mut failed = None;
        let many = if history {
            match &self.history {
                Some(Ok(found)) => {
                    let mut servers: Vec<&str> = found.iter().map(|l| l.server.as_str()).collect();
                    servers.sort();
                    servers.dedup();
                    lines.extend(found.iter().cloned().map(|l| {
                        let index = servers.iter().position(|s| *s == l.server).unwrap_or(0);
                        let name = l.server_name.clone();
                        (l, name, tint(index))
                    }));
                    servers.len() > 1
                }
                Some(Err(error)) => {
                    failed = Some(error_text(error));
                    false
                }
                None => false,
            }
        } else {
            for (index, server) in up.iter().enumerate() {
                match self.lines.get(&server.id) {
                    Some(Ok(found)) => lines.extend(
                        found
                            .iter()
                            .cloned()
                            .map(|l| (l, server.name.clone(), tint(index))),
                    ),
                    Some(Err(error)) => failed = Some(error_text(error)),
                    None => {}
                }
            }
            up.len() > 1
        };
        lines.sort_by(|a, b| a.0.at.cmp(&b.0.at));
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        let shown: Vec<_> = lines
            .into_iter()
            .filter(|(l, ..)| needle.is_empty() || l.text.to_lowercase().contains(&needle))
            .collect();
        let shown = &shown[shown.len().saturating_sub(300)..];
        let paused = self.paused;
        let kept = self.live.read(cx).view.as_ref().and_then(|v| v.logs.clone());
        let time = match kept.as_ref().map_or(7 * 24, |k| k.hours) {
            1 => "hour".to_owned(),
            hours if hours % 24 != 0 => format!("{hours} hours"),
            24 => "day".to_owned(),
            hours => format!("{} days", hours / 24),
        };
        let sent = kept.and_then(|k| k.to);
        let action = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(176.)).child(self.filter.clone()))
            .child(
                button("history", "", Variant::Ghost, Size::Small, &theme)
                    .text_color(if history { theme.primary } else { theme.mist })
                    .child(
                        icon("clock-rotate-left")
                            .size(px(12.))
                            .text_color(if history { theme.primary } else { theme.mist }),
                    )
                    .child("History")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.showing_history = !history;
                        this.history = None;
                        cx.notify();
                    })),
            )
            .child(
                button("follow", "", Variant::Ghost, Size::Small, &theme)
                    .text_color(theme.mist)
                    .child(
                        icon(if paused { "play" } else { "pause" })
                            .size(px(12.))
                            .text_color(theme.mist),
                    )
                    .child(if paused { "Follow" } else { "Pause" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.paused = !this.paused;
                        cx.notify();
                    })),
            );
        let mut body = div()
            .id("log-lines")
            .max_h(px(384.))
            .overflow_y_scroll()
            .font_family(MONO)
            .text_size(px(13.))
            .line_height(px(24.));
        if shown.is_empty() {
            let text = failed.unwrap_or_else(|| {
                if !needle.is_empty() {
                    "No lines match.".into()
                } else if history && self.history.is_none() {
                    "Loading\u{2026}".into()
                } else if history {
                    format!("Nothing logged in the last {time}.")
                } else if up.is_empty() {
                    "It isn't running anywhere right now.".into()
                } else {
                    "Nothing logged yet.".into()
                }
            });
            body = body.child(
                div()
                    .font_family(crate::FONT)
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(text),
            );
        } else {
            let project = format!("innos-{}-", self.item.name);
            for (line, server, tint) in shown {
                let at = line.at.get(11..19).unwrap_or("\u{2014}").to_owned();
                let container = line
                    .container
                    .strip_prefix(&project)
                    .unwrap_or(&line.container);
                let service = container
                    .rsplit_once('-')
                    .filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit()))
                    .map_or(container, |(s, _)| s)
                    .to_owned();
                body = body.child(
                    div()
                        .flex()
                        .gap_3()
                        .child(div().flex_none().text_color(theme.mist).child(at))
                        .when(many, |el| {
                            el.child(
                                div()
                                    .w_20()
                                    .flex_none()
                                    .truncate()
                                    .text_color(*tint)
                                    .child(server.clone()),
                            )
                        })
                        .child(
                            div()
                                .w_20()
                                .flex_none()
                                .truncate()
                                .text_color(theme.mist)
                                .child(service),
                        )
                        .child(div().min_w_0().flex_1().child(line.text.clone())),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Logs", Some(action.into_any_element())))
            .children(sent.map(|to| hint(format!("New lines are also sent to {to}."), &theme)))
            .child(card(&theme).child(body))
    }
}

pub struct ItemPage {
    pub name: String,
    live: Entity<Live>,
    containers: Vec<Container>,
    samples: HashMap<String, Vec<f64>>,
    logs: Entity<Logs>,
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

impl ItemPage {
    pub fn new(item: DeployedItem, live: Entity<Live>, cx: &mut Context<Self>) -> Self {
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
        let logs = cx.new(|cx| Logs::new(item.clone(), live.clone(), cx));
        let secrets = cx.new(|cx| ServiceSecrets::new(name.clone(), live.clone(), cx));
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((api, item)) = this.update(cx, |this, cx| {
                    (cx.global::<Session>().api.clone(), this.item(cx))
                }) else {
                    break;
                };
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
        cx.notify();
    }

    fn restart(&mut self, item: &DeployedItem, cx: &mut Context<Self>) {
        let (name, up): (String, Vec<String>) = (
            item.name.clone(),
            item.servers
                .iter()
                .filter(|s| s.up)
                .map(|s| s.id.clone())
                .collect(),
        );
        self.act(cx, async move |api| {
            for server in up {
                api.restart_on(&name, &server).await?;
            }
            Ok(Done::Nothing)
        });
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
                                    .child(item.label()),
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
                                    el.on_click(cx.listener(move |this, _, _, cx| {
                                        let app = moving.clone();
                                        this.act(cx, async move |api| {
                                            api.move_now(&app).await.map(Done::View)
                                        });
                                    }))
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
                                    cx.listener(move |this, _, _, cx| this.restart(&target, cx)),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    fn rollout(&self, item: &DeployedItem, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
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
            let (service, action) = (item.name.clone(), *action);
            button(action, *label, Variant::Outline, Size::Small, theme)
                .disabled(self.pending)
                .when(!self.pending, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let service = service.clone();
                        this.act(cx, async move |api| {
                            api.steer_rollout(&service, action).await.map(Done::View)
                        });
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
                    .child(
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
                            )),
                    ),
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
            .children(
                crate::launch::may_in("logs", item.project.as_deref(), cx)
                    .then(|| self.logs.clone()),
            )
            .child(self.containers(&theme))
            .child(self.secrets.clone())
            .child(item_facts(&item, &view, &theme))
            .into_any_element()
    }
}
