use std::{collections::HashMap, time::Duration};

use api::{
    ApiError, ContainerStats, DeployOrigin, DeployPlan, DeployProblem, DeployRelease, DeploySource, DeployedItem,
    DeployedServer, Deployment,
};
use gpui::{
    AnyElement, App, Context, ElementId, Entity, FontWeight, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Task, WeakEntity, div, prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    color::Color,
    dialog,
    errors::error_text,
    format::when,
    parts::pending,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button},
};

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

/// Like `8m`, `4h` or `2d`.
pub fn since(at: i64) -> String {
    let passed = (web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        - at)
        .max(0);
    match passed {
        0..60 => "now".into(),
        60..3600 => format!("{}m", passed / 60),
        3600..86400 => format!("{}h", passed / 3600),
        _ => format!("{}d", passed / 86400),
    }
}

/// A project with its environments. What's in the cluster's own file is a project without a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Family {
    pub name: String,
    /// What each environment is called, and the project it is. The first is production.
    pub environments: Vec<(String, String)>,
}

impl Family {
    pub fn has(&self, project: &str) -> bool {
        self.environments.iter().any(|(_, name)| name == project)
    }
}

pub fn project_of(item: &DeployedItem) -> &str {
    item.project.as_deref().unwrap_or_default()
}

pub fn members<'a>(view: &'a Deployment, project: &str) -> Vec<&'a DeployedItem> {
    let mut items: Vec<_> = view.items.iter().filter(|i| project_of(i) == project).collect();
    let rank = |i: &DeployedItem| match i.kind.as_str() {
        "database" => 2,
        "background" => 1,
        _ => 0,
    };
    items.sort_by_cached_key(|i| (rank(i), short_name(i)));
    items
}

fn environment_name(name: &str) -> String {
    if let Some(number) = name.strip_prefix("preview-") {
        return format!("#{number}");
    }
    let mut chars = name.chars();
    chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
}

/// Every project, with `shop-staging` under `shop` when they have a service in common.
pub fn families(view: &Deployment) -> Vec<Family> {
    let mut names: Vec<&str> = view.items.iter().map(project_of).chain(view.projects.keys().map(String::as_str)).collect();
    names.sort();
    names.dedup();
    let services = |project: &str| -> Vec<String> { members(view, project).into_iter().map(short_name).collect() };
    let base = |name: &str| {
        let own = services(name);
        names.iter().copied().find(|base| {
            let under = !base.is_empty() && name.strip_prefix(base).is_some_and(|rest| rest.starts_with('-'));
            under && services(base).iter().any(|s| own.contains(s))
        })
    };
    let mut found: Vec<Family> = Vec::new();
    for name in &names {
        if base(name).is_none() {
            found.push(Family { name: name.to_string(), environments: vec![("Production".into(), name.to_string())] });
        }
    }
    for name in &names {
        if let Some(base) = base(name)
            && let Some(family) = found.iter_mut().find(|f| f.name == base)
        {
            family.environments.push((environment_name(&name[base.len() + 1..]), name.to_string()));
        }
    }
    found.sort_by_key(|f| (f.name.is_empty(), f.name.clone()));
    found
}

/// What a project is called. The cluster's own file goes by its repository or file name.
pub fn title(project: &str, view: &Deployment) -> String {
    if !project.is_empty() {
        return project.to_owned();
    }
    match &view.source {
        Some(DeploySource::Git { url, .. }) => {
            let url = url.trim_end_matches('/').trim_end_matches(".git");
            url.rsplit(['/', ':']).next().unwrap_or(url).to_owned()
        }
        Some(DeploySource::Upload { name, .. }) => name.clone(),
        None => "Cluster".into(),
    }
}

pub fn releases<'a>(view: &'a Deployment, project: &str) -> Vec<&'a DeployRelease> {
    view.history.iter().filter(|r| r.project.as_deref().unwrap_or_default() == project).collect()
}

