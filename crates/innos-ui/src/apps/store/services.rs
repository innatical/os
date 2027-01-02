use api::{StoreService, StoreVersion};
use gpui::{
    AnyElement, Context, Focusable, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::{
    Store, counted,
    linux::{FEATURE_HEIGHT, LinuxApps},
    update_for,
};
use crate::{
    apps::sidebar::{self, nav_item, sidebar_label},
    errors::error_text,
    parts::{display, problem, section},
    theme::{IconPack, Theme},
    widgets::{Disable, Size, Variant, button},
};

#[derive(Clone, PartialEq)]
pub enum Page {
    Discover,
    Library,
    Category(String),
}

impl Page {
    fn title(&self) -> SharedString {
        match self {
            Page::Discover => "Discover".into(),
            Page::Library => "Library".into(),
            Page::Category(name) => name.clone().into(),
        }
    }
}

fn glyph(category: &str) -> &'static str {
    match category {
        "Chat" => "comments",
        "Developer" => "code",
        "Files" => "folder",
        "Internet" => "globe",
        "Music & video" => "music",
        "Notes" => "note-sticky",
        "Photos" => "image",
        "Reading" => "book",
        "Security" => "shield-check",
        "Smart home" => "house",
        "Tools" => "wrench",
        "Websites" => "browser",
        _ => "grid-2",
    }
}

fn categories(services: &[StoreService]) -> Vec<String> {
    let mut categories: Vec<String> = Vec::new();
    for service in services {
        if !categories.contains(&service.category) {
            categories.push(service.category.clone());
        }
    }
    categories
}

/// The services Discover leads with: the first from each of the catalog's first three categories.
fn leading(services: &[StoreService]) -> Vec<StoreService> {
    categories(services)
        .iter()
        .take(3)
        .filter_map(|category| services.iter().find(|s| &s.category == category).cloned())
        .collect()
}

fn count(n: usize) -> String {
    if n == 1 { "1 service".into() } else { format!("{n} services") }
}

pub fn art(service: &StoreService, size: f32, theme: &Theme, cx: &mut Context<Store>) -> AnyElement {
    let glyph = service.icon_style.as_deref() == Some("glyph");
    let theme = theme.with_icons(IconPack::Duo);
    crate::dock::app_art(&service.name, Some(&service.icon), glyph, service.hue.as_deref(), size, &theme, cx)
}

pub fn named(service: &StoreService, line: String, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(service.name.clone()))
        .child(div().truncate().text_size(px(14.)).text_color(theme.mist).child(line))
}

fn listed(title: &str, detail: String, feature: Option<AnyElement>, rest: AnyElement, theme: &Theme, cx: &Context<Store>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_5()
        .children(LinuxApps::header(cx.entity_id(), title.to_owned(), Some(detail), theme, cx))
        .child(div().flex().flex_col().gap_3().children(feature).child(rest))
        .into_any_element()
}

impl Store {
    pub(super) fn services(&self, cx: &gpui::App) -> Vec<StoreService> {
        self.store.read(cx).data.as_ref().map(|s| s.services.clone()).unwrap_or_default()
    }

    pub(super) fn updates(&self, cx: &gpui::App) -> Vec<(StoreService, StoreVersion)> {
        self.services(cx)
            .into_iter()
            .filter_map(|service| {
                let installed = self.installed(&service.id, cx)?;
                let update = update_for(&service.versions, installed.version.as_deref())?.clone();
                Some((service, update))
            })
            .collect()
    }

    pub(super) fn query(&self, cx: &gpui::App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    pub(super) fn found(&self, cx: &gpui::App) -> Vec<StoreService> {
        let query = self.query(cx);
        self.services(cx)
            .into_iter()
            .filter(|s| format!("{} {} {}", s.name, s.tagline, s.category).to_lowercase().contains(&query))
            .collect()
    }

    pub(super) fn searched(&mut self, cx: &mut Context<Self>) {
        if !self.desktop(cx) && !self.query(cx).is_empty() {
            self.detail = None;
            sidebar::show(cx.entity_id(), "Search", cx);
            sidebar::to_top(cx.entity_id(), cx);
        }
        cx.notify();
    }

    pub(super) fn service_title(&self, cx: &gpui::App) -> SharedString {
        match self.detail.as_ref().and_then(|d| self.find(&d.id, cx)) {
            Some(service) => service.name.into(),
            None => self.list_title(cx),
        }
    }

    /// The title of the page that a service's own page goes back to.
    pub(super) fn list_title(&self, cx: &gpui::App) -> SharedString {
        if self.desktop(cx) {
            "Services".into()
        } else if self.query(cx).is_empty() {
            self.page.title()
        } else {
            "Search".into()
        }
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        self.search.update(cx, |field, cx| field.set_value("", cx));
        self.detail = None;
        sidebar::to_top(owner, cx);
        sidebar::show(owner, page.title(), cx);
        self.page = page;
        cx.notify();
    }

    pub(super) fn service_nav(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let owner = cx.entity_id();
        let searching = !self.query(cx).is_empty();
        let item = |page: Page, glyph: &'static str, cx: &mut Context<Self>| {
            nav_item(owner, page.title(), glyph, !searching && self.page == page, theme, cx)
                .on_click(cx.listener(move |this, _, _, cx| this.go(page.clone(), cx)))
                .into_any_element()
        };
        let library = item(Page::Library, "grid-2", cx);
        let mut nav = vec![
            item(Page::Discover, "compass", cx),
            counted(library, self.updates(cx).len(), theme),
        ];
        let categories = categories(&self.services(cx));
        if !categories.is_empty() {
            nav.push(sidebar_label("Categories", theme));
        }
        for name in categories {
            let glyph = glyph(&name);
            nav.push(item(Page::Category(name), glyph, cx));
        }
        nav
    }

