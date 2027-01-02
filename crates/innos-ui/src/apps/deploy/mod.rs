mod database;
mod item;
mod log_text;
mod logs;
mod map;
mod pages;
mod project;
mod secrets;
mod servers;
mod shared;
mod traffic;

use std::rc::Rc;

use api::{DeployPlan, DeployRelease, DeployedItem, Deployment};
use gpui::{
    AnyElement, AnyView, App, AppContext, ClipboardItem, Context, Entity, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    apps::sidebar::{self, nav_item, split_with},
    dialog,
    errors::error_text,
    parts::{pending, problem, segment, segments},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

use database::DatabasePage;
use item::ItemPage;
use logs::Logs;
use pages::{Page, Pages};
use project::ProjectPage;
use secrets::SecretsPage;
use shared::{
    Family, Kept, Level, Live, Shown, families, heading, health, hint, level_dot, level_text, problems,
    project_of, releases, short_name, since, steps, summary, title,
};
pub(super) use shared::{amber_text, badge};
use traffic::TrafficPage;

const FOUND: usize = 12;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Route {
    Overview,
    New,
    Traffic,
    Source,
    Secrets,
    Settings,
    Item(String),
    Project(String),
    /// A project's secrets.
    Vault(String),
    /// The secrets any service can use.
    Shared,
    /// A project, with one of its deploys open.
    Release(String, i64),
}

pub type Go = Rc<dyn Fn(Route, &mut App)>;
pub type Act = Rc<dyn Fn(&mut App)>;

struct GitDialog {
    url: Entity<TextInput>,
    branch: Entity<TextInput>,
    path: Entity<TextInput>,
    token: Entity<TextInput>,
    access: &'static str,
    key: Option<String>,
    live: Entity<Live>,
    pending: bool,
    problem: Option<SharedString>,
}

impl GitDialog {
    fn new(key: Option<String>, live: Entity<Live>, cx: &mut Context<Self>) -> Self {
        let field = |cx: &mut Context<Self>,
                     placeholder: &'static str,
                     value: &str,
                     mono: bool,
                     secret: bool| {
            let entity = cx.new(|cx| {
                let f = TextInput::new(cx).placeholder(placeholder);
                let f = if mono { f.mono() } else { f };
                if secret { f.secret() } else { f }
            });
            entity.update(cx, |f, cx| f.set_value(value, cx));
            let this = cx.entity().downgrade();
            entity.update(cx, |f, _| {
                f.on_change(move |_, cx| {
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
            });
            entity
        };
        let url = field(cx, "https://github.com/you/infra.git", "", true, false);
        let branch = field(cx, "main", "main", true, false);
        let path = field(cx, "innos.toml", "innos.toml", true, false);
        let token = field(cx, "", "", false, true);
        Self {
            url,
            branch,
            path,
            token,
            access: "public",
            key,
            live,
            pending: false,
            problem: None,
        }
    }

    fn choose(&mut self, access: &'static str, cx: &mut Context<Self>) {
        self.access = access;
        cx.notify();
        if access != "key" || self.key.is_some() {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        cx.spawn(async move |this, cx| {
            let found = api.deploy_key().await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match found {
                    Ok(found) => this.key = Some(found.key),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let value = |f: &Entity<TextInput>, cx: &gpui::App| f.read(cx).value().trim().to_owned();
        let (url, branch, path, token) = (
            value(&self.url, cx),
            value(&self.branch, cx),
            value(&self.path, cx),
            value(&self.token, cx),
        );
        let (api, access, live) = (
            cx.global::<Session>().api.clone(),
            self.access,
            self.live.downgrade(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let token = (access == "token").then_some(token);
            let result = api
                .connect_git(&url, &branch, &path, access, token.as_deref())
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(view) => {
                        let _ = live.update(cx, |live, cx| live.set(view, cx));
                        dialog::close(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for GitDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = !self.url.read(cx).value().trim().is_empty()
            && !self.pending
            && (self.access != "key" || self.key.is_some());
        let label = |text: &'static str| {
            div()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        let mut picker = segments(&theme);
        for (value, name) in [
            ("public", "Public"),
            ("key", "Deploy key"),
            ("token", "Access token"),
        ] {
            picker = picker.child(
                segment(value, self.access == value, true, &theme)
                    .flex_1()
                    .text_center()
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(value, cx)))
                    .child(name),
            );
        }
        let mut access = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(label("Access"))
            .child(picker);
        if let (true, Some(key)) = (self.access == "key", &self.key) {
            let copy = key.clone();
            access = access.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_2()
                    .child(hint(
                        "Add this key to the repository as a read-only deploy key, then connect.",
                        &theme,
                    ))
                    .child(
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
                                    .text_size(px(12.))
                                    .child(key.clone()),
                            )
                            .child(icon_button("copy-deploy-key", "copy", &theme).on_click(
                                move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                                },
                            )),
                    ),
            );
        }
        if self.access == "token" {
            access = access.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_2()
                    .child(label("Access token"))
                    .child(self.token.clone())
                    .child(hint("A token that can read this repository.", &theme)),
            );
        }
        dialog::card(576., &theme)
            .child(dialog::header(
                "Deploy from a git repository",
                "New commits on the branch deploy within 5 minutes.",
                &theme,
            ))
            .child(div().flex().flex_col().gap_2().child(label("Repository")).child(self.url.clone()))
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    .child(div().flex().flex_col().gap_2().child(label("Branch")).child(self.branch.clone()))
                    .child(div().flex().flex_col().gap_2().child(label("Deploy file")).child(self.path.clone())),
            )
            .child(access)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme).disabled(self.pending).on_click(|_, _, cx| dialog::close(cx)).into_any_element(),
                button("connect", if self.pending { "Connecting…" } else { "Connect" }, Variant::Primary, Size::Default, &theme)
                    .disabled(!ready)
                    .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.connect(cx))))
                    .into_any_element(),
            ]))
    }
}

