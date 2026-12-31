mod database;
mod group;
mod item;
mod log_text;
mod logs;
mod pages;
mod secrets;
mod shared;
mod traffic;

use std::{collections::HashMap, rc::Rc};

use api::{DeployPlan, DeployedItem, Deployment};
use gpui::{
    AnyElement, AnyView, App, AppContext, ClipboardItem, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    apps::sidebar::{self, nav_item, sidebar_label, split},
    color::Color,
    context_menu, dialog,
    errors::error_text,
    menu,
    parts::{pending, problem},
    prefs::{self, DeployList, Grouping, Prefs},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

use database::DatabasePage;
use group::GroupPage;
use item::ItemPage;
use pages::{Page, Pages};
use secrets::SecretsPage;
use shared::{
    AMBER, Kept, Level, Live, Shown, group_name, grouped, grouping, health, hint, level_dot, problems, short_name, steps,
};
use traffic::TrafficPage;

const FOLD_OVER: usize = 12;
const PEEK: usize = 6;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Route {
    Overview,
    Deploys,
    Traffic,
    Source,
    Secrets,
    Settings,
    Item(String),
    Group(String),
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
        let mut picker = div()
            .grid()
            .grid_cols(3)
            .p_1()
            .rounded_xl()
            .bg(theme.foreground.alpha(0.05));
        let mist = theme.mist;
        let foreground = theme.foreground;
        for (value, name) in [
            ("public", "Public"),
            ("key", "Deploy key"),
            ("token", "Access token"),
        ] {
            let on = self.access == value;
            picker = picker.child(
                div()
                    .id(value)
                    .flex()
                    .justify_center()
                    .px_3()
                    .py(px(6.))
                    .rounded_lg()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .when(on, |el| el.bg(theme.primary).text_color(Color::WHITE))
                    .when(!on, |el| {
                        el.text_color(mist).hover(move |s| s.text_color(foreground))
                    })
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
                "The cluster checks the branch every 5 minutes and deploys each new commit, or holds it for approval if you turn that on in Settings. Services with a build: section are built from the repository.",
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
    groups: Kept<GroupPage>,
    find: Entity<TextInput>,
    folded: HashMap<String, bool>,
    expanded: HashMap<String, bool>,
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
        let pages = cx.new(|cx| Pages::new(live.clone(), go, on_git, on_upload, cx));
        let find = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Find")
                .leading("magnifying-glass")
                .height(32.)
        });
        let this = cx.entity().downgrade();
        find.update(cx, |f, _| {
            f.on_change(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            live,
            route: Route::Overview,
            pages,
            traffic: None,
            secrets: None,
            items: Kept::default(),
            databases: Kept::default(),
            groups: Kept::default(),
            find,
            folded: HashMap::new(),
            expanded: HashMap::new(),
        }
    }

    fn go_handle(cx: &mut Context<Self>) -> Go {
        let this = cx.entity().downgrade();
        Rc::new(move |route, cx| {
            let _ = this.update(cx, |this, cx| this.go(route, cx));
        })
    }

    fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        let title = match &route {
            Route::Overview => "Overview".to_owned(),
            Route::Deploys => "Deploys".to_owned(),
            Route::Traffic => "Traffic".to_owned(),
            Route::Source => "Source".to_owned(),
            Route::Secrets => "Secrets".to_owned(),
            Route::Settings => "Settings".to_owned(),
            Route::Item(name) => name.clone(),
            Route::Group(group) => group_name(group),
        };
        sidebar::show(cx.entity_id(), title, cx);
        if self.route != route {
            self.items.leave(cx);
            self.databases.leave(cx);
            self.groups.leave(cx);
            if let Some(traffic) = &self.traffic {
                traffic.update(cx, |page, cx| page.show(false, cx));
            }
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
                    .child(div().text_color(theme.mist).child("A deploy file lists your services and where they run. The cluster keeps it that way, moves them when a server goes down, and shows everything here.")),
            )
            .child(if !crate::launch::may("deploy", cx) {
                hint("Nothing is deployed yet. An admin can start here.", theme).into_any_element()
            } else {
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_3()
                    .child(choice("start-git", "code-branch", "Deploy from a git repository", "Every new commit on your branch goes out by itself, and services are built from your code.").on_click(cx.listener(|this, _, _, cx| this.git(cx))))
                    .child(choice("start-upload", "file-arrow-up", "Upload a deploy file", "Review what changes, then deploy. Upload a new version whenever you like.").on_click(cx.listener(|this, _, _, cx| this.upload(cx))))
                    .into_any_element()
            })
            .child(div().p_4().rounded_2xl().bg(theme.foreground.alpha(0.05)).font_family(MONO).text_size(px(12.)).line_height(px(20.)).text_color(theme.mist).children(example.lines().map(|l| div().whitespace_nowrap().child(if l.is_empty() { " ".to_owned() } else { l.to_owned() }))))
            .into_any_element()
    }

    fn finder(
        &self,
        view: &Deployment,
        list: &DeployList,
        only: Option<&str>,
        by: Grouping,
        theme: &Theme,
    ) -> AnyElement {
        let projects = projects(view);
        let loose = view.items.iter().any(|i| i.project.is_none());
        let changed = list.only_problems || only.is_some();
        let (list, only) = (list.clone(), only.map(str::to_owned));
        let set = |label: String, on: bool, change: Rc<dyn Fn(&mut DeployList)>| {
            menu::item(label, move |window, cx| {
                prefs::set_deploy(|list| change(list), cx);
                window.refresh();
            })
            .checked(on)
        };
        let options = move || {
            let mut items = Vec::new();
            if !projects.is_empty() {
                items.push(set("Group by project".into(), by == Grouping::Project, Rc::new(|l| l.group = Some(Grouping::Project))));
            }
            items.extend([
                set("Group by type".into(), by == Grouping::Kind, Rc::new(|l| l.group = Some(Grouping::Kind))),
                set("Group by server".into(), by == Grouping::Server, Rc::new(|l| l.group = Some(Grouping::Server))),
                set("Don't group".into(), by == Grouping::Off, Rc::new(|l| l.group = Some(Grouping::Off))),
                menu::Item::Separator,
                set("Sort by name".into(), !list.worst_first, Rc::new(|l| l.worst_first = false)),
                set("Problems first".into(), list.worst_first, Rc::new(|l| l.worst_first = true)),
                menu::Item::Separator,
                set("Only show problems".into(), list.only_problems, Rc::new(|l| l.only_problems = !l.only_problems)),
            ]);
            if projects.len() + usize::from(loose) > 1 && !projects.is_empty() {
                items.push(menu::Item::Separator);
                items.push(set("All projects".into(), only.is_none(), Rc::new(|l| l.project = None)));
                let loose = loose.then(|| ("Without a project".to_owned(), String::new()));
                for (label, project) in projects.iter().map(|p| (p.clone(), p.clone())).chain(loose) {
                    let on = only.as_ref() == Some(&project);
                    items.push(set(label, on, Rc::new(move |l| l.project = Some(project.clone()))));
                }
            }
            items
        };
        let (lit, ink) = (theme.hover, if changed { theme.primary } else { theme.mist });
        div()
            .flex()
            .items_center()
            .gap_1()
            .mx_1()
            .mt_3()
            .child(div().flex_1().min_w_0().child(self.find.clone()))
            .child(
                div()
                    .id("deploy-view")
                    .flex()
                    .flex_none()
                    .size_8()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(move |s| s.bg(lit))
                    .on_click(move |event, _, cx| context_menu::show(event.position(), options(), cx))
                    .child(icon("sliders").size(px(14.)).text_color(ink)),
            )
            .into_any_element()
    }

    /// What the list is narrowed to, each with a way to undo it.
    fn narrowed(
        &self,
        list: &DeployList,
        only: Option<&str>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let project = only.map(|p| if p.is_empty() { "Without a project".to_owned() } else { p.to_owned() });
        let problems = list.only_problems.then(|| "Problems".to_owned());
        if project.is_none() && problems.is_none() {
            return None;
        }
        let raised = theme.raised;
        let chip = |id: &'static str, label: String, clear: fn(&mut DeployList), cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(3.))
                .rounded_full()
                .bg(theme.primary.mix_oklab(12., theme.panel))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |s| s.bg(raised))
                .on_click(cx.listener(move |_, _, _, cx| {
                    prefs::set_deploy(clear, cx);
                    cx.notify();
                }))
                .child(div().truncate().child(label))
                .child(icon("xmark").size(px(9.)).flex_none().text_color(theme.mist))
        };
        let project = project.map(|label| chip("clear-project", label, |l| l.project = None, cx));
        let problems = problems.map(|label| chip("clear-problems", label, |l| l.only_problems = false, cx));
        Some(div().flex().flex_wrap().gap_1().mx_1().mt_1().children(project).children(problems).into_any_element())
    }

    fn entry(
        &self,
        group: &str,
        item: &DeployedItem,
        label: String,
        view: &Deployment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let glyph = match (
            item.kind.as_str(),
            item.database.as_ref().map(|d| d.engine.as_str()),
        ) {
            ("service", _) => "grid-2",
            (_, Some("redis")) => "bolt",
            ("database", _) => "database",
            _ => "cube",
        };
        let level = health(item, view).0;
        let current = self.route == Route::Item(item.name.clone());
        let name = item.name.clone();
        let mut el = nav_item(cx.entity_id(), label, glyph, current, theme, cx);
        if level != Level::Ok {
            el = el.child(div().ml_auto().child(shared::dot(level_dot(level, theme))));
        }
        let el = el.on_click(cx.listener(move |this, _, _, cx| this.go(Route::Item(name.clone()), cx)));
        entry_in(group, &item.name, el)
    }

    fn sidebar(&self, view: &Deployment, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let missing: usize = view
            .vaults
            .services
            .iter()
            .map(|v| v.needs.iter().filter(|n| n.from.is_none()).count())
            .sum();
        let top = [
            (Route::Overview, "gauge", "Overview", None),
            (
                Route::Deploys,
                "clock-rotate-left",
                "Deploys",
                view.waiting.as_ref().map(|_| "1".to_owned()),
            ),
            (Route::Traffic, "globe", "Traffic", None),
            (Route::Source, "code-branch", "Source", None),
            (
                Route::Secrets,
                "key",
                "Secrets",
                (missing > 0).then(|| missing.to_string()),
            ),
            (Route::Settings, "sliders", "Settings", None),
        ];
        let mut nav: Vec<AnyElement> = Vec::new();
        let (deploys, sees) = (crate::launch::may("deploy", cx), crate::launch::may("see", cx));
        for (route, glyph, name, badge) in top {
            let shown = match route {
                Route::Settings => deploys,
                Route::Traffic | Route::Source => sees,
                _ => true,
            };
            if !shown {
                continue;
            }
            let current = self.route == route;
            let mut el = nav_item(cx.entity_id(), name, glyph, current, theme, cx);
            if let Some(badge) = badge {
                el = el.child(
                    div()
                        .ml_2()
                        .px(px(6.))
                        .rounded_full()
                        .bg(Color::hex(AMBER))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Color::WHITE)
                        .child(badge),
                );
            }
            nav.push(
                el.on_click(cx.listener(move |this, _, _, cx| this.go(route.clone(), cx)))
                    .into_any_element(),
            );
        }
        if view.items.is_empty() {
            return nav;
        }
        nav.push(
            div()
                .mx(px(14.))
                .mt_3()
                .border_t_1()
                .border_color(theme.foreground.alpha(0.1))
                .into_any_element(),
        );
        let list = cx.try_global::<Prefs>().map(|p| p.deploy.clone()).unwrap_or_default();
        let projects = projects(view);
        let only = list.project.clone().filter(|p| p.is_empty() || projects.contains(p));
        let by = grouping(&view.items, cx);
        nav.push(self.finder(view, &list, only.as_deref(), by, theme));
        nav.extend(self.narrowed(&list, only.as_deref(), theme, cx));

        let mut items: Vec<&DeployedItem> = view
            .items
            .iter()
            .filter(|i| only.as_deref().is_none_or(|p| i.project.as_deref().unwrap_or_default() == p))
            .filter(|i| !list.only_problems || health(i, view).0 != Level::Ok)
            .collect();
        if list.worst_first {
            items.sort_by_cached_key(|i| (trouble(health(i, view).0), i.label().to_lowercase()));
        } else {
            items.sort_by_cached_key(|i| i.label().to_lowercase());
        }

        let needle = self.find.read(cx).value().trim().to_lowercase();
        if !needle.is_empty() {
            items.retain(|i| {
                [&i.name, &i.label()].into_iter().chain(&i.group).any(|text| text.to_lowercase().contains(&needle))
            });
            nav.push(sidebar_label(if items.is_empty() { "Nothing found" } else { "Found" }, theme));
            for item in items {
                nav.push(self.entry("found", item, item.label(), view, theme, cx));
            }
            return nav;
        }
        if items.is_empty() {
            let text = if list.only_problems { "No problems." } else { "Nothing here." };
            nav.push(hint(text, theme).px(px(14.)).pt_3().into_any_element());
            return nav;
        }
        let big = items.len() > FOLD_OVER;
        let groups = grouped(items.iter().copied(), by);
        if big && !list.only_problems {
            let attention: Vec<_> = items.iter().filter(|i| health(i, view).0 != Level::Ok).collect();
            if !attention.is_empty() {
                nav.push(sidebar_label("Needs attention", theme));
                for item in attention {
                    nav.push(self.entry("attention", item, item.label(), view, theme, cx));
                }
            }
        }
        let current_group = match &self.route {
            Route::Group(g) => Some(g.clone()),
            Route::Item(name) => groups
                .iter()
                .find(|(_, m)| m.iter().any(|i| &i.name == name))
                .map(|(g, _)| g.clone()),
            _ => None,
        };
        for (group, members) in &groups {
            let open = self
                .folded
                .get(group)
                .copied()
                .unwrap_or(!big || current_group.as_ref() == Some(group));
            let show_all = self.expanded.get(group).copied().unwrap_or(false)
                || !big
                || members.len() <= PEEK + 2;
            let warn = !open && members.iter().any(|m| health(m, view).0 != Level::Ok);
            let key = group.clone();
            nav.push(
                div()
                    .id(SharedString::from(format!("fold-{group}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .pt(px(14.))
                    .pb_1()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.mist)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.folded.insert(key.clone(), !open);
                        cx.notify();
                    }))
                    .child(
                        icon(if open { "chevron-down" } else { "chevron-right" })
                            .size(px(10.))
                            .flex_none()
                            .text_color(theme.mist),
                    )
                    .child(div().truncate().child(group_name(group).to_uppercase()))
                    .when(warn, |el| {
                        el.child(div().size(px(6.)).flex_none().rounded_full().bg(Color::hex(AMBER)))
                    })
                    .child(
                        div()
                            .ml_auto()
                            .font_weight(FontWeight::MEDIUM)
                            .child(members.len().to_string()),
                    )
                    .into_any_element(),
            );
            if !open {
                continue;
            }
            if big {
                let target = group.clone();
                let all = nav_item(
                    cx.entity_id(),
                    format!("All {}", members.len()),
                    "grid-2",
                    self.route == Route::Group(group.clone()),
                    theme,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.go(Route::Group(target.clone()), cx)));
                nav.push(entry_in(group, "all", all));
            }
            let visible = if show_all { members.len() } else { PEEK };
            let current = |i: &DeployedItem| self.route == Route::Item(i.name.clone());
            let members_shown = members.iter().enumerate().filter(|(n, i)| *n < visible || current(i));
            for (_, item) in members_shown {
                let name = if by == Grouping::Project { short_name(item) } else { item.label() };
                nav.push(self.entry(group, item, name, view, theme, cx));
            }
            if visible < members.len() {
                let key = group.clone();
                nav.push(
                    div()
                        .id(SharedString::from(format!("more-{group}")))
                        .px(px(14.))
                        .py_1()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.expanded.insert(key.clone(), true);
                            cx.notify();
                        }))
                        .child(format!("{} more", members.len() - visible))
                        .into_any_element(),
                );
            }
        }
        nav
    }

    fn body(&mut self, view: &Deployment, cx: &mut Context<Self>) -> AnyView {
        let live = self.live.clone();
        let go = Self::go_handle(cx);
        let page = |this: &mut Self, page: Page, cx: &mut Context<Self>| {
            this.pages.update(cx, |p, cx| {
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
                let owner = cx.entity_id();
                if item.database.is_some() {
                    let make = |cx: &mut App| cx.new(|cx| DatabasePage::new(item, live, owner, go, cx));
                    self.databases.open(&name, cx, make).into()
                } else {
                    let make = |cx: &mut App| cx.new(|cx| ItemPage::new(item, live, owner, cx));
                    self.items.open(&name, cx, make).into()
                }
            }
            Route::Group(name) => {
                let make = |cx: &mut App| cx.new(|cx| GroupPage::new(name.clone(), live, go, cx));
                self.groups.open(&name, cx, make).into()
            }
            Route::Traffic => {
                let page = self.traffic.get_or_insert_with(|| cx.new(|cx| TrafficPage::new(live, go, cx))).clone();
                page.update(cx, |page, cx| page.show(true, cx));
                page.into()
            }
            Route::Secrets => self
                .secrets
                .get_or_insert_with(|| cx.new(|cx| SecretsPage::new(live, go, cx)))
                .clone()
                .into(),
            Route::Deploys => page(self, Page::Deploys, cx),
            Route::Source => page(self, Page::Source, cx),
            Route::Settings => page(self, Page::Settings, cx),
            Route::Overview => page(self, Page::Overview, cx),
        }
    }
}

/// One item can be listed under several groups, so each needs its own id.
fn entry_in(group: &str, name: &str, el: impl IntoElement) -> AnyElement {
    div()
        .id(SharedString::from(format!("{group}/{name}")))
        .flex()
        .flex_col()
        .child(el)
        .into_any_element()
}

fn projects(view: &Deployment) -> Vec<String> {
    let mut names: Vec<String> = view.items.iter().filter_map(|i| i.project.clone()).collect();
    names.sort();
    names.dedup();
    names
}

fn trouble(level: Level) -> u8 {
    match level {
        Level::Bad => 0,
        Level::Warn => 1,
        Level::Off => 2,
        Level::Ok => 3,
    }
}

impl Render for Deploy {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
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
            return self.start(&theme, cx);
        }
        let nav = self.sidebar(&view, &theme, cx);
        let body = self.body(&view, cx);
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .child(split(cx.entity_id(), "deploy", nav, body.into_any_element(), &theme, cx))
            .into_any_element()
    }
}