    /// The search field for the window's header.
    pub(super) fn service_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity_id();
        let narrow = sidebar::stacked(owner, cx);
        let filtering = !self.query(cx).is_empty();
        let field = sidebar::search_field(owner, &self.search, filtering, 0., 0., cx);
        div()
            .flex()
            .w_full()
            .when(narrow, |el| el.justify_end())
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(field.width))
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        if this.search.focus_handle(cx).is_focused(window) {
                            window.blur(cx);
                        }
                    }))
                    .child(sidebar::search_box(owner, &self.search, &field, window, cx)),
            )
            .into_any_element()
    }

    pub(super) fn services_page(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let error = store.error.as_ref().map(error_text);
        let empty = store.data.as_ref().is_some_and(|s| s.services.is_empty());
        let note = |text: &'static str| div().text_color(theme.mist).child(text).into_any_element();
        let body = if !self.query(cx).is_empty() {
            let found = self.found(cx);
            let results = if found.is_empty() { note("No services match.") } else { self.grid(&found, theme, cx) };
            listed("Search", count(found.len()), None, results, theme, cx)
        } else {
            match &self.page {
                Page::Library => self.library(theme, cx),
                _ if empty => note("There are no services to install yet."),
                Page::Discover => self.discover(theme, cx),
                Page::Category(name) => {
                    let services: Vec<_> = self.services(cx).into_iter().filter(|s| &s.category == name).collect();
                    let feature = services.first().map(|s| self.feature(s, theme, cx));
                    let rest = self.grid(services.get(1..).unwrap_or_default(), theme, cx);
                    listed(name, count(services.len()), feature, rest, theme, cx)
                }
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(error.map(|e| problem(e, theme)))
            .child(body)
            .into_any_element()
    }

    fn discover(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let services = self.services(cx);
        let leading = leading(&services);
        let Some((first, rest)) = leading.split_first() else {
            return div().into_any_element();
        };
        let wide = self.content >= 720.;
        let feature = self.feature(first, theme, cx);
        let spotlights: Vec<AnyElement> = rest.iter().map(|s| self.spotlight(s, theme, cx)).collect();
        div()
            .flex()
            .flex_col()
            .gap_10()
            .child(
                div()
                    .grid()
                    .grid_cols(if wide { 4 } else { 1 })
                    .gap_3()
                    .child(div().when(wide, |el| el.col_span(3)).min_w_0().child(feature))
                    .child(div().flex().flex_col().gap_3().min_w_0().children(spotlights)),
            )
            .child(section("All services", None, self.grid(&services, theme, cx)))
            .into_any_element()
    }

    fn feature(&self, service: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let wide = self.content >= 720.;
        let solid = if theme.dark { theme.card } else { theme.accent.color.mix_oklab(7., theme.panel) };
        let target = service.clone();
        let words = div()
            .flex()
            .flex_col()
            .gap_1()
            .max_w(px(400.))
            .child(div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(theme.mist).child("Editor’s pick"))
            .child(display(30., 34.).child(service.tagline.clone()))
            .child(div().pt_1().text_color(theme.mist).line_clamp(4).child(service.description.clone()));
        let name = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .text_size(px(18.))
                    .line_height(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(service.name.clone()),
            )
            .child(div().flex().pt_2().child(self.action(service, theme, cx)));
        div()
            .id("feature")
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.open(&target, cx)))
            .flex()
            .items_center()
            .gap_6()
            .h(px(FEATURE_HEIGHT))
            .p_5()
            .rounded_2xl()
            .bg(solid)
            .child(
                div().flex().flex_col().flex_1().min_w_0().h_full().child(words).child(
                    div()
                        .mt_auto()
                        .flex()
                        .items_center()
                        .gap_4()
                        .when(!wide, |el| el.child(art(service, 78., theme, cx)))
                        .child(name),
                ),
            )
            .when(wide, |el| el.child(div().flex_none().px_6().child(art(service, 176., theme, cx))))
            .into_any_element()
    }

    fn spotlight(&self, service: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let kicker = div()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.mist)
            .child(service.category.clone());
        self.opens(format!("spotlight-{}", service.id), service, theme.card_hover, cx)
            .flex()
            .flex_col()
            .min_w_0()
            .h(px(152.))
            .p_4()
            .rounded_2xl()
            .bg(theme.card)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(art(service, 40., theme, cx))
                    .child(self.action(service, theme, cx)),
            )
            .child(
                div()
                    .mt_auto()
                    .flex()
                    .flex_col()
                    .child(kicker)
                    .child(div().flex().child(named(service, service.tagline.clone(), theme))),
            )
            .into_any_element()
    }

    fn library(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut installing = Vec::new();
        let mut installed = Vec::new();
        for service in self.services(cx) {
            if self.installed(&service.id, cx).is_some() {
                installed.push(service);
            } else if self.busy(&service.id, cx) {
                installing.push(service);
            }
        }
        let updates = self.updates(cx);
        let detail = (!installed.is_empty()).then(|| count(installed.len()));
        let mut page = div().flex().flex_col().gap_10().children(LinuxApps::header(cx.entity_id(), "Library", detail, theme, cx));
        if installing.is_empty() && installed.is_empty() {
            let loaded = self.apps.read(cx).data.is_some();
            return page
                .when(loaded, |el| el.child(div().text_color(theme.mist).child("Services you install show up here.")))
                .into_any_element();
        }
        if !updates.is_empty() {
            page = page.child(self.updates_card(updates, theme, cx));
        }
        for (title, services) in [("Installing", installing), ("Installed", installed)] {
            if !services.is_empty() {
                let rows = services.iter().map(|s| self.row(s, theme, cx)).collect();
                page = page.child(section(title, None, LinuxApps::rows(rows, theme)));
            }
        }
        page.into_any_element()
    }

    pub(super) fn updates_card(
        &self,
        updates: Vec<(StoreService, StoreVersion)>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let running = self.pending.contains("update-all") || updates.iter().any(|(s, _)| self.busy(&s.id, cx));
        let mut stack = div().flex().flex_none();
        for (i, (service, _)) in updates.iter().take(4).enumerate() {
            stack = stack.child(div().when(i > 0, |el| el.ml(px(-8.))).child(art(service, 40., theme, cx)));
        }
        let names = match updates.as_slice() {
            [(a, _), (b, _)] => format!("{} and {}", a.name, b.name),
            [(a, _), (b, _), rest @ ..] => format!("{}, {} and {} more", a.name, b.name, rest.len()),
            _ => updates.iter().map(|(s, _)| s.name.clone()).collect(),
        };
        let one = updates.len() == 1;
        let title = if one { "1 update".to_owned() } else { format!("{} updates", updates.len()) };
        let update = button("update-all", if one { "Update" } else { "Update all" }, Variant::Primary, Size::Default, theme)
            .disabled(running)
            .when(!running, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| match updates.as_slice() {
                    [(service, update)] => this.switch_to(service, update.version.clone(), None, cx),
                    _ => this.update_all(updates.clone(), cx),
                }))
            });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_5()
                    .py_4()
                    .rounded_2xl()
                    .bg(theme.card)
                    .child(stack)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_size(px(14.)).text_color(theme.mist).truncate().child(names)),
                    )
                    .child(update),
            )
            .children(self.problems.get("update-all").cloned().map(|p| problem(p, theme)))
            .into_any_element()
    }

    fn row(&self, service: &StoreService, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.installed(&service.id, cx);
        let version = installed.as_ref().and_then(|i| i.version.clone());
        let update = update_for(&service.versions, version.as_deref()).map(|u| u.version.clone());
        let outdated = update.is_some() && !self.busy(&service.id, cx);
        let line = match (&installed, version, update) {
            (None, ..) => service.tagline.clone(),
            (_, Some(version), Some(update)) => format!("Version {version} · {update} available"),
            (_, Some(version), None) => format!("Version {version}"),
            (_, None, _) => "Installed from your own compose file".into(),
        };
        let url = installed.filter(|_| outdated).and_then(|i| self.url(service, &i, cx));
        let open = url.map(|url| {
            button(SharedString::from(format!("row-open-{}", service.id)), "Open", Variant::Secondary, Size::Small, theme)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&url);
                })
        });
        self.opens(format!("row-{}", service.id), service, theme.hover, cx)
            .flex()
            .items_center()
            .gap_3()
            .mx(px(-8.))
            .px_2()
            .rounded_xl()
            .child(art(service, 40., theme, cx))
            .child(named(service, line, theme))
            .child(div().flex().flex_none().items_start().gap_2().child(self.action(service, theme, cx)).children(open))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(id: &str, category: &str) -> StoreService {
        serde_json::from_value(serde_json::json!({ "id": id, "name": id, "category": category, "compose": "" })).unwrap()
    }

    #[test]
    fn discover_leads_with_different_categories() {
        let services =
            [("a", "Files"), ("b", "Files"), ("c", "Chat"), ("d", "Notes"), ("e", "Tools")].map(|(id, of)| service(id, of));
        let ids: Vec<_> = leading(&services).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["a", "c", "d"]);
        assert!(leading(&[]).is_empty());
    }

    #[test]
    fn category_icons_exist() {
        for category in [
            "Chat", "Developer", "Files", "Internet", "Music & video", "Notes", "Photos", "Reading", "Security",
            "Smart home", "Tools", "Websites", "Other",
        ] {
            assert!(crate::icon_set::has(glyph(category)), "{category}");
        }
    }
}
