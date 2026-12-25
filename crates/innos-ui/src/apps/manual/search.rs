use gpui::{
    AnyElement, App, AppContext, BoxShadow, Context, Entity, Focusable, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::{Manual, contents::Page, text};
use crate::{
    apps::sidebar,
    color::Color,
    input::{Down, Up},
    theme::Theme,
    widgets::{TextInput, icon},
};

pub struct Found {
    pub page: &'static Page,
    pub heading: Option<(String, String)>,
    pub excerpt: String,
}

pub struct SearchBar {
    manual: Entity<Manual>,
}

impl SearchBar {
    pub fn new(manual: Entity<Manual>, cx: &mut Context<Self>) -> Self {
        cx.observe(&manual, |_, _, cx| cx.notify()).detach();
        Self { manual }
    }
}

impl Render for SearchBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.manual.update(cx, |manual, cx| manual.search_bar(window, cx));
        div().flex_1().min_w_0().child(bar)
    }
}

pub fn field(cx: &mut Context<Manual>) -> Entity<TextInput> {
    let search = cx.new(|cx| TextInput::new(cx).placeholder("Search the manual").leading("magnifying-glass").height(36.));
    let this = cx.entity().downgrade();
    search.update(cx, |field, _| {
        let (submit, cancel) = (this.clone(), this.clone());
        field.on_change(move |_, cx| {
            let _ = this.update(cx, |this, cx| {
                this.listing = true;
                this.active = 0;
                this.results_scroll.set_offset(Default::default());
                cx.notify();
            });
        });
        field.on_submit(move |window, cx| {
            let _ = submit.update(cx, |this, cx| this.open_result(this.active, window, cx));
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
    search
}

impl Manual {
    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_owned()
    }

    fn showing(&self, cx: &App) -> bool {
        self.listing && self.query(cx).chars().count() >= 2
    }

    pub fn results(&mut self, cx: &App) -> Vec<Found> {
        let query = self.query(cx);
        let Some(edition) = self.edition(cx).filter(|_| query.chars().count() >= 2) else { return Vec::new() };
        if self.index.as_ref().is_none_or(|(e, _)| *e != edition) {
            let all = edition.pages().flat_map(|p| text::passages(p.slug, p.source)).collect();
            self.index = Some((edition, all));
        }
        let Some((_, passages)) = &self.index else { return Vec::new() };
        text::search(passages, &query)
            .into_iter()
            .filter_map(|(p, excerpt)| Some(Found { page: edition.page(p.page)?, heading: p.heading.clone(), excerpt }))
            .collect()
    }

    fn leave_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listing = false;
        if self.search.focus_handle(cx).is_focused(window) {
            window.blur(cx);
        }
        cx.notify();
    }

    pub fn open_result(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Found { page, heading, .. }) = self.results(cx).into_iter().nth(at) {
            self.leave_search(window, cx);
            self.go(page, heading.map(|(_, slug)| slug), cx);
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.results(cx).len();
        if count == 0 {
            return;
        }
        self.listing = true;
        self.active = (self.active.min(count - 1) as isize + by).rem_euclid(count as isize) as usize;
        self.results_scroll.scroll_to_item(self.active);
        cx.notify();
    }

    fn result(&self, at: usize, found: Found, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Found { page, heading, excerpt } = found;
        let name: SharedString = match heading {
            Some((heading, _)) => format!("{} › {heading}", page.name).into(),
            None => page.title().into(),
        };
        div()
            .id(("result", at))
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
            .on_click(cx.listener(move |this, _, window, cx| this.open_result(at, window, cx)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .size(px(40.))
                    .items_center()
                    .justify_center()
                    .rounded(px(12.))
                    .bg(theme.primary.alpha(0.12))
                    .child(icon(page.glyph).size_4().text_color(theme.primary)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(name))
                    .child(div().truncate().text_size(px(13.)).text_color(theme.mist).child(excerpt)),
            )
            .into_any_element()
    }

    fn popover(&mut self, window: &Window, theme: &Theme, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let results = self.results(cx);
        let none = results.is_empty();
        let mut list = div()
            .id("results")
            .flex()
            .flex_col()
            .max_h(px((f32::from(window.viewport_size().height) - 120.).clamp(160., 480.)))
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&self.results_scroll);
        for (at, found) in results.into_iter().enumerate() {
            list = list.child(self.result(at, found, theme, cx));
        }
        if none {
            let note = div().flex_none().px_3().py_2().text_size(px(14.)).text_color(theme.mist);
            list = list.child(note.child("Nothing in the manual matches."));
        }
        let shadow = BoxShadow::new(px(0.), px(20.), Color::BLACK.alpha(0.35).into()).blur_radius(px(40.));
        div()
            .id("search-popover")
            .occlude()
            .absolute()
            .overflow_hidden()
            .rounded(px(22.))
            .bg(theme.panel)
            .border_1()
            .border_color(theme.outline)
            .shadow(vec![shadow.spread_radius(px(-10.))])
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.leave_search(window, cx)))
            .child(list)
    }

    /// Looks and behaves like the Apps store's search field.
    fn search_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = *cx.global::<Theme>();
        let width = self.width.get() + 40.;
        let narrow = sidebar::stacked(cx.entity_id(), cx);
        let back = div().absolute().inset_0().rounded_full();
        let back = if sidebar::scrolled(cx.entity_id(), cx) {
            let (fill, edge, shade) = if theme.dark {
                (theme.line, theme.accent.soft.alpha(0.25), 0.45)
            } else {
                (theme.panel, theme.line, 0.14)
            };
            let shadow = BoxShadow::new(px(0.), px(4.), Color::BLACK.alpha(shade).into()).blur_radius(px(14.));
            back.bg(fill).border_1().border_color(edge).shadow(vec![shadow])
        } else {
            back.bg(theme.panel)
        };
        let field = (width - 360.).clamp(150., 420.);
        let list = 500_f32.min(width - 24.);
        let popover = self.showing(cx).then(|| {
            let popover = self.popover(window, &theme, cx).top(px(44.)).w(px(list));
            if narrow { popover.right(px(-116.)) } else { popover.left(px((field - list) / 2.)) }
        });
        div()
            .flex()
            .w_full()
            .map(|el| if narrow { el.justify_end() } else { el.justify_center().pl(px(30.)) })
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(field))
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
                    .child(back)
                    .child(self.search.clone())
                    .children(popover),
            )
            .into_any_element()
    }
}
