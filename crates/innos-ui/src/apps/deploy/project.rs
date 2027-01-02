use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

use api::{DeployOrigin, DeployRelease, DeploySource, DeployedItem, DeployedJob, Deployment, ServiceLoad};
use gpui::{
    AnyElement, Context, Entity, EntityId, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px,
};

use super::{
    Go, Route,
    map::{self, Facts, per_second},
    secrets::{self, Target},
    shared::{
        AMBER, Busy, Container, Done, GREEN, Level, Live, RESTING, Shown, ago, amber_text, dot, families, gather,
        glyph, health, heading, hint, last_good, level_dot, level_text, list, members, red_text, release_mark,
        releases, short_name, since, tag, ticks, title, took, touches, totals, trouble, version, worst,
    },
};
use crate::{
    DISPLAY, MONO,
    apps::sidebar,
    color::Color,
    format::bytes,
    jobs::spinner,
    launch::{admin, deployed_url, may, may_in},
    parts::{problem, segment, segments, tabular},
    prefs::{self, Prefs},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, Variant, button, icon},
};

const DEPLOYS: usize = 6;
/// The sheet's padding, the gap beside the sidebar and the map's own padding.
const AROUND: f32 = 110.;

/// What one environment of a project runs, and everything to do with it.
pub struct ProjectPage {
    pub name: String,
    live: Entity<Live>,
    go: Go,
    owner: EntityId,
    stats: HashMap<String, Vec<Container>>,
    loads: HashMap<String, ServiceLoad>,
    jobs: Vec<DeployedJob>,
    open: Option<i64>,
    all: bool,
    shown: bool,
    pending: bool,
    problem: Option<SharedString>,
    _poll: Task<()>,
}

impl Busy for ProjectPage {
    fn busy(&mut self) -> (&mut bool, &mut Option<SharedString>) {
        (&mut self.pending, &mut self.problem)
    }

    fn live(&self) -> Entity<Live> {
        self.live.clone()
    }
}

impl Shown for ProjectPage {
    fn show(&mut self, shown: bool, _: &mut Context<Self>) {
        if !shown {
            self.problem = None;
        }
        self.shown = shown;
    }
}

/// How many requests each service with a domain gets through all the entries together.
async fn measure(api: &api::Api, view: &Deployment, items: &[DeployedItem]) -> HashMap<String, ServiceLoad> {
    let entries = view.traffic.entries.iter().filter(|e| e.up && e.entry);
    let served = items.iter().filter(|i| view.traffic.domains.iter().any(|d| d.service == i.name));
    let asked: Vec<(&str, &str)> =
        served.flat_map(|i| entries.clone().map(|e| (i.name.as_str(), e.id.as_str()))).collect();
    let found = futures::future::join_all(asked.iter().map(|(name, server)| api.service_load(name, server))).await;
    let mut loads: HashMap<String, ServiceLoad> = HashMap::new();
    for ((name, _), load) in asked.into_iter().zip(found) {
        let Ok(load) = load else { continue };
        let sum = loads.entry(name.to_owned()).or_insert(ServiceLoad { requests: 0., failed: 0. });
        sum.requests += load.requests;
        sum.failed += load.failed;
    }
    loads
}

fn failing(load: &ServiceLoad) -> f64 {
    if load.requests > 0. { load.failed / load.requests * 100. } else { 0. }
}

fn jobs_of(project: &str, view: &Deployment, jobs: &[DeployedJob]) -> Vec<DeployedJob> {
    let mine = |name: &String| match project {
        "" => !view.projects.values().any(|p| p.names.contains(name)),
        project => view.projects.get(project).is_some_and(|p| p.names.contains(name)),
    };
    jobs.iter().filter(|j| j.deployed && mine(&j.name)).cloned().collect()
}