struct UploadDialog {
    name: String,
    source: String,
    plan: Option<Result<DeployPlan, api::ApiError>>,
    live: Entity<Live>,
    pending: bool,
    problem: Option<SharedString>,
}

impl UploadDialog {
    fn new(name: String, source: String, live: Entity<Live>, cx: &mut Context<Self>) -> Self {
        let (api, text) = (cx.global::<Session>().api.clone(), source.clone());
        cx.spawn(async move |this, cx| {
            let found = api.plan_deploy(&text).await.map(|r| r.plan);
            let _ = this.update(cx, |this, cx| {
                this.plan = Some(found);
                cx.notify();
            });
        })
        .detach();
        Self {
            name,
            source,
            plan: None,
            live,
            pending: false,
            problem: None,
        }
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let (api, source, name, live) = (
            cx.global::<Session>().api.clone(),
            self.source.clone(),
            self.name.clone(),
            self.live.downgrade(),
        );
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = api.apply_deploy(&source, &name).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(view) => {
                        let _ = live.update(cx, |live, cx| live.set(view, cx));
                        dialog::close(cx);
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for UploadDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = matches!(self.plan, Some(Ok(_))) && !self.pending;
        let mut body = div().flex().flex_col().gap_4();
        match &self.plan {
            Some(Ok(plan)) => {
                body = body.children(steps(
                    plan,
                    Some("No changes. The cluster already matches this file."),
                    &theme,
                ))
            }
            Some(Err(error)) if !error.problems.is_empty() => {
                body = body.child(problems(&error.problems, &theme))
            }
            Some(Err(error)) => body = body.child(problem(error_text(error), &theme)),
            None => body = body.child(hint("Checking what changes…", &theme)),
        }
        dialog::card(576., &theme)
            .child(dialog::header(
                format!("Deploy {}?", self.name),
                "These are the changes the cluster makes to match the file.",
                &theme,
            ))
            .child(body)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button("cancel", "Cancel", Variant::Outline, Size::Default, &theme)
                    .disabled(self.pending)
                    .on_click(|_, _, cx| dialog::close(cx))
                    .into_any_element(),
                button(
                    "deploy",
                    if self.pending {
                        "Deploying…"
                    } else {
                        "Deploy"
                    },
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .disabled(!ready)
                .when(ready, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.apply(cx)))
                })
                .into_any_element(),
            ]))
    }
}

