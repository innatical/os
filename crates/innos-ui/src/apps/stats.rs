use std::{cmp::Ordering, collections::{HashMap, HashSet}, rc::Rc, time::Duration};

use api::{ApiError, ProcessInfo, Processes, Server, Stats as Reading, StatsRange, StatsSample};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, ElementId, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Task, Window,
    div, prelude::FluentBuilder, px,
};

use crate::{
    data,
    select::Select,
    apps::{settings::tag, sidebar::{self, nav_item, split_with}},
    chart::{Chart, OnHover, Series},
    color::Color,
    errors::error_text,
    format::{bytes, pct, percent, rate, uptime},
    measure::Width,
    parts::{big, display, facts, label, link, meter, pills, problem, section, swatch, tabular},
    session::Session,
    theme::Theme,
    widgets::{TextInput, icon},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Cpu,
    Memory,
    Disk,
    Network,
    Processes,
}

const PAGES: [(Page, &str, &str); 6] = [
    (Page::Overview, "Overview", "gauge-high"),
    (Page::Cpu, "CPU", "microchip"),
    (Page::Memory, "Memory", "memory"),
    (Page::Disk, "Storage", "hard-drive"),
    (Page::Network, "Network", "arrow-right-arrow-left"),
    (Page::Processes, "Processes", "list"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Processes,
    Apps,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Cpu,
    Memory,
    Disk,
}

struct Row {
    key: String,
    name: String,
    detail: String,
    cpu: f64,
    memory: f64,
    disk: f64,
    members: Vec<Row>,
}

impl Row {
    fn order(&self, other: &Row, (by, down): (Column, bool)) -> Ordering {
        let order = match by {
            Column::Name => self.name.to_lowercase().cmp(&other.name.to_lowercase()),
            Column::Cpu => self.cpu.total_cmp(&other.cpu),
            Column::Memory => self.memory.total_cmp(&other.memory),
            Column::Disk => self.disk.total_cmp(&other.disk),
        };
        if down { order.reverse() } else { order }.then_with(|| self.key.cmp(&other.key))
    }
}

/// One row for each process, or for all those with the same name in the same app and server.
fn combined(processes: Vec<(Option<&str>, &ProcessInfo)>, needle: &str) -> Vec<Row> {
    let mut groups: HashMap<_, Vec<&ProcessInfo>> = HashMap::new();
    for (server, p) in processes {
        let found = [Some(p.name.as_str()), server, p.app.as_deref(), Some(&p.pid.to_string())]
            .into_iter()
            .flatten()
            .any(|text| text.to_lowercase().contains(needle));
        if found {
            groups.entry((server, p.app.as_deref(), p.name.as_str())).or_default().push(p);
        }
    }
    groups
        .into_iter()
        .map(|((server, app, name), found)| {
            let place = server.unwrap_or_default();
            let alone = found.len() == 1;
            let last = if alone { found[0].pid.to_string() } else { format!("{} processes", found.len()) };
            Row {
                key: if alone {
                    format!("{place}/{}", found[0].pid)
                } else {
                    format!("{place}/{}/{name}", app.unwrap_or_default())
                },
                name: name.to_owned(),
                detail: server.into_iter().chain(app).chain([last.as_str()]).collect::<Vec<_>>().join(" · "),
                cpu: found.iter().map(|p| p.cpu).sum(),
                memory: found.iter().map(|p| p.memory as f64).sum(),
                disk: found.iter().map(|p| p.read + p.write).sum(),
                members: if alone {
                    Vec::new()
                } else {
                    found
                        .iter()
                        .map(|p| Row {
                            key: format!("{place}/{}", p.pid),
                            name: p.pid.to_string(),
                            detail: String::new(),
                            cpu: p.cpu,
                            memory: p.memory as f64,
                            disk: p.read + p.write,
                            members: Vec::new(),
                        })
                        .collect()
                },
            }
        })
        .collect()
}

/// One of several servers shown together.
struct Machine {
    server: Server,
    reading: Option<Result<Reading, ApiError>>,
    processes: Vec<ProcessInfo>,
}

impl Machine {
    fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref()?.as_ref().ok()
    }

    fn up(&self) -> bool {
        self.server.health != "down"
    }

    fn state(&self) -> String {
        match &self.reading {
            _ if !self.up() => "Offline".into(),
            Some(Err(error)) if error.code != "stats_warming_up" => error_text(error),
            Some(Ok(reading)) => format!("up {}", uptime(reading.uptime)),
            _ => "Gathering readings…".into(),
        }
    }
}

fn last(reading: Option<&Reading>) -> Option<StatsSample> {
    reading?.history.last().copied()
}

fn picked(reading: Option<&Reading>, pick: fn(&StatsSample) -> f64) -> Vec<f64> {
    reading.map(|r| r.history.iter().map(pick).collect()).unwrap_or_default()
}

fn times(reading: Option<&Reading>) -> Vec<f64> {
    picked(reading, |s| s.t)
}

fn main_disk(reading: &Reading) -> Option<&api::Disk> {
    reading.disks.iter().find(|d| d.data).or(reading.disks.first())
}

pub struct Stats {
    page: Page,
    range: StatsRange,
    /// The one server shown, or none for all of them.
    server: Option<String>,
    choosing: bool,
    asked_all: bool,
    machines: Vec<Machine>,
    _poll: Task<()>,
    reading: Option<Result<Reading, ApiError>>,
    processes: Option<Result<Processes, ApiError>>,
    hovers: HashMap<&'static str, usize>,
    group: Group,
    sort: (Column, bool),
    open: HashSet<String>,
    search: Entity<TextInput>,
    width: Width,
}

fn servers_now(cx: &App) -> Vec<Server> {
    data::query_ref::<data::Servers>(cx).unwrap_or_default()
}

fn kib(v: f64) -> String {
    bytes(v)
}

fn card(content: impl IntoElement, theme: &Theme) -> AnyElement {
    div().min_w_0().p_4().rounded_2xl().bg(theme.card).child(content).into_any_element()
}