/// Whether a deploy changed `item`.
pub fn touches(release: &DeployRelease, item: &DeployedItem) -> bool {
    let names = [item.name.clone(), item.label(), short_name(item)];
    release.changes.iter().flat_map(|text| text.split_whitespace()).any(|word| {
        let word = word.trim_matches([',', '.', ':']).trim_end_matches("'s");
        names.iter().any(|name| name == word)
    })
}

/// The deploy to go back to when the newest one failed.
pub fn last_good<'a>(releases: &[&'a DeployRelease]) -> Option<&'a DeployRelease> {
    let (newest, earlier) = releases.split_first()?;
    (newest.status == "failed").then_some(())?;
    earlier.iter().copied().find(|r| r.error.is_none() && matches!(r.status.as_str(), "done" | "replaced"))
}

pub fn release_commit(release: &DeployRelease) -> Option<&str> {
    match (&release.commit, &release.origin) {
        (Some(commit), _) => Some(&commit.id),
        // A project's deploy also names the commit of the cluster's file, which isn't what it's about.
        (None, DeployOrigin::Git { commit }) if release.project.is_none() => Some(commit),
        _ => None,
    }
}

pub fn release_mark(release: &DeployRelease) -> String {
    release_commit(release).map(short).unwrap_or_default()
}

/// The person behind a deploy, if it's known to be one.
pub fn release_author(release: &DeployRelease) -> Option<&str> {
    match release.rollback_of {
        Some(_) => Some(&release.by),
        None => release.author.as_deref(),
    }
}

/// What's wrong with a service, and what would fix it.
pub struct Trouble {
    pub level: Level,
    pub text: String,
    /// A secret it's waiting for.
    pub secret: Option<String>,
    /// Whether it's on a server that's offline.
    pub lost: bool,
}

pub fn trouble(item: &DeployedItem, view: &Deployment) -> Option<Trouble> {
    let (level, state) = health(item, view);
    if level == Level::Ok {
        return None;
    }
    let failure = view.activity.as_ref().and_then(|a| a.failures.get(&item.name));
    let secret = view
        .vaults
        .services
        .iter()
        .find(|v| v.service == item.name)
        .and_then(|v| v.needs.iter().find(|n| n.from.is_none()))
        .map(|n| n.name.clone());
    let offline: Vec<&str> = item.servers.iter().filter(|s| !s.up).map(|s| s.name.as_str()).collect();
    let note = view.plan.notes.iter().find(|n| n.service == item.name).map(|n| n.text.clone());
    let text = match (failure, &secret) {
        (Some(failure), _) => failure.clone(),
        (None, Some(secret)) => format!("{secret} isn't set"),
        (None, None) if offline.len() == 1 => format!("{} is offline", offline[0]),
        (None, None) if !offline.is_empty() => format!("{} are offline", offline.join(" and ")),
        (None, None) => note.unwrap_or(state),
    };
    let named = [item.name.clone(), item.label(), short_name(item)];
    let text = named.iter().find_map(|name| text.strip_prefix(name.as_str())?.strip_prefix(' ')).unwrap_or(&text).to_owned();
    Some(Trouble { level, text, secret, lost: !offline.is_empty() && !item.moving_now })
}

/// What's wrong in a project, short enough for one line.
pub fn summary(project: &str, view: &Deployment) -> Option<(Level, String)> {
    let items = members(view, project);
    let level = worst(&items, view);
    let names: Vec<String> =
        items.iter().filter(|i| health(i, view).0 == level).map(|i| short_name(i)).collect();
    match (level, names.as_slice()) {
        (Level::Ok, _) | (_, []) => None,
        (_, [name]) => {
            let item = items.iter().find(|i| health(i, view).0 == level)?;
            Some((level, format!("{name}: {}", trouble(item, view)?.text)))
        }
        (Level::Bad, [a, b]) => Some((level, format!("{a} and {b} failing"))),
        (Level::Bad, _) => Some((level, format!("{} failing", names.len()))),
        (Level::Off, _) => Some((level, format!("{} stopped", names.len()))),
        (_, [a, b]) => Some((level, format!("{a} and {b} not ready"))),
        _ => Some((level, format!("{} not ready", names.len()))),
    }
}

