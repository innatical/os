use std::{collections::HashMap, time::Duration};

use api::{
    ApiError, ContainerStats, DeployPlan, DeployProblem, DeployedItem, DeployedServer, Deployment,
};
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled,
    Task, WeakEntity, div, prelude::FluentBuilder, px, relative,
};

use crate::{MONO, color::Color, errors::error_text, format::when, session::Session, theme::Theme};

pub struct Live {
    pub view: Option<Deployment>,
    pub error: Option<ApiError>,
    _poll: Task<()>,
}

impl Live {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let areas = &["deploy", "services", "cluster", "backups", "sites", "entry"];
        crate::sync::on(areas, cx, |this, cx| this.refresh(cx));
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(api) = this.update(cx, |_, cx| cx.global::<Session>().api.clone()) else {
                    break;
                };
                let found = api.deployment().await;
                if this
                    .update(cx, |this, cx| {
                        match found {
                            Ok(view) => {
                                this.view = Some(view);
                                this.error = None;
                            }
                            Err(error) => this.error = Some(error),
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                crate::poll::wait(Duration::from_secs(5), cx).await;
            }
        });
        Self {
            view: None,
            error: None,
            _poll: poll,
        }
    }

    pub fn set(&mut self, view: Deployment, cx: &mut Context<Self>) {
        self.view = Some(view);
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let found = api.deployment().await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(view) = found {
                    this.set(view, cx);
                }
            });
        })
        .detach();
    }
}

pub enum Done {
    Nothing,
    View(Deployment),
    Refresh,
}

pub trait Busy: Sized + 'static {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>);
    fn live(&self) -> Entity<Live>;

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<Done, ApiError> + 'static,
    ) {
        let (api, live) = (cx.global::<Session>().api.clone(), self.live().downgrade());
        let (pending, trouble) = self.busy();
        *pending = true;
        *trouble = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                let (pending, trouble) = this.busy();
                *pending = false;
                match result {
                    Ok(done) => land(&live, done, cx),
                    Err(error) => *trouble = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub fn land(live: &WeakEntity<Live>, done: Done, cx: &mut App) {
    let _ = live.update(cx, |live, cx| match done {
        Done::View(view) => live.set(view, cx),
        Done::Refresh => live.refresh(cx),
        Done::Nothing => {}
    });
}

pub fn ago(seconds: Option<i64>) -> String {
    let Some(seconds) = seconds.filter(|s| *s > 0) else {
        return String::new();
    };
    let text = when(seconds * 1000);
    match text.split_once(' ') {
        Some((word @ ("Today" | "Yesterday"), rest)) => format!("{} {rest}", word.to_lowercase()),
        _ => text,
    }
}

pub fn short(commit: &str) -> String {
    commit.chars().take(7).collect()
}

pub fn took(seconds: i64) -> String {
    let seconds = seconds.max(0) as f64;
    if seconds < 60. {
        return format!("{}s", seconds.round().max(1.) as i64);
    }
    let minutes = (seconds / 60.).floor() as i64;
    if minutes < 60 {
        return format!("{minutes}m {}s", (seconds % 60.).round() as i64);
    }
    format!("{}h {}m", minutes / 60, minutes % 60)
}

pub fn group_of(item: &DeployedItem) -> String {
    item.group
        .clone()
        .unwrap_or_else(|| match item.kind.as_str() {
            "background" => "background".into(),
            "database" => "databases".into(),
            _ => "services".into(),
        })
}

pub fn group_name(group: &str) -> String {
    match group {
        "services" => "Services".into(),
        "background" => "Background".into(),
        "databases" => "Databases".into(),
        other => other.to_owned(),
    }
}

pub fn grouped(items: &[DeployedItem]) -> Vec<(String, Vec<DeployedItem>)> {
    let mut groups: Vec<(String, Vec<DeployedItem>)> = Vec::new();
    for item in items {
        let group = group_of(item);
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, members)) => members.push(item.clone()),
            None => groups.push((group, vec![item.clone()])),
        }
    }
    let rank = |g: &str| match g {
        "databases" => -1,
        "background" => 1,
        "services" => 2,
        _ => 0,
    };
    groups.sort_by(|(a, _), (b, _)| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    groups
}

pub fn engine_name(engine: &str) -> &'static str {
    match engine {
        "postgres" => "Postgres",
        "mysql" => "MySQL",
        "redis" => "Redis",
        _ => "Database",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Bad,
    Off,
}

pub const GREEN: u32 = 0x10b981;
pub const AMBER: u32 = 0xf59e0b;
pub const RED: u32 = 0xef4444;

