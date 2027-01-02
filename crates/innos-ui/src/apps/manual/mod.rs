mod contents;
mod pictures;
mod search;
mod text;

use std::{cell::Cell, ops::Range, rc::Rc, sync::OnceLock, time::Duration};

use gpui::{
    AnyElement, AnyView, App, AppContext, ClipboardItem, Context, Entity, EntityId, FontStyle, FontWeight, HighlightStyle, ImageSource,
    InteractiveElement, InteractiveText, IntoElement, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement,
    Styled, StyledText, WeakEntity, Window, canvas, div, img, point, prelude::FluentBuilder, px, relative,
};

use self::{
    contents::{Edition, Page},
    text::{Block, Document, Passage, Rich, Style},
};
use crate::{
    MONO,
    apps::sidebar::{self, nav_item, sidebar_heading, split_with},
    data,
    measure::Width,
    parts::tabular,
    theme::Theme,
    widgets::{TextInput, icon, icon_button},
    wm::BAR,
};

const MEASURE: f32 = 700.0;

pub struct Manual {
    /// The compositor's window it's in, if it's in one.
    window: Option<u32>,
    status:Entity<data::Query<data::Status>>,
    page: &'static str,
    route: Option<String>,
    shown: Option<(Edition, &'static str, Rc<Document>)>,
    jump: Rc<Cell<Option<String>>>,
    search: Entity<TextInput>,
    index: Option<(Edition, Vec<Passage>)>,
    listing: bool,
    active: usize,
    results_scroll: ScrollHandle,
    width: Width,
    copied: Option<usize>,
}

/// What's in the manual about `query`, as titles with what they say and where they are.
pub fn find(query: &str, most: usize, cx: &App) -> Vec<(String, String, String)> {
    static DESKTOP: OnceLock<Vec<Passage>> = OnceLock::new();
    static SERVER: OnceLock<Vec<Passage>> = OnceLock::new();
    let Some(status) = data::query_ref::<data::Status>(cx) else { return Vec::new() };
    let (edition, index) = if status.server { (Edition::Server, &SERVER) } else { (Edition::Desktop, &DESKTOP) };
    let index = index.get_or_init(|| edition.pages().flat_map(|p| text::passages(p.slug, p.source)).collect());
    text::search(index, query)
        .into_iter()
        .take(most)
        .map(|(passage, excerpt)| match &passage.heading {
            Some((name, slug)) => (name.clone(), excerpt, format!("{}#{slug}", passage.page)),
            None => (passage.title.clone(), excerpt, passage.page.to_owned()),
        })
        .collect()
}

/// The manual, and the search field for its window's bar.
pub fn open(window: Option<u32>, route: &str, cx: &mut App) -> (AnyView, AnyView) {
    let manual = cx.new(|cx| Manual { window, ..Manual::new(route, cx) });
    sidebar::searches(manual.entity_id(), cx);
    let bar = cx.new(|cx| search::SearchBar::new(manual.clone(), cx));
    (manual.into(), bar.into())
}

impl Manual {
    pub fn new(route: &str, cx: &mut Context<Self>) -> Self {
        let status = data::watch::<data::Status, _>(cx);
        let search = search::field(cx);
        Self {
            window: None,
            status,
            page: "welcome",
            route: Some(route.to_owned()).filter(|r| !r.is_empty()),
            shown: None,
            jump: Rc::default(),
            search,
            index: None,
            listing: false,
            active: 0,
            results_scroll: ScrollHandle::new(),
            width: Width::default(),
            copied: None,
        }
    }

    /// A machine that can't say what it is still gets a manual, since that's when it's needed most.
    fn edition(&self, cx: &App) -> Option<Edition> {
        let status = self.status.read(cx);
        let desktop = match &status.data {
            Some(status) => !status.server,
            None if status.error.is_some() => crate::place::desktop() || crate::compositor::present(cx),
            None => return None,
        };
        Some(if desktop { Edition::Desktop } else { Edition::Server })
    }

    fn go(&mut self, page: &'static Page, heading: Option<String>, cx: &mut Context<Self>) {
        if self.window.is_some() {
            crate::compositor::send_as(self.window, serde_json::json!({ "type": "route", "route": page.slug }), cx);
        }
        self.page = page.slug;
        self.copied = None;
        self.jump.set(heading);
        sidebar::show(cx.entity_id(), page.title(), cx);
        sidebar::to_top(cx.entity_id(), cx);
        cx.notify();
    }