impl Stats {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let servers = data::watch::<data::Servers, _>(cx);
        cx.observe(&servers, |this, _, cx| {
            let gone = this.server.as_ref().is_some_and(|id| !servers_now(cx).iter().any(|s| s.id == *id));
            if gone {
                this.choose(None, cx);
            } else if this.together(cx) != this.asked_all {
                this.restart(cx);
            }
        })
        .detach();
        let poll = Self::poll(cx);
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search")
                .leading("magnifying-glass")
                .height(40.0)
        });
        let this = cx.entity().downgrade();
        search.update(cx, |input, _| {
            input.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            page: Page::Overview,
            range: StatsRange::Hour,
            server: None,
            choosing: false,
            asked_all: servers_now(cx).len() > 1,
            machines: Vec::new(),
            _poll: poll,
            reading: None,
            processes: None,
            hovers: HashMap::new(),
            group: Group::Processes,
            sort: (Column::Cpu, true),
            open: HashSet::new(),
            search,
            width: Width::default(),
        }
    }

    fn poll(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((api, range, wants, server, all)) = this.update(cx, |this, cx| {
                    (
                        cx.global::<Session>().api.clone(),
                        this.range,
                        !matches!(this.page, Page::Disk | Page::Network),
                        this.server.clone(),
                        this.together(cx).then(|| servers_now(cx)),
                    )
                }) else {
                    break;
                };
                let step = match all {
                    Some(servers) => {
                        let asks = servers.into_iter().map(async |server| {
                            let mut machine = Machine { server, reading: None, processes: Vec::new() };
                            if machine.up() {
                                let id = Some(machine.server.id.as_str());
                                let processes = async { if wants { api.processes(id).await.ok() } else { None } };
                                let (reading, processes) = futures::future::join(api.stats(id, range), processes).await;
                                machine.reading = Some(reading);
                                machine.processes = processes.map(|p| p.processes).unwrap_or_default();
                            }
                            machine
                        });
                        let machines = futures::future::join_all(asks).await;
                        let step = machines.iter().filter_map(|m| Some(m.reading()?.step)).min().unwrap_or(5).max(5);
                        let alive = this.update(cx, |this, cx| {
                            this.machines = machines;
                            cx.notify();
                        });
                        if alive.is_err() {
                            break;
                        }
                        step
                    }
                    None => {
                        let result = api.stats(server.as_deref(), range).await;
                        let processes = if wants { Some(api.processes(server.as_deref()).await) } else { None };
                        let step = result.as_ref().map(|r| r.step).unwrap_or(2).max(1);
                        let alive = this.update(cx, |this, cx| {
                            this.reading = Some(result);
                            if processes.is_some() {
                                this.processes = processes;
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            break;
                        }
                        step
                    }
                };
                crate::poll::wait(Duration::from_secs(step.min(30)), cx).await;
            }
        })
    }

    /// Whether every server is shown at once.
    fn together(&self, cx: &App) -> bool {
        self.server.is_none() && servers_now(cx).len() > 1
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.asked_all = self.together(cx);
        self.machines.clear();
        (self.reading, self.processes) = (None, None);
        self.hovers.clear();
        self._poll = Self::poll(cx);
        cx.notify();
    }

    fn choose(&mut self, server: Option<String>, cx: &mut Context<Self>) {
        self.server = server;
        self.restart(cx);
    }

    fn everyone(&self) -> Vec<(Option<&str>, &ProcessInfo)> {
        if !self.machines.is_empty() {
            let mut all = Vec::new();
            for machine in &self.machines {
                all.extend(machine.processes.iter().map(|p| (Some(machine.server.name.as_str()), p)));
            }
            return all;
        }
        let one = self.processes.as_ref().and_then(|p| p.as_ref().ok());
        one.into_iter().flat_map(|p| &p.processes).map(|p| (None, p)).collect()
    }

    fn panel(&self) -> f32 {
        self.width.get() + 40.0
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        if let Some((_, name, _)) = PAGES.iter().find(|p| p.0 == page) {
            sidebar::show(cx.entity_id(), *name, cx);
        }
        self.page = page;
        self._poll = Self::poll(cx);
        self.hovers.clear();
        cx.notify();
    }

    fn chart(&self, chart: Chart, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = chart.id;
        let this = cx.entity().downgrade();
        let on: OnHover = Rc::new(move |at, cx| {
            let _ = this.update(cx, |this, cx| {
                match at {
                    Some(at) => this.hovers.insert(id, at),
                    None => this.hovers.remove(id),
                };
                cx.notify();
            });
        });
        chart.render(self.hovers.get(id).copied(), on, theme)
    }

    fn headline_text(&self, cx: &App) -> (SharedString, Option<String>) {
        let together = self.together(cx);
        let title = PAGES.iter().find(|p| p.0 == self.page).map_or("", |p| p.1);
        match self.page {
            Page::Overview if together => {
                let down = self.machines.iter().filter(|m| !m.up()).count();
                ("All servers".into(), (down > 0).then(|| format!("{down} offline")))
            }
            Page::Overview => {
                let stats = self.reading();
                let name = stats
                    .and_then(|s| s.hostname.clone())
                    .map(SharedString::from)
                    .unwrap_or_else(|| cx.global::<Session>().host.clone());
                let facts = stats.map(|s| {
                    [Some(s.cpu.brand.clone()), s.os.clone(), Some(format!("up {}", uptime(s.uptime)))]
                        .into_iter()
                        .flatten()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                });
                (name, facts)
            }
            Page::Processes => {
                let data = self.processes.as_ref().and_then(|p| p.as_ref().ok());
                let detail = data.map(|d| format!("{} running", d.total)).or_else(|| {
                    let count: usize = self.machines.iter().map(|m| m.processes.len()).sum();
                    let up = self.machines.iter().filter(|m| m.up()).count();
                    (count > 0).then(|| format!("{count} running on {up} servers"))
                });
                (title.into(), detail)
            }
            _ => (title.into(), None),
        }
    }

    /// The server and time range pickers, when the page has any.
    fn tools(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let this = cx.entity().downgrade();
        let servers = servers_now(cx);
        let several = servers.len() > 1;
        let range = match self.page {
            Page::Processes => false,
            Page::Overview => !self.together(cx),
            _ => !self.together(cx) || !self.machines.is_empty(),
        };
        let chooser = several.then(|| {
            let mut options: Vec<(SharedString, SharedString)> = vec![("".into(), "All servers".into())];
            options.extend(servers.into_iter().map(|s| (s.id.into(), s.name.into())));
            let mut select = Select::new("server", options, self.server.clone().unwrap_or_default());
            (select.open, select.height, select.width) = (self.choosing, 36., 168.);
            let (toggled, picked) = (this.clone(), this.clone());
            select.render(
                theme,
                move |open, _, cx| {
                    let _ = toggled.update(cx, |this, cx| {
                        this.choosing = open;
                        cx.notify();
                    });
                },
                move |id, _, cx| {
                    let _ = picked.update(cx, |this, cx| {
                        this.choose(Some(id.to_string()).filter(|id| !id.is_empty()), cx)
                    });
                },
            )
        });
        (several || range).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .children(chooser)
                .when(range, |el| {
                    el.child(pills(
                        "range",
                        self.range,
                        &[(StatsRange::Hour, "Hour"), (StatsRange::Day, "24 hours")],
                        theme,
                        move |range, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.range = range;
                                this._poll = Self::poll(cx);
                                cx.notify();
                            });
                        },
                    ))
                })
                .into_any_element()
        })
    }

    /// Whether the window's bar has room for [`Self::tools`] beside the page's title.
    fn roomy(&self, cx: &Context<Self>) -> bool {
        sidebar::line(cx.entity_id(), cx).is_some_and(|line| self.panel() - line >= 600.)
    }

    fn bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        sidebar::line(cx.entity_id(), cx)?;
        let (title, detail) = self.headline_text(cx);
        let tools = self.roomy(cx).then(|| self.tools(theme, cx)).flatten();
        Some(sidebar::heading(title, detail.map(Into::into), tools, theme))
    }

    /// What the window's bar doesn't have: the title in a narrow window, and the pickers when they don't fit.
    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lined = sidebar::line(cx.entity_id(), cx).is_some();
        if lined && self.roomy(cx) {
            return None;
        }
        let tools = self.tools(theme, cx);
        if lined {
            return tools.map(|tools| div().flex().justify_end().child(tools).into_any_element());
        }
        let (title, detail) = self.headline_text(cx);
        let several = servers_now(cx).len() > 1 && self.panel() < 672.0;
        Some(
            div()
                .flex()
                .when(several, |el| el.flex_wrap())
                .items_start()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .when(several, |el| el.w_full())
                        .gap_1()
                        .child(display(30., 37.5).truncate().child(title))
                        .children(detail.map(|d| div().text_color(theme.mist).truncate().child(d))),
                )
                .children(tools)
                .into_any_element(),
        )
    }

    /// Every server's own numbers for one page, one card each.
    fn compare(
        &self,
        about: fn(&Reading) -> (String, String),
        chart: fn(&Self, &Reading, &Theme, &mut Context<Self>) -> AnyElement,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut grid = div().grid().grid_cols(if self.panel() >= 896.0 { 2 } else { 1 }).gap_3();
        for machine in &self.machines {
            let (value, detail) = machine.reading().map(about).unwrap_or(("–".into(), machine.state()));
            let body = match machine.reading() {
                Some(reading) => chart(self, reading, theme, cx),
                None => div().h_20().into_any_element(),
            };
            let id = machine.server.id.clone();
            let hover = theme.card_hover;
            grid = grid.child(
                div()
                    .id(SharedString::from(format!("machine-{id}")))
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_3()
                    .p_4()
                    .rounded_2xl()
                    .bg(theme.card)
                    .hover(move |s| s.bg(hover))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(Some(id.clone()), cx)))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_4()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(machine.server.name.clone()),
                            )
                            .child(div().flex_none().font_features(tabular()).child(detail)),
                    )
                    .child(display(36., 36.).font_features(tabular()).child(value))
                    .child(body),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.header(theme, cx))
            .child(grid)
            .into_any_element()
    }

    fn servers(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let panel = self.panel();
        let mut grid = div()
            .grid()
            .grid_cols(if panel >= 1024.0 { 3 } else if panel >= 672.0 { 2 } else { 1 })
            .gap_3();
        for machine in &self.machines {
            let reading = machine.reading();
            let now = last(reading);
            let bars = [
                ("CPU", now.map(|n| n.cpu as f64)),
                ("Memory", reading.map(|r| percent(r.memory.used, r.memory.total))),
                ("Storage", reading.and_then(main_disk).map(|d| percent(d.used, d.total))),
            ];
            let id = machine.server.id.clone();
            let hover = theme.card_hover;
            let mut card = div()
                .id(SharedString::from(format!("machine-{id}")))
                .flex()
                .flex_col()
                .min_w_0()
                .gap_3()
                .p_4()
                .rounded_2xl()
                .bg(theme.card)
                .hover(move |s| s.bg(hover))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.choose(Some(id.clone()), cx)))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap_4()
                        .whitespace_nowrap()
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(18.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(machine.server.name.clone()),
                                )
                                .children(machine.server.witness.then(|| tag("Witness", theme))),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(14.))
                                .text_color(if machine.up() { theme.mist } else { theme.destructive })
                                .child(machine.state()),
                        ),
                );
            for (name, value) in bars {
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(px(14.))
                        .child(div().w(px(60.)).flex_none().text_color(theme.mist).child(name))
                        .child(div().flex_1().min_w_0().child(meter(name, value.unwrap_or(0.0), 8.0, theme)))
                        .child(
                            div()
                                .w_10()
                                .flex_none()
                                .flex()
                                .justify_end()
                                .font_features(tabular())
                                .child(value.map(pct).unwrap_or("–".into())),
                        ),
                );
            }
            let flow = |value: Option<f64>| value.map(rate).unwrap_or("–".into());
            grid = grid.child(
                card.child(
                    div()
                        .flex()
                        .justify_between()
                        .text_size(px(12.))
                        .text_color(theme.mist)
                        .font_features(tabular())
                        .child(format!("In {}", flow(now.map(|n| n.rx))))
                        .child(format!("Out {}", flow(now.map(|n| n.tx)))),
                ),
            );
        }
        let wide = panel >= 896.0;
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.header(theme, cx))
            .child(
                div().flex().flex_col().gap_3().child(grid).child(
                    div()
                        .when(wide, |el| el.grid().grid_cols(2))
                        .when(!wide, |el| el.flex().flex_col())
                        .gap_3()
                        .child(self.top(true, 6, theme, cx))
                        .child(self.top(false, 6, theme, cx)),
                ),
            )
            .into_any_element()
    }

    /// The page for all servers at once, or none for the pages that look the same either way.
    fn all(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.together(cx) {
            return None;
        }
        if self.machines.is_empty() {
            return Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .children(self.header(theme, cx))
                    .child(crate::parts::pending("loading", "Loading…", theme))
                    .into_any_element(),
            );
        }
        Some(match self.page {
            Page::Overview => self.servers(theme, cx),
            Page::Processes => return None,
            Page::Cpu => self.compare(
                |r| {
                    let now = last(Some(r)).map(|n| pct(n.cpu as f64)).unwrap_or("–".into());
                    (now, format!("{} cores · load {:.2}", r.cpu.cores.len(), r.cpu.load[0]))
                },
                |this, r, theme, cx| this.line(Some(r), "cpu", "CPU", |s| s.cpu as f64, Some(100.0), false, pct, theme, cx),
                theme,
                cx,
            ),
            Page::Memory => self.compare(
                |r| {
                    let (used, total) = (r.memory.used, r.memory.total);
                    (pct(percent(used, total)), format!("{} of {}", bytes(used as f64), bytes(total as f64)))
                },
                |this, r, theme, cx| {
                    let total = Some(r.memory.total as f64);
                    this.line(Some(r), "memory", "Memory", |s| s.mem as f64, total, false, kib, theme, cx)
                },
                theme,
                cx,
            ),
            Page::Disk => self.compare(
                |r| match main_disk(r) {
                    Some(d) => (
                        pct(percent(d.used, d.total)),
                        format!("{} free of {}", bytes(d.total.saturating_sub(d.used) as f64), bytes(d.total as f64)),
                    ),
                    None => ("–".into(), String::new()),
                },
                |this, r, theme, cx| {
                    let picks: [fn(&StatsSample) -> f64; 2] = [|s| s.read, |s| s.write];
                    this.pair(Some(r), "disk", ["Read", "Write"], picks, 64.0 * 1024.0, false, theme, cx)
                },
                theme,
                cx,
            ),
            Page::Network => self.compare(
                |r| match last(Some(r)) {
                    Some(n) => (rate(n.rx + n.tx), format!("In {} · Out {}", rate(n.rx), rate(n.tx))),
                    None => ("–".into(), String::new()),
                },
                |this, r, theme, cx| {
                    let picks: [fn(&StatsSample) -> f64; 2] = [|s| s.rx, |s| s.tx];
                    this.pair(Some(r), "network", ["In", "Out"], picks, 16.0 * 1024.0, false, theme, cx)
                },
                theme,
                cx,
            ),
        })
    }

    fn page(
        &self,
        body: Vec<AnyElement>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let trouble = match &self.reading {
            Some(Err(error)) if error.code != "stats_warming_up" => {
                Some(problem(error_text(error), theme))
            }
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.header(theme, cx))
            .children(trouble)
            .child(div().flex().flex_col().gap_3().children(body))
            .into_any_element()
    }

    fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref().and_then(|r| r.as_ref().ok())
    }

    fn now(&self) -> Option<StatsSample> {
        last(self.reading())
    }

    fn line(
        &self,
        reading: Option<&Reading>,
        id: &'static str,
        name: &'static str,
        pick: fn(&StatsSample) -> f64,
        max: Option<f64>,
        large: bool,
        format: fn(f64) -> String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chart = Chart {
            id,
            times: times(reading),
            series: vec![Series {
                name,
                values: picked(reading, pick),
                color: theme.primary,
            }],
            step: reading.map_or(2.0, |r| r.step as f64),
            max,
            floor: 0.0,
            large,
            format,
        };
        self.chart(chart, theme, cx)
    }

    fn pair(
        &self,
        reading: Option<&Reading>,
        id: &'static str,
        names: [&'static str; 2],
        picks: [fn(&StatsSample) -> f64; 2],
        floor: f64,
        large: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chart = Chart {
            id,
            times: times(reading),
            series: vec![
                Series {
                    name: names[0],
                    values: picked(reading, picks[0]),
                    color: theme.primary,
                },
                Series {
                    name: names[1],
                    values: picked(reading, picks[1]),
                    color: theme.series_2,
                },
            ],
            step: reading.map_or(2.0, |r| r.step as f64),
            max: None,
            floor,
            large,
            format: rate,
        };
        self.chart(chart, theme, cx)
    }

    fn tile(
        &self,
        title: &'static str,
        value: String,
        detail: impl IntoElement,
        body: impl IntoElement,
        page: Page,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hover = theme.card_hover;
        div()
            .id(title)
            .flex()
            .flex_col()
            .min_w_0()
            .gap_3()
            .p_4()
            .rounded_2xl()
            .bg(theme.card)
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_4()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .whitespace_nowrap()
                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(title))
                    .child(div().min_w_0().overflow_hidden().font_features(tabular()).child(detail)),
            )
            .child(display(36., 36.).font_features(tabular()).child(value))
            .child(body)
            .into_any_element()
    }

    fn overview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let body = match &self.reading {
            None => crate::parts::pending("loading", "Loading…", theme),
            Some(Err(error)) if error.code == "stats_warming_up" => div()
                .text_color(theme.mist)
                .child("Gathering readings…")
                .into_any_element(),
            Some(Err(error)) => div()
                .flex()
                .items_center()
                .gap_2()
                .text_color(theme.mist)
                .child(
                    icon("circle-exclamation")
                        .size(px(16.))
                        .text_color(theme.mist),
                )
                .child(error_text(error))
                .into_any_element(),
            Some(Ok(stats)) => {
                let wide = self.panel() >= 896.0;
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.tiles(stats, theme, cx))
                    .child(
                        div()
                            .when(wide, |el| el.grid().grid_cols(2))
                            .when(!wide, |el| el.flex().flex_col())
                            .gap_3()
                            .child(self.top(true, 5, theme, cx))
                            .child(self.top(false, 5, theme, cx)),
                    )
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.header(theme, cx))
            .child(body)
            .into_any_element()
    }

    fn tiles(&self, stats: &Reading, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = self.now();
        let disk = main_disk(stats);
        let cpu_chart = self.line(
            Some(stats),
            "tile-cpu",
            "CPU",
            |s| s.cpu as f64,
            Some(100.0),
            false,
            pct,
            theme,
            cx,
        );
        let cpu = self.tile(
            "CPU",
            now.map(|n| pct(n.cpu as f64)).unwrap_or("–".into()),
            format!(
                "{} cores · load {:.2}",
                stats.cpu.cores.len(),
                stats.cpu.load[0]
            ),
            cpu_chart,
            Page::Cpu,
            theme,
            cx,
        );
        let memory_chart = self.line(
            Some(stats),
            "tile-memory",
            "Memory",
            |s| s.mem as f64,
            Some(stats.memory.total as f64),
            false,
            kib,
            theme,
            cx,
        );
        let memory = self.tile(
            "Memory",
            pct(percent(stats.memory.used, stats.memory.total)),
            format!(
                "{} of {}",
                bytes(stats.memory.used as f64),
                bytes(stats.memory.total as f64)
            ),
            memory_chart,
            Page::Memory,
            theme,
            cx,
        );
        let used = disk.map(|d| percent(d.used, d.total)).unwrap_or(0.0);
        let storage = self.tile(
            "Storage",
            disk.map(|_| pct(used)).unwrap_or("–".into()),
            disk.map(|d| {
                format!(
                    "{} free of {}",
                    bytes((d.total - d.used) as f64),
                    bytes(d.total as f64)
                )
            })
            .unwrap_or_default(),
            div()
                .flex()
                .flex_col()
                .h_20()
                .justify_end()
                .gap_3()
                .child(meter("memory-meter", used, 10.0, theme))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .text_size(px(12.))
                        .text_color(theme.mist)
                        .font_features(tabular())
                        .child(format!(
                            "Read {}",
                            now.map(|n| rate(n.read)).unwrap_or("–".into())
                        ))
                        .child(format!(
                            "Write {}",
                            now.map(|n| rate(n.write)).unwrap_or("–".into())
                        )),
                ),
            Page::Disk,
            theme,
            cx,
        );
        let network_chart = self.pair(
            Some(stats),
            "tile-network",
            ["In", "Out"],
            [|s| s.rx, |s| s.tx],
            1024.0,
            false,
            theme,
            cx,
        );
        let network = self.tile(
            "Network",
            now.map(|n| rate(n.rx + n.tx)).unwrap_or("–".into()),
            div().flex().gap_3().when_some(now, |el, n| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(swatch(theme.primary))
                        .child(format!("In {}", rate(n.rx))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(swatch(theme.series_2))
                        .child(format!("Out {}", rate(n.tx))),
                )
            }),
            network_chart,
            Page::Network,
            theme,
            cx,
        );
        div()
            .grid()
            .grid_cols(if self.panel() >= 672.0 { 2 } else { 1 })
            .gap_3()
            .child(cpu)
            .child(memory)
            .child(storage)
            .child(network)
            .into_any_element()
    }

    fn top(&self, by_cpu: bool, most: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut list = self.everyone();
        if by_cpu {
            list.sort_by(|a, b| b.1.cpu.total_cmp(&a.1.cpu));
        } else {
            list.sort_by(|a, b| b.1.memory.cmp(&a.1.memory));
        }
        list.truncate(most);
        let (id, column) = if by_cpu { ("all-by-cpu", Column::Cpu) } else { ("all-by-memory", Column::Memory) };
        let all = link(id, "Show all", theme).on_click(cx.listener(move |this, _, _, cx| {
            this.group = Group::Processes;
            this.sort = (column, true);
            this.go(Page::Processes, cx);
        }));
        let body = if list.is_empty() {
            div()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child("Gathering readings…")
                .into_any_element()
        } else {
            let count = list.len();
            let mut rows = div().flex().flex_col();
            for (i, (server, p)) in list.into_iter().enumerate() {
                rows =
                    rows.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .py(px(10.))
                            .when(i + 1 < count, |el| {
                                el.border_b_1().border_color(theme.foreground.alpha(0.1))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(p.name.clone()),
                            )
                            .children(server.map(str::to_owned).or(p.app.clone()).map(|app| {
                                div().text_size(px(14.)).text_color(theme.mist).child(app)
                            }))
                            .child(
                                div()
                                    .w_24()
                                    .flex()
                                    .justify_end()
                                    .font_features(tabular())
                                    .child(if by_cpu {
                                        pct(p.cpu)
                                    } else {
                                        bytes(p.memory as f64)
                                    }),
                            ),
                    );
            }
            rows.into_any_element()
        };
        let title = if by_cpu { "Using the most CPU" } else { "Using the most memory" };
        card(section(title, Some(all.into_any_element()), body), theme)
    }

    fn headline(
        &self,
        value: String,
        side: Option<AnyElement>,
        chart: AnyElement,
        theme: &Theme,
    ) -> AnyElement {
        let content = div()
            .flex()
            .flex_col()
            .gap_8()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(label("In use", theme))
                            .child(big(value)),
                    )
                    .children(side),
            )
            .child(chart);
        card(content, theme)
    }

    fn cpu(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let stats = self.reading().cloned();
        let now = self.now();
        let loads = stats.as_ref().map(|stats| {
            let mut row = div().flex().gap_8().font_features(tabular());
            for (i, name) in ["1 min", "5 min", "15 min"].into_iter().enumerate() {
                row = row.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .child(format!("Load, {name}")),
                        )
                        .child(
                            div()
                                .text_size(px(24.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("{:.2}", stats.cpu.load[i])),
                        ),
                );
            }
            row.into_any_element()
        });
        let chart = self.line(
            self.reading(),
            "cpu",
            "CPU",
            |s| s.cpu as f64,
            Some(100.0),
            true,
            pct,
            theme,
            cx,
        );
        let mut body = vec![self.headline(
            now.map(|n| pct(n.cpu as f64)).unwrap_or("–".into()),
            loads,
            chart,
            theme,
        )];
        let Some(stats) = stats else {
            body.push(self.top(true, 6, theme, cx));
            return self.page(body, theme, cx);
        };
        if !stats.cpu.cores.is_empty() {
            let columns = if self.panel() >= 1024.0 {
                4
            } else if self.panel() >= 672.0 {
                3
            } else {
                2
            };
            let mut grid = div().grid().grid_cols(columns).gap_x_8().gap_y_3();
            for (i, value) in stats.cpu.cores.iter().enumerate() {
                grid = grid.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .w(px(56.))
                                .flex_none()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .font_features(tabular())
                                .child(format!("Core {}", i + 1)),
                        )
                        .child(meter(("core", i), *value as f64, 8.0, theme))
                        .child(
                            div()
                                .w_10()
                                .flex_none()
                                .flex()
                                .justify_end()
                                .text_size(px(14.))
                                .font_features(tabular())
                                .child(pct(*value as f64)),
                        ),
                );
            }
            body.push(card(section("Cores", None, grid), theme));
        }
        let cores = stats.cpu.cores.len();
        let processor = section(
            "Processor",
            None,
            facts(
                vec![
                    (
                        "Model",
                        if stats.cpu.brand.is_empty() {
                            "Unknown".into()
                        } else {
                            stats.cpu.brand.clone()
                        },
                    ),
                    (
                        "Cores",
                        stats
                            .cpu
                            .physical
                            .map(|p| format!("{p} physical, {cores} threads"))
                            .unwrap_or(cores.to_string()),
                    ),
                    (
                        "Speed",
                        if stats.cpu.frequency > 0 {
                            format!("{:.2} GHz", stats.cpu.frequency as f64 / 1000.0)
                        } else {
                            "Unknown".into()
                        },
                    ),
                    ("Architecture", stats.arch.clone()),
                    ("Up for", uptime(stats.uptime)),
                ],
                theme,
            ),
        );
        let wide = self.panel() >= 896.0;
        body.push(
            div()
                .when(wide, |el| el.grid().grid_cols(2))
                .when(!wide, |el| el.flex().flex_col())
                .gap_3()
                .child(self.top(true, 6, theme, cx))
                .child(card(processor, theme))
                .into_any_element(),
        );
        self.page(body, theme, cx)
    }

    fn memory(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let memory = self.reading().map(|r| r.memory);
        let chart = self.line(
            self.reading(),
            "memory",
            "Memory",
            |s| s.mem as f64,
            memory.map(|m| m.total as f64),
            true,
            kib,
            theme,
            cx,
        );
        let side = memory.map(|m| {
            div()
                .text_color(theme.mist)
                .font_features(tabular())
                .child(format!(
                    "{} of {}, {} available",
                    bytes(m.used as f64),
                    bytes(m.total as f64),
                    bytes(m.available as f64)
                ))
                .into_any_element()
        });
        let mut body = vec![
            self.headline(
                memory
                    .map(|m| pct(percent(m.used, m.total)))
                    .unwrap_or("–".into()),
                side,
                chart,
                theme,
            ),
        ];
        if let Some(m) = memory.filter(|m| m.swap_total > 0) {
            let swap = self.line(
                self.reading(),
                "swap",
                "Swap",
                |s| s.swap as f64,
                Some(m.swap_total as f64),
                false,
                kib,
                theme,
                cx,
            );
            body.push(card(
                section(
                    "Swap",
                    None,
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .justify_between()
                                .gap_4()
                                .child(
                                    display(30., 36.)
                                        .font_features(tabular())
                                        .child(pct(percent(m.swap_used, m.swap_total))),
                                )
                                .child(
                                    div().text_color(theme.mist).font_features(tabular()).child(
                                        format!(
                                            "{} of {}",
                                            bytes(m.swap_used as f64),
                                            bytes(m.swap_total as f64)
                                        ),
                                    ),
                                ),
                        )
                        .child(swap),
                ),
                theme,
            ));
        }
        body.push(self.top(false, 6, theme, cx));
        self.page(body, theme, cx)
    }

    fn legend(&self, items: [(&'static str, String, Color); 2], theme: &Theme) -> impl IntoElement {
        let mut row = div().flex().flex_wrap().gap_x_10().gap_y_4();
        for (name, value, color) in items {
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(15.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.mist)
                            .child(swatch(color))
                            .child(name),
                    )
                    .child(display(48., 48.).font_features(tabular()).child(value)),
            );
        }
        row
    }

    fn disk(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = self.now();
        let chart = self.pair(
            self.reading(),
            "disk",
            ["Read", "Write"],
            [|s| s.read, |s| s.write],
            64.0 * 1024.0,
            true,
            theme,
            cx,
        );
        let legend = self.legend(
            [
                (
                    "Read",
                    now.map(|n| rate(n.read)).unwrap_or("–".into()),
                    theme.primary,
                ),
                (
                    "Write",
                    now.map(|n| rate(n.write)).unwrap_or("–".into()),
                    theme.series_2,
                ),
            ],
            theme,
        );
        let mut body = vec![card(div().flex().flex_col().gap_8().child(legend).child(chart), theme)];
        if let Some(stats) = self.reading().filter(|s| !s.disks.is_empty()) {
            let main = stats.disks.iter().position(|d| d.data).unwrap_or(0);
            let columns = if self.panel() >= 768.0 { 2 } else { 1 };
            let mut grid = div().grid().grid_cols(columns).gap_8();
            for (i, disk) in stats.disks.iter().enumerate() {
                let kind = match disk.kind.as_str() {
                    "ssd" => "SSD",
                    "hdd" => "Hard drive",
                    _ => "",
                };
                let about = [
                    if i == main { "Apps and files" } else { "" },
                    kind,
                    disk.fs.as_str(),
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
                grid = grid.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(disk.mount.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(14.))
                                        .text_color(theme.mist)
                                        .child(about),
                                ),
                        )
                        .child(meter(("disk", i), percent(disk.used, disk.total), 10.0, theme))
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .gap_3()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .font_features(tabular())
                                .child(format!(
                                    "{} of {}",
                                    bytes(disk.used as f64),
                                    bytes(disk.total as f64)
                                ))
                                .child(format!("{} free", bytes((disk.total - disk.used) as f64))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_4()
                                .text_size(px(12.))
                                .text_color(theme.mist)
                                .font_features(tabular())
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(disk.name.clone()),
                                )
                                .child(
                                    div()
                                        .ml_auto()
                                        .flex_none()
                                        .child(format!("Read {}", rate(disk.read))),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .child(format!("Write {}", rate(disk.write))),
                                ),
                        ),
                );
            }
            body.push(card(section("Drives", None, grid), theme));
        }
        self.page(body, theme, cx)
    }

    fn network(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = self.now();
        let chart = self.pair(
            self.reading(),
            "network",
            ["In", "Out"],
            [|s| s.rx, |s| s.tx],
            16.0 * 1024.0,
            true,
            theme,
            cx,
        );
        let legend = self.legend(
            [
                (
                    "In",
                    now.map(|n| rate(n.rx)).unwrap_or("–".into()),
                    theme.primary,
                ),
                (
                    "Out",
                    now.map(|n| rate(n.tx)).unwrap_or("–".into()),
                    theme.series_2,
                ),
            ],
            theme,
        );
        let mut body = vec![card(div().flex().flex_col().gap_8().child(legend).child(chart), theme)];
        if let Some(stats) = self.reading().filter(|s| !s.networks.is_empty()) {
            let wide = self.panel() >= 672.0;
            let cell = |text: String, right: bool| {
                let el = div().py(px(10.)).font_features(tabular());
                if right {
                    el.w_24().flex_none().flex().justify_end().child(text)
                } else {
                    el.flex_1()
                        .min_w_0()
                        .font_weight(FontWeight::MEDIUM)
                        .child(text)
                }
            };
            let heading = |text: &'static str| div().w_24().py_2().flex().justify_end().child(text);
            let mut table = div().flex().flex_col().child(
                div()
                    .flex()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.mist)
                    .border_b_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .child(div().flex_1().py_2().child("Name"))
                    .child(heading("In"))
                    .child(heading("Out"))
                    .when(wide, |el| {
                        el.child(heading("Received")).child(heading("Sent"))
                    }),
            );
            let count = stats.networks.len();
            for (i, n) in stats.networks.iter().enumerate() {
                table = table.child(
                    div()
                        .flex()
                        .when(n.rx == 0.0 && n.tx == 0.0, |el| el.text_color(theme.mist))
                        .when(i + 1 < count, |el| {
                            el.border_b_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .child(cell(n.name.clone(), false))
                        .child(cell(rate(n.rx), true))
                        .child(cell(rate(n.tx), true))
                        .when(wide, |el| {
                            el.child(cell(bytes(n.total_rx as f64), true))
                                .child(cell(bytes(n.total_tx as f64), true))
                        }),
                );
            }
            body.push(card(section("Connections", None, table), theme));
        }
        self.page(body, theme, cx)
    }

    fn rows(&self, cx: &mut Context<Self>) -> (Vec<Row>, usize) {
        let processes = self.everyone();
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let mut rows: Vec<Row> = match self.group {
            Group::Apps => {
                let mut groups: Vec<(String, Row, usize)> = Vec::new();
                for (_, p) in processes {
                    let key = p.app.clone().unwrap_or_default();
                    let index = match groups.iter().position(|(k, ..)| *k == key) {
                        Some(i) => i,
                        None => {
                            let name = p.app.clone().unwrap_or_else(|| "System".into());
                            groups.push((
                                key.clone(),
                                Row {
                                    key: key.clone(),
                                    name,
                                    detail: String::new(),
                                    cpu: 0.0,
                                    memory: 0.0,
                                    disk: 0.0,
                                    members: Vec::new(),
                                },
                                0,
                            ));
                            groups.len() - 1
                        }
                    };
                    let (_, row, count) = &mut groups[index];
                    row.cpu += p.cpu;
                    row.memory += p.memory as f64;
                    row.disk += p.read + p.write;
                    *count += 1;
                }
                groups
                    .into_iter()
                    .map(|(_, mut row, count)| {
                        row.detail = if count == 1 {
                            "1 process".into()
                        } else {
                            format!("{count} processes")
                        };
                        row
                    })
                    .collect()
            }
            Group::Processes => combined(processes, &needle),
        };
        if self.group == Group::Apps && !needle.is_empty() {
            rows.retain(|r| {
                r.name.to_lowercase().contains(&needle) || r.detail.to_lowercase().contains(&needle)
            });
        }
        rows.sort_by(|a, b| a.order(b, self.sort));
        for row in &mut rows {
            row.members.sort_by(|a, b| a.order(b, self.sort));
        }
        let total = rows.len();
        rows.truncate(200);
        (rows, total)
    }

    fn processes_page(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let data = self.processes.as_ref().and_then(|p| p.as_ref().ok());
        let empty = self.everyone().is_empty() && (data.is_some() || !self.machines.is_empty());
        let this = cx.entity().downgrade();
        let wide = self.panel() >= 672.0;
        let controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(wide, |el| el.max_w(px(320.)))
                    .child(self.search.clone()),
            )
            .child(pills(
                "group",
                self.group,
                &[(Group::Processes, "Processes"), (Group::Apps, "By app")],
                theme,
                move |group, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.group = group;
                        cx.notify();
                    });
                },
            ));
        let (rows, total) = self.rows(cx);
        let (by, down) = self.sort;
        let width = if wide { 112.0 } else { 96.0 };
        let mut headings = Vec::new();
        for (column, name) in [
            (Column::Name, "Name"),
            (Column::Cpu, "CPU"),
            (Column::Memory, "Memory"),
            (Column::Disk, "Disk"),
        ] {
            if column == Column::Disk && !wide {
                continue;
            }
            let current = by == column;
            let foreground = theme.foreground;
            let button = div()
                .id(name)
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .when(current, |el| el.text_color(theme.foreground))
                .hover(move |s| s.text_color(foreground))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sort = if this.sort.0 == column {
                        (column, !this.sort.1)
                    } else {
                        (column, column != Column::Name)
                    };
                    cx.notify();
                }))
                .child(name)
                .when(current, |el| {
                    el.child(
                        icon(if down { "arrow-down" } else { "arrow-up" })
                            .size_3()
                            .text_color(theme.foreground),
                    )
                });
            let cell = if column == Column::Name {
                div().flex_1().py_2()
            } else {
                div().w(px(width)).py_2().flex().justify_end()
            };
            headings.push(cell.child(button));
        }
        let mut table = div().flex().flex_col().font_features(tabular()).child(
            div()
                .flex()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .border_b_1()
                .border_color(theme.foreground.alpha(0.1))
                .children(headings),
        );
        let count = rows.len();
        let mut shown = Vec::new();
        for row in &rows {
            let open = self.open.contains(&row.key);
            shown.push((row, open, false));
            if open {
                shown.extend(row.members.iter().map(|member| (member, false, true)));
            }
        }
        let lines = shown.len();
        for (i, (row, open, member)) in shown.into_iter().enumerate() {
            let key = row.key.clone();
            table =
                table.child(
                    div()
                        .id(ElementId::Name(row.key.clone().into()))
                        .flex()
                        .items_center()
                        .when(i + 1 < lines, |el| {
                            el.border_b_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .when(member, |el| el.text_size(px(14.)).text_color(theme.mist))
                        .when(!row.members.is_empty(), |el| {
                            el.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                                if !this.open.remove(&key) {
                                    this.open.insert(key.clone());
                                }
                                cx.notify();
                            }))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .py_2()
                                .pr_4()
                                .when(member, |el| el.pl_4())
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .when(!member, |el| el.font_weight(FontWeight::MEDIUM))
                                                .child(row.name.clone()),
                                        )
                                        .when(!row.members.is_empty(), |el| {
                                            el.child(
                                                icon(if open { "chevron-down" } else { "chevron-right" })
                                                    .size(px(12.))
                                                    .flex_none()
                                                    .text_color(theme.mist),
                                            )
                                        }),
                                )
                                .when(!member, |el| {
                                    el.child(
                                        div()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(px(12.))
                                            .text_color(theme.mist)
                                            .child(row.detail.clone()),
                                    )
                                }),
                        )
                        .child(div().w(px(width)).flex().justify_end().child(pct(row.cpu)))
                        .child(
                            div()
                                .w(px(width))
                                .flex()
                                .justify_end()
                                .child(bytes(row.memory)),
                        )
                        .when(wide, |el| {
                            el.child(div().w(px(width)).flex().justify_end().child(
                                if row.disk > 0.0 {
                                    rate(row.disk)
                                } else {
                                    "–".into()
                                },
                            ))
                        }),
                );
        }
        let trouble = match &self.processes {
            Some(Err(error)) => Some(problem(error_text(error), theme)),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.header(theme, cx))
            .children(trouble)
            .child(controls)
            .child(if empty {
                div()
                    .text_color(theme.mist)
                    .child("Gathering readings…")
                    .into_any_element()
            } else {
                card(table, theme)
            })
            .when(total > count, |el| {
                el.child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(format!(
                            "Showing the top {count} of {total}. Search to find the rest."
                        )),
                )
            })
            .into_any_element()
    }
}

