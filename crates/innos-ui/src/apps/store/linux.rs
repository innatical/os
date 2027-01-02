use std::{collections::HashMap, time::Duration};

use api::{LinuxApp, LinuxDetail, LinuxDiscover, LinuxFeature, LinuxStatus};
use gpui::{
    AnyElement, AppContext, BoxShadow, Context, Entity, EntityId, Focusable, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ObjectFit, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    StyledImage, Task, Window, div, img, linear_color_stop, linear_gradient,
    prelude::FluentBuilder, px, relative,
};

use crate::{
    apps::sidebar,
    data::{self, Query},
    dock::{decode_image, icon_element, store_icon},
    errors::error_text,
    format::bytes,
    input::{Down, Up},
    linux::{self as installed, Act},
    parts::{display, facts, link, meter, pending, problem, section},
    session::Session,
    compositor,
    theme::{IconPack, Theme},
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

#[derive(Clone, PartialEq)]
pub enum Page {
    Discover,
    Library,
    Category(String),
    Collection(usize),
    App(String),
}

impl Page {
    pub fn title(&self, discover: Option<&LinuxDiscover>) -> SharedString {
        match self {
            Page::Discover => "Discover".into(),
            Page::Library => "Library".into(),
            Page::Category(name) => name.clone().into(),
            Page::Collection(at) => discover
                .and_then(|d| d.collections.get(*at))
                .map_or("Collection".into(), |c| c.title.clone().into()),
            Page::App(_) => "App".into(),
        }
    }
}

pub fn glyph(category: &str) -> &'static str {
    match category {
        "Internet" => "globe",
        "Chat" => "comments",
        "Music & video" => "music",
        "Work" => "file-lines",
        "Create" => "palette",
        "Games" => "gamepad",
        "Developer tools" => "code",
        "Learn" => "book",
        "Utilities" => "sliders",
        _ => "grid-2",
    }
}

fn runs(app: &LinuxApp, arch: Option<&str>) -> bool {
    let arch = match arch {
        Some("arm64") => Some("aarch64"),
        other => other,
    };
    arch.is_none_or(|arch| app.arches.is_empty() || app.arches.iter().any(|a| a == arch))
}

pub const FEATURE_HEIGHT: f32 = 316.;
const CLUSTER: f32 = 78.;
const CLUSTER_GAP: f32 = 6.;
/// How square each icon's squircle is: lower is rounder.
const LEAD_POWER: f32 = 3.9;
const SMALL_POWER: f32 = 2.8;

fn card_bg(theme: &Theme) -> crate::color::Color {
    theme.card
}

pub struct LinuxApps {
    status: Entity<Query<data::Linux>>,
    store: Entity<Query<data::Store>>,
    pub search: Entity<TextInput>,
    found: Option<Result<Vec<LinuxApp>, SharedString>>,
    search_task: Option<Task<()>>,
    searching: bool,
    /// Whether the search results are showing.
    listing: bool,
    active: usize,
    results_scroll: ScrollHandle,
    /// Set when a search result opened an app, for the store to leave its Services tab.
    pub jumped: bool,
    /// The whole window's width, where `width` is the page's.
    pub window: f32,
    problems: HashMap<String, SharedString>,
    details: HashMap<String, Result<LinuxDetail, SharedString>>,
    known: HashMap<String, LinuxApp>,
    back: Option<Page>,
    pub page: Page,
    pub width: f32,
    owner: EntityId,
}