    pub fn show(&mut self, route: &str, cx: &mut Context<Self>) {
        self.listing = false;
        self.route = Some(route.to_owned());
        cx.notify();
    }

    fn follow(&mut self, link: &str, cx: &mut Context<Self>) {
        if link.contains("://") {
            cx.open_url(link);
            return;
        }
        let (file, heading) = link.split_once('#').map_or((link, None), |(f, h)| (f, Some(h.to_owned())));
        let slug = if file.is_empty() { self.page } else { file.trim_end_matches(".md") };
        if let Some(page) = self.edition(cx).and_then(|e| e.page(slug)) {
            self.go(page, heading, cx);
        }
    }

    fn copy(&mut self, id: usize, code: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        self.copied = Some(id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            crate::poll::wait(Duration::from_secs(2), cx).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied == Some(id) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn nav(&self, edition: Edition, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut nav = Vec::new();
        for (i, section) in edition.sections().iter().enumerate() {
            nav.push(sidebar_heading(section.name, i == 0, theme));
            nav.extend(section.pages.iter().map(|page| {
                nav_item(cx.entity_id(), page.name, page.glyph, self.page == page.slug, theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.go(page, None, cx)))
                    .into_any_element()
            }));
        }
        nav
    }
}

impl Render for Manual {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let Some(edition) = self.edition(cx) else { return div() };
        if let Some(route) = self.route.take() {
            self.follow(&route, cx);
            let owner = cx.entity_id();
            cx.defer(move |cx| cx.notify(owner));
        }
        if edition.page(self.page).is_none() {
            self.page = "welcome";
        }
        let current = (edition, self.page);
        if self.shown.as_ref().is_none_or(|(e, p, _)| (*e, *p) != current) {
            let source = edition.page(self.page).map_or("", |p| p.source);
            self.shown = Some((edition, self.page, Rc::new(text::read(source))));
        }
        let document = self.shown.as_ref().map(|(.., d)| d.clone()).expect("read above");
        let nav = self.nav(edition, &theme, cx);
        let mut pen = Pen {
            theme,
            page: self.page,
            next: 0,
            jump: self.jump.clone(),
            copied: self.copied,
            owner: cx.entity_id(),
            manual: cx.entity().downgrade(),
        };
        let body = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(MEASURE))
            .when(sidebar::stacked(cx.entity_id(), cx), |el| el.mx_auto())
            .pb_4()
            .children(document.blocks.iter().map(|b| pen.block(b)).collect::<Vec<_>>())
            .children(edition.after(self.page).map(|next| {
                let hover = theme.card_hover;
                div()
                    .id("next")
                    .flex()
                    .items_center()
                    .gap_4()
                    .mt_10()
                    .p_4()
                    .rounded_2xl()
                    .bg(theme.card)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(icon(next.glyph).size_4().flex_none().text_color(theme.primary))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(13.)).text_color(theme.mist).child("Next"))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(next.name)),
                    )
                    .child(icon("arrow-right").size_4().flex_none().text_color(theme.mist))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(next, None, cx)))
            }))
            .into_any_element();
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .relative()
            .child(self.width.probe(cx.entity_id()))
            .child(split_with(cx.entity_id(), "manual", nav, body, false, &theme, cx))
    }
}

struct Pen {
    theme: Theme,
    page: &'static str,
    next: usize,
    jump: Rc<Cell<Option<String>>>,
    copied: Option<usize>,
    owner: EntityId,
    manual: WeakEntity<Manual>,
}

impl Pen {
    fn id(&mut self) -> usize {
        self.next += 1;
        self.next
    }