pub struct Deploy {
    live: Entity<Live>,
    route: Route,
    pages: Entity<Pages>,
    traffic: Option<Entity<TrafficPage>>,
    secrets: Option<Entity<SecretsPage>>,
    items: Kept<ItemPage>,
    databases: Kept<DatabasePage>,
    projects: Kept<ProjectPage>,
    /// A deploy to open once its project is on screen.
    reveal: Option<i64>,
    find: Entity<TextInput>,
}

impl Deploy {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let live = cx.new(Live::new);
        cx.observe(&live, |_, _, cx| cx.notify()).detach();
        let go = Self::go_handle(cx);
        let this = cx.entity().downgrade();
        let on_git: Act = {
            let this = this.clone();
            Rc::new(move |cx| {
                let _ = this.update(cx, |this, cx| this.git(cx));
            })
        };
        let on_upload: Act = Rc::new(move |cx| {
            let _ = this.update(cx, |this, cx| this.upload(cx));
        });
        let owner = cx.entity_id();
        let pages = cx.new(|cx| Pages::new(live.clone(), go, on_git, on_upload, owner, cx));
        let find = cx.new(|cx| {
            TextInput::new(cx).placeholder("Find a service or commit").leading("magnifying-glass").height(36.)
        });
        let this = cx.entity().downgrade();
        find.update(cx, |f, _| {
            f.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| {
                    sidebar::to_top(cx.entity_id(), cx);
                    cx.notify();
                });
            })
        });
        sidebar::searches(owner, cx);
        Self {
            live,
            route: Route::Overview,
            pages,
            traffic: None,
            secrets: None,
            items: Kept::default(),
            databases: Kept::default(),
            projects: Kept::default(),
            reveal: None,
            find,
        }
    }

    fn go_handle(cx: &mut Context<Self>) -> Go {
        let this = cx.entity().downgrade();
        Rc::new(move |route, cx| {
            let _ = this.update(cx, |this, cx| this.go(route, cx));
        })
    }

    fn name_of(route: &Route) -> String {
        match route {
            Route::Overview | Route::Release(..) => "Overview".to_owned(),
            Route::New => "New project".to_owned(),
            Route::Traffic => "Traffic".to_owned(),
            Route::Source => "Source".to_owned(),
            Route::Secrets | Route::Vault(_) => "Secrets".to_owned(),
            Route::Settings => "Settings".to_owned(),
            Route::Item(name) => name.clone(),
            Route::Shared => "Shared".to_owned(),
            Route::Project(project) if project.is_empty() => "Cluster services".to_owned(),
            Route::Project(project) => project.clone(),
        }
    }

    fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        let route = match route {
            Route::Release(project, id) => {
                self.reveal = Some(id);
                Route::Project(project)
            }
            route => route,
        };
        sidebar::show(cx.entity_id(), Self::name_of(&route), cx);
        self.find.update(cx, |find, cx| find.set_value("", cx));
        if self.route != route {
            self.items.leave(cx);
            self.databases.leave(cx);
            self.projects.leave(cx);
            self.pages.update(cx, |pages, cx| pages.show(false, cx));
            if let Some(traffic) = &self.traffic {
                traffic.update(cx, |page, cx| page.show(false, cx));
            }
            sidebar::to_top(cx.entity_id(), cx);
        }
        self.route = route;
        cx.notify();
    }

    fn git(&mut self, cx: &mut Context<Self>) {
        let key = self.live.read(cx).view.as_ref().and_then(|v| v.key.clone());
        let live = self.live.clone();
        let view = cx.new(|cx| GitDialog::new(key, live, cx));
        dialog::show(view, cx);
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let Some(pick) = cx.global::<Session>().pick_file.clone() else {
            return;
        };
        let live = self.live.clone();
        cx.spawn(async move |_, cx| {
            let Some((name, bytes)) = pick(".toml,text/plain", false).await.into_iter().next()
            else {
                return;
            };
            let source = String::from_utf8_lossy(&bytes).into_owned();
            cx.update(|cx| {
                let view = cx.new(|cx| UploadDialog::new(name, source, live, cx));
                dialog::show(view, cx);
            });
        })
        .detach();
    }

    fn start(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let choice =
            |id: &'static str, glyph: &'static str, title: &'static str, detail: &'static str| {
                let border = theme.primary.alpha(0.4);
                let fill = theme.primary.alpha(0.03);
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_5()
                    .rounded_2xl()
                    .border_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(border).bg(fill))
                    .child(icon(glyph).size_5().text_color(theme.primary))
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(hint(detail, theme))
            };
        let example = "[services.immich]\nfrom = \"store:immich\"\non = \"primary\"\n\n[services.backend]\nbuild = \"backend\"   # built from your repository\nport = 8080\ncopies = 2";
        div()
            .flex()
            .flex_col()
            .gap_6()
            .py_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .max_w(px(576.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Run your stack across the cluster"))
            )
            .child(if !crate::launch::may("deploy", cx) {
                hint("Nothing is deployed yet. An admin can start here.", theme).into_any_element()
            } else {
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    .child(choice("start-git", "code-branch", "Deploy from a git repository", "Each new commit goes out by itself.").on_click(cx.listener(|this, _, _, cx| this.git(cx))))
                    .child(choice("start-upload", "file-arrow-up", "Upload a deploy file", "See what changes before it deploys.").on_click(cx.listener(|this, _, _, cx| this.upload(cx))))
                    .into_any_element()
            })
            .child(div().p_4().rounded_2xl().bg(theme.foreground.alpha(0.05)).font_family(MONO).text_size(px(12.)).line_height(px(20.)).text_color(theme.mist).children(example.lines().map(|l| div().whitespace_nowrap().child(if l.is_empty() { " ".to_owned() } else { l.to_owned() }))))
            .into_any_element()
    }

    /// A project on two lines: its name, and what's wrong or when it was last deployed.
    fn entry(&self, family: &Family, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity_id();
        let current = !sidebar::listing(owner, cx)
            && match &self.route {
                Route::Project(project) | Route::Vault(project) => family.has(project),
                Route::Item(name) => view.items.iter().any(|i| &i.name == name && family.has(project_of(i))),
                _ => false,
            };
        let production = summary(&family.name, view);
        let elsewhere = || {
            family.environments.iter().skip(1).find_map(|(label, project)| {
                let (level, text) = summary(project, view)?;
                Some((level, format!("{label}: {text}")))
            })
        };
        let wrong = production.or_else(elsewhere);
        let level = wrong.as_ref().map_or(Level::Ok, |(level, _)| *level);
        let last = releases(view, &family.name).first().map(|r| since(r.at));
        let text = wrong.map(|(_, text)| text).or_else(|| {
            last.map(|at| if at == "now" { "Just now".to_owned() } else { format!("{at} ago") })
        });
        let (foreground, target) = (theme.foreground, family.name.clone());
        div()
            .id(SharedString::from(format!("project-{}", family.name)))
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px(px(14.))
            .py(px(7.))
            .rounded(px(18.))
            .cursor_pointer()
            .text_color(theme.mist)
            .when(current, |el| el.bg(theme.primary.mix_oklch(12., theme.panel)).text_color(theme.foreground))
            .when(!current, |el| el.hover(move |s| s.text_color(foreground)))
            .on_click(cx.listener(move |this, _, _, cx| this.go(Route::Project(target.clone()), cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .line_height(px(20.))
                            .font_weight(if current { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .child(family.name.clone()),
                    )
                    .children(text.map(|text| {
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(level_text(level, theme))
                            .child(text)
                    })),
            )
            .when(level != Level::Ok, |el| el.child(shared::dot(level_dot(level, theme))))
            .into_any_element()
    }

    fn sidebar(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let missing: usize = view
            .vaults
            .services
            .iter()
            .map(|v| v.needs.iter().filter(|n| n.from.is_none()).count())
            .sum();
        let (deploys, sees) = (crate::launch::may("deploy", cx), crate::launch::may("see", cx));
        let mut nav = self.places([(Route::Overview, "gauge", "Overview", usize::from(view.waiting.is_some()))], theme, cx);
        let (projects, own): (Vec<_>, Vec<_>) = families(view).into_iter().partition(|f| !f.name.is_empty());
        if !projects.is_empty() || deploys {
            let add = deploys.then(|| {
                sidebar::heading_button("add-project", "plus", theme)
                    .on_click(cx.listener(|this, _, _, cx| this.go(Route::New, cx)))
                    .into_any_element()
            });
            nav.push(sidebar::section_heading("Projects", false, add, theme));
            nav.extend(projects.iter().map(|family| self.entry(family, view, theme, cx)));
        }
        nav.push(sidebar::section_heading("Cluster", false, None, theme));
        if !own.is_empty() {
            let current = match &self.route {
                Route::Project(project) | Route::Vault(project) => project.is_empty(),
                Route::Item(name) => view.items.iter().any(|i| &i.name == name && project_of(i).is_empty()),
                _ => false,
            };
            let level = summary("", view).map_or(Level::Ok, |(level, _)| level);
            nav.push(
                nav_item(cx.entity_id(), "Services", "cube", current, theme, cx)
                    .when(level != Level::Ok, |el| {
                        el.child(div().flex_1()).child(shared::dot(level_dot(level, theme)))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.go(Route::Project(String::new()), cx)))
                    .into_any_element(),
            );
        }
        let cluster = [
            (Route::Traffic, "globe", "Traffic", 0),
            (Route::Secrets, "key", "Secrets", missing),
            (Route::Source, "code-branch", "Source", 0),
            (Route::Settings, "sliders", "Settings", 0),
        ];
        let cluster = cluster.into_iter().filter(|(route, ..)| match route {
            Route::Settings => deploys,
            Route::Traffic | Route::Source => sees,
            _ => true,
        });
        nav.extend(self.places(cluster, theme, cx));
        nav
    }

    fn places(
        &self,
        places: impl IntoIterator<Item = (Route, &'static str, &'static str, usize)>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        places
            .into_iter()
            .map(|(route, glyph, name, badge)| {
                let current = self.route == route || (route == Route::Secrets && self.route == Route::Shared);
                nav_item(cx.entity_id(), name, glyph, current, theme, cx)
                    .when(badge > 0, |el| el.child(shared::badge(badge)))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(route.clone(), cx)))
                    .into_any_element()
            })
            .collect()
    }

    /// Everything the search finds: services by name, and deploys by title, commit or author.
    fn found(&self, needle: &str, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let services: Vec<&DeployedItem> = view
            .items
            .iter()
            .filter(|i| i.name.to_lowercase().contains(needle) || i.label().to_lowercase().contains(needle))
            .take(FOUND)
            .collect();
        let deploys: Vec<&DeployRelease> = view
            .history
            .iter()
            .filter(|r| {
                shared::release_commit(r).is_some_and(|commit| commit.starts_with(needle))
                    || r.title.to_lowercase().contains(needle)
                    || shared::release_author(r).is_some_and(|who| who.to_lowercase().contains(needle))
            })
            .take(FOUND)
            .collect();
        if services.is_empty() && deploys.is_empty() {
            return hint("Nothing found", theme).into_any_element();
        }
        let wide = sidebar::window_width(cx.entity_id(), cx) > pages::WIDE;
        let hover = theme.hover;
        let rows = services.iter().enumerate().map(|(index, item)| {
            let level = health(item, view).0;
            let name = item.name.clone();
            shared::fitted(div(), index == 0, index + 1 == services.len())
                .id(SharedString::from(format!("found-{}", item.name)))
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py(px(11.))
                .when(index > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.1)))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, _, cx| this.go(Route::Item(name.clone()), cx)))
                .child(icon(shared::glyph(item)).size(px(14.)).flex_none().text_color(theme.mist))
                .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(short_name(item)))
                .child(div().flex_none().text_color(theme.mist).child(title(project_of(item))))
                .when(level != Level::Ok, |el| el.child(shared::dot(level_dot(level, theme))))
        });
        let rows: Vec<_> = rows.collect();
        let go = Self::go_handle(cx);
        div()
            .flex()
            .flex_col()
            .gap_8()
            .when(!services.is_empty(), |el| {
                let list = shared::list(theme).overflow_hidden().text_size(px(14.)).children(rows);
                el.child(div().flex().flex_col().gap_3().child(heading("Services", None)).child(list))
            })
            .when(!deploys.is_empty(), |el| {
                let list = pages::recent(view, deploys, &go, wide, theme);
                el.child(div().flex().flex_col().gap_3().child(heading("Deploys", None)).child(list))
            })
            .into_any_element()
    }

    /// How a repository gets a project of its own.
    fn adding(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let server = crate::data::query_ref::<crate::data::Remote>(cx)
            .and_then(|r| r.link)
            .map_or_else(|| "https://your-server.example.com".to_owned(), |link| format!("https://{}", link.address));
        let trusts = view.file.as_ref().is_some_and(|file| file.contains("[deploy.github"));
        let workflow = format!(
            "permissions:\n  contents: read\n  id-token: write\nsteps:\n  - uses: actions/checkout@v4\n  - uses: innatical/os/actions/deploy@main\n    with:\n      server: {server}"
        );
        let trust = "[deploy.github]\nowners = { acme = 1234567 }".to_owned();
        let terminal = "inn os deploy apply innos.toml --project shop".to_owned();
        let snippet = |id: &'static str, name: &'static str, text: String| {
            let lines: Vec<_> = text.lines().map(|l| div().whitespace_nowrap().child(l.to_owned())).collect();
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .font_weight(FontWeight::MEDIUM)
                        .child(name)
                        .child(
                            button(id, "", Variant::Outline, Size::Small, theme)
                                .child(icon("copy").size(px(12.)).text_color(theme.foreground))
                                .child("Copy")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                                }),
                        ),
                )
                .child(
                    shared::card(theme)
                        .overflow_hidden()
                        .font_family(MONO)
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .children(lines),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .w_full()
            .max_w(px(560.))
            .when(!trusts, |el| {
                el.child(snippet("copy-trust", "Trust your GitHub account in the cluster's file", trust))
            })
            .child(snippet("copy-workflow", "Deploy from GitHub Actions", workflow))
            .child(snippet("copy-terminal", "Or from a terminal", terminal))
            .into_any_element()
    }

    /// The logs filling the open page, if they are.
    fn full_logs(&self, cx: &App) -> Option<Entity<Logs>> {
        let Route::Item(name) = &self.route else { return None };
        let logs = match self.items.get(name) {
            Some(page) => page.read(cx).logs.clone(),
            None => self.databases.get(name)?.read(cx).logs.clone(),
        };
        logs.read(cx).full.then_some(logs)
    }

    /// What the page is called, with the way back and what can be done to all of it.
    fn heading(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if !self.find.read(cx).value().trim().is_empty() {
            return sidebar::heading("Search", None, None, theme);
        }
        if let Some(logs) = self.full_logs(cx) {
            let tools = logs.update(cx, |logs, cx| logs.actions(theme, cx));
            let name = logs.read(cx).title();
            let back = sidebar::back_button(theme)
                .on_click(move |_, _, cx| logs.update(cx, |logs, cx| logs.expand(false, cx)));
            return sidebar::headed(Some(back), sidebar::heading(name, None, Some(tools), theme));
        }
        if let Some((back, name)) = self.back(view) {
            let button = sidebar::back_button(theme)
                .on_click(cx.listener(move |this, _, _, cx| this.go(back.clone(), cx)));
            return sidebar::headed(Some(button), sidebar::heading(name, None, None, theme));
        }
        let (name, tools) = match &self.route {
            Route::Project(project) => {
                let family = families(view).into_iter().find(|f| f.has(project));
                let page = self.projects.get(project).filter(|page| page.read(cx).roomy(cx)).cloned();
                let tools = page.map(|page| page.update(cx, |page, cx| page.tools(view, theme, cx)));
                (Self::name_of(&Route::Project(family.map_or_else(|| project.clone(), |f| f.name))), tools)
            }
            route => (Self::name_of(route), None),
        };
        sidebar::heading(name, None, tools, theme)
    }

    /// The page's heading and the search field, for the window's header.
    fn bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity_id();
        let view = self.live.read(cx).view.clone().filter(|v| v.source.is_some());
        let Some(view) = view.filter(|_| !sidebar::listing(owner, cx)) else {
            return div().into_any_element();
        };
        let theme = *cx.global::<Theme>();
        let filtering = !self.find.read(cx).value().trim().is_empty();
        let deploys = crate::launch::may("deploy", cx);
        let field = sidebar::search_field(owner, &self.find, filtering, if deploys { 44. } else { 0. }, 0., cx);
        let search = div()
            .relative()
            .flex_none()
            .w(px(field.width))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                if this.find.focus_handle(cx).is_focused(window) {
                    window.blur(cx);
                }
            }))
            .child(sidebar::search_box(owner, &self.find, &field, window, cx));
        if sidebar::stacked(owner, cx) {
            let new = deploys.then(|| {
                button("new-project", "", Variant::Outline, Size::Default, &theme)
                    .w(px(36.))
                    .px_0()
                    .child(icon("plus").size(px(12.)).text_color(theme.foreground))
                    .on_click(cx.listener(|this, _, _, cx| this.go(Route::New, cx)))
            });
            return div().flex().w_full().items_center().justify_end().gap_2().child(search).children(new).into_any_element();
        }
        let heading = self.heading(&view, &theme, cx);
        sidebar::search_bar(owner, || heading, search.into_any_element(), cx).into_any_element()
    }

    fn body(&mut self, view: &Deployment, cx: &mut Context<Self>) -> AnyView {
        let live = self.live.clone();
        let go = Self::go_handle(cx);
        let owner = cx.entity_id();
        let page = |this: &mut Self, page: Page, cx: &mut Context<Self>| {
            this.pages.update(cx, |p, cx| {
                p.show(true, cx);
                if p.page != page {
                    p.page = page;
                    cx.notify();
                }
            });
            AnyView::from(this.pages.clone())
        };
        match self.route.clone() {
            Route::Item(name) => {
                let Some(item) = view.items.iter().find(|i| i.name == name).cloned() else {
                    return page(self, Page::Overview, cx);
                };
                if item.database.is_some() {
                    let make = |cx: &mut App| cx.new(|cx| DatabasePage::new(item, live, owner, go, cx));
                    self.databases.open(&name, cx, make).into()
                } else {
                    let make = |cx: &mut App| cx.new(|cx| ItemPage::new(item, live, owner, cx));
                    self.items.open(&name, cx, make).into()
                }
            }
            Route::Project(name) => {
                let make = |cx: &mut App| cx.new(|cx| ProjectPage::new(name.clone(), live, go, owner, cx));
                let page = self.projects.open(&name, cx, make);
                if let Some(id) = self.reveal.take() {
                    page.update(cx, |page, cx| page.reveal(id, cx));
                }
                page.into()
            }
            Route::Traffic => {
                let page = self.traffic.get_or_insert_with(|| cx.new(|cx| TrafficPage::new(live, go, cx))).clone();
                page.update(cx, |page, cx| page.show(true, cx));
                page.into()
            }
            route @ (Route::Secrets | Route::Vault(_) | Route::Shared) => {
                let at = match route {
                    Route::Vault(project) => secrets::At::Project(project),
                    Route::Shared => secrets::At::Shared,
                    _ => secrets::At::Everything,
                };
                let page = self.secrets.get_or_insert_with(|| cx.new(|cx| SecretsPage::new(live, go, owner, cx))).clone();
                page.update(cx, |page, cx| page.show(at, cx));
                page.into()
            }
            Route::Source => page(self, Page::Source, cx),
            Route::Settings => page(self, Page::Settings, cx),
            Route::Overview | Route::New | Route::Release(..) => page(self, Page::Overview, cx),
        }
    }

    /// The way back from a service or a project's secrets to the project, and from the shared ones to all of them.
    fn back(&self, view: &Deployment) -> Option<(Route, String)> {
        let back = match &self.route {
            Route::Item(name) => Route::Project(project_of(view.items.iter().find(|i| &i.name == name)?).to_owned()),
            Route::Vault(project) => Route::Project(project.clone()),
            Route::Shared => Route::Secrets,
            _ => return None,
        };
        let name = Self::name_of(&back);
        Some((back, name))
    }

    /// The way back in a narrow window, whose bar has no room for it.
    fn crumb(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (back, name) = self.back(view)?;
        Some(
            div()
                .flex()
                .mb_2()
                .ml(px(-12.))
                .child(
                    button("crumb", "", Variant::Ghost, Size::Small, theme)
                        .text_color(theme.mist)
                        .child(icon("arrow-left").size(px(12.)).text_color(theme.mist))
                        .child(name)
                        .on_click(cx.listener(move |this, _, _, cx| this.go(back.clone(), cx))),
                )
                .into_any_element(),
        )
    }
}