impl LinuxApps {
    pub fn new(owner: EntityId, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextInput::new(cx).placeholder("Search").leading("magnifying-glass").height(36.));
        let this = cx.entity().downgrade();
        search.update(cx, |field, _| {
            let (submit, cancel) = (this.clone(), this.clone());
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.searched(cx));
            });
            field.on_submit(move |window, cx| {
                let _ = submit.update(cx, |this, cx| {
                    let (ours, more) = this.results(cx);
                    if let Some(app) = ours.iter().chain(&more).nth(this.active) {
                        this.open_result(app, window, cx);
                    }
                });
            });
            field.on_cancel(move |window, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    if this.showing(cx) {
                        this.listing = false;
                        cx.notify();
                    } else {
                        this.search.update(cx, |field, cx| field.set_value("", cx));
                        this.leave_search(window, cx);
                    }
                });
            });
        });
        Self {
            status: data::watch::<data::Linux, _>(cx),
            store: data::watch::<data::Store, _>(cx),
            search,
            found: None,
            search_task: None,
            searching: false,
            listing: false,
            active: 0,
            results_scroll: ScrollHandle::new(),
            jumped: false,
            window: 1024.,
            problems: HashMap::new(),
            details: HashMap::new(),
            known: HashMap::new(),
            back: None,
            page: Page::Discover,
            width: 1024.,
            owner,
        }
    }

    /// The categories of our picks that run here, in the order desktop.json lists them.
    pub fn categories(&self, cx: &gpui::App) -> Vec<String> {
        let mut categories: Vec<String> = Vec::new();
        for app in self.runnable(cx) {
            if !categories.contains(&app.category) {
                categories.push(app.category.clone());
            }
        }
        categories
    }

    pub fn discover<'a>(&self, cx: &'a gpui::App) -> Option<&'a LinuxDiscover> {
        self.store.read(cx).data.as_ref().and_then(|s| s.linux_discover.as_ref())
    }

    fn runnable<'a>(&self, cx: &'a gpui::App) -> impl Iterator<Item = &'a LinuxApp> + use<'a> {
        let arch = self.status.read(cx).data.as_ref().and_then(|s| s.arch.as_deref());
        let listed = self.store.read(cx).data.as_ref().map_or(&[][..], |s| &s.linux);
        listed.iter().filter(move |a| runs(a, arch))
    }

    fn pick(&self, id: &str, cx: &gpui::App) -> Option<LinuxApp> {
        self.runnable(cx).find(|a| a.id == id).cloned()
    }

    fn picked(&self, ids: &[String], cx: &gpui::App) -> Vec<LinuxApp> {
        ids.iter().filter_map(|id| self.pick(id, cx)).collect()
    }

    pub fn title(&self, cx: &gpui::App) -> SharedString {
        match &self.page {
            Page::App(id) => self.lookup(id, cx).map_or("App".into(), |a| a.name.into()),
            page => page.title(self.discover(cx)),
        }
    }

    fn lookup(&self, id: &str, cx: &gpui::App) -> Option<LinuxApp> {
        self.pick(id, cx).or_else(|| self.known.get(id).cloned())
    }

    pub fn update_count(&self, cx: &gpui::App) -> usize {
        self.status.read(cx).data.as_ref().map_or(0, |s| s.updates.len())
    }

    fn open_app(&mut self, app: &LinuxApp, cx: &mut Context<Self>) {
        self.known.insert(app.id.clone(), app.clone());
        if !matches!(self.page, Page::App(_)) {
            self.back = Some(self.page.clone());
        }
        self.load(app.id.clone(), cx);
        self.go(Page::App(app.id.clone()), cx);
    }

    fn load(&mut self, id: String, cx: &mut Context<Self>) {
        if !matches!(self.details.get(&id), Some(Ok(_))) {
            self.details.remove(&id);
            let api = cx.global::<Session>().api.clone();
            cx.spawn(async move |this, cx| {
                let found = api.linux_app(&id).await.map_err(|e| SharedString::from(error_text(&e)));
                let _ = this.update(cx, |this, cx| {
                    this.details.insert(id, found);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        if let Page::Category(name) = &page
            && let Some(feature) = self.featured(name, cx)
        {
            self.load(feature.flatpak, cx);
        }
        if self.page != page {
            sidebar::to_top(self.owner, cx);
        }
        self.page = page;
        sidebar::show(self.owner, self.title(cx), cx);
        cx.notify();
    }

    fn query(&self, cx: &gpui::App) -> String {
        self.search.read(cx).value().trim().to_owned()
    }

    fn searched(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.listing = true;
        self.active = 0;
        self.results_scroll.set_offset(Default::default());
        self.searching = query.chars().count() >= 2;
        if !self.searching {
            self.found = None;
            self.search_task = None;
            cx.notify();
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let result = api.search_linux(&query).await;
            let _ = this.update(cx, |this, cx| {
                let picks: Vec<&LinuxApp> = this.runnable(cx).collect();
                let drawn = |mut app: LinuxApp| {
                    app.art = picks.iter().find(|p| p.id == app.id).and_then(|p| p.art.clone());
                    app
                };
                this.searching = false;
                this.found = Some(result.map(|f| f.apps.into_iter().map(drawn).collect()).map_err(|e| error_text(&e).into()));
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn act(&mut self, id: String, install: Option<(String, Option<String>)>, retry: bool, cx: &mut Context<Self>) {
        self.problems.remove(&id);
        let download = self.lookup(&id, cx).is_some_and(|a| a.download.is_some());
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            if retry {
                let _ = api.dismiss_linux(&id).await;
            }
            let result = match &install {
                Some((name, icon)) => api.install_linux(&id, Some(name), icon.as_deref(), download).await,
                None => api.remove_linux(&id).await,
            };
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.problems.insert(id, error_text(&error).into());
                }
                data::refresh::<data::Linux>(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn update(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        for id in &ids {
            self.problems.remove(id);
        }
        cx.spawn(async move |this, cx| {
            for id in ids {
                let _ = api.dismiss_linux(&id).await;
                let result = api.update_linux(&id).await;
                let _ = this.update(cx, |this, cx| {
                    if let Err(error) = result {
                        this.problems.insert(id, error_text(&error).into());
                    }
                    data::refresh::<data::Linux>(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |_, cx| {
            let _ = api.check_linux().await;
            cx.update(data::refresh::<data::Linux>);
        })
        .detach();
    }

    fn action(&self, app: &LinuxApp, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let installed = status.installed.iter().any(|i| i.id == app.id);
        let busy = status.busy.iter().find(|b| b.id == app.id);
        let failed: Option<SharedString> = busy
            .and_then(|b| b.error.clone().map(Into::into))
            .or_else(|| self.problems.get(&app.id).cloned());
        let id = app.id.clone();
        let controls = match busy {
            Some(b) if b.error.is_none() => {
                let label: SharedString = match (b.action.as_str(), b.paused, b.progress) {
                    ("install", true, _) => "Paused".into(),
                    ("install", false, Some(p)) => format!("{}%", (p * 100.0).round() as u32).into(),
                    ("install", false, None) => "Installing…".into(),
                    ("update", _, Some(p)) => format!("Updating {}%", (p * 100.0).round() as u32).into(),
                    ("update", _, None) => "Updating…".into(),
                    _ => "Removing…".into(),
                };
                button(SharedString::from(format!("busy-{id}")), label, Variant::Secondary, Size::Small, theme)
                    .disabled(true)
                    .into_any_element()
            }
            _ if installed => button(SharedString::from(format!("open-{id}")), "Open", Variant::Secondary, Size::Small, theme)
                .when(compositor::present(cx), |el| el.on_click(move |_, _, cx| installed::launch(&id, cx)))
                .into_any_element(),
            Some(b) if b.action == "update" => {
                let ids = vec![id.clone()];
                button(SharedString::from(format!("retry-{id}")), "Try again", Variant::Primary, Size::Small, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.update(ids.clone(), cx)))
                    .into_any_element()
            }
            _ => {
                let retry = busy.is_some();
                let label = if failed.is_some() { "Try again" } else { "Install" };
                let meta = (app.name.clone(), app.icon.clone().filter(|i| i.starts_with("data:image/")));
                button(SharedString::from(format!("install-{id}")), label, Variant::Primary, Size::Small, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.act(id.clone(), Some(meta.clone()), retry, cx)))
                    .into_any_element()
            }
        };
        div()
            .id(SharedString::from(format!("action-{}", app.id)))
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_none()
            .flex_col()
            .items_end()
            .gap_1()
            .child(controls)
            .children(failed.map(|f| div().max_w(px(200.)).text_right().text_size(px(12.)).text_color(theme.destructive).child(f)))
            .into_any_element()
    }

    fn named(app: &LinuxApp, theme: &Theme) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().truncate().child(app.name.clone()))
                    .when(app.verified, |el| el.child(icon("circle-check").size(px(12.)).flex_none().text_color(theme.primary))),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(if app.tagline.is_empty() { app.developer.clone().unwrap_or_default() } else { app.tagline.clone() }),
            )
    }

    fn opens(&self, id: impl Into<SharedString>, app: &LinuxApp, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let hover = theme.card_hover;
        let open = app.clone();
        div()
            .id(id.into())
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| this.open_app(&open, cx)))
    }

    fn card(&self, app: &LinuxApp, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        self.opens(format!("card-{}", app.id), app, theme, cx)
            .flex()
            .items_center()
            .gap_3()
            .min_w_0()
            .p_4()
            .rounded_2xl()
            .bg(card_bg(theme))
            .child(store_icon(app, 48., None, theme, cx))
            .child(Self::named(app, theme))
            .child(self.action(app, status, theme, cx))
            .into_any_element()
    }

    fn columns(&self) -> u16 {
        match self.width {
            w if w >= 1100. => 3,
            w if w >= 520. => 2,
            _ => 1,
        }
    }

    fn grid(&self, apps: &[LinuxApp], status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let cards: Vec<AnyElement> = apps.iter().map(|a| self.card(a, status, theme, cx)).collect();
        div().grid().grid_cols(self.columns()).gap_3().children(cards).into_any_element()
    }

    /// A page's title, unless the window's bar has it.
    pub fn header(owner: EntityId, title: impl Into<SharedString>, detail: Option<String>, theme: &Theme, cx: &gpui::App) -> Option<AnyElement> {
        sidebar::line(owner, cx).is_none().then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(display(30., 37.5).child(title.into()))
                .children(detail.map(|d| div().text_color(theme.mist).child(d)))
                .into_any_element()
        })
    }

    pub(super) fn heading(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if matches!(self.page, Page::App(_)) {
            let back = self.back.clone().unwrap_or(Page::Discover);
            let title = back.title(self.discover(cx));
            let button = sidebar::back_button(theme)
                .on_click(cx.listener(move |this, _, _, cx| this.go(back.clone(), cx)));
            return sidebar::headed(Some(button), sidebar::heading(title, None, None, theme));
        }
        let any = self.page == Page::Library && installed::apps(cx).iter().any(|a| a.busy.as_ref().is_none_or(|b| b.action != "install"));
        let check = any.then(|| self.check_button(theme, cx));
        sidebar::heading(self.title(cx), None, check, theme)
    }

    fn check_button(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let checking = self.status.read(cx).data.as_ref().is_some_and(|s| s.checking);
        button("check-updates", if checking { "Checking…" } else { "Check for updates" }, Variant::Outline, Size::Small, theme)
            .disabled(checking)
            .when(!checking, |el| el.on_click(cx.listener(|this, _, _, cx| this.check(cx))))
            .into_any_element()
    }

    /// The app a category's page leads with: the catalog's choice, or else the category's first app.
    fn featured(&self, category: &str, cx: &gpui::App) -> Option<LinuxFeature> {
        let chosen = self.discover(cx).and_then(|d| d.categories.get(category)).filter(|f| self.pick(&f.flatpak, cx).is_some());
        chosen.cloned().or_else(|| {
            let app = self.runnable(cx).find(|a| a.category == category)?.clone();
            Some(LinuxFeature {
                flatpak: app.id,
                kicker: "Editor’s pick".into(),
                headline: if app.tagline.is_empty() { app.name } else { app.tagline },
                ..Default::default()
            })
        })
    }

    fn feature(&self, feature: &LinuxFeature, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let app = self.pick(&feature.flatpak, cx)?;
        let solid = if theme.dark { card_bg(theme) } else { theme.accent.color.mix_oklab(7., theme.panel) };
        let shot = feature
            .screenshot
            .as_deref()
            .or_else(|| self.details.get(&feature.flatpak)?.as_ref().ok()?.screenshots.first().map(String::as_str))
            .and_then(|s| decode_image(s, cx));
        let wide = self.width >= 720.;
        let open = app.clone();
        Some(
            div()
                .id("feature")
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.open_app(&open, cx)))
                .relative()
                .flex()
                .flex_col()
                .when(wide, |el| el.col_span(3))
                .min_w_0()
                .h(px(FEATURE_HEIGHT))
                .p_5()
                .rounded_2xl()
                .overflow_hidden()
                .bg(solid)
                .when_some(shot.filter(|_| wide), |el, shot| {
                    el.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(0.38))
                            .right_0()
                            .child(
                                img(shot)
                                    .w_full()
                                    .h(px(FEATURE_HEIGHT))
                                    // taffy grows images to width / ratio, past the set height.
                                    .aspect_ratio(16.)
                                    .rounded_r(px(16.))
                                    .object_fit(ObjectFit::Cover)
                                    .opacity(0.9),
                            ),
                    )
                    .child(div().absolute().inset_0().rounded_2xl().bg(linear_gradient(
                        90.,
                        linear_color_stop(solid, 0.42),
                        linear_color_stop(solid.alpha(0.), 0.85),
                    )))
                })
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .max_w(px(320.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(theme.mist).child(feature.kicker.clone()))
                        .child(display(30., 34.).child(feature.headline.clone()))
                        .when(!feature.blurb.is_empty(), |el| el.child(div().pt_1().text_color(theme.mist).child(feature.blurb.clone()))),
                )
                .child(
                    div()
                        .relative()
                        .mt_auto()
                        .flex()
                        .items_center()
                        .gap_4()
                        .child(store_icon(&app, CLUSTER, Some(LEAD_POWER), theme, cx))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_size(px(18.)).line_height(px(22.)).font_weight(FontWeight::SEMIBOLD).truncate().child(app.name.clone()))
                                .children(app.developer.clone().map(|d| {
                                    div().text_size(px(13.)).line_height(px(16.)).text_color(theme.mist).truncate().child(d)
                                }))
                                .child(div().flex().pt_2().child(self.action(&app, status, theme, cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn spotlight(&self, kicker: &str, app: &LinuxApp, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        self.opens(format!("spotlight-{}", app.id), app, theme, cx)
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h(px(152.))
            .p_4()
            .rounded_2xl()
            .bg(card_bg(theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(store_icon(app, 40., None, theme, cx))
                    .child(self.action(app, status, theme, cx)),
            )
            .child(
                div()
                    .mt_auto()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(theme.mist).child(kicker.to_owned()))
                    .child(div().flex().child(Self::named(app, theme))),
            )
            .into_any_element()
    }

    fn collection(&self, at: usize, title: &str, apps: &[LinuxApp], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let hover = theme.card_hover;
        let columns = if self.width >= 720. { 4. } else { 2. };
        let inner = (self.width - 12. * (columns - 1.)) / columns - 32.;
        let lead = CLUSTER.min((inner - 8.) / 2.).floor();
        let small = ((lead - CLUSTER_GAP) / 2.).floor();
        let mut cluster = div().flex().gap_2();
        if let Some((first, rest)) = apps.split_first() {
            let mut others = div().flex().flex_wrap().content_start().w(px(lead + 1.)).gap(px(CLUSTER_GAP));
            for app in rest.iter().take(4) {
                others = others.child(store_icon(app, small, Some(SMALL_POWER), theme, cx));
            }
            cluster = cluster.child(store_icon(first, lead, Some(LEAD_POWER), theme, cx)).child(others);
        }
        div()
            .id(SharedString::from(format!("collection-{at}")))
            .flex()
            .flex_col()
            .min_w_0()
            .h(px(152.))
            .p_4()
            .rounded_2xl()
            .bg(card_bg(theme))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Collection(at), cx)))
            .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title.to_owned()))
            .child(div().mt_auto().child(cluster))
            .into_any_element()
    }

    fn discover_page(&self, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let discover = self.discover(cx).cloned().unwrap_or_default();
        let wide = self.width >= 720.;
        let mut page = div().flex().flex_col().gap_10();
        let feature = discover.feature.as_ref().and_then(|f| self.feature(f, status, theme, cx));
        let spotlights: Vec<AnyElement> = discover
            .spotlights
            .iter()
            .filter_map(|s| Some((s.kicker.clone(), self.pick(&s.flatpak, cx)?)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(kicker, app)| self.spotlight(&kicker, &app, status, theme, cx))
            .collect();
        let collections: Vec<AnyElement> = discover
            .collections
            .iter()
            .enumerate()
            .map(|(at, c)| (at, c.title.clone(), self.picked(&c.flatpaks, cx)))
            .filter(|(_, _, apps)| apps.len() >= 2)
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(at, title, apps)| self.collection(at, &title, &apps, theme, cx))
            .collect();
        let mut bento = div().flex().flex_col().gap_3();
        if feature.is_some() || !spotlights.is_empty() {
            let side = div().flex().flex_col().gap_3().children(spotlights);
            bento = bento.child(
                div()
                    .grid()
                    .grid_cols(if wide { 4 } else { 1 })
                    .gap_3()
                    .children(feature)
                    .child(side),
            );
        }
        if !collections.is_empty() {
            bento = bento.child(div().grid().grid_cols(if wide { 4 } else { 2 }).gap_3().children(collections));
        }
        page = page.child(bento);
        let start = if discover.start.is_empty() {
            self.runnable(cx).take(6).cloned().collect()
        } else {
            self.picked(&discover.start, cx)
        };
        if !start.is_empty() {
            page = page.child(section("Start here", None, self.grid(&start, status, theme, cx)));
        }
        page.into_any_element()
    }

    fn category_page(&self, name: &str, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let apps: Vec<LinuxApp> = self.runnable(cx).filter(|a| a.category == name).cloned().collect();
        let count = match apps.len() {
            1 => "1 app".to_owned(),
            n => format!("{n} apps"),
        };
        let featured = self.featured(name, cx);
        let feature = featured.as_ref().and_then(|f| self.feature(f, status, theme, cx));
        let rest: Vec<LinuxApp> = apps.into_iter().filter(|a| featured.as_ref().is_none_or(|f| f.flatpak != a.id)).collect();
        div()
            .flex()
            .flex_col()
            .gap_5()
            .children(Self::header(self.owner, name.to_owned(), Some(count), theme, cx))
            .child(div().flex().flex_col().gap_3().children(feature).child(self.grid(&rest, status, theme, cx)))
            .into_any_element()
    }

    fn collection_page(&self, at: usize, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(collection) = self.discover(cx).and_then(|d| d.collections.get(at)).cloned() else {
            return div().into_any_element();
        };
        let apps = self.picked(&collection.flatpaks, cx);
        div()
            .flex()
            .flex_col()
            .gap_5()
            .children(Self::header(self.owner, collection.title, None, theme, cx))
            .child(self.grid(&apps, status, theme, cx))
            .into_any_element()
    }

    /// What the search bar's popover lists: our picks first, then the rest of Flathub.
    fn results(&self, cx: &gpui::App) -> (Vec<LinuxApp>, Vec<LinuxApp>) {
        let needle = self.query(cx).to_lowercase();
        if needle.chars().count() < 2 {
            return Default::default();
        }
        let matches = |a: &LinuxApp| format!("{} {} {}", a.name, a.tagline, a.category).to_lowercase().contains(&needle);
        let ours: Vec<LinuxApp> = self.runnable(cx).filter(|a| matches(a)).cloned().collect();
        let status = self.status.read(cx).data.as_ref();
        let arch = status.and_then(|s| s.arch.as_deref());
        let more = self.found.iter().flatten().flatten();
        let more = more
            .filter(|a| runs(a, arch) && !ours.iter().any(|o| o.id == a.id))
            // Until the new search answers, only the last one's apps that still match.
            .filter(|a| !self.searching || matches(a))
            .cloned()
            .collect();
        (ours, more)
    }

    fn showing(&self, cx: &gpui::App) -> bool {
        self.listing && self.query(cx).chars().count() >= 2
    }

    fn leave_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listing = false;
        if self.search.focus_handle(cx).is_focused(window) {
            window.blur(cx);
        }
        cx.notify();
    }

    fn open_result(&mut self, app: &LinuxApp, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_search(window, cx);
        self.jumped = true;
        self.open_app(app, cx);
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let (ours, more) = self.results(cx);
        let count = ours.len() + more.len();
        if count == 0 {
            return;
        }
        self.listing = true;
        self.active = (self.active.min(count - 1) as isize + by).rem_euclid(count as isize) as usize;
        let headings = if ours.is_empty() || self.active < ours.len() { 1 } else { 2 };
        self.results_scroll.scroll_to_item(self.active + headings);
        cx.notify();
    }

    fn result(&self, at: usize, app: &LinuxApp, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open = app.clone();
        div()
            .id(SharedString::from(format!("result-{}", app.id)))
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(px(14.))
            .cursor_pointer()
            .when(at == self.active, |el| el.bg(theme.raised))
            .on_hover(cx.listener(move |this, inside: &bool, _, cx| {
                if *inside && this.active != at {
                    this.active = at;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.open_result(&open, window, cx)))
            .child(store_icon(app, 40., None, theme, cx))
            .child(Self::named(app, theme))
            .child(self.action(app, status, theme, cx))
            .into_any_element()
    }

    fn popover(&self, status: &LinuxStatus, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let (ours, more) = self.results(cx);
        let heading = |text: &'static str| {
            div()
                .flex_none()
                .px_3()
                .pt_2()
                .pb_1()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.mist)
                .child(text)
        };
        let mut list = div()
            .id("results")
            .flex()
            .flex_col()
            .max_h(px((f32::from(window.viewport_size().height) - 120.).clamp(160., 480.)))
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&self.results_scroll);
        if !ours.is_empty() {
            list = list.child(heading("Our picks"));
            for (i, app) in ours.iter().enumerate() {
                list = list.child(self.result(i, app, status, theme, cx));
            }
        }
        if !more.is_empty() {
            list = list.child(heading("On Flathub"));
            for (i, app) in more.iter().enumerate() {
                list = list.child(self.result(ours.len() + i, app, status, theme, cx));
            }
        }
        let note = |text: &'static str| div().flex_none().px_3().py_2().text_size(px(14.)).text_color(theme.mist).child(text).into_any_element();
        let tail = match &self.found {
            _ if self.searching => Some(note("Searching Flathub…")),
            Some(Err(e)) => Some(div().flex_none().p_2().child(problem(e.clone(), theme)).into_any_element()),
            _ if ours.is_empty() && more.is_empty() => Some(note("No apps match.")),
            _ => None,
        };
        div()
            .id("search-popover")
            .occlude()
            .absolute()
            .overflow_hidden()
            .rounded(px(22.))
            .bg(theme.panel)
            .border_1()
            .border_color(theme.outline)
            .shadow(vec![BoxShadow::new(px(0.), px(20.), crate::color::Color::BLACK.alpha(0.35).into()).blur_radius(px(40.)).spread_radius(px(-10.))])
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.leave_search(window, cx)))
            .child(list.children(tail))
    }

    /// The search field for the window's header, with its results below it.
    pub fn search_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.global::<Theme>();
        let Some(status) = self.status.read(cx).data.clone().filter(|s| s.available) else {
            return div().into_any_element();
        };
        let narrow = sidebar::stacked(self.owner, cx);
        let list = 500_f32.min(self.window - 24.);
        let showing = self.showing(cx);
        let field = sidebar::search_field(self.owner, &self.search, showing, 0., list, cx);
        let search = sidebar::search_box(self.owner, &self.search, &field, window, cx);
        let popover = showing.then(|| self.popover(&status, window, &theme, cx).top(px(44.)).w(px(list)).left(px(field.start)));
        div()
            .flex()
            .w_full()
            .when(narrow, |el| el.justify_end())
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(field.width))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                        this.listing = true;
                        cx.notify();
                    }))
                    .when(popover.is_none(), |el| {
                        el.on_mouse_down_out(cx.listener(|this, _, window, cx| this.leave_search(window, cx)))
                    })
                    .capture_action(cx.listener(|this, _: &Up, _, cx| {
                        this.step(-1, cx);
                        cx.stop_propagation();
                    }))
                    .capture_action(cx.listener(|this, _: &Down, _, cx| {
                        this.step(1, cx);
                        cx.stop_propagation();
                    }))
                    .child(search)
                    .children(popover),
            )
            .into_any_element()
    }

    fn library_page(&self, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let apps = installed::apps(cx);
        let (busy, done): (Vec<_>, Vec<_>) = apps.into_iter().partition(|a| a.busy.as_ref().is_some_and(|b| b.action == "install"));
        let detail = match done.len() {
            0 => None,
            1 => Some("1 app".to_owned()),
            n => Some(format!("{n} apps")),
        };
        let mut page = div().flex().flex_col().gap_10().children(Self::header(self.owner, "Library", detail, theme, cx).map(|header| {
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_4()
                .child(header)
                .when(!done.is_empty(), |el| el.child(self.check_button(theme, cx)))
        }));
        if busy.is_empty() && done.is_empty() {
            return page
                .child(div().text_color(theme.mist).child("Apps you install show up here."))
                .into_any_element();
        }
        let waiting: Vec<&installed::LinuxApp> = done
            .iter()
            .filter(|a| status.updates.iter().any(|u| u.id == a.id) && a.busy.is_none())
            .collect();
        if !waiting.is_empty() {
            page = page.child(self.updates_card(&waiting, theme, cx));
        }
        if !busy.is_empty() {
            let rows: Vec<AnyElement> = busy.iter().map(|app| self.installing_row(app, theme, cx)).collect();
            page = page.child(section("Installing", None, Self::rows(rows, theme)));
        }
        if !done.is_empty() {
            let rows: Vec<AnyElement> = done.iter().map(|app| self.installed_row(app, status, theme, cx)).collect();
            page = page.child(section("Installed", None, Self::rows(rows, theme)));
        }
        page.into_any_element()
    }

    fn updates_card(&self, waiting: &[&installed::LinuxApp], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut stack = div().flex().flex_none();
        for (i, app) in waiting.iter().take(4).enumerate() {
            stack = stack.child(div().when(i > 0, |el| el.ml(px(-8.))).child(self.installed_icon(app, theme, cx)));
        }
        let names: Vec<String> = waiting.iter().map(|a| a.name.to_string()).collect();
        let names = match names.as_slice() {
            [one] => one.clone(),
            [a, b] => format!("{a} and {b}"),
            [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
            [] => String::new(),
        };
        let count = match waiting.len() {
            1 => "1 update".to_owned(),
            n => format!("{n} updates"),
        };
        let ids: Vec<String> = waiting.iter().map(|a| a.id.clone()).collect();
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_5()
            .py_4()
            .rounded_2xl()
            .bg(card_bg(theme))
            .child(stack)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(count))
                    .child(div().text_size(px(14.)).text_color(theme.mist).truncate().child(names)),
            )
            .child(
                button("update-all", if waiting.len() == 1 { "Update" } else { "Update all" }, Variant::Primary, Size::Default, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.update(ids.clone(), cx))),
            )
            .into_any_element()
    }

    pub fn rows(rows: Vec<AnyElement>, theme: &Theme) -> AnyElement {
        let line = theme.foreground.alpha(0.06);
        let mut list = div().flex().flex_col().px_4().py_1().rounded_2xl().bg(card_bg(theme));
        for (i, row) in rows.into_iter().enumerate() {
            list = list.child(div().py_3().when(i > 0, |el| el.border_t_1().border_color(line)).child(row));
        }
        list.into_any_element()
    }

    fn version(&self, id: &str, cx: &gpui::App) -> Option<String> {
        self.status
            .read(cx)
            .data
            .as_ref()?
            .installed
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.version.clone())
            .filter(|v| !v.is_empty())
    }

    fn installed_icon(&self, app: &installed::LinuxApp, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let shown = matches!(&app.icon, crate::dock::DockIcon::App { image: Some(_), .. });
        let ours = |pick: &LinuxApp| pick.art.is_some() || (pick.background.is_some() && pick.icon.is_some());
        match self.pick(&app.id, cx).filter(|pick| ours(pick) || !shown) {
            Some(pick) => store_icon(&pick, 40., None, theme, cx),
            None => icon_element(&app.icon, 40., &theme.with_icons(IconPack::Duo), cx),
        }
    }

    fn installed_row(&self, app: &installed::LinuxApp, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (open, remove) = (app.id.clone(), app.clone());
        let busy = app.busy.as_ref();
        let updating = busy.is_some_and(|b| b.action == "update" && b.error.is_none());
        let removing = busy.is_some_and(|b| b.action == "remove" && b.error.is_none());
        let failed = busy.and_then(|b| b.error.clone()).or_else(|| self.problems.get(&app.id).map(|p| p.to_string()));
        let update = status.updates.iter().find(|u| u.id == app.id);
        let version = self.version(&app.id, cx);
        let line: Option<String> = match (updating, update, version) {
            (true, _, _) => Some(match busy.and_then(|b| b.progress) {
                Some(p) => format!("Updating… {}%", (p * 100.0).round() as u32),
                None => "Updating…".to_owned(),
            }),
            (false, Some(u), Some(v)) if !u.version.is_empty() => Some(format!("Version {v} · {} available", u.version)),
            (false, Some(_), _) => Some("Update available".to_owned()),
            (false, None, Some(v)) => Some(format!("Version {v}")),
            (false, None, None) => None,
        };
        let line = failed.clone().or(line);
        let ids = vec![app.id.clone()];
        let pick = self.lookup(&app.id, cx).unwrap_or_else(|| LinuxApp { id: app.id.clone(), name: app.name.to_string(), ..Default::default() });
        let hover = theme.hover;
        let opened = pick.clone();
        div()
            .id(SharedString::from(format!("row-{}", app.id)))
            .flex()
            .items_center()
            .gap_3()
            .mx(px(-8.))
            .px_2()
            .rounded_xl()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| this.open_app(&opened, cx)))
            .child(self.installed_icon(app, theme, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(app.name.clone()))
                    .children(line.map(|v| {
                        div()
                            .text_size(px(14.))
                            .truncate()
                            .text_color(if failed.is_some() {
                                theme.destructive
                            } else if update.is_some() && !updating {
                                theme.primary
                            } else {
                                theme.mist
                            })
                            .child(v)
                    })),
            )
            .when(updating && self.width >= 520., |el| {
                el.child(
                    div().w(px(120.)).flex_none().child(meter(
                        SharedString::from(format!("meter-{}", app.id)),
                        f64::from(busy.and_then(|b| b.progress).unwrap_or(0.0)) * 100.0,
                        6.,
                        theme,
                    )),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("row-actions-{}", app.id)))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_none()
                    .gap_2()
                    .when((update.is_some() || failed.is_some()) && !updating && !removing, |el| {
                        el.child(
                            button(SharedString::from(format!("update-{}", app.id)), if failed.is_some() { "Try again" } else { "Update" }, Variant::Primary, Size::Small, theme)
                                .on_click(cx.listener(move |this, _, _, cx| this.update(ids.clone(), cx))),
                        )
                    })
                    .when(compositor::present(cx) && !removing && !updating, |el| {
                        el.child(
                            button(SharedString::from(format!("open-{open}")), "Open", Variant::Secondary, Size::Small, theme)
                                .on_click(move |_, _, cx| installed::launch(&open, cx)),
                        )
                    })
                    .when(!updating, |el| {
                        el.child(
                            button(
                                SharedString::from(format!("remove-{}", app.id)),
                                if removing { "Removing…" } else { "Remove" },
                                Variant::Secondary,
                                Size::Small,
                                theme,
                            )
                            .disabled(removing)
                            .when(!removing, |el| el.on_click(move |_, window, cx| installed::ask_uninstall(remove.clone(), window, cx))),
                        )
                    }),
            )
            .into_any_element()
    }

    fn detail_page(&self, id: &str, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let detail = self.details.get(id).cloned();
        let ready = detail.as_ref().and_then(|d| d.as_ref().ok()).cloned();
        let base = self.lookup(id, cx);
        let app = match (&base, &ready) {
            (Some(base), Some(d)) => LinuxApp {
                tagline: if base.tagline.is_empty() { d.tagline.clone() } else { base.tagline.clone() },
                developer: base.developer.clone().or_else(|| d.developer.clone()),
                icon: base.icon.clone().or_else(|| d.icon.clone()),
                ..base.clone()
            },
            (Some(base), None) => base.clone(),
            (None, Some(d)) => LinuxApp {
                id: d.id.clone(),
                name: d.name.clone(),
                tagline: d.tagline.clone(),
                developer: d.developer.clone(),
                icon: d.icon.clone(),
                verified: d.verified,
                download: d.download.clone(),
                ..Default::default()
            },
            (None, None) => LinuxApp { id: id.to_owned(), name: id.rsplit('.').next().unwrap_or(id).to_owned(), ..Default::default() },
        };
        let back = self.back.clone().unwrap_or(Page::Discover);
        let back_title = back.title(self.discover(cx));
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .when(sidebar::line(self.owner, cx).is_some(), |el| el.pt_4())
            .children(sidebar::line(self.owner, cx).is_none().then(|| {
                link("back", format!("‹ {back_title}"), theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(back.clone(), cx)))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(store_icon(&app, 80., None, theme, cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(display(30., 37.5).child(app.name.clone()))
                                    .when(app.verified, |el| el.child(icon("circle-check").size_4().flex_none().text_color(theme.primary))),
                            )
                            .child(div().text_color(theme.mist).truncate().child(app.tagline.clone())),
                    )
                    .child(self.detail_action(&app, status, theme, cx)),
            );
        match &detail {
            None => return page.child(pending("detail-loading", "Loading…", theme)).into_any_element(),
            Some(Err(error)) => return page.child(problem(error.clone(), theme)).into_any_element(),
            Some(Ok(_)) => {}
        }
        let Some(detail) = ready else { return page.into_any_element() };
        if !detail.screenshots.is_empty() {
            let mut shots = div()
                .id("screenshots")
                .flex()
                .gap_3()
                .overflow_x_scroll();
            for (i, shot) in detail.screenshots.iter().enumerate() {
                if let Some(image) = decode_image(shot, cx) {
                    shots = shots.child(
                        div()
                            .flex_none()
                            .w(px(420.))
                            .h(px(240.))
                            .rounded_xl()
                            .overflow_hidden()
                            .bg(card_bg(theme))
                            .child(img(image).id(SharedString::from(format!("shot-{i}"))).size_full().object_fit(ObjectFit::Contain)),
                    );
                }
            }
            page = page.child(shots);
        }
        if !detail.description.is_empty() {
            page = page.child(div().max_w(px(680.)).line_height(relative(1.55)).child(detail.description.clone()));
        }
        let mut rows: Vec<(&'static str, String)> = Vec::new();
        if let Some(developer) = app.developer.clone().or(detail.developer.clone()) {
            rows.push(("Made by", developer));
        }
        let listed = detail.download.as_ref().map(|d| d.version.clone());
        if let Some(version) = self.version(id, cx).or(listed) {
            rows.push(("Version", version));
        }
        if let Some(size) = detail.download_size {
            rows.push(("Download", bytes(size as f64)));
        }
        if let Some(size) = detail.installed_size {
            rows.push(("Installed size", bytes(size as f64)));
        }
        if let Some(license) = detail.license.clone() {
            rows.push(("License", license));
        }
        match &detail.download {
            Some(download) => rows.push(("From", download.publisher.clone())),
            None => rows.push(("Flathub ID", detail.id.clone())),
        }
        let mut links = div().flex().gap_4();
        for (label, url) in [("Website", detail.website.clone()), ("Help", detail.help.clone())] {
            if let Some(url) = url {
                links = links.child(link(SharedString::from(format!("link-{label}")), label, theme).on_click(move |_, _, cx| cx.open_url(&url)));
            }
        }
        page.child(section("Details", None, div().flex().flex_col().gap_4().child(facts(rows, theme)).child(links)))
            .into_any_element()
    }

    fn detail_action(&self, app: &LinuxApp, status: &LinuxStatus, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let update = status.updates.iter().any(|u| u.id == app.id);
        let busy = status.busy.iter().any(|b| b.id == app.id);
        let ids = vec![app.id.clone()];
        div()
            .flex()
            .flex_none()
            .items_start()
            .gap_2()
            .when(update && !busy, |el| {
                el.child(
                    button("detail-update", "Update", Variant::Primary, Size::Small, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.update(ids.clone(), cx))),
                )
            })
            .child(self.action(app, status, theme, cx))
            .into_any_element()
    }

    fn installing_row(&self, app: &installed::LinuxApp, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(busy) = app.busy.clone() else { return div().into_any_element() };
        let failed = busy.error.clone();
        let state: SharedString = match (&failed, busy.paused, busy.progress) {
            (Some(error), _, _) => error.clone().into(),
            (None, true, _) => "Paused".into(),
            (None, false, Some(p)) => format!("{}%", (p * 100.0).round() as u32).into(),
            (None, false, None) => "Starting…".into(),
        };
        let button_for = |label: &'static str, act: Act, app: &installed::LinuxApp| {
            let app = app.clone();
            button(SharedString::from(format!("{label}-{}", app.id)), label, Variant::Secondary, Size::Small, theme)
                .on_click(move |_, _, cx| installed::act(&app, act, cx))
        };
        let controls = match (&failed, busy.paused) {
            (Some(_), _) => vec![button_for("Try again", Act::Retry, app), button_for("Cancel", Act::Cancel, app)],
            (None, true) => vec![button_for("Resume", Act::Resume, app), button_for("Cancel", Act::Cancel, app)],
            (None, false) => vec![button_for("Pause", Act::Pause, app), button_for("Cancel", Act::Cancel, app)],
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(self.installed_icon(app, theme, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(app.name.clone()))
                    .child(
                        div()
                            .text_size(px(14.))
                            .truncate()
                            .text_color(if failed.is_some() { theme.destructive } else { theme.mist })
                            .child(state),
                    ),
            )
            .when(failed.is_none() && self.width >= 520., |el| {
                el.child(
                    div()
                        .w(px(120.))
                        .flex_none()
                        .child(meter(SharedString::from(format!("meter-{}", app.id)), f64::from(busy.progress.unwrap_or(0.0)) * 100.0, 6., theme)),
                )
            })
            .child(div().flex().flex_none().gap_2().children(controls))
            .into_any_element()
    }
}

impl Render for LinuxApps {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let status = self.status.read(cx);
        if let Some(error) = &status.error {
            return problem(error_text(error), &theme).into_any_element();
        }
        let Some(status) = status.data.clone() else {
            return div().into_any_element();
        };
        let store_error = self.store.read(cx).error.as_ref().map(error_text);
        let body = match self.page.clone() {
            Page::Discover => self.discover_page(&status, &theme, cx),
            Page::Library => self.library_page(&status, &theme, cx),
            Page::App(id) => self.detail_page(&id, &status, &theme, cx),
            Page::Category(name) => self.category_page(&name, &status, &theme, cx),
            Page::Collection(at) => self.collection_page(at, &status, &theme, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(store_error.filter(|_| self.page != Page::Library).map(|e| problem(e, &theme)))
            .child(body)
            .into_any_element()
    }
}
