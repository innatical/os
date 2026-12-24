mod database;
mod group;
mod item;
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
    dialog,
    errors::error_text,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button},
};

use database::DatabasePage;
use group::GroupPage;
use item::ItemPage;
use pages::{Page, Pages};
use secrets::SecretsPage;
use shared::{AMBER, Level, Live, group_name, grouped, health, hint, level_dot, problems, steps};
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
    item: Option<Entity<ItemPage>>,
    database: Option<Entity<DatabasePage>>,
    group: Option<Entity<GroupPage>>,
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
                .placeholder("Find a service")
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
            item: None,
            database: None,
            group: None,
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
                    .child(div().text_color(theme.mist).child("A deploy file lists your services and where they run. The cluster keeps it that way, moves them when a server goes down, and shows everything here. Background services stay off the desktop.")),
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

    fn entry(
        &self,
        item: &DeployedItem,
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
        let mut el = nav_item(cx.entity_id(), item.name.clone(), glyph, current, theme, cx);
        if level != Level::Ok {
            el = el.child(div().ml_auto().child(shared::dot(level_dot(level, theme))));
        }
        el.on_click(cx.listener(move |this, _, _, cx| this.go(Route::Item(name.clone()), cx)))
            .into_any_element()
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
        let big = view.items.len() > FOLD_OVER;
        if big {
            nav.push(
                div()
                    .mx_1()
                    .mt_3()
                    .mb_1()
                    .child(self.find.clone())
                    .into_any_element(),
            );
        }
        let needle = self.find.read(cx).value().trim().to_lowercase();
        if !needle.is_empty() {
            let found: Vec<&DeployedItem> = view
                .items
                .iter()
                .filter(|i| i.name.contains(&needle))
                .collect();
            nav.push(sidebar_label(
                if found.is_empty() {
                    "Nothing found"
                } else {
                    "Found"
                },
                theme,
            ));
            for item in found {
                nav.push(self.entry(item, view, theme, cx));
            }
            return nav;
        }
        let groups = grouped(&view.items);
        if big {
            let attention: Vec<&DeployedItem> = view
                .items
                .iter()
                .filter(|i| health(i, view).0 != Level::Ok)
                .collect();
            if !attention.is_empty() {
                nav.push(sidebar_label("Needs attention", theme));
                for item in attention {
                    nav.push(self.entry(item, view, theme, cx));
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
            if big {
                let warn = members.iter().any(|m| health(m, view).0 != Level::Ok);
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
                            icon(if open {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            })
                            .size(px(10.))
                            .text_color(theme.mist),
                        )
                        .child(div().truncate().child(group_name(group).to_uppercase()))
                        .when(warn, |el| {
                            el.child(div().size(px(6.)).rounded_full().bg(Color::hex(AMBER)))
                        })
                        .child(
                            div()
                                .ml_auto()
                                .font_weight(FontWeight::MEDIUM)
                                .child(members.len().to_string()),
                        )
                        .into_any_element(),
                );
            } else {
                nav.push(sidebar_label_owned(group_name(group), theme));
            }
            if !open {
                continue;
            }
            if big {
                let target = group.clone();
                nav.push(
                    nav_item(
                        cx.entity_id(),
                        format!("All {}", members.len()),
                        "grid-2",
                        self.route == Route::Group(group.clone()),
                        theme,
                        cx,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.go(Route::Group(target.clone()), cx)
                        }),
                    )
                    .into_any_element(),
                );
            }
            let visible = if show_all { members.len() } else { PEEK };
            for item in members.iter().take(visible) {
                nav.push(self.entry(item, view, theme, cx));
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
                if item.database.is_some() {
                    if self
                        .database
                        .as_ref()
                        .is_none_or(|d| d.read(cx).name != name)
                    {
                        self.database = Some(cx.new(|cx| DatabasePage::new(item, live, go, cx)));
                    }
                    self.database
                        .clone()
                        .map(AnyView::from)
                        .unwrap_or_else(|| page(self, Page::Overview, cx))
                } else {
                    if self.item.as_ref().is_none_or(|d| d.read(cx).name != name) {
                        self.item = Some(cx.new(|cx| ItemPage::new(item, live, cx)));
                    }
                    self.item
                        .clone()
                        .map(AnyView::from)
                        .unwrap_or_else(|| page(self, Page::Overview, cx))
                }
            }
            Route::Group(name) => {
                if self.group.as_ref().is_none_or(|g| g.read(cx).name != name) {
                    self.group = Some(cx.new(|cx| GroupPage::new(name, live, go, cx)));
                }
                self.group
                    .clone()
                    .map(AnyView::from)
                    .unwrap_or_else(|| page(self, Page::Overview, cx))
            }
            Route::Traffic => self
                .traffic
                .get_or_insert_with(|| cx.new(|cx| TrafficPage::new(live, go, cx)))
                .clone()
                .into(),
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

fn sidebar_label_owned(text: String, theme: &Theme) -> AnyElement {
    div()
        .px(px(14.))
        .pt(px(14.))
        .pb_1()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.mist)
        .child(text.to_uppercase())
        .into_any_element()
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
            return div()
                .children(error.map(|e| problem(error_text(&e), &theme)))
                .into_any_element();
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