/// Deploy, and its page's heading and the search field for its window's bar.
pub fn open(cx: &mut App) -> (AnyView, AnyView) {
    let deploy = cx.new(Deploy::new);
    let bar = cx.new(|cx| {
        cx.observe(&deploy, |_, _, cx| cx.notify()).detach();
        Bar { deploy: deploy.clone() }
    });
    (deploy.into(), bar.into())
}

struct Bar {
    deploy: Entity<Deploy>,
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.deploy.update(cx, |deploy, cx| deploy.bar(window, cx));
        div().flex_1().min_w_0().child(bar)
    }
}

impl Render for Deploy {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let owner = cx.entity_id();
        let live = self.live.read(cx);
        let (view, error) = (live.view.clone(), live.error.clone());
        if error.as_ref().is_some_and(|e| e.code == "no_cluster") {
            return div().text_color(theme.mist).child("Start a cluster in Settings › Servers first. Deploy runs your stack across it.").into_any_element();
        }
        let Some(view) = view else {
            return match error {
                Some(error) => problem(error_text(&error), &theme).into_any_element(),
                None => pending("loading", "Loading your services…", &theme),
            };
        };
        if view.source.is_none() {
            sidebar::alone(owner, window, cx);
            return self.start(&theme, cx);
        }
        let nav = self.sidebar(&view, &theme, cx);
        let needle = self.find.read(cx).value().trim().to_lowercase();
        let body = if !needle.is_empty() {
            self.found(&needle, &view, &theme, cx)
        } else if self.route == Route::New {
            self.adding(&view, &theme, cx)
        } else {
            let narrow = sidebar::stacked(owner, cx);
            let crumb = narrow.then(|| self.crumb(&view, &theme, cx)).flatten();
            let below = !narrow && self.back(&view).is_some() && self.full_logs(cx).is_none();
            div()
                .flex()
                .flex_col()
                .flex_grow(1.)
                .when(below, |el| el.pt_4())
                .children(crumb)
                .child(self.body(&view, cx))
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(split_with(owner, "deploy", nav, body, false, &theme, cx))
            .into_any_element()
    }
}
