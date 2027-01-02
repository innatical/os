use std::{collections::HashMap, time::Duration};

use api::{
    Backup, DatabaseAnswer, DatabaseStats, DatabaseTable, DeployPlan, DeployedItem, DeployedServer,
    Deployment, RewindWindow,
};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, EntityId, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task,
    Window, div, prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    logs::Logs,
    shared::{
        AMBER, Busy, Container, Done, GREEN, Level, Live, RED, RESTING, Shown, ago, amber_text, card, dot,
        engine_name, facts, fitted, gather, heading, health, hint, level_dot, level_text, list, loading, red_text,
        row, server_state, short_name, steps, totals,
    },
};
use crate::{
    DISPLAY, MONO,
    chart::sparkline,
    color::Color,
    data, dialog,
    errors::error_text,
    format::{bytes, local_moment as local, parse_moment as parse_local, when},
    parts::{pending, problem, tabular},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, switch},
};

const KEEP: usize = 40;

fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn compact(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 10_000 {
        format!("{}k", (n as f64 / 1000.).round())
    } else {
        count(n)
    }
}

fn wipes(query: &str) -> bool {
    let written: Vec<&str> = query.lines().filter(|line| !line.trim_start().starts_with("--")).collect();
    written.join("\n").to_uppercase().split(';').any(|statement| {
        let words: Vec<&str> = statement.split_whitespace().collect();
        match words.first() {
            Some(&("DROP" | "TRUNCATE" | "FLUSHALL" | "FLUSHDB")) => true,
            Some(&"ALTER") => words.contains(&"DROP"),
            Some(&("DELETE" | "UPDATE")) => !words.contains(&"WHERE"),
            _ => false,
        }
    })
}

fn behind(lag: Option<f64>) -> String {
    match lag {
        None => "Following every change".into(),
        Some(l) if l < 1. => format!("{} seconds behind", ((l * 10.).round() / 10.).max(0.1)),
        Some(l) if l < 120. => format!("{} seconds behind", l.round()),
        Some(l) => format!("{} minutes behind", (l / 60.).round()),
    }
}