pub fn worst(items: &[&DeployedItem], view: &Deployment) -> Level {
    let levels: Vec<Level> = items.iter().map(|i| health(i, view).0).collect();
    [Level::Bad, Level::Warn, Level::Off].into_iter().find(|level| levels.contains(level)).unwrap_or(Level::Ok)
}

pub fn glyph(item: &DeployedItem) -> &'static str {
    match (item.kind.as_str(), item.database.as_ref().map(|d| d.engine.as_str())) {
        ("service", _) => "grid-2",
        (_, Some("redis")) => "bolt",
        ("database", _) => "database",
        _ => "cube",
    }
}

/// The version people know it by: the image's tag, or the database and its version.
pub fn version(item: &DeployedItem) -> String {
    if let Some(database) = &item.database {
        return format!("{} {}", engine_name(&database.engine), database.version);
    }
    let image = item.from.split('@').next().unwrap_or_default();
    let tag = image.rsplit('/').next().and_then(|name| name.split_once(':')).map(|(_, tag)| tag.to_owned());
    let digest = || item.from.split_once("@sha256:").map(|(_, digest)| short(digest));
    let installed = || item.servers.iter().find_map(|s| s.version.clone());
    tag.filter(|_| !item.from.starts_with("store:")).or_else(digest).or_else(installed).unwrap_or_default()
}

/// A tick for each copy, lit while it's running.
pub fn ticks(item: &DeployedItem, theme: &Theme) -> AnyElement {
    marks(item.copies_running(), item.copies.max(item.copies_running()), theme)
}

/// A mark for each of `most` copies, with the ones that are up lit.
pub fn marks(up: u32, most: u32, theme: &Theme) -> AnyElement {
    if most > 8 {
        return div().text_size(px(14.)).text_color(theme.mist).child(format!("{up}/{most}")).into_any_element();
    }
    div()
        .flex()
        .flex_none()
        .gap(px(3.))
        .children((0..most).map(|n| {
            let lit = if n < up { Color::hex(GREEN) } else { theme.foreground.alpha(0.2) };
            div().w(px(7.)).h(px(14.)).rounded(px(2.)).bg(lit)
        }))
        .into_any_element()
}

