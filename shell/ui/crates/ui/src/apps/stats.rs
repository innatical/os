use std::{collections::HashMap, rc::Rc, time::Duration};

use api::{ApiError, Processes, Stats as Reading, StatsRange, StatsSample};
use gpui::{
    AnyElement, AppContext, Context, ElementId, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};

use crate::{
    apps::sidebar::{self, nav_item, split},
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
}

pub struct Stats {
    page: Page,
    range: StatsRange,
    reading: Option<Result<Reading, ApiError>>,
    processes: Option<Result<Processes, ApiError>>,
    hovers: HashMap<&'static str, usize>,
    group: Group,
    sort: (Column, bool),
    search: Entity<TextInput>,
    width: Width,
}

fn kib(v: f64) -> String {
    bytes(v)
}

impl Stats {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((api, range, wants)) = this.update(cx, |this, cx| {
                    (
                        cx.global::<Session>().api.clone(),
                        this.range,
                        matches!(this.page, Page::Cpu | Page::Memory | Page::Processes),
                    )
                }) else {
                    break;
                };
                let result = api.stats(range).await;
                let processes = if wants {
                    Some(api.processes().await)
                } else {
                    None
                };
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
                crate::poll::wait(Duration::from_secs(step), cx).await;
            }
        })
        .detach();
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
            reading: None,
            processes: None,
            hovers: HashMap::new(),
            group: Group::Processes,
            sort: (Column::Cpu, true),
            search,
            width: Width::default(),
        }
    }

    fn panel(&self) -> f32 {
        self.width.get() + 40.0
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        if let Some((_, name, _)) = PAGES.iter().find(|p| p.0 == page) {
            sidebar::show(cx.entity_id(), *name, cx);
        }
        self.page = page;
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

    fn header(
        &self,
        title: &'static str,
        detail: Option<String>,
        range: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let this = cx.entity().downgrade();
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_1()
                    .child(display(30., 37.5).child(title))
                    .children(detail.map(|d| {
                        div()
                            .text_color(theme.mist)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(d)
                    })),
            )
            .when(range, |el| {
                el.child(pills(
                    "range",
                    self.range,
                    &[(StatsRange::Hour, "Hour"), (StatsRange::Day, "24 hours")],
                    theme,
                    move |range, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.range = range;
                            cx.notify();
                        });
                    },
                ))
            })
    }

    fn page(
        &self,
        title: &'static str,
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
            .gap_10()
            .child(self.header(title, None, true, theme, cx))
            .children(trouble)
            .children(body)
            .into_any_element()
    }

    fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref().and_then(|r| r.as_ref().ok())
    }

    fn series(&self, pick: fn(&StatsSample) -> f64) -> Vec<f64> {
        self.reading()
            .map(|r| r.history.iter().map(pick).collect())
            .unwrap_or_default()
    }

    fn times(&self) -> Vec<f64> {
        self.reading()
            .map(|r| r.history.iter().map(|s| s.t).collect())
            .unwrap_or_default()
    }

    fn step(&self) -> f64 {
        self.reading().map(|r| r.step as f64).unwrap_or(2.0)
    }

    fn now(&self) -> Option<StatsSample> {
        self.reading().and_then(|r| r.history.last().copied())
    }

    fn line(
        &self,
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
            times: self.times(),
            series: vec![Series {
                name,
                values: self.series(pick),
                color: theme.primary,
            }],
            step: self.step(),
            max,
            floor: 0.0,
            large,
            format,
        };
        self.chart(chart, theme, cx)
    }

    fn pair(
        &self,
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
            times: self.times(),
            series: vec![
                Series {
                    name: names[0],
                    values: self.series(picks[0]),
                    color: theme.primary,
                },
                Series {
                    name: names[1],
                    values: self.series(picks[1]),
                    color: theme.series_2,
                },
            ],
            step: self.step(),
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
        let hover = theme.foreground.alpha(0.06);
        div()
            .id(title)
            .flex()
            .flex_col()
            .min_w_0()
            .gap_3()
            .p_4()
            .rounded_2xl()
            .bg(theme.foreground.alpha(0.035))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.mist)
                    .child(title),
            )
            .child(display(36., 36.).font_features(tabular()).child(value))
            .child(
                div()
                    .min_h_5()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .font_features(tabular())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(detail),
            )
            .child(body)
            .into_any_element()
    }

    fn overview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let host = cx.global::<Session>().host.clone();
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
            Some(Ok(stats)) => self
                .server(&stats.clone(), &host, theme, cx)
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap_10()
            .child(self.header("Overview", None, true, theme, cx))
            .child(body)
            .into_any_element()
    }

    fn server(
        &self,
        stats: &Reading,
        host: &SharedString,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let now = self.now();
        let disk = stats.disks.iter().find(|d| d.data).or(stats.disks.first());
        let name = stats
            .hostname
            .clone()
            .map(SharedString::from)
            .unwrap_or_else(|| host.clone());
        let facts = [
            Some(stats.cpu.brand.clone()),
            stats.os.clone(),
            Some(format!("up {}", uptime(stats.uptime))),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let cpu_chart = self.line(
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
        let columns = if self.panel() >= 1024.0 {
            4
        } else if self.panel() >= 672.0 {
            2
        } else {
            1
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .justify_between()
                    .gap_x_4()
                    .gap_y_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(div().size_2().rounded_full().bg(Color::hex(0x10b981)))
                            .child(name),
                    )
                    .child(div().text_size(px(14.)).text_color(theme.mist).child(facts)),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap_3()
                    .child(cpu)
                    .child(memory)
                    .child(storage)
                    .child(network),
            )
    }

    fn top(&self, by_cpu: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut list: Vec<_> = self
            .processes
            .as_ref()
            .and_then(|p| p.as_ref().ok())
            .map(|p| p.processes.clone())
            .unwrap_or_default();
        if by_cpu {
            list.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
        } else {
            list.sort_by(|a, b| b.memory.cmp(&a.memory));
        }
        list.truncate(6);
        let all = link("all-processes", "All processes", theme)
            .on_click(cx.listener(|this, _, _, cx| this.go(Page::Processes, cx)));
        let body = if list.is_empty() {
            div()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child("Gathering readings…")
                .into_any_element()
        } else {
            let count = list.len();
            let mut rows = div().flex().flex_col();
            for (i, p) in list.into_iter().enumerate() {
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
                            .children(p.app.clone().map(|app| {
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
        section(
            if by_cpu {
                "Using the most CPU"
            } else {
                "Using the most memory"
            },
            Some(all.into_any_element()),
            body,
        )
        .into_any_element()
    }

    fn headline(
        &self,
        value: String,
        side: Option<AnyElement>,
        chart: AnyElement,
        theme: &Theme,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_6()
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
            .child(chart)
            .into_any_element()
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
            body.push(self.top(true, theme, cx));
            return self.page("CPU", body, theme, cx);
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
            body.push(section("Cores", None, grid).into_any_element());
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
                .gap_12()
                .child(self.top(true, theme, cx))
                .child(processor)
                .into_any_element(),
        );
        self.page("CPU", body, theme, cx)
    }

    fn memory(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let memory = self.reading().map(|r| r.memory);
        let chart = self.line(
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
                "swap",
                "Swap",
                |s| s.swap as f64,
                Some(m.swap_total as f64),
                false,
                kib,
                theme,
                cx,
            );
            body.push(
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
                )
                .into_any_element(),
            );
        }
        body.push(self.top(false, theme, cx));
        self.page("Memory", body, theme, cx)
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
        let mut body = vec![
            div()
                .flex()
                .flex_col()
                .gap_6()
                .child(legend)
                .child(chart)
                .into_any_element(),
        ];
        if let Some(stats) = self.reading().filter(|s| !s.disks.is_empty()) {
            let main = stats.disks.iter().position(|d| d.data).unwrap_or(0);
            let columns = if self.panel() >= 768.0 { 2 } else { 1 };
            let mut grid = div().grid().grid_cols(columns).gap_3();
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
                        .p_4()
                        .rounded_2xl()
                        .bg(theme.foreground.alpha(0.035))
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
            body.push(section("Drives", None, grid).into_any_element());
        }
        self.page("Storage", body, theme, cx)
    }

    fn network(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let now = self.now();
        let chart = self.pair(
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
        let mut body = vec![
            div()
                .flex()
                .flex_col()
                .gap_6()
                .child(legend)
                .child(chart)
                .into_any_element(),
        ];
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
            body.push(section("Connections", None, table).into_any_element());
        }
        self.page("Network", body, theme, cx)
    }

    fn rows(&self, cx: &mut Context<Self>) -> (Vec<Row>, usize) {
        let processes = self
            .processes
            .as_ref()
            .and_then(|p| p.as_ref().ok())
            .map(|p| p.processes.as_slice())
            .unwrap_or(&[]);
        let mut rows: Vec<Row> = match self.group {
            Group::Apps => {
                let mut groups: Vec<(String, Row, usize)> = Vec::new();
                for p in processes {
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
            Group::Processes => processes
                .iter()
                .map(|p| Row {
                    key: p.pid.to_string(),
                    name: p.name.clone(),
                    detail: p
                        .app
                        .as_ref()
                        .map(|app| format!("{app} · {}", p.pid))
                        .unwrap_or(p.pid.to_string()),
                    cpu: p.cpu,
                    memory: p.memory as f64,
                    disk: p.read + p.write,
                })
                .collect(),
        };
        let needle = self.search.read(cx).value().trim().to_lowercase();
        if !needle.is_empty() {
            rows.retain(|r| {
                r.name.to_lowercase().contains(&needle) || r.detail.to_lowercase().contains(&needle)
            });
        }
        let (by, down) = self.sort;
        rows.sort_by(|a, b| {
            let order = match by {
                Column::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                Column::Cpu => a.cpu.total_cmp(&b.cpu),
                Column::Memory => a.memory.total_cmp(&b.memory),
                Column::Disk => a.disk.total_cmp(&b.disk),
            };
            if down { order.reverse() } else { order }
        });
        let total = rows.len();
        rows.truncate(200);
        (rows, total)
    }

    fn processes_page(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let data = self.processes.as_ref().and_then(|p| p.as_ref().ok());
        let detail = data.map(|d| format!("{} running", d.total));
        let empty = data.is_some_and(|d| d.processes.is_empty());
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
        for (i, row) in rows.iter().enumerate() {
            table =
                table.child(
                    div()
                        .id(ElementId::Name(row.key.clone().into()))
                        .flex()
                        .items_center()
                        .when(i + 1 < count, |el| {
                            el.border_b_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .py_2()
                                .pr_4()
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(row.name.clone()),
                                )
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(12.))
                                        .text_color(theme.mist)
                                        .child(row.detail.clone()),
                                ),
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
            .gap_8()
            .child(self.header("Processes", detail, false, theme, cx))
            .children(trouble)
            .child(controls)
            .child(if empty {
                div()
                    .text_color(theme.mist)
                    .child("Gathering readings…")
                    .into_any_element()
            } else {
                table.into_any_element()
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
        let body = match self.page {
            Page::Overview => self.overview(&theme, cx),
            Page::Cpu => self.cpu(&theme, cx),
            Page::Memory => self.memory(&theme, cx),
            Page::Disk => self.disk(&theme, cx),
            Page::Network => self.network(&theme, cx),
            Page::Processes => self.processes_page(&theme, cx),
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(self.width.probe(cx.entity_id()))
            .child(split(cx.entity_id(), nav, body, &theme, cx))
            .into_any_element()
    }
}