fn quoted(name: &str, mysql: bool) -> String {
    name.split('.')
        .map(|part| {
            let plain = part
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if mysql {
                format!("`{part}`")
            } else if plain {
                part.to_owned()
            } else {
                format!("\"{part}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn csv(answer: &DatabaseAnswer) -> String {
    let cell = |v: Option<&str>| match v {
        None => String::new(),
        Some(v) if v.contains([',', '"', '\n']) => format!("\"{}\"", v.replace('"', "\"\"")),
        Some(v) => v.to_owned(),
    };
    std::iter::once(
        answer
            .columns
            .iter()
            .map(|c| cell(Some(c)))
            .collect::<Vec<_>>()
            .join(","),
    )
    .chain(answer.rows.iter().map(|r| {
        r.iter()
            .map(|v| cell(v.as_deref()))
            .collect::<Vec<_>>()
            .join(",")
    }))
    .collect::<Vec<_>>()
    .join("\n")
}

fn expires(seconds: Option<i64>) -> String {
    match seconds {
        None => "Never expires".into(),
        Some(s) if s < 3600 => format!("Expires in {} min", (s as f64 / 60.).round().max(1.)),
        Some(s) if s < 86400 * 2 => format!("Expires in {} h", (s as f64 / 3600.).round()),
        Some(s) => format!("Expires in {} days", (s as f64 / 86400.).round()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Data,
    Backups,
}

struct Answer {
    answer: DatabaseAnswer,
    took: u128,
    place: String,
}

const TABLES_FIT: usize = 15;
const REWIND_FOR: f64 = 60.;

pub struct DatabasePage {
    pub name: String,
    live: Entity<Live>,
    go: Go,
    tab: Tab,
    readings: HashMap<String, Result<DatabaseStats, api::ApiError>>,
    containers: Vec<Container>,
    rates: Vec<f64>,
    last: Option<(f64, u64)>,
    loaded: bool,
    shown: bool,
    pub logs: Entity<Logs>,
    copied: bool,
    inside: Entity<TextInput>,
    table_filter: Entity<TextInput>,
    query: Entity<TextInput>,
    tables: Option<Result<Vec<DatabaseTable>, api::ApiError>>,
    tables_for: Option<(String, String)>,
    write: bool,
    running: bool,
    answer: Option<Answer>,
    rewind: Option<Option<RewindWindow>>,
    rewind_at: f64,
    moment: Entity<TextInput>,
    rewinding: bool,
    done: Option<String>,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

impl Busy for DatabasePage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl Shown for DatabasePage {
    fn show(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.copied = false;
        (self.done, self.problem) = (None, None);
        self.rest_logs(cx);
    }
}

fn now() -> f64 {
    jiff::Timestamp::now().as_millisecond() as f64 / 1000.
}

impl DatabasePage {
    pub fn new(item: DeployedItem, live: Entity<Live>, owner: EntityId, go: Go, cx: &mut Context<Self>) -> Self {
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
        data::watch::<data::Backups, _>(cx);
        let input = |cx: &mut Context<Self>, make: &dyn Fn(TextInput) -> TextInput| {
            let entity = cx.new(|cx| make(TextInput::new(cx)));
            let this = cx.entity().downgrade();
            entity.update(cx, |f, _| {
                f.on_change(move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
            entity
        };
        let mysql = item.database.as_ref().is_some_and(|d| d.engine == "mysql");
        let redis = item.database.as_ref().is_some_and(|d| d.engine == "redis");
        let inside = input(cx, &|f| f.height(32.).mono());
        inside.update(cx, |f, cx| f.set_value(if redis { "*" } else { "app" }, cx));
        let table_filter = input(cx, &|f| {
            f.placeholder(if redis {
                "Find keys, like session:*"
            } else {
                "Find a table"
            })
            .leading("magnifying-glass")
            .height(32.)
        });
        let query = input(cx, &|f| {
            let f = f
                .placeholder(if redis {
                    "GET session:8f2a91c0"
                } else if mysql {
                    "select * from orders limit 10;"
                } else {
                    "select now();"
                })
                .mono();
            if redis { f } else { f.rows(6) }
        });
        let moment = input(cx, &|f| f.placeholder("2026-12-06 17:30:00").mono());
        let this = cx.entity().downgrade();
        query.update(cx, |f, _| {
            f.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.run_query(None, cx));
            })
        });
        let this = cx.entity().downgrade();
        table_filter.update(cx, |f, _| {
            f.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.tables_for = None;
                    this.load_tables(cx);
                });
            })
        });
        let name = item.name.clone();
        let logs = cx.new(|cx| Logs::new(item.clone(), live.clone(), owner, cx));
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
                    let reachable: Vec<DeployedServer> = item
                        .servers
                        .iter()
                        .filter(|s| s.up && s.status.as_deref() == Some("running"))
                        .cloned()
                        .collect();
                    let readings = futures::future::join_all(
                        reachable
                            .iter()
                            .map(|s| api.database_reading(&item.name, &s.id)),
                    )
                    .await;
                    let containers = gather(&api, std::slice::from_ref(&item))
                        .await
                        .remove(&item.name)
                        .unwrap_or_default();
                    let found: HashMap<String, _> = reachable
                        .into_iter()
                        .map(|s| s.id)
                        .zip(readings.into_iter().map(|r| r.map(|r| r.stats)))
                        .collect();
                    if this
                        .update(cx, |this, cx| this.measured(found, containers, cx))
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
            go,
            tab: Tab::Overview,
            readings: HashMap::new(),
            containers: Vec::new(),
            rates: Vec::new(),
            last: None,
            loaded: false,
            shown: true,
            logs,
            copied: false,
            inside,
            table_filter,
            query,
            tables: None,
            tables_for: None,
            write: false,
            running: false,
            answer: None,
            rewind: None,
            rewind_at: 0.,
            moment,
            rewinding: false,
            done: None,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    fn rest_logs(&self, cx: &mut Context<Self>) {
        let resting = !self.shown || self.tab != Tab::Overview;
        self.logs.update(cx, |logs, _| logs.rest(resting));
    }

    fn open_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.rest_logs(cx);
        match tab {
            Tab::Overview => {}
            Tab::Data => self.load_tables(cx),
            Tab::Backups => {
                if !matches!(self.rewind, Some(Some(_))) || now() - self.rewind_at > REWIND_FOR {
                    self.load_rewind(cx);
                }
                if data::query::<data::Backups>(cx).read(cx).error.is_some() {
                    data::refresh::<data::Backups>(cx);
                }
            }
        }
        cx.notify();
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

    fn writer(&self, item: &DeployedItem) -> Option<String> {
        item.database
            .as_ref()
            .and_then(|d| d.writer.as_ref().map(|w| w.server.clone()))
            .or_else(|| {
                item.servers
                    .iter()
                    .find(|s| s.up && s.status.as_deref() == Some("running"))
                    .map(|s| s.id.clone())
            })
    }

    fn reader(&self, item: &DeployedItem, writer: Option<&str>) -> Option<String> {
        item.servers
            .iter()
            .find(|s| {
                Some(s.id.as_str()) != writer
                    && self
                        .readings
                        .get(&s.id)
                        .and_then(|r| r.as_ref().ok())
                        .is_some_and(|r| r.standby && r.following)
            })
            .map(|s| s.id.clone())
    }

    fn measured(
        &mut self,
        found: HashMap<String, Result<DatabaseStats, api::ApiError>>,
        containers: Vec<Container>,
        cx: &mut Context<Self>,
    ) {
        self.readings = found;
        self.containers = containers;
        self.loaded = true;
        if let Some(item) = self.item(cx) {
            if let Some(Ok(stats)) = self.writer(&item).and_then(|w| self.readings.get(&w)) {
                let at = now();
                if let Some((before, ops)) = self.last {
                    if at - before >= 1. && stats.operations >= ops {
                        self.rates
                            .push((stats.operations - ops) as f64 / (at - before));
                        if self.rates.len() > KEEP {
                            self.rates.remove(0);
                        }
                    }
                }
                self.last = Some((at, stats.operations));
            }
        }
        if self.tab == Tab::Data && self.tables.is_none() {
            self.load_tables(cx);
        }
        cx.notify();
    }

    fn load_tables(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.item(cx) else { return };
        let redis = item.database.as_ref().is_some_and(|d| d.engine == "redis");
        let writer = self.writer(&item);
        let source = if redis {
            self.reader(&item, writer.as_deref()).or(writer)
        } else {
            writer.or_else(|| self.reader(&item, None))
        };
        let Some(source) = source else { return };
        let inside = if redis {
            Some(self.table_filter.read(cx).value().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("*")
                .to_owned()
        } else {
            self.inside.read(cx).value().trim().to_owned()
        };
        if self.tables_for.as_ref() == Some(&(source.clone(), inside.clone())) {
            return;
        }
        self.tables_for = Some((source.clone(), inside.clone()));
        let (api, name) = (cx.global::<Session>().api.clone(), self.name.clone());
        cx.spawn(async move |this, cx| {
            let found = api.database_tables(&name, &source, &inside).await;
            let _ = this.update(cx, |this, cx| {
                this.tables = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_query(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        let Some(item) = self.item(cx) else { return };
        let query = text.unwrap_or_else(|| self.query.read(cx).value().to_owned());
        if !self.write || !wipes(&query) {
            return self.run_now(query, cx);
        }
        let (this, name) = (cx.entity().downgrade(), short_name(&item).to_string());
        crate::confirm::typed(
            format!("Run this on {name}?"),
            "It deletes or changes everything it's aimed at. This can't be undone.",
            name,
            "Run",
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.run_now(query.clone(), cx));
            },
            cx,
        );
    }

    fn run_now(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(item) = self.item(cx) else { return };
        let redis = item.database.as_ref().is_some_and(|d| d.engine == "redis");
        let writer = self.writer(&item);
        let target = if self.write {
            writer.clone()
        } else {
            self.reader(&item, writer.as_deref()).or(writer.clone())
        };
        let Some(target) = target.filter(|_| !query.trim().is_empty() && !self.running) else {
            return;
        };
        let place = if Some(&target) != writer.as_ref() {
            "Ran on the standby, so it doesn't slow down the service."
        } else if self.write {
            "Ran on the copy that takes writes."
        } else {
            ""
        };
        let place = place.to_owned();
        let inside = if redis {
            String::new()
        } else {
            self.inside.read(cx).value().trim().to_owned()
        };
        let (api, name, write) = (
            cx.global::<Session>().api.clone(),
            self.name.clone(),
            self.write,
        );
        self.running = true;
        self.problem = None;
        cx.notify();
        let started = jiff::Timestamp::now();
        cx.spawn(async move |this, cx| {
            let result = api
                .database_query(&name, &target, &inside, &query, write)
                .await;
            let took = (jiff::Timestamp::now() - started).get_milliseconds().max(0) as u128;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                match result {
                    Ok(answer) => {
                        this.answer = Some(Answer {
                            answer,
                            took,
                            place,
                        })
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tabs(&self, data: &'static str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = div()
            .flex()
            .gap_5()
            .border_b_1()
            .border_color(theme.foreground.alpha(0.1))
            .mt(px(-8.));
        let project = self.item(cx).and_then(|item| item.project);
        let may = |permission| crate::launch::may_in(permission, project.as_deref(), cx);
        let (queries, backs_up) = (may("query"), may("backups") || may("restore"));
        for (tab, label) in [
            (Tab::Overview, "Overview"),
            (Tab::Data, data),
            (Tab::Backups, "Backups"),
        ] {
            if (tab == Tab::Data && !queries) || (tab == Tab::Backups && !backs_up) {
                continue;
            }
            let on = self.tab == tab;
            let foreground = theme.foreground;
            bar = bar.child(
                div()
                    .id(label)
                    .mb(px(-1.))
                    .pb_2()
                    .border_b_2()
                    .border_color(if on {
                        theme.primary
                    } else {
                        theme.primary.alpha(0.)
                    })
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if on { theme.foreground } else { theme.mist })
                    .cursor_pointer()
                    .hover(move |s| s.text_color(foreground))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(tab, cx)))
                    .child(label),
            );
        }
        bar.into_any_element()
    }

    fn numbers(
        &self,
        item: &DeployedItem,
        stats: Option<&DatabaseStats>,
        theme: &Theme,
    ) -> AnyElement {
        let redis = item.database.as_ref().is_some_and(|d| d.engine == "redis");
        let scale = self.rates.iter().cloned().fold(1., f64::max) * 1.25;
        let spark = (self.rates.len() > 1).then(|| {
            self.rates
                .iter()
                .map(|r| r / scale * 100.)
                .collect::<Vec<_>>()
        });
        let rate = self
            .rates
            .last()
            .map(|r| count(r.round() as u64))
            .unwrap_or_else(|| "\u{2014}".into());
        let looked = stats.map(|s| s.hits + s.misses).unwrap_or(0);
        let hit = match stats {
            Some(s) if looked > 0 => format!("{:.1}%", s.hits as f64 / looked as f64 * 100.),
            _ => "\u{2014}".into(),
        };
        let measuring = if self.rates.is_empty() {
            "Measuring…"
        } else {
            "Over the last few seconds"
        };
        let dash = || "\u{2014}".to_owned();
        let tiles: Vec<(&str, String, Option<String>, Option<Vec<f64>>)> = if redis {
            vec![
                (
                    "Memory",
                    stats
                        .and_then(|s| s.memory)
                        .map(|m| bytes(m as f64))
                        .unwrap_or_else(dash),
                    Some(
                        stats
                            .and_then(|s| s.max_memory)
                            .map(|m| format!("of {}", bytes(m as f64)))
                            .unwrap_or_else(|| "No limit set".into()),
                    ),
                    None,
                ),
                (
                    "Keys",
                    stats.and_then(|s| s.keys).map(count).unwrap_or_else(dash),
                    Some("In every database".into()),
                    None,
                ),
                ("Commands per second", rate, Some(measuring.into()), spark),
                (
                    "Hit rate",
                    hit,
                    Some("Keys found when asked for".into()),
                    None,
                ),
            ]
        } else {
            vec![
                (
                    "Size",
                    stats.map(|s| bytes(s.size as f64)).unwrap_or_else(dash),
                    Some("On disk".into()),
                    None,
                ),
                (
                    "Connections",
                    stats.map(|s| count(s.connections)).unwrap_or_else(dash),
                    stats
                        .and_then(|s| s.max_connections)
                        .map(|m| format!("of {} allowed", count(m))),
                    None,
                ),
                ("Queries per second", rate, Some(measuring.into()), spark),
                (
                    "Served from memory",
                    hit,
                    Some("Reads that skipped the disk".into()),
                    None,
                ),
            ]
        };
        let mut grid = div()
            .grid()
            .grid_cols(4)
            .rounded_2xl()
            .bg(theme.card);
        for (i, (label, value, detail, spark)) in tiles.into_iter().enumerate() {
            grid = grid.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .px_4()
                    .py_3()
                    .when(i > 0, |el| {
                        el.border_l_1().border_color(theme.foreground.alpha(0.1))
                    })
                    .child(hint(label, theme))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .font_features(tabular())
                            .child(if self.loaded {
                                value.into_any_element()
                            } else {
                                pending(("number", i), "\u{2014}", theme)
                            }),
                    )
                    .child(match spark {
                        _ if !self.loaded => loading(("number-detail", i), theme),
                        Some(values) => div()
                            .h_8()
                            .child(sparkline(values, theme))
                            .into_any_element(),
                        None => div()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .children(detail)
                            .into_any_element(),
                    }),
            );
        }
        grid.into_any_element()
    }

    fn copies(
        &self,
        item: &DeployedItem,
        writer: Option<&str>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let wants_standby = item.copies > 1;
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Copies", None));
        if item.servers.is_empty() {
            section = section.child(hint("It isn't on a server yet.", theme));
        } else {
            let mut servers = item.servers.clone();
            servers.sort_by_key(|s| Some(s.id.as_str()) != writer);
            let mut rows = list(theme);
            for (i, server) in servers.iter().enumerate() {
                let stats = self.readings.get(&server.id).and_then(|r| r.as_ref().ok());
                let trouble = stats.and_then(|stats| {
                    if stats.fenced {
                        Some("It lost touch with the other servers, so it stopped taking writes until they're back.".to_owned())
                    } else if stats.archive_failing {
                        Some("It can't save its change log, so going back to a point in time may not work.".to_owned())
                    } else {
                        None
                    }
                });
                let (role, tone, detail): (&str, u32, Option<String>) = if !server.up {
                    ("offline", RED, Some("Its server is offline".into()))
                } else if Some(server.id.as_str()) == writer {
                    ("takes writes", GREEN, None)
                } else if let Some(stats) = stats {
                    if stats.standby && stats.following {
                        (
                            "standby",
                            GREEN,
                            Some(format!("{} · takes over by itself", behind(stats.lag))),
                        )
                    } else {
                        (
                            "becoming the standby",
                            AMBER,
                            Some("Copying everything from the main copy".into()),
                        )
                    }
                } else if !self.loaded {
                    ("checking", 0, Some("Loading…".into()))
                } else {
                    ("starting", 0, Some("Waiting for it to answer".into()))
                };
                let (tone, detail) = match trouble {
                    Some(trouble) if server.up => (AMBER, Some(trouble)),
                    _ => (tone, detail),
                };
                let detail = if Some(server.id.as_str()) == writer && tone != AMBER {
                    let sum = totals(self.containers.iter().filter(|c| c.server_id == server.id));
                    Some(if sum.measured {
                        format!("{:.1}% CPU · {} memory", sum.cpu, bytes(sum.memory as f64))
                    } else {
                        server_state(server).0.to_owned()
                    })
                } else {
                    detail
                };
                let (id, to) = (server.id.clone(), server.name.clone());
                let name = self.name.clone();
                rows = rows.child(
                    row(i == 0, theme)
                        .child(dot(if tone == 0 {
                            theme.foreground.alpha(0.3)
                        } else {
                            Color::hex(tone)
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(server.name.clone())
                                        .child(
                                            div()
                                                .font_weight(FontWeight::NORMAL)
                                                .text_color(theme.mist)
                                                .child(format!("· {role}")),
                                        ),
                                )
                                .children(detail.map(|d| hint(d, theme))),
                        )
                        .when(role == "standby" && crate::launch::may_in("operate", item.project.as_deref(), cx), |el| {
                            el.child(
                                button(
                                    SharedString::from(format!("switch-{}", server.id)),
                                    "",
                                    Variant::Outline,
                                    Size::Small,
                                    theme,
                                )
                                .disabled(self.pending)
                                .child(
                                    icon("arrow-right-arrow-left")
                                        .size(px(12.))
                                        .text_color(theme.foreground),
                                )
                                .child("Switch writes here")
                                .when(!self.pending, |el| {
                                    el.on_click(cx.listener(move |_, _, _, cx| {
                                        let (this, name, id) = (cx.entity().downgrade(), name.clone(), id.clone());
                                        dialog::confirm(
                                            format!("Switch writes to {to}?"),
                                            "Writes pause for a few seconds.",
                                            "Switch",
                                            move |_, cx| {
                                                let (name, id) = (name.clone(), id.clone());
                                                let _ = this.update(cx, |this, cx| {
                                                    this.act(cx, async move |api| {
                                                        api.switch_writer(&name, &id).await.map(Done::View)
                                                    })
                                                });
                                            },
                                            cx,
                                        );
                                    }))
                                }),
                            )
                        }),
                );
            }
            section = section.child(rows);
        }
        section
            .child(if wants_standby {
                hint("Switching pauses writes for a few seconds.", theme).into_any_element()
            } else {
                div().flex().flex_wrap().gap_x_1().text_size(px(14.)).text_color(theme.mist).child("Set").child(super::shared::code("copies = 2", theme)).child("for a standby that takes over.").into_any_element()
            })
            .into_any_element()
    }

    fn connect(&self, item: &DeployedItem, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(db) = &item.database else {
            return div().into_any_element();
        };
        let shown = match db.engine.as_str() {
            "postgres" => format!(
                "postgres://app:\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}@{}:{}/app",
                db.address, db.port
            ),
            "mysql" => format!(
                "mysql://app:\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}@{}:{}/app",
                db.address, db.port
            ),
            _ => format!(
                "redis://:\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}@{}:{}",
                db.address, db.port
            ),
        };
        let variable = if db.engine == "redis" {
            "REDIS_URL"
        } else {
            "DATABASE_URL"
        };
        let reads = db.reads.as_ref().filter(|_| item.copies > 1).map(|at| ("DATABASE_READ_URL".to_owned(), at.to_string()));
        let pool = db.pool.as_ref().map(|at| ("DATABASE_POOL_URL".to_owned(), at.to_string()));
        let extra: Vec<_> = reads.into_iter().chain(pool).collect();
        let used = if db.used_by.is_empty() {
            div()
                .flex()
                .flex_wrap()
                .gap_x_1()
                .text_size(px(14.))
                .child("Add")
                .child(super::shared::code(
                    format!("databases = [\"{}\"]", item.name),
                    theme,
                ))
                .child("to a service to give it")
                .child(super::shared::code(variable, theme))
        } else {
            let mut line = div()
                .flex()
                .flex_wrap()
                .gap_x_1()
                .text_size(px(14.))
                .child(super::shared::code(variable, theme))
                .child("in");
            for (i, name) in db.used_by.iter().enumerate() {
                let go = self.go.clone();
                let target = name.clone();
                line = line.child(
                    div()
                        .id(SharedString::from(format!("user-{name}")))
                        .text_color(theme.primary)
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .on_click(move |_, _, cx| go(Route::Item(target.clone()), cx))
                        .child(format!(
                            "{name}{}",
                            if i + 1 < db.used_by.len() { "," } else { "" }
                        )),
                );
            }
            line
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Connect", None))
            .child(used)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().min_w_0().flex_1().truncate().px_3().py_2().rounded_xl().bg(theme.foreground.alpha(0.05)).font_family(MONO).text_size(px(14.)).child(shown))
                    .children(crate::launch::may_in("reveal", item.project.as_deref(), cx).then(|| {
                        button("copy-url", "", Variant::Outline, Size::Default, theme)
                            .disabled(self.pending)
                            .child(icon("copy").size(px(14.)).text_color(theme.foreground))
                            .child(if self.copied { "Copied" } else { "Copy" })
                            .when(!self.pending, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    let (api, name) = (cx.global::<Session>().api.clone(), this.name.clone());
                                    cx.spawn(async move |this, cx| {
                                        let found = api.database_connection(&name).await;
                                        let _ = this.update(cx, |this, cx| {
                                            match found {
                                                Ok(found) => {
                                                    if let Some(url) = found.url {
                                                        cx.write_to_clipboard(ClipboardItem::new_string(url));
                                                        this.copied = true;
                                                    }
                                                }
                                                Err(error) => this.problem = Some(error_text(&error).into()),
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }))
                            })
                    })),
            )
            .children((!extra.is_empty()).then(|| facts(extra, 2, theme)))
            .into_any_element()
    }

    fn overview(
        &self,
        item: &DeployedItem,
        view: &Deployment,
        writer: Option<&str>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(db) = item.database.clone() else {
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
        let reading = writer.and_then(|w| self.readings.get(w));
        let stats = reading.and_then(|r| r.as_ref().ok());
        let mut page = div().flex().flex_col().gap_8();
        if let Some(took) = db.writer.as_ref().and_then(|w| {
            w.took_over_from
                .as_ref()
                .map(|from| (from.clone(), w.since))
        }) {
            if now() - (took.1 as f64) < 86400. {
                let from = item
                    .servers
                    .iter()
                    .find(|s| s.id == took.0)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "the old server".into());
                let to = writer
                    .and_then(|w| item.servers.iter().find(|s| s.id == w))
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "another server".into());
                page = page.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_4()
                        .rounded_2xl()
                        .border_1()
                        .border_color(Color::hex(AMBER).alpha(0.4))
                        .bg(Color::hex(AMBER).alpha(0.06))
                        .child(div().font_weight(FontWeight::MEDIUM).child(format!("{to} took over from {from} {}", ago(Some(took.1)))))
                        .child(hint(
                            format!("{from} stopped answering, so its standby on {to} started taking writes. {} followed it, so services reconnected by themselves. When {from} is back, its copy is backed up and it becomes the standby.", db.address),
                            theme,
                        )),
                );
            }
        }
        let warnings = view
            .activity
            .as_ref()
            .and_then(|a| a.databases.get(&item.name).cloned())
            .unwrap_or_default();
        if !warnings.is_empty() {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(Color::hex(AMBER).alpha(0.4))
                    .bg(Color::hex(AMBER).alpha(0.06))
                    .child(div().font_weight(FontWeight::MEDIUM).child("This database needs attention"))
                    .children(warnings.into_iter().map(|w| hint(w, theme))),
            );
        }
        if failure.is_some() || !plan.steps.is_empty() || !plan.notes.is_empty() {
            page = page.child(
                card(theme)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(failure.map(|f| {
                        div()
                            .text_size(px(14.))
                            .text_color(red_text(theme))
                            .child(format!("Couldn't finish: {f}. It's tried again shortly."))
                    }))
                    .children(steps(&plan, None, theme)),
            );
        }
        page = page.child(self.numbers(item, stats, theme));
        if let Some(Err(error)) = reading {
            page = page.child(
                hint(
                    format!("Couldn't read its numbers: {}", error_text(error)),
                    theme,
                )
                .mt(px(-20.)),
            );
        }
        page = page
            .child(self.copies(item, writer, theme, cx))
            .child(self.connect(item, theme, cx));
        if db.engine != "redis" {
            if let Some(stats) = stats.filter(|s| !s.inside.is_empty()) {
                let mut rows = list(theme);
                for (i, inside) in stats.inside.iter().enumerate() {
                    rows = rows.child(
                        row(i == 0, theme)
                            .child(icon("database").size(px(13.)).text_color(theme.mist))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(inside.name.clone()),
                                    )
                                    .children(
                                        inside
                                            .owner
                                            .clone()
                                            .map(|o| hint(format!("Owned by {o}"), theme)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .font_features(tabular())
                                    .child(bytes(inside.size as f64)),
                            ),
                    );
                }
                page = page.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(heading(format!("Inside {}", item.name), None))
                        .child(rows),
                );
            }
        }
        let wants_standby = item.copies > 1;
        let on = match item.on.as_str() {
            "any" => "Any server".to_owned(),
            "primary" => "The primary".to_owned(),
            other => other.to_owned(),
        };
        let heal = match item.heal_after {
            None => "It waits for it to come back".to_owned(),
            Some(after) if wants_standby => format!(
                "The standby takes over after {}",
                if after < 60 {
                    format!("{after} seconds")
                } else {
                    format!("{} minutes", (after as f64 / 60.).round())
                }
            ),
            Some(after) => format!(
                "It's restored on another server after {} minutes",
                (after as f64 / 60.).round().max(1.)
            ),
        };
        let reads = crate::launch::may_in("logs", item.project.as_deref(), cx);
        page.children(reads.then(|| self.logs.clone()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(heading("How it's deployed", None))
                    .child(facts(
                        vec![
                            (
                                "Engine".into(),
                                format!("{} {}", engine_name(&db.engine), db.version),
                            ),
                            (
                                "Copies".into(),
                                match item.copies {
                                    0 | 1 => "1".into(),
                                    2 => "2, one takes writes and one is a standby".into(),
                                    more => format!("{more}, one takes writes and {} are standbys", more - 1),
                                },
                            ),
                            ("Runs on".into(), on),
                            (
                                if wants_standby {
                                    "If the server taking writes goes offline".into()
                                } else {
                                    "If its server goes offline".into()
                                },
                                heal,
                            ),
                            (
                                "Backups".into(),
                                "Taken while it runs, without pausing it".into(),
                            ),
                            (
                                "Used by".into(),
                                if db.used_by.is_empty() {
                                    "Nothing yet".into()
                                } else {
                                    db.used_by.join(", ")
                                },
                            ),
                            (
                                "Group".into(),
                                item.group.clone().unwrap_or_else(|| "None".into()),
                            ),
                        ],
                        0,
                        theme,
                    )),
            )
            .into_any_element()
    }

    fn write_switch(&self, redis: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let write = self.write;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(
                        switch("allow-changes", write, false, theme).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.write = !this.write;
                                cx.notify();
                            },
                        )),
                    )
                    .child("Allow changes"),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(if write { amber_text(theme) } else { theme.mist })
                    .child(match (write, redis) {
                        (true, true) => "Commands can change and delete keys",
                        (true, false) => "Statements can change and delete data",
                        _ => "Read only, so nothing can be changed by accident",
                    }),
            )
            .into_any_element()
    }

    fn results(&self, theme: &Theme) -> Option<AnyElement> {
        let Answer {
            answer,
            took,
            place,
        } = self.answer.as_ref()?;
        if let Some(error) = &answer.error {
            return Some(
                div()
                    .p_4()
                    .rounded_2xl()
                    .border_1()
                    .border_color(Color::hex(RED).alpha(0.3))
                    .bg(Color::hex(RED).alpha(0.05))
                    .font_family(MONO)
                    .text_size(px(14.))
                    .text_color(red_text(theme))
                    .children(error.lines().map(|l| div().child(l.to_owned())))
                    .into_any_element(),
            );
        }
        if answer.columns.is_empty() {
            return Some(
                hint(format!("Done, with nothing to show. {place}"), theme).into_any_element(),
            );
        }
        let mut header = div()
            .flex()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.mist);
        for column in &answer.columns {
            header = header.child(
                div()
                    .w(px(176.))
                    .flex_none()
                    .truncate()
                    .px_4()
                    .py(px(10.))
                    .child(column.clone()),
            );
        }
        let mut table = div()
            .id("results")
            .max_h(px(448.))
            .overflow_scroll()
            .rounded_2xl()
            .bg(theme.card)
            .child(header);
        for values in &answer.rows {
            let mut line = div()
                .flex()
                .border_t_1()
                .border_color(theme.foreground.alpha(0.05))
                .font_family(MONO)
                .text_size(px(13.))
                .font_features(tabular());
            for cell in values {
                line = line.child(
                    div()
                        .w(px(176.))
                        .flex_none()
                        .truncate()
                        .px_4()
                        .py_2()
                        .when(cell.is_none(), |el| el.text_color(theme.mist).italic())
                        .child(cell.clone().unwrap_or_else(|| "null".into())),
                );
            }
            table = table.child(line);
        }
        let rows = answer.rows.len() as u64;
        let summary = if answer.truncated {
            format!("First {} rows", count(rows))
        } else {
            format!("{} {}", count(rows), if rows == 1 { "row" } else { "rows" })
        };
        let took = if *took < 1000 {
            format!("{took} ms")
        } else {
            format!("{:.1} s", *took as f64 / 1000.)
        };
        let text = csv(answer);
        Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(table)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_3()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(format!("{summary} in {took}"))
                        .child(place.clone())
                        .child(
                            div()
                                .id("copy-csv")
                                .ml_auto()
                                .text_color(theme.primary)
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                                })
                                .child("Copy as CSV"),
                        ),
                )
                .into_any_element(),
        )
    }

    fn query_tab(&self, item: &DeployedItem, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mysql = item.database.as_ref().is_some_and(|d| d.engine == "mysql");
        let needle = self.table_filter.read(cx).value().trim().to_owned();
        let mut side = div()
            .flex()
            .flex_col()
            .gap_2()
            .w(px(208.))
            .flex_none()
            .child(self.table_filter.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .pt_1()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("In")
                    .child(div().w(px(96.)).child(self.inside.clone()))
                    .children(self.tables.as_ref().and_then(|t| t.as_ref().ok()).map(|t| {
                        format!(
                            "· {} {}",
                            t.len(),
                            if t.len() == 1 { "table" } else { "tables" }
                        )
                    })),
            );
        let hover = theme.hover;
        match &self.tables {
            Some(Err(error)) => side = side.child(hint(error_text(error), theme).px_1()),
            Some(Ok(tables)) if tables.is_empty() => {
                side = side.child(hint("No tables yet.", theme).px_1())
            }
            Some(Ok(tables)) => {
                let mut list = div()
                    .id("tables")
                    .flex()
                    .flex_col()
                    .max_h(px(512.))
                    .overflow_y_scroll();
                let found: Vec<_> = tables.iter().filter(|t| t.name.contains(&needle)).collect();
                let scrolls = found.len() > TABLES_FIT;
                for table in found {
                    let text = format!("select * from {} limit 100;", quoted(&table.name, mysql));
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("table-{}", table.name)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py(px(6.))
                            .rounded_xl()
                            .text_size(px(14.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.query.update(cx, |f, cx| f.set_value(text.clone(), cx));
                                this.run_query(Some(text.clone()), cx);
                            }))
                            .child(icon("table").size_3().text_color(theme.mist))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .font_family(MONO)
                                    .child(table.name.clone()),
                            )
                            .children(table.rows.map(|r| {
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.mist)
                                    .font_features(tabular())
                                    .child(compact(r))
                            })),
                    );
                }
                side = side.child(div().id("tables-box").child(list).when(scrolls, |el| {
                    el.on_scroll(|_, _, cx| cx.stop_propagation())
                }));
            }
            None => side = side.child(div().px_1().child(loading("tables-loading", theme))),
        }
        let ready = !self.running && !self.query.read(cx).value().trim().is_empty();
        let editor = div()
            .rounded_2xl()
            .bg(theme.card)
            .overflow_hidden()
            .child(div().p_2().child(self.query.clone()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .child(self.write_switch(false, theme, cx))
                    .child(
                        div().ml_auto().child(
                            button("run-query", "", Variant::Primary, Size::Small, theme)
                                .disabled(!ready)
                                .child(icon("play").size(px(11.)).text_color(Color::WHITE))
                                .child("Run")
                                .when(ready, |el| {
                                    el.on_click(
                                        cx.listener(|this, _, _, cx| this.run_query(None, cx)),
                                    )
                                }),
                        ),
                    ),
            );
        let reload = div()
            .id("reload-tables")
            .text_size(px(14.))
            .text_color(theme.primary)
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.tables_for = None;
                this.load_tables(cx);
            }));
        div()
            .flex()
            .gap_6()
            .child(side.child(reload.child("Refresh tables")))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .min_w_0()
                    .flex_1()
                    .child(editor)
                    .children(self.problem.clone().map(|p| problem(p, theme)))
                    .children(self.results(theme)),
            )
            .into_any_element()
    }

    fn keys_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.table_filter.clone());
        match &self.tables {
            Some(Err(error)) => section = section.child(hint(error_text(error), theme)),
            Some(Ok(keys)) if keys.is_empty() => {
                section = section.child(hint("No keys match.", theme))
            }
            Some(Ok(keys)) => {
                let hover = theme.card_hover;
                let mut rows = list(theme);
                for (i, key) in keys.iter().enumerate() {
                    let kind = key.kind.clone().unwrap_or_default();
                    let verb = match kind.as_str() {
                        "hash" => "HGETALL",
                        "list" => "LRANGE",
                        "set" => "SMEMBERS",
                        "zset" => "ZRANGE",
                        _ => "GET",
                    };
                    let tail = if matches!(kind.as_str(), "list" | "zset") {
                        " 0 99"
                    } else {
                        ""
                    };
                    let text = format!("{verb} \"{}\"{tail}", key.name);
                    rows = rows.child(
                        fitted(div(), i == 0, i + 1 == keys.len())
                            .id(SharedString::from(format!("key-{}", key.name)))
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_4()
                            .py(px(10.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .when(i > 0, |el| {
                                el.border_t_1().border_color(theme.foreground.alpha(0.1))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.query.update(cx, |f, cx| f.set_value(text.clone(), cx));
                                this.run_query(Some(text.clone()), cx);
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .font_family(MONO)
                                    .text_size(px(14.))
                                    .child(key.name.clone()),
                            )
                            .child(hint(kind, theme))
                            .child(
                                div()
                                    .w(px(144.))
                                    .text_right()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(expires(key.expires_in)),
                            ),
                    );
                }
                section = section.child(rows);
                if keys.len() == 200 {
                    section = section.child(hint(
                        "Showing the first 200. Narrow it down to see more.",
                        theme,
                    ));
                }
            }
            None => section = section.child(loading("keys-loading", theme)),
        }
        let ready = !self.running && !self.query.read(cx).value().trim().is_empty();
        let console = div()
            .rounded_2xl()
            .bg(theme.card)
            .overflow_hidden()
            .child(div().p_2().child(self.query.clone()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .child(self.write_switch(true, theme, cx))
                    .child(
                        div().ml_auto().child(
                            button("run-command", "", Variant::Primary, Size::Small, theme)
                                .disabled(!ready)
                                .child(icon("play").size(px(11.)).text_color(Color::WHITE))
                                .child("Run")
                                .when(ready, |el| {
                                    el.on_click(
                                        cx.listener(|this, _, _, cx| this.run_query(None, cx)),
                                    )
                                }),
                        ),
                    ),
            );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(section)
            .child(console)
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .children(self.results(theme))
            .into_any_element()
    }

    fn load_rewind(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.item(cx) else { return };
        if item
            .database
            .as_ref()
            .is_none_or(|d| d.engine != "postgres")
        {
            return;
        }
        let Some(writer) = self.writer(&item) else {
            return;
        };
        let (api, name) = (cx.global::<Session>().api.clone(), self.name.clone());
        cx.spawn(async move |this, cx| {
            let found = api.rewind_window(&name, &writer).await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if this.moment.read(cx).value().is_empty() {
                    let start = local(now() as i64 - 300);
                    this.moment.update(cx, |f, cx| f.set_value(start, cx));
                }
                this.rewind = Some(found);
                this.rewind_at = now();
                cx.notify();
            });
        })
        .detach();
    }

    fn rewind_section(
        &self,
        item: &DeployedItem,
        writer: &str,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if item.database.as_ref().is_none_or(|d| d.engine != "postgres") {
            return None;
        }
        let mut section = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(heading("Go back to a moment", None));
        let Some(range) = &self.rewind else {
            return Some(section.child(loading("rewind-loading", theme)).into_any_element());
        };
        let Some(range) = range else {
            return Some(section.child(hint("Available after the first backup.", theme)).into_any_element());
        };
        let at = now() as i64;
        let chosen = parse_local(self.moment.read(cx).value());
        let span = (range.to - range.from).max(1);
        let valid = chosen.is_some_and(|c| c >= range.from && c <= at);
        let days = ((at - range.from) as f64 / 86400.).round() as i64;
        let kept = if days < 1 {
            format!("since {}", when(range.from * 1000).to_lowercase())
        } else {
            format!(
                "from the last {}",
                if days == 1 {
                    "day".into()
                } else {
                    format!("{days} days")
                }
            )
        };
        let last_deploy = view
            .history
            .iter()
            .find(|r| r.at > range.from && r.at < at)
            .map(|r| r.at);
        let near = chosen
            .and_then(|c| view.history.iter().find(|r| r.at >= c && r.at - c < 3600))
            .map(|r| r.title.clone());
        let mut bar = div().relative().h_8().child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top_3()
                .h_2()
                .rounded_full()
                .bg(theme.primary.alpha(0.25)),
        );
        if let (true, Some(c)) = (valid, chosen) {
            bar = bar.child(
                div()
                    .absolute()
                    .top_1()
                    .bottom_1()
                    .w(px(2.))
                    .rounded_full()
                    .bg(Color::hex(RED))
                    .left(gpui::relative(
                        ((c - range.from) as f32 / span as f32).min(1.),
                    )),
            );
        }
        let mut chips = div().flex().flex_wrap().gap(px(6.)).pb_1();
        let mut presets: Vec<(&str, i64)> =
            vec![("5 minutes ago", at - 300), ("1 hour ago", at - 3600)];
        if let Some(deploy) = last_deploy {
            presets.push(("Before the last deploy", deploy - 60));
        }
        let hover = theme.card_hover;
        for (label, value) in presets {
            chips = chips.child(
                div()
                    .id(label)
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .bg(theme.card)
                    .hover(move |s| s.bg(hover))
                    .text_size(px(14.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.moment
                            .update(cx, |f, cx| f.set_value(local(value), cx))
                    }))
                    .child(label),
            );
        }
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_2xl()
            .bg(theme.card)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_size(px(14.))
                            .child(div().text_color(theme.mist).child("Moment"))
                            .child(div().w(px(256.)).child(self.moment.clone())),
                    )
                    .child(chips),
            );
        if !valid {
            panel = panel.child(
                div()
                    .text_size(px(14.))
                    .text_color(amber_text(theme))
                    .child(format!(
                        "Pick a moment between {} and now.",
                        when(range.from * 1000).to_lowercase()
                    )),
            );
        } else if let Some(title) = near {
            panel = panel.child(
                div()
                    .flex()
                    .gap_1()
                    .text_size(px(14.))
                    .child("That's just before the deploy")
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("{title}.")),
                    ),
            );
        }
        let this = cx.entity().downgrade();
        let (name, writer, standby) = (item.name.clone(), writer.to_owned(), item.copies > 1);
        let label = chosen
            .map(|c| format!("Go back to {}", local(c).get(11..).unwrap_or_default()))
            .unwrap_or_else(|| "Go back".into());
        let title = chosen
            .map(|c| {
                format!(
                    "Take {} back to {}?",
                    item.name,
                    when(c * 1000).to_lowercase()
                )
            })
            .unwrap_or_default();
        let description = format!(
            "{} stops taking writes for a minute or two, then has exactly what it had at that second. Everything after is backed up first, so you can come back to it.{}",
            item.name,
            if standby {
                " The standby is rebuilt from it afterwards."
            } else {
                ""
            }
        );
        panel = panel.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    button("rewind", label, Variant::Outline, Size::Small, theme)
                        .disabled(!valid || self.pending || self.rewinding)
                        .when(valid && !self.pending && !self.rewinding, |el| {
                            el.on_click(move |_, _, cx| {
                                let (this, name, writer) =
                                    (this.clone(), name.clone(), writer.clone());
                                let Some(at) = chosen else { return };
                                dialog::confirm(
                                    title.clone(),
                                    description.clone(),
                                    "Go back",
                                    move |_, cx| {
                                        let (name, writer) = (name.clone(), writer.clone());
                                        let _ = this.update(cx, |this, cx| {
                                            this.rewinding = true;
                                            this.act(cx, async move |api| {
                                                api.rewind(&name, &writer, at).await?;
                                                Ok(Done::Nothing)
                                            });
                                        });
                                    },
                                    cx,
                                );
                            })
                        }),
                )
                .when(self.rewinding, |el| {
                    el.child(hint(
                        "Going back now…",
                        theme,
                    ))
                }),
        );
        section = section
            .child(hint(format!("Any second {kept}."), theme).mt(px(-8.)))
            .child(bar)
            .child(div().mt(px(-12.)).flex().justify_between().text_size(px(12.)).text_color(theme.mist).child(when(range.from * 1000)).child("Now"))
            .child(panel);
        Some(section.into_any_element())
    }

    fn backups_tab(
        &self,
        item: &DeployedItem,
        writer: Option<&str>,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = data::query::<data::Backups>(cx).read(cx);
        let (backups, failed) = (query.data.clone(), query.error.as_ref().map(error_text));
        let mine: Vec<Backup> = backups
            .iter()
            .flatten()
            .filter(|b| b.service == item.name)
            .cloned()
            .collect();
        let writer_name = writer
            .and_then(|w| item.servers.iter().find(|s| s.id == w))
            .map(|s| s.name.clone());
        let standby = item.copies > 1;
        let restores = crate::launch::may_in("restore", item.project.as_deref(), cx);
        let backs_up = crate::launch::may_in("backups", item.project.as_deref(), cx);
        let mut page = div().flex().flex_col().gap_8();
        if let Some(w) = writer.filter(|_| restores) {
            page = page.children(self.rewind_section(item, w, view, theme, cx));
        }
        let back_up = {
            let (name, writer) = (item.name.clone(), writer.map(str::to_owned));
            button(
                "back-up-db",
                "Back up now",
                Variant::Outline,
                Size::Small,
                theme,
            )
            .disabled(self.pending || writer.is_none())
            .when(!self.pending && writer.is_some(), |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    let (name, writer) = (name.clone(), writer.clone().unwrap_or_default());
                    this.done = Some("Backing it up now. It shows here when it's done.".into());
                    this.act(cx, async move |api| {
                        api.back_up_on(&name, &writer).await?;
                        Ok(Done::Nothing)
                    });
                }))
            })
            .into_any_element()
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Full copies", backs_up.then_some(back_up)))
            .children(self.done.clone().map(|d| hint(d, theme)))
            .children(self.problem.clone().map(|p| problem(p, theme)));
        if !mine.is_empty() {
            let mut rows = list(theme);
            for (i, backup) in mine.iter().enumerate() {
                let here = writer.is_some_and(|w| backup.servers.iter().any(|s| s.id == w));
                let kept = backup
                    .servers
                    .iter()
                    .map(|s| s.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                let kind = match backup.kind.as_str() {
                    "manual" => "Backed up by hand",
                    "daily" => "Scheduled",
                    "before_update" => "Before an update",
                    "before_restore" => "Before a restore",
                    other => other,
                };
                let action = if !restores {
                    div().into_any_element()
                } else if here {
                    let this = cx.entity().downgrade();
                    let (target, writer) = (backup.clone(), writer.unwrap_or_default().to_owned());
                    let description: &'static str = if standby {
                        "It stops for a moment and goes back to this copy. What's there now is backed up first. The standby is rebuilt from it afterwards."
                    } else {
                        "It stops for a moment and goes back to this copy. What's there now is backed up first."
                    };
                    super::shared::confirm(
                        format!("restore-{}", backup.id),
                        "Restore",
                        format!(
                            "Restore {} to {}?",
                            item.name,
                            when(backup.created_at).to_lowercase()
                        ),
                        description,
                        self.pending,
                        theme,
                        move |cx| {
                            let (backup, writer) = (target.clone(), writer.clone());
                            let _ = this.update(cx, |this, cx| {
                                this.done = Some("Restoring it now.".into());
                                this.act(cx, async move |api| {
                                    api.restore_on(&backup, &writer).await?;
                                    Ok(Done::Nothing)
                                });
                            });
                        },
                    )
                } else {
                    hint(
                        format!(
                            "Not on {}",
                            writer_name.clone().unwrap_or_else(|| "its server".into())
                        ),
                        theme,
                    )
                    .into_any_element()
                };
                rows = rows.child(
                    row(i == 0, theme)
                        .child(icon("shield-check").size(px(13.)).text_color(theme.mist))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(when(backup.created_at)),
                                )
                                .child(hint(
                                    if kept.is_empty() {
                                        kind.to_owned()
                                    } else {
                                        format!("{kind} · kept on {kept}")
                                    },
                                    theme,
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .font_features(tabular())
                                .child(bytes(backup.size as f64)),
                        )
                        .child(action),
                );
            }
            section = section.child(rows);
        } else if backups.is_some() {
            section = section.child(hint(
                "None yet. One is taken every night.",
                theme,
            ));
        } else {
            section = section.child(match failed {
                Some(failed) => hint(failed, theme).into_any_element(),
                None => loading("backups-loading", theme),
            });
        }
        page.child(section).into_any_element()
    }
}