impl ProjectPage {
    pub fn new(name: String, live: Entity<Live>, go: Go, owner: EntityId, cx: &mut Context<Self>) -> Self {
        crate::data::watch::<crate::data::Apps, _>(cx);
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok((shown, api, view, counts)) = this.update(cx, |this, cx| {
                    (this.shown, cx.global::<Session>().api.clone(), this.live.read(cx).view.clone(), admin(cx))
                }) else {
                    break;
                };
                let Some(view) = view.filter(|_| shown) else {
                    crate::poll::wait(RESTING, cx).await;
                    continue;
                };
                let Ok(items) = this.read_with(cx, |this, _| {
                    map::around(&view, &this.name).into_iter().cloned().collect::<Vec<_>>()
                }) else {
                    break;
                };
                let loads = async { if counts { measure(&api, &view, &items).await } else { HashMap::new() } };
                let (stats, loads, jobs) = futures::join!(gather(&api, &items), loads, api.deployed_jobs());
                let done = this.update(cx, |this, cx| {
                    this.stats = stats;
                    this.loads = loads;
                    if let Ok(found) = jobs {
                        this.jobs = found.jobs;
                    }
                    cx.notify();
                });
                if done.is_err() {
                    break;
                }
                crate::poll::wait(Duration::from_secs(5), cx).await;
            }
        });
        Self {
            name,
            live,
            go,
            owner,
            stats: HashMap::new(),
            loads: HashMap::new(),
            jobs: Vec::new(),
            open: None,
            all: false,
            shown: true,
            pending: false,
            problem: None,
            _poll: poll,
        }
    }

    /// Opens one of its deploys.
    pub fn reveal(&mut self, id: i64, cx: &mut Context<Self>) {
        self.open = Some(id);
        self.all = true;
        cx.notify();
    }

    fn project(&self) -> Option<&str> {
        Some(self.name.as_str()).filter(|name| !name.is_empty())
    }

    fn roll_back(&mut self, id: i64, cx: &mut Context<Self>) {
        self.act(cx, async move |api| api.rollback_deploy(id).await.map(Done::View));
    }

    fn header(&self, view: &Deployment, items: &[&DeployedItem], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let family = families(view).into_iter().find(|f| f.has(&self.name));
        let name = family.as_ref().map_or(self.name.as_str(), |f| f.name.as_str());
        let environments = family.as_ref().map(|f| f.environments.as_slice()).unwrap_or_default();
        let switch = (environments.len() > 1).then(|| {
            segments(theme).children(environments.iter().map(|(label, project)| {
                let level = worst(&members(view, project), view);
                let (go, target) = (self.go.clone(), project.clone());
                segment(SharedString::from(format!("environment-{project}")), *project == self.name, true, theme)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(level != Level::Ok, |el| el.child(dot(level_dot(level, theme))))
                    .child(label.clone())
                    .on_click(move |_, _, cx| go(Route::Project(target.clone()), cx))
            }))
        });
        let domain = view
            .traffic
            .domains
            .iter()
            .find(|d| items.iter().any(|i| i.name == d.service))
            .map(|d| format!("https://{}", d.domain));
        let url = domain.or_else(|| items.iter().find_map(|i| deployed_url(&i.name, cx)));
        let restarts: Vec<(String, String)> = items
            .iter()
            .flat_map(|i| i.servers.iter().filter(|s| s.up).map(|s| (i.name.clone(), s.id.clone())))
            .collect();
        let operates = may_in("operate", self.project(), cx) && !restarts.is_empty();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .when(!sidebar::stacked(self.owner, cx), |el| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(DISPLAY)
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_size(px(30.))
                        .line_height(px(38.))
                        .child(title(name, view)),
                )
            })
            .children(switch)
            .child(div().flex_1())
            .children(operates.then(|| {
                button("restart-all", "", Variant::Ghost, Size::Small, theme)
                    .text_color(theme.mist)
                    .disabled(self.pending)
                    .child(icon("rotate-right").size(px(12.)).text_color(theme.mist))
                    .child("Restart all")
                    .when(!self.pending, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            let restarts = restarts.clone();
                            this.act(cx, async move |api| {
                                for (name, server) in restarts {
                                    api.restart_on(&name, &server).await?;
                                }
                                Ok(Done::Nothing)
                            });
                        }))
                    })
            }))
            .children(url.map(|url| {
                button("open-page", "", Variant::Outline, Size::Small, theme)
                    .child(icon("arrow-up-right-from-square").size(px(12.)).text_color(theme.foreground))
                    .child("Open")
                    .on_click(move |_, _, cx| cx.open_url(&url))
            }))
            .into_any_element()
    }

    /// What's wrong, each with what fixes it.
    fn troubles(
        &self,
        view: &Deployment,
        items: &[&DeployedItem],
        history: &[&DeployRelease],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let back = last_good(history).filter(|r| may("deploy", cx) && self.returns(r, view));
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut level = Level::Warn;
        let mut offered = false;
        let line = |mark: Level, text: AnyElement, fixes: Vec<AnyElement>| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(icon("triangle-exclamation").size(px(14.)).flex_none().text_color(level_dot(mark, theme)))
                .child(div().flex_1().min_w(px(180.)).child(text))
                .when(!fixes.is_empty(), |el| el.child(div().flex().flex_wrap().gap_2().children(fixes)))
                .into_any_element()
        };
        let roll_back = |release: &DeployRelease, cx: &mut Context<Self>| {
            let (id, mark) = (release.id, release_mark(release));
            button("roll-back", "", Variant::Primary, Size::Small, theme)
                .disabled(self.pending)
                .child(icon("arrow-rotate-left").size(px(12.)).text_color(Color::WHITE))
                .child(if mark.is_empty() { "Roll back" } else { "Roll back to" })
                .when(!mark.is_empty(), |el| el.child(div().font_family(MONO).child(mark)))
                .when(!self.pending, |el| el.on_click(cx.listener(move |this, _, _, cx| this.roll_back(id, cx))))
                .into_any_element()
        };
        for item in items {
            let Some(trouble) = trouble(item, view) else { continue };
            if trouble.level == Level::Bad {
                level = Level::Bad;
            }
            let mut fixes = Vec::new();
            if let Some(secret) = trouble.secret.clone().filter(|name| !name.contains('/'))
                && may_in("secrets", self.project(), cx)
            {
                let (live, target) = (self.live.clone(), self.vault(&item.name));
                let used_by = self.users(view, items, &secret);
                fixes.push(
                    button(SharedString::from(format!("set-for-{}", item.name)), "", Variant::Primary, Size::Small, theme)
                        .child(icon("key").size(px(12.)).text_color(Color::WHITE))
                        .child(format!("Set {secret}"))
                        .on_click(move |_, _, cx| {
                            secrets::ask(target.clone(), Some(secret.clone()), used_by.clone(), &live, cx)
                        })
                        .into_any_element(),
                );
            }
            if trouble.lost && may_in("operate", self.project(), cx) {
                let name = item.name.clone();
                fixes.push(
                    button(SharedString::from(format!("move-{name}")), "Move now", Variant::Outline, Size::Small, theme)
                        .disabled(self.pending)
                        .when(!self.pending, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                let name = name.clone();
                                this.act(cx, async move |api| api.move_now(&name).await.map(Done::View));
                            }))
                        })
                        .into_any_element(),
                );
            }
            let (go, target) = (self.go.clone(), item.name.clone());
            fixes.push(
                button(SharedString::from(format!("look-{}", item.name)), "", Variant::Outline, Size::Small, theme)
                    .child(icon("terminal").size(px(12.)).text_color(theme.foreground))
                    .child("Logs")
                    .on_click(move |_, _, cx| go(Route::Item(target.clone()), cx))
                    .into_any_element(),
            );
            if let Some(back) = back.filter(|_| trouble.level == Level::Bad && trouble.secret.is_none() && !offered) {
                offered = true;
                fixes.push(roll_back(back, cx));
            }
            let text = div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .child(div().font_weight(FontWeight::MEDIUM).child(short_name(item)))
                .child(div().min_w_0().text_color(level_text(trouble.level, theme)).child(trouble.text));
            rows.push(line(trouble.level, text.into_any_element(), fixes));
        }
        for item in items {
            let share = self.loads.get(&item.name).map_or(0., failing);
            if share >= 1. {
                let text = div()
                    .flex()
                    .flex_wrap()
                    .gap_x_2()
                    .child(div().font_weight(FontWeight::MEDIUM).child(short_name(item)))
                    .child(div().text_color(red_text(theme)).child(format!("{share:.1}% of requests fail")));
                level = Level::Bad;
                rows.push(line(Level::Bad, text.into_any_element(), Vec::new()));
            }
        }
        if let Some(newest) = history.first().filter(|r| r.status == "failed" && !offered) {
            let fixes = back.map(|back| roll_back(back, cx)).into_iter().collect();
            let why = newest.error.clone().unwrap_or_else(|| "Couldn't finish deploying".into());
            let text = div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .child(div().font_weight(FontWeight::MEDIUM).child(newest.title.clone()))
                .child(div().min_w_0().text_color(red_text(theme)).child(why));
            level = Level::Bad;
            rows.push(line(Level::Bad, text.into_any_element(), fixes));
        }
        (!rows.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_2xl()
                .border_1()
                .border_color(level_dot(level, theme).alpha(0.45))
                .text_size(px(14.))
                .children(rows)
                .into_any_element()
        })
    }

    /// Whether the server would go back to it. The cluster's own file only goes back within the same source.
    fn returns(&self, release: &DeployRelease, view: &Deployment) -> bool {
        let git = matches!(view.source, Some(DeploySource::Git { .. }));
        !self.name.is_empty() || matches!(release.origin, DeployOrigin::Git { .. }) == git
    }

    fn vault(&self, service: &str) -> Target {
        match self.project() {
            Some(project) => Target::Project(project.to_owned()),
            None => Target::Service(service.to_owned()),
        }
    }

    fn users(&self, view: &Deployment, items: &[&DeployedItem], secret: &str) -> Vec<String> {
        match self.project() {
            Some(project) => secrets::waiting_in(view, project, secret),
            None => view
                .vaults
                .services
                .iter()
                .filter(|v| items.iter().any(|i| i.name == v.service) && v.needs.iter().any(|n| n.name == secret))
                .map(|v| v.service.clone())
                .collect(),
        }
    }

    fn facts(&self, item: &DeployedItem, view: &Deployment) -> Facts {
        let load = self.loads.get(&item.name);
        let sum = totals(self.stats.get(&item.name).into_iter().flatten());
        let share = load.map_or(0., failing);
        let (level, note) = match trouble(item, view) {
            Some(trouble) => (trouble.level, trouble.text),
            None if share >= 1. => (Level::Bad, format!("{share:.1}% of requests fail")),
            None if sum.measured => (Level::Ok, format!("{:.0}% CPU, {}", sum.cpu, bytes(sum.memory as f64))),
            None => (Level::Ok, String::new()),
        };
        Facts {
            level,
            domain: view.traffic.domains.iter().find(|d| d.service == item.name).map(|d| d.domain.clone()),
            requests: load.map(|l| l.requests),
            note,
        }
    }

    fn services(
        &self,
        view: &Deployment,
        items: &[&DeployedItem],
        opened: Option<&DeployRelease>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chosen = cx.try_global::<Prefs>().is_some_and(|p| p.deploy.list);
        let room = sidebar::window_width(self.owner, cx) - sidebar::width(self.owner, "deploy", cx) - AROUND;
        let all = map::around(view, &self.name);
        let has_domain = |i: &DeployedItem| view.traffic.domains.iter().any(|d| d.service == i.name);
        let plan = (!sidebar::stacked(self.owner, cx))
            .then(|| map::plan(&all, map::most_columns(room), has_domain))
            .flatten();
        let switch = plan.is_some().then(|| {
            let option = |id: &'static str, list: bool| {
                segment(id, list == chosen, true, theme)
                    .on_click(move |_, window, cx| {
                        prefs::set_deploy(|deploy| deploy.list = list, cx);
                        window.refresh();
                    })
                    .child(id)
            };
            segments(theme).child(option("Map", false)).child(option("List", true)).into_any_element()
        });
        let faded = |item: &DeployedItem| opened.is_some_and(|release| !touches(release, item));
        let body = match plan.filter(|_| !chosen) {
            Some(plan) => map::draw(&plan, view, &self.name, |i| self.facts(i, view), faded, &self.go, theme),
            None => self.table(view, items, faded, theme, cx),
        };
        div().flex().flex_col().gap_3().child(heading("Services", switch)).child(body).into_any_element()
    }

    fn table(
        &self,
        view: &Deployment,
        items: &[&DeployedItem],
        faded: impl Fn(&DeployedItem) -> bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if items.is_empty() {
            return hint("Nothing running", theme).into_any_element();
        }
        let wide = sidebar::window_width(self.owner, cx) > 980.;
        let narrow = sidebar::stacked(self.owner, cx);
        let counted = !self.loads.is_empty() && !narrow;
        let cell = |w: f32| div().w(px(w)).flex_none();
        let mut table = list(theme).overflow_hidden().text_size(px(14.)).child(
            div()
                .flex()
                .gap_4()
                .px_4()
                .py(px(10.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .child(div().flex_1().min_w_0().child("Service"))
                .when(!narrow, |el| el.child(cell(110.).child("Version")))
                .child(cell(76.).child("Copies"))
                .when(counted, |el| {
                    el.child(cell(64.).text_right().child("Requests")).child(cell(52.).text_right().child("Failed"))
                })
                .when(wide, |el| el.child(cell(52.).text_right().child("CPU")))
                .when(!narrow, |el| el.child(cell(72.).text_right().child("Memory"))),
        );
        let hover = theme.hover;
        for item in items {
            let level = health(item, view).0;
            let sum = totals(self.stats.get(&item.name).into_iter().flatten());
            let load = self.loads.get(&item.name);
            let share = load.map(failing);
            let (go, target) = (self.go.clone(), item.name.clone());
            table = table.child(
                div()
                    .id(SharedString::from(format!("row-{}", item.name)))
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_4()
                    .py(px(10.))
                    .border_t_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .font_features(tabular())
                    .when(faded(item), |el| el.opacity(0.35))
                    .on_click(move |_, _, cx| go(Route::Item(target.clone()), cx))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(icon(glyph(item)).size(px(14.)).flex_none().text_color(theme.mist))
                            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(short_name(item)))
                            .when(level != Level::Ok, |el| el.child(dot(level_dot(level, theme)))),
                    )
                    .when(!narrow, |el| {
                        let mono = item.database.is_none();
                        let version = div().truncate().when(mono, |el| el.font_family(MONO).text_size(px(13.)));
                        el.child(cell(110.).text_color(theme.mist).child(version.child(version_or_dash(item))))
                    })
                    .child(cell(76.).child(ticks(item, theme)))
                    .when(counted, |el| {
                        el.child(cell(64.).text_right().children(load.map(|l| per_second(l.requests)))).child(
                            cell(52.)
                                .text_right()
                                .text_color(if share.is_some_and(|s| s >= 1.) { red_text(theme) } else { theme.mist })
                                .children(share.map(|s| format!("{s:.1}%"))),
                        )
                    })
                    .when(wide, |el| {
                        let cpu = sum.measured.then(|| format!("{:.0}%", sum.cpu));
                        el.child(cell(52.).text_right().text_color(theme.mist).children(cpu))
                    })
                    .when(!narrow, |el| {
                        let memory = sum.measured.then(|| bytes(sum.memory as f64));
                        el.child(cell(72.).text_right().text_color(theme.mist).children(memory))
                    }),
            );
        }
        table.into_any_element()
    }

    fn deploys(&self, view: &Deployment, history: &[&DeployRelease], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let section = div().flex().flex_col().gap_3().child(heading("Deploys", None));
        if history.is_empty() {
            return section.child(hint("None yet", theme)).into_any_element();
        }
        let live = history.iter().find(|r| r.status == "done").map(|r| r.id);
        let shown = if self.all { history.len() } else { DEPLOYS };
        let mut rows = list(theme).overflow_hidden().text_size(px(14.));
        for (index, release) in history.iter().take(shown).enumerate() {
            let id = release.id;
            let open = self.open == Some(id);
            let hover = theme.hover;
            let head = div()
                .id(SharedString::from(format!("deploy-{id}")))
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py(px(11.))
                .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open = (this.open != Some(id)).then_some(id);
                    cx.notify();
                }))
                .children(release_line(release, live == Some(id), theme));
            rows = rows.child(head);
            if open {
                rows = rows.child(self.opened(release, view, live == Some(id), theme, cx));
            }
        }
        let more = (history.len() > shown).then(|| {
            button("all-deploys", format!("Show all {}", history.len()), Variant::Ghost, Size::Small, theme)
                .text_color(theme.mist)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.all = true;
                    cx.notify();
                }))
        });
        section.child(rows).children(more.map(|more| div().flex().child(more))).into_any_element()
    }

    fn opened(
        &self,
        release: &DeployRelease,
        view: &Deployment,
        live: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let by = release.author.clone().unwrap_or_else(|| release.by.clone());
        let mut about = format!("{by}, {}", ago(Some(release.at)));
        if let Some(finished) = release.finished_at {
            about.push_str(&format!(", took {}", took(finished - release.at)));
        }
        if release.rollback_of.is_some() {
            about.push_str(", a rollback");
        }
        let id = release.id;
        let goes_back = !live && release.status != "deploying" && self.returns(release, view) && may("deploy", cx);
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .pl(px(42.))
            .pr_4()
            .pt_2()
            .pb_3()
            .children(release.error.clone().map(|error| div().text_color(red_text(theme)).child(error)))
            .children((!release.changes.is_empty()).then(|| {
                div().flex().flex_col().gap_1().children(release.changes.iter().cloned().map(|c| div().child(c)))
            }))
            .child(hint(about, theme))
            .when(goes_back, |el| {
                el.child(
                    button(SharedString::from(format!("rollback-{id}")), "", Variant::Outline, Size::Small, theme)
                        .mt_1()
                        .disabled(self.pending)
                        .child(icon("arrow-rotate-left").size(px(12.)).text_color(theme.foreground))
                        .child("Roll back to this")
                        .when(!self.pending, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| this.roll_back(id, cx)))
                        }),
                )
            })
            .into_any_element()
    }

    fn domains(&self, view: &Deployment, items: &[&DeployedItem], theme: &Theme) -> Option<AnyElement> {
        let hover = theme.hover;
        let found: Vec<_> = view
            .traffic
            .domains
            .iter()
            .filter_map(|d| Some((d, items.iter().find(|i| i.name == d.service)?)))
            .collect();
        if found.is_empty() {
            return None;
        }
        let mut rows = list(theme).overflow_hidden().text_size(px(14.));
        for (index, (domain, item)) in found.into_iter().enumerate() {
            let issuing = view.activity.as_ref().and_then(|a| a.issuing.get(domain.host()));
            let failed = issuing.filter(|i| i.state == "failed");
            let trouble = domain
                .problem
                .clone()
                .or_else(|| failed.map(|i| i.error.clone().unwrap_or_else(|| "Couldn't get a certificate".into())));
            let left = domain.certificate.as_ref().map(|c| {
                let days = (c.expires_at - now()).max(0) / 86400;
                (format!("{days}d"), days < if c.own { 14 } else { 7 })
            });
            let mark = match (&trouble, left) {
                (Some(_), _) => icon("triangle-exclamation").size(px(13.)).text_color(red_text(theme)).into_any_element(),
                (None, Some((text, soon))) => {
                    let ink = if soon { amber_text(theme) } else { theme.mist };
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .text_color(ink)
                        .child(icon("lock").size(px(12.)).text_color(ink))
                        .child(text)
                        .into_any_element()
                }
                (None, None) => icon("lock").size(px(12.)).text_color(theme.mist).into_any_element(),
            };
            let url = format!("https://{}", domain.domain);
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("domain-{}", domain.domain)))
                    .px_4()
                    .py(px(11.))
                    .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(domain.domain.clone()))
                            .child(div().flex_none().text_color(theme.mist).child(short_name(item)))
                            .child(div().flex_1())
                            .child(mark),
                    )
                    .children(trouble.map(|text| div().text_color(red_text(theme)).child(text))),
            );
        }
        Some(div().flex().flex_col().gap_3().child(heading("Domains", None)).child(rows).into_any_element())
    }

    fn secrets(&self, view: &Deployment, items: &[&DeployedItem], theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut found: BTreeMap<String, (Vec<String>, Option<String>, bool)> = BTreeMap::new();
        for vault in &view.vaults.services {
            let Some(item) = items.iter().find(|i| i.name == vault.service) else { continue };
            for need in &vault.needs {
                let entry = found.entry(need.name.clone()).or_default();
                entry.0.push(short_name(item));
                entry.1 = entry.1.take().or(need.from.clone());
                entry.2 |= need.from.is_none();
            }
        }
        if let Some(vault) = view.vaults.projects.iter().find(|p| Some(p.project.as_str()) == self.project()) {
            for secret in &vault.own {
                found.entry(secret.name.clone()).or_default().1.get_or_insert_with(|| "project".into());
            }
        }
        if found.is_empty() {
            return None;
        }
        let sets = may_in("secrets", self.project(), cx);
        let add = self.project().filter(|_| sets).map(|project| {
            let (live, target) = (self.live.clone(), Target::Project(project.to_owned()));
            sidebar::heading_button("add-secret", "plus", theme)
                .on_click(move |_, _, cx| secrets::ask(target.clone(), None, Vec::new(), &live, cx))
                .into_any_element()
        });
        let mut rows = list(theme).overflow_hidden().text_size(px(14.));
        for (index, (name, (used, from, missing))) in found.into_iter().enumerate() {
            let changes = sets && !name.contains('/') && (missing || from.as_deref() == Some("project"));
            let first = items.iter().find(|i| used.first() == Some(&short_name(i))).map_or("", |i| i.name.as_str());
            let (live, target, secret) = (self.live.clone(), self.vault(first), name.clone());
            let used_by = self.users(view, items, &name);
            let unused = used.is_empty();
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .min_h(px(44.))
                    .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                    .child(icon("key").size(px(12.)).flex_none().text_color(if missing { Color::hex(AMBER) } else { theme.mist }))
                    .child(div().min_w_0().truncate().font_family(MONO).text_size(px(13.)).child(name.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.mist)
                            .child(if unused { "not used".to_owned() } else { used.join(", ") }),
                    )
                    .children(changes.then(|| {
                        button(
                            SharedString::from(format!("secret-{name}")),
                            if missing { "Set" } else { "Replace" },
                            if missing { Variant::Primary } else { Variant::Ghost },
                            Size::Small,
                            theme,
                        )
                        .when(!missing, |el| el.text_color(theme.mist))
                        .on_click(move |_, _, cx| {
                            secrets::ask(target.clone(), Some(secret.clone()), used_by.clone(), &live, cx)
                        })
                    })),
            );
        }
        Some(div().flex().flex_col().gap_3().child(heading("Secrets", add)).child(rows).into_any_element())
    }

    fn jobs(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let jobs = jobs_of(&self.name, view, &self.jobs);
        if jobs.is_empty() {
            return None;
        }
        let runs = may_in("operate", self.project(), cx);
        let mut rows = list(theme).overflow_hidden().text_size(px(14.));
        for (index, job) in jobs.into_iter().enumerate() {
            let prefix = format!("{}-", self.name);
            let name = job.name.strip_prefix(&prefix).unwrap_or(&job.name).to_owned();
            let when = match (&job.schedule, &job.before) {
                (Some(schedule), _) => schedule.clone(),
                (None, Some(before)) if !before.is_empty() => "Before deploys".into(),
                _ => String::new(),
            };
            let last = job.runs.first();
            let state = last.map(|run| (run.status.as_str(), since(run.finished_at.unwrap_or(run.fired_at))));
            let going = matches!(state, Some(("pending" | "running" | "waiting", _)));
            let why = last.filter(|r| matches!(r.status.as_str(), "failed" | "timed_out" | "lost"));
            let mark = state.map(|(status, at)| {
                let (glyph, ink) = match status {
                    "succeeded" => ("check", Color::hex(GREEN)),
                    "failed" | "timed_out" | "lost" => ("xmark", red_text(theme)),
                    _ => ("clock", theme.mist),
                };
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .text_color(theme.mist)
                    .child(if going {
                        spinner(SharedString::from(format!("job-{name}")), 13., theme.mist).into_any_element()
                    } else {
                        icon(glyph).size(px(12.)).text_color(ink).into_any_element()
                    })
                    .child(at)
            });
            let target = job.name.clone();
            let error = why.and_then(|r| r.error.clone());
            rows = rows.child(
                div()
                    .px_4()
                    .py(px(7.))
                    .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_h(px(30.))
                            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(name.clone()))
                            .child(div().flex_1().min_w_0().truncate().text_color(theme.mist).child(when))
                            .children(mark)
                            .children(runs.then(|| {
                                button(SharedString::from(format!("run-{name}")), "Run", Variant::Ghost, Size::Small, theme)
                                    .text_color(theme.mist)
                                    .disabled(self.pending || going)
                                    .when(!self.pending && !going, |el| {
                                        el.on_click(cx.listener(move |this, _, _, cx| {
                                            let job = target.clone();
                                            this.act(cx, async move |api| {
                                                api.run_job(&job).await?;
                                                Ok(Done::Refresh)
                                            });
                                        }))
                                    })
                            })),
                    )
                    .children(error.map(|error| div().text_color(red_text(theme)).child(error))),
            );
        }
        Some(div().flex().flex_col().gap_3().child(heading("Jobs", None)).child(rows).into_any_element())
    }
}