/// Stats, and its page's title and pickers for the window's bar.
pub fn open(cx: &mut App) -> (AnyView, AnyView) {
    let stats = cx.new(Stats::new);
    let bar = cx.new(|cx| {
        cx.observe(&stats, |_, _, cx| cx.notify()).detach();
        Bar(stats.clone())
    });
    (stats.into(), bar.into())
}

struct Bar(Entity<Stats>);

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let bar = self.0.update(cx, |stats, cx| stats.bar(&theme, cx));
        div().flex_1().min_w_0().children(bar)
    }
}

impl Render for Stats {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut nav = Vec::new();
        for (page, name, glyph) in PAGES {
            nav.push(
                nav_item(cx.entity_id(), name, glyph, self.page == page, &theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
                    .into_any_element(),
            );
        }
        let all = self.all(&theme, cx);
        let body = all.unwrap_or_else(|| match self.page {
            Page::Overview => self.overview(&theme, cx),
            Page::Cpu => self.cpu(&theme, cx),
            Page::Memory => self.memory(&theme, cx),
            Page::Disk => self.disk(&theme, cx),
            Page::Network => self.network(&theme, cx),
            Page::Processes => self.processes_page(&theme, cx),
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(self.width.probe(cx.entity_id()))
            .child(split_with(cx.entity_id(), "system", nav, body, false, &theme, cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, name: &str, app: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent: None,
            name: name.into(),
            cpu: 1.0,
            memory: 100,
            read: 2.0,
            write: 3.0,
            runtime: 0,
            app: Some(app.into()),
        }
    }

    #[test]
    fn combines_processes_with_the_same_name_and_app() {
        let all = [process(1, "postgres", "acme"), process(2, "postgres", "acme"), process(3, "postgres", "api")];
        let list = || all.iter().map(|p| (None, p)).collect::<Vec<_>>();
        let mut rows = combined(list(), "");
        rows.sort_by(|a, b| a.order(b, (Column::Memory, true)));
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].cpu, rows[0].memory, rows[0].disk), (2.0, 200.0, 10.0));
        assert_eq!(rows[0].detail, "acme · 2 processes");
        assert_eq!(rows[0].members.len(), 2);
        assert_eq!(rows[1].detail, "api · 3");
        assert!(rows[1].members.is_empty());

        let rows = combined(list(), "2");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].detail, "acme · 2");
    }
}