/// The item's name without its project, for lists already under the project's name.
pub fn short_name(item: &DeployedItem) -> String {
    let label = item.label();
    let short = item.project.as_ref().and_then(|p| label.strip_prefix(p.as_str())?.strip_prefix('/'));
    short.unwrap_or(&label).to_owned()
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

/// How many things need a look, for the right of a sidebar item.
pub fn badge(count: usize) -> gpui::Div {
    div()
        .ml_auto()
        .flex_none()
        .px(px(6.))
        .rounded_full()
        .bg(Color::hex(AMBER))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(Color::WHITE)
        .child(count.to_string())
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

pub fn ask_restart<T: Busy>(item: &DeployedItem, cx: &mut Context<T>) {
    let (this, name) = (cx.entity().downgrade(), item.name.clone());
    let up: Vec<String> = item.servers.iter().filter(|s| s.up).map(|s| s.id.clone()).collect();
    dialog::confirm(
        format!("Restart {}?", short_name(item)),
        "It can be unreachable for a moment.",
        "Restart",
        move |_, cx| {
            let (name, up) = (name.clone(), up.clone());
            let _ = this.update(cx, |this, cx| {
                this.act(cx, async move |api| {
                    for server in up {
                        api.restart_on(&name, &server).await?;
                    }
                    Ok(Done::Nothing)
                })
            });
        },
        cx,
    );
}

pub fn ask_move<T: Busy>(name: &str, cx: &mut Context<T>) {
    let (this, name) = (cx.entity().downgrade(), name.to_owned());
    dialog::confirm(
        format!("Move {name} now?"),
        "It starts on another server instead of waiting for its own to come back.",
        "Move now",
        move |_, cx| {
            let name = name.clone();
            let _ = this.update(cx, |this, cx| {
                this.act(cx, async move |api| api.move_now(&name).await.map(Done::View))
            });
        },
        cx,
    );
}

/// A button that asks before it does something.
pub fn confirm(
    id: impl Into<SharedString>,
    label: &'static str,
    title: impl Into<SharedString>,
    about: impl Into<SharedString>,
    disabled: bool,
    theme: &Theme,
    go: impl Fn(&mut App) + Clone + 'static,
) -> AnyElement {
    let (title, about): (SharedString, SharedString) = (title.into(), about.into());
    button(id.into(), label, Variant::Outline, Size::Small, theme)
        .disabled(disabled)
        .when(!disabled, |el| {
            el.on_click(move |_, _, cx| {
                let go = go.clone();
                dialog::confirm(title.clone(), about.clone(), label, move |_, cx| go(cx), cx)
            })
        })
        .into_any_element()
}

pub fn card(theme: &Theme) -> gpui::Div {
    div().rounded_2xl().p_4().bg(theme.card)
}

pub fn list(theme: &Theme) -> gpui::Div {
    div().flex().flex_col().rounded_2xl().bg(theme.card)
}

/// Rounds a row that lights up to fit the ends of its [`list`], which doesn't clip its corners.
pub fn fitted<E: Styled + FluentBuilder>(row: E, first: bool, last: bool) -> E {
    row.when(first, |el| el.rounded_t_2xl()).when(last, |el| el.rounded_b_2xl())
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

pub fn loading(id: impl Into<ElementId>, theme: &Theme) -> AnyElement {
    div().text_size(px(14.)).child(pending(id, "Loading…", theme)).into_any_element()
}

/// A page that only asks the server for things while it's the one on screen.
pub trait Shown: Sized + 'static {
    fn show(&mut self, shown: bool, cx: &mut Context<Self>);
}

/// How often a page looks whether it's on screen again.
pub const RESTING: Duration = Duration::from_secs(1);
const KEPT: usize = 12;

/// The pages opened last, with everything they had loaded.
pub struct Kept<T>(Vec<(String, Entity<T>)>);

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Shown> Kept<T> {
    pub fn open(&mut self, name: &str, cx: &mut App, make: impl FnOnce(&mut App) -> Entity<T>) -> Entity<T> {
        let kept = self.0.iter().position(|(n, _)| n == name).map(|at| self.0.remove(at).1);
        let page = kept.unwrap_or_else(|| make(cx));
        self.0.push((name.to_owned(), page.clone()));
        if self.0.len() > KEPT {
            self.0.remove(0);
        }
        page.update(cx, |page, cx| page.show(true, cx));
        page
    }

    pub fn get(&self, name: &str) -> Option<&Entity<T>> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, page)| page)
    }

    pub fn leave(&self, cx: &mut App) {
        for (_, page) in &self.0 {
            page.update(cx, |page, cx| page.show(false, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, TestAppContext};

    use super::*;

    struct Page {
        shown: bool,
    }

    impl Shown for Page {
        fn show(&mut self, shown: bool, _: &mut Context<Self>) {
            self.shown = shown;
        }
    }

    #[gpui::test]
    fn a_page_is_kept_and_rests_while_another_is_open(cx: &mut TestAppContext) {
        let mut kept = Kept::<Page>::default();
        let mut open = |name: &str, cx: &mut TestAppContext| {
            cx.update(|cx| {
                kept.leave(cx);
                kept.open(name, cx, |cx| cx.new(|_| Page { shown: true }))
            })
        };
        let api = open("api", cx);
        let data = open("data", cx);
        assert!(!api.read_with(cx, |p, _| p.shown) && data.read_with(cx, |p, _| p.shown));
        assert_eq!(open("api", cx), api);
        assert!(api.read_with(cx, |p, _| p.shown) && !data.read_with(cx, |p, _| p.shown));
        for i in 0..KEPT {
            open(&i.to_string(), cx);
        }
        assert_ne!(open("api", cx), api);
    }

    fn item(name: &str, project: Option<&str>, kind: &str, servers: &[&str]) -> DeployedItem {
        let servers: Vec<_> = servers.iter().map(|s| serde_json::json!({ "id": s, "name": s, "up": true })).collect();
        let short = project.and_then(|p| name.strip_prefix(p)?.strip_prefix('-'));
        serde_json::from_value(serde_json::json!({
            "name": name, "project": project, "short": short, "kind": kind, "servers": servers,
        }))
        .unwrap()
    }

    fn view(items: Vec<DeployedItem>) -> Deployment {
        let mut view: Deployment = serde_json::from_value(serde_json::json!({ "source": null, "file": null, "key": null })).unwrap();
        view.items = items;
        view
    }

    #[test]
    fn environments_are_listed_under_their_project() {
        let view = view(vec![
            item("shop-data", Some("shop"), "database", &["north"]),
            item("shop-api", Some("shop"), "service", &["north", "south"]),
            item("shop-staging-api", Some("shop-staging"), "service", &["north"]),
            item("shop-preview-42-api", Some("shop-preview-42"), "service", &["north"]),
            item("shop-tools-wiki", Some("shop-tools"), "service", &["north"]),
            item("blog", None, "service", &["south"]),
        ]);
        let found = families(&view);
        assert_eq!(found.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["shop", "shop-tools", ""]);
        let names: Vec<&str> = found[0].environments.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["Production", "#42", "Staging"]);
        let inside: Vec<String> = members(&view, "shop").into_iter().map(short_name).collect();
        assert_eq!(inside, ["api", "data"], "databases come last");
    }

    fn release(status: &str, changes: &[&str]) -> DeployRelease {
        serde_json::from_value(serde_json::json!({
            "id": 1, "at": 0, "by": "sam", "origin": { "kind": "git", "commit": "4e81d70aa" }, "title": "A change",
            "author": null, "changes": changes, "status": status, "finished_at": 1, "error": null, "rollback_of": null,
        }))
        .unwrap()
    }

    #[test]
    fn a_projects_deploy_names_its_own_commit_and_author() {
        let mut shop = release("done", &[]);
        assert_eq!(release_mark(&shop), "4e81d70");
        shop.project = Some("shop".into());
        assert_eq!((release_mark(&shop).as_str(), release_author(&shop)), ("", None));
        shop.commit = Some(api::DeployCommit { id: "9f2c1ab04d7e".into(), repository: "acme/shop".into() });
        shop.author = Some("Ada".into());
        assert_eq!((release_mark(&shop).as_str(), release_author(&shop)), ("9f2c1ab", Some("Ada")));
        shop.rollback_of = Some(1);
        assert_eq!(release_author(&shop), Some("sam"), "whoever rolled back");
    }

    #[test]
    fn goes_back_only_after_a_failure() {
        let (good, bad) = (release("replaced", &[]), release("failed", &[]));
        assert!(last_good(&[&bad, &good]).is_some());
        assert!(last_good(&[&good, &bad]).is_none() && last_good(&[&bad]).is_none());
    }

    #[test]
    fn knows_what_a_deploy_changed() {
        let api = item("shop-api", Some("shop"), "service", &[]);
        assert!(touches(&release("done", &["Update shop-api"]), &api));
        assert!(touches(&release("done", &["Move shop-api's disk to north and start it there"]), &api));
        assert!(touches(&release("done", &["Run one copy of shop-api on north"]), &api));
        assert!(!touches(&release("done", &["Update shop-api-docs"]), &api));
    }

    #[test]
    fn shows_the_version_people_know() {
        let of = |from: &str| {
            let mut item = item("api", None, "service", &[]);
            item.from = from.into();
            version(&item)
        };
        assert_eq!(of("ghcr.io/acme/api:1.4"), "1.4");
        assert_eq!(of("ghcr.io/acme/api:1.4@sha256:0123456789ab"), "1.4");
        assert_eq!(of("localhost:5000/api@sha256:0123456789ab"), "0123456");
        assert_eq!(of("store:immich"), "");
    }
}