fn version_or_dash(item: &DeployedItem) -> String {
    Some(version(item)).filter(|v| !v.is_empty()).unwrap_or_else(|| "\u{2014}".into())
}

fn now() -> i64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// One deploy on one line, for lists of them.
pub fn release_line(release: &DeployRelease, live: bool, theme: &Theme) -> Vec<AnyElement> {
    let green = if theme.dark { Color::hex(0x34d399) } else { Color::hex(0x047857) };
    let failed = release.status == "failed";
    let mark = match release.status.as_str() {
        "deploying" => {
            spinner(SharedString::from(format!("release-{}", release.id)), 13., theme.primary).into_any_element()
        }
        "failed" => icon("xmark").size(px(13.)).text_color(red_text(theme)).into_any_element(),
        _ => icon("check").size(px(13.)).text_color(if live { green } else { theme.mist }).into_any_element(),
    };
    let state = match release.status.as_str() {
        "failed" => Some(tag("Failed", Color::hex(super::shared::RED).alpha(0.14), red_text(theme)).into_any_element()),
        "deploying" => Some(tag("Deploying", theme.primary.alpha(0.14), theme.foreground).into_any_element()),
        _ => live.then(|| tag("Live", Color::hex(GREEN).alpha(0.15), green).into_any_element()),
    };
    let old = !live && !failed && release.status != "deploying";
    let mut line = vec![
        div().flex_none().w(px(14.)).child(mark).into_any_element(),
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .font_weight(FontWeight::MEDIUM)
            .when(old, |el| el.text_color(theme.mist))
            .child(release.title.clone())
            .into_any_element(),
    ];
    line.extend(state);
    let commit = release_mark(release);
    if !commit.is_empty() {
        line.push(
            div().flex_none().font_family(MONO).text_size(px(13.)).text_color(theme.mist).child(commit).into_any_element(),
        );
    }
    line.push(
        div()
            .flex_none()
            .w(px(34.))
            .text_right()
            .font_features(tabular())
            .text_color(theme.mist)
            .child(since(release.at))
            .into_any_element(),
    );
    line
}