pub fn level_dot(level: Level, theme: &Theme) -> Color {
    match level {
        Level::Ok => Color::hex(GREEN),
        Level::Warn => Color::hex(AMBER),
        Level::Bad => Color::hex(RED),
        Level::Off => theme.foreground.alpha(0.3),
    }
}

pub fn level_text(level: Level, theme: &Theme) -> Color {
    match level {
        Level::Warn => {
            if theme.dark {
                Color::hex(0xfbbf24)
            } else {
                Color::hex(0xb45309)
            }
        }
        Level::Bad => {
            if theme.dark {
                Color::hex(0xf87171)
            } else {
                Color::hex(0xdc2626)
            }
        }
        _ => theme.mist,
    }
}

pub fn amber_text(theme: &Theme) -> Color {
    level_text(Level::Warn, theme)
}

pub fn red_text(theme: &Theme) -> Color {
    level_text(Level::Bad, theme)
}

pub fn server_state(server: &DeployedServer) -> (&'static str, Option<u32>) {
    if !server.up {
        return ("Offline", Some(RED));
    }
    match server.status.as_deref() {
        Some("running") => ("Running", Some(GREEN)),
        Some("partial") => ("Partly running", Some(AMBER)),
        Some("stopped") => ("Stopped", None),
        Some("not_created") => ("Starting", None),
        _ => ("Unknown", None),
    }
}

pub fn health(item: &DeployedItem, view: &Deployment) -> (Level, String) {
    if view
        .activity
        .as_ref()
        .is_some_and(|a| a.failures.contains_key(&item.name))
    {
        return (Level::Bad, "Couldn't finish deploying".into());
    }
    if view
        .plan
        .notes
        .iter()
        .any(|n| n.service == item.name && n.text.starts_with("It needs the secret"))
    {
        return (Level::Bad, "Needs a secret".into());
    }
    if item.servers.is_empty() {
        let starting = view.plan.steps.iter().any(|s| s.service == item.name);
        return (
            Level::Warn,
            if starting {
                "Starting"
            } else {
                "Not placed yet"
            }
            .into(),
        );
    }
    let running = item.copies_running();
    if running < item.copies {
        if item
            .servers
            .iter()
            .all(|s| s.up && s.status.as_deref() == Some("stopped"))
        {
            return (Level::Off, "Stopped".into());
        }
        if item.copies == 1 {
            return (Level::Warn, server_state(&item.servers[0]).0.into());
        }
        return (
            Level::Warn,
            format!("{running} of {} copies running", item.copies),
        );
    }
    (
        Level::Ok,
        if item.copies > 1 {
            match item.servers.iter().filter(|s| s.copies_running() > 0).count() {
                1 => format!("{} copies running on one server", item.copies),
                servers => format!("{} copies running on {servers} servers", item.copies),
            }
        } else {
            "Running".into()
        },
    )
}

pub fn dot(color: Color) -> impl IntoElement {
    div().size_2().flex_none().rounded_full().bg(color)
}

pub fn kind_badge(kind: &str, theme: &Theme) -> impl IntoElement {
    let label = match kind {
        "background" => "Background",
        "database" => "Database",
        _ => "Service",
    };
    let shown = kind == "service";
    div()
        .flex_none()
        .px_2()
        .rounded_full()
        .text_size(px(12.))
        .bg(if shown {
            theme.foreground.alpha(0.05)
        } else {
            theme.primary.alpha(0.1)
        })
        .text_color(if shown { theme.mist } else { theme.primary })
        .child(label)
}

pub fn tag(text: impl Into<SharedString>, fill: Color, ink: Color) -> impl IntoElement {
    div()
        .flex_none()
        .px_2()
        .rounded_full()
        .text_size(px(12.))
        .bg(fill)
        .text_color(ink)
        .child(text.into())
}

pub fn heading(title: impl Into<SharedString>, action: Option<AnyElement>) -> impl IntoElement {
    div()
        .flex()
        .flex_wrap()
        .min_h_8()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .children(action)
}

pub fn card(theme: &Theme) -> gpui::Div {
    div()
        .rounded_2xl()
        .p_4()
        .border_1()
        .border_color(theme.foreground.alpha(0.1))
}

pub fn list(theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .rounded_2xl()
        .border_1()
        .border_color(theme.foreground.alpha(0.1))
}

pub fn row(first: bool, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_4()
        .gap_y_2()
        .px_4()
        .py_3()
        .when(!first, |el| {
            el.border_t_1().border_color(theme.foreground.alpha(0.1))
        })
}

pub fn hint(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(text.into())
}

pub fn code(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .font_family(MONO)
        .text_color(theme.foreground)
        .child(text.into())
}