impl Render for DatabasePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let Some(item) = view.items.iter().find(|i| i.name == self.name).cloned() else {
            return div().into_any_element();
        };
        let Some(db) = item.database.clone() else {
            return div().into_any_element();
        };
        if crate::launch::may_in("logs", item.project.as_deref(), cx) && self.logs.read(cx).full {
            return self.logs.clone().into_any_element();
        }
        let writer = self.writer(&item);
        let wants_standby = item.copies > 1;
        let standby = self.reader(&item, writer.as_deref()).is_some();
        let unread = self.readings.iter().any(|(server, reading)| Some(server) != writer.as_ref() && reading.is_err());
        let (level, text) = health(&item, &view);
        let (level, text) = if level != Level::Ok {
            (level, text)
        } else if view
            .activity
            .as_ref()
            .is_some_and(|a| a.databases.get(&item.name).is_some_and(|w| !w.is_empty()))
        {
            (Level::Warn, "Needs attention".to_owned())
        } else if wants_standby && !standby && !self.loaded {
            (Level::Ok, "Running".to_owned())
        } else if wants_standby && !standby && unread {
            (Level::Warn, "Couldn't check the standby".to_owned())
        } else if wants_standby && !standby {
            (Level::Warn, "Running without a standby".to_owned())
        } else {
            (
                Level::Ok,
                if wants_standby {
                    "Running with a standby".into()
                } else {
                    "Running".into()
                },
            )
        };
        let writer_name = writer
            .as_ref()
            .and_then(|w| item.servers.iter().find(|s| &s.id == w))
            .map(|s| s.name.clone());
        let up = item.servers.iter().any(|s| s.up);
        let redis = db.engine == "redis";
        let header = div()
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
                                    .child(short_name(&item)),
                            )
                            .child(super::shared::tag(
                                format!("{} {}", engine_name(&db.engine), db.version),
                                theme.primary.alpha(0.1),
                                theme.primary,
                            )),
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
                                    .text_color(level_text(level, &theme))
                                    .child(dot(level_dot(level, &theme)))
                                    .child(text),
                            )
                            .children(writer_name.map(|w| {
                                if wants_standby {
                                    format!("Writes go to {w}")
                                } else {
                                    format!("Runs on {w}")
                                }
                            })),
                    ),
            )
            .children(crate::launch::may_in("operate", item.project.as_deref(), cx).then(|| {
                button("restart-db", "", Variant::Outline, Size::Small, &theme)
                    .disabled(self.pending || !up)
                    .child(
                        icon("rotate-right")
                            .size(px(12.))
                            .text_color(theme.foreground),
                    )
                    .child("Restart")
                    .when(!self.pending && up, |el| {
                        let target = item.clone();
                        el.on_click(cx.listener(move |_, _, _, cx| super::shared::ask_restart(&target, cx)))
                    })
            }));
        let tabs = self.tabs(if redis { "Keys" } else { "Query" }, &theme, cx);
        let body = match self.tab {
            Tab::Overview => self.overview(&item, &view, writer.as_deref(), &theme, cx),
            Tab::Data if redis => self.keys_tab(&theme, cx),
            Tab::Data => self.query_tab(&item, &theme, cx),
            Tab::Backups => self.backups_tab(&item, writer.as_deref(), &view, &theme, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(header)
            .when(self.tab == Tab::Overview, |el| {
                el.children(self.problem.clone().map(|p| problem(p, &theme)))
            })
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::wipes;

    #[test]
    fn what_empties_a_table_or_drops_it_asks_first() {
        for query in [
            "drop table orders",
            "-- tidy up\nTRUNCATE orders;",
            "select 1; delete from orders",
            "update orders set paid = true",
            "alter table orders drop column note",
            "FLUSHALL",
        ] {
            assert!(wipes(query), "{query}");
        }
        for query in [
            "select * from orders",
            "delete from orders where id = 4",
            "update orders set paid = true where id = 4",
            "-- drop table orders\nselect 1",
            "alter table orders add column note text",
            "DEL cart:4",
        ] {
            assert!(!wipes(query), "{query}");
        }
    }
}