impl Render for ProjectPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(view) = self.live.read(cx).view.clone() else {
            return div().into_any_element();
        };
        let items = members(&view, &self.name);
        let history = releases(&view, &self.name);
        let opened = self.open.and_then(|id| history.iter().copied().find(|r| r.id == id));
        let side: Vec<AnyElement> = [
            self.domains(&view, &items, &theme),
            self.secrets(&view, &items, &theme, cx),
            self.jobs(&view, &theme, cx),
        ]
        .into_iter()
        .flatten()
        .collect();
        let room = sidebar::window_width(self.owner, cx) - sidebar::width(self.owner, "deploy", cx);
        let beside = room > 720. && !sidebar::stacked(self.owner, cx);
        let deploys = self.deploys(&view, &history, &theme, cx);
        let lower = if side.is_empty() {
            deploys
        } else {
            let column = |grow: f32| {
                div().flex().flex_col().gap_8().min_w_0().when(beside, |el| el.flex_grow(grow).flex_shrink(1.).flex_basis(px(0.)))
            };
            div()
                .flex()
                .gap_8()
                .when(!beside, |el| el.flex_col())
                .child(column(3.).child(deploys))
                .child(column(2.).children(side))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(self.header(&view, &items, &theme, cx))
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(self.troubles(&view, &items, &history, &theme, cx))
            .child(self.services(&view, &items, opened, &theme, cx))
            .child(lower)
            .into_any_element()
    }
}