    /// Text with keys in it, laid out a word at a time so each key can be drawn as a key.
    fn keys(&self, rich: &Rich) -> AnyElement {
        let theme = &self.theme;
        let mut line = div().flex().flex_wrap().items_center();
        let mut at = 0;
        let plain = Style::default();
        let mut parts: Vec<(&str, Style)> = Vec::new();
        for (range, style) in &rich.spans {
            parts.push((&rich.text[at..range.start], plain));
            parts.push((&rich.text[range.clone()], *style));
            at = range.end;
        }
        parts.push((&rich.text[at..], plain));
        for (text, style) in parts {
            if style.key {
                line = line.child(
                    div()
                        .flex()
                        .flex_none()
                        .min_w(px(24.))
                        .h(px(22.))
                        .px(px(7.))
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .border_1()
                        .border_b_2()
                        .border_color(theme.foreground.alpha(0.16))
                        .bg(theme.panel)
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(text.to_owned()),
                );
                continue;
            }
            for word in text.split_inclusive(' ') {
                let spaced = word.ends_with(' ');
                line = line.child(
                    div()
                        .flex_none()
                        .when(style.strong, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .when(spaced, |el| el.mr(px(4.5)))
                        .child(word.trim_end().to_owned()),
                );
            }
        }
        line.into_any_element()
    }

    fn rich(&mut self, rich: &Rich) -> AnyElement {
        if rich.spans.iter().any(|(_, s)| s.key) {
            return self.keys(rich);
        }
        let theme = &self.theme;
        let highlights: Vec<(Range<usize>, HighlightStyle)> = rich
            .spans
            .iter()
            .map(|(range, style)| {
                let look = HighlightStyle {
                    color: match () {
                        _ if style.link => Some(theme.primary.into()),
                        _ if style.code => Some(theme.foreground.into()),
                        _ => None,
                    },
                    font_weight: match () {
                        _ if style.strong => Some(FontWeight::SEMIBOLD),
                        _ if style.link => Some(FontWeight::MEDIUM),
                        _ => None,
                    },
                    font_style: style.emphasis.then_some(FontStyle::Italic),
                    ..Default::default()
                };
                (range.clone(), look)
            })
            .collect();
        let mono: Vec<(Range<usize>, SharedString)> =
            rich.spans.iter().filter(|(_, s)| s.code).map(|(r, _)| (r.clone(), MONO.into())).collect();
        let text = StyledText::new(rich.text.clone()).with_highlights(highlights).with_font_family_overrides(mono);
        if rich.links.is_empty() {
            return text.into_any_element();
        }
        let (ranges, urls): (Vec<_>, Vec<_>) = rich.links.iter().cloned().unzip();
        let manual = self.manual.clone();
        let n = self.id();
        let id = SharedString::from(format!("{}-{n}", self.page));
        InteractiveText::new(id, text)
            .on_click(ranges, move |i, _, cx: &mut App| {
                let _ = manual.update(cx, |this, cx| this.follow(&urls[i], cx));
            })
            .into_any_element()
    }

    fn mark(&self, slug: String) -> impl IntoElement + use<> {
        let (jump, owner) = (self.jump.clone(), self.owner);
        canvas(
            move |bounds, window, _| {
                let wanted = jump.take();
                if wanted.as_ref() != Some(&slug) {
                    jump.set(wanted);
                    return;
                }
                window.on_next_frame(move |window, cx| {
                    let Some(scroll) = sidebar::scroll(owner, cx) else { return };
                    let offset = scroll.offset();
                    let down = bounds.top() - scroll.bounds().top() - px(BAR + 12.);
                    let y = (offset.y - down).max(-scroll.max_offset().y).min(px(0.));
                    scroll.set_offset(point(offset.x, y));
                    window.refresh();
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .size_0()
    }

    fn block(&mut self, block: &Block) -> AnyElement {
        let theme = self.theme;
        match block {
            Block::Heading { large, text, slug } => div()
                .relative()
                .pt(px(if *large { 32. } else { 24. }))
                .text_size(px(if *large { 20. } else { 17. }))
                .line_height(px(26.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(self.mark(slug.clone()))
                .child(self.rich(text))
                .into_any_element(),
            Block::Paragraph(text) => self.paragraph(text).pt_3().into_any_element(),
            Block::List { first, items } => {
                let items: Vec<AnyElement> = items
                    .iter()
                    .enumerate()
                    .map(|(i, blocks)| {
                        let mark = match first {
                            Some(first) => div()
                                .font_features(tabular())
                                .text_color(theme.mist)
                                .child(format!("{}.", first + i as u64)),
                            None => div()
                                .flex()
                                .h(px(26.))
                                .items_center()
                                .child(div().ml(px(4.)).size(px(5.)).rounded_full().bg(theme.mist)),
                        };
                        let mut body = div().flex().flex_col().flex_1().min_w_0();
                        for (n, block) in blocks.iter().enumerate() {
                            body = body.child(match block {
                                Block::Paragraph(text) => {
                                    self.paragraph(text).when(n > 0, |el| el.pt_2()).into_any_element()
                                }
                                block => self.block(block),
                            });
                        }
                        div()
                            .flex()
                            .text_size(px(16.))
                            .line_height(px(26.))
                            .child(mark.flex_none().w(px(24.)))
                            .child(body)
                            .into_any_element()
                    })
                    .collect();
                div().flex().flex_col().gap(px(6.)).pt_3().children(items).into_any_element()
            }
            Block::Picture { file, .. } => {
                let Some((image, (width, height))) = pictures::get(file) else { return div().into_any_element() };
                div()
                    .mt_4()
                    .mb_1()
                    .w_full()
                    .max_w(px(width as f32 / 2.))
                    .rounded_2xl()
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.outline)
                    .map(|mut el| {
                        el.style().aspect_ratio = Some(width as f32 / height as f32);
                        el
                    })
                    .child(img(ImageSource::Image(image)).size_full().rounded_2xl())
                    .into_any_element()
            }
            Block::Code(code) => {
                let id = self.id();
                let manual = self.manual.clone();
                let copied = self.copied == Some(id);
                let copy = code.clone();
                div()
                    .flex()
                    .items_start()
                    .mt_4()
                    .mb_1()
                    .rounded_2xl()
                    .bg(theme.card)
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-code-{id}", self.page)))
                            .flex_1()
                            .min_w_0()
                            .overflow_x_scroll()
                            .py_4()
                            .ml_4()
                            .font_family(MONO)
                            .text_size(px(14.))
                            .line_height(px(22.))
                            .whitespace_nowrap()
                            .child(div().flex().flex_col().children(code.split('\n').map(|line| {
                                let line = if line.is_empty() { " ".to_owned() } else { line.to_owned() };
                                div().flex_none().child(line)
                            }))),
                    )
                    .child(
                        div().flex_none().p_2().child(
                            icon_button(("copy", id), if copied { "check" } else { "copy" }, &theme).on_click(
                                move |_, _, cx| {
                                    let _ = manual.update(cx, |this, cx| this.copy(id, copy.clone(), cx));
                                },
                            ),
                        ),
                    )
                    .into_any_element()
            }
            Block::Table { head, rows } => {
                let widths = widths(head, rows);
                let mut table = div()
                    .flex()
                    .flex_col()
                    .mt_4()
                    .mb_1()
                    .px_4()
                    .py_1()
                    .rounded_2xl()
                    .bg(theme.card)
                    .text_size(px(15.))
                    .line_height(px(23.));
                let head = Some(head).filter(|cells| cells.iter().any(|c| !c.text.is_empty()));
                let all = head.map(|h| (h, true)).into_iter().chain(rows.iter().map(|r| (r, false)));
                for (n, (cells, top)) in all.enumerate() {
                    let mut row = div()
                        .flex()
                        .gap_4()
                        .py(px(10.))
                        .when(n > 0, |el| el.border_t_1().border_color(theme.border));
                    if top {
                        row = row.text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.mist);
                    }
                    for (cell, width) in cells.iter().zip(&widths) {
                        let cell = self.rich(cell);
                        row = row.child(div().flex_basis(relative(*width)).flex_shrink(1.).min_w_0().child(cell));
                    }
                    table = table.child(row);
                }
                table.into_any_element()
            }
        }
    }

    fn paragraph(&mut self, text: &Rich) -> gpui::Div {
        div().w_full().text_size(px(16.)).line_height(px(26.)).child(self.rich(text))
    }
}

fn widths(head: &[Rich], rows: &[Vec<Rich>]) -> Vec<f32> {
    let longest = |i: usize| {
        let cells = rows.iter().filter_map(|r| r.get(i)).chain(head.get(i));
        cells.map(|c| c.text.chars().count()).max().unwrap_or(0).clamp(12, 48) as f32
    };
    let all: Vec<f32> = (0..head.len()).map(longest).collect();
    let total: f32 = all.iter().sum();
    all.into_iter().map(|w| w / total).collect()
}

#[cfg(test)]
mod tests;