pub fn facts(rows: Vec<(String, String)>, mono: usize, theme: &Theme) -> impl IntoElement {
    let mut names = div()
        .flex()
        .flex_col()
        .gap_2()
        .flex_none()
        .text_color(theme.mist);
    let mut values = div().flex().flex_col().gap_2().min_w_0().flex_1();
    for (i, (name, value)) in rows.into_iter().enumerate() {
        names = names.child(name);
        values = values.child(div().when(i < mono, |el| el.font_family(MONO)).child(value));
    }
    div()
        .flex()
        .gap_x_10()
        .text_size(px(14.))
        .child(names)
        .child(values)
}

pub fn steps(plan: &DeployPlan, empty: Option<&str>, theme: &Theme) -> Option<AnyElement> {
    if plan.steps.is_empty() && plan.notes.is_empty() {
        return empty.map(|e| hint(e.to_owned(), theme).into_any_element());
    }
    let mut out = div().flex().flex_col().gap_3();
    if !plan.steps.is_empty() {
        let mut list = div().flex().flex_col().gap(px(6.)).text_size(px(14.));
        for step in &plan.steps {
            let (mark, color) = match step.kind.as_str() {
                "install" => (
                    "+",
                    if theme.dark {
                        Color::hex(0x34d399)
                    } else {
                        Color::hex(0x059669)
                    },
                ),
                "remove" => ("\u{2212}", red_text(theme)),
                "move" | "reattach" => ("\u{2192}", theme.primary),
                "restore" => ("\u{21ba}", theme.primary),
                "start" => ("\u{25b8}", theme.primary),
                _ => ("~", theme.primary),
            };
            list = list.child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_3()
                    .child(
                        div()
                            .w_3()
                            .flex_none()
                            .font_family(MONO)
                            .text_color(color)
                            .child(mark),
                    )
                    .child(div().min_w_0().flex_1().child(step.text.clone())),
            );
        }
        out = out.child(list);
    }
    for note in &plan.notes {
        out = out.child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .text_size(px(14.))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{}:", note.service)),
                )
                .child(div().text_color(theme.mist).child(note.text.clone())),
        );
    }
    Some(out.into_any_element())
}

pub fn problems(list: &[DeployProblem], theme: &Theme) -> AnyElement {
    let mut out = div()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(14.))
        .text_color(red_text(theme));
    for problem in list {
        out = out.child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(problem.service.clone().map(|app| {
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("{app}:"))
                }))
                .child(problem.message.clone()),
        );
    }
    out.into_any_element()
}

#[derive(Clone)]
pub struct Container {
    pub stats: ContainerStats,
    pub server: String,
    pub server_id: String,
}

pub struct Totals {
    pub measured: bool,
    pub cpu: f64,
    pub memory: u64,
    pub limit: u64,
}

pub fn totals<'a>(list: impl IntoIterator<Item = &'a Container>) -> Totals {
    let mut out = Totals {
        measured: false,
        cpu: 0.,
        memory: 0,
        limit: 1,
    };
    for c in list {
        out.measured |= c.stats.cpu_percent.is_some();
        out.cpu += c.stats.cpu_percent.unwrap_or(0.);
        out.memory += c.stats.memory_bytes.unwrap_or(0);
        out.limit = out.limit.max(c.stats.memory_limit.unwrap_or(0));
    }
    out
}

pub async fn gather(api: &api::Api, items: &[DeployedItem]) -> HashMap<String, Vec<Container>> {
    let targets: Vec<(String, DeployedServer)> = items
        .iter()
        .flat_map(|i| {
            i.servers
                .iter()
                .filter(|s| s.up)
                .map(move |s| (i.name.clone(), s.clone()))
        })
        .collect();
    let results = futures::future::join_all(
        targets
            .iter()
            .map(|(name, server)| api.service_stats(name, &server.id)),
    )
    .await;
    let mut found: HashMap<String, Vec<Container>> = HashMap::new();
    for ((name, server), result) in targets.into_iter().zip(results) {
        let list = found.entry(name).or_default();
        for stats in result.unwrap_or_default() {
            list.push(Container {
                stats,
                server: server.name.clone(),
                server_id: server.id.clone(),
            });
        }
    }
    found
}

pub fn usage_bar(value: Option<f64>, max: f64, theme: &Theme) -> impl IntoElement {
    let share = value.map(|v| (v / max).clamp(0., 1.)).unwrap_or(0.) as f32;
    div()
        .h_1()
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(theme.foreground.alpha(0.1))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(theme.primary)
                .w(relative(share)),
        )
}
