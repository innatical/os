use std::collections::HashMap;

use gpui::{
    AnyElement, App, EntityId, FontWeight, Global, InteractiveElement, IntoElement, ParentElement,
    Pixels, Point, SharedString, Stateful, Styled, div, prelude::FluentBuilder, px,
};

use crate::{
    sticky::sticky,
    theme::Theme,
    widgets::icon,
    wm::{BAR, TRAVEL},
};

pub fn sidebar_item(
    name: impl Into<SharedString>,
    glyph: &str,
    current: bool,
    theme: &Theme,
) -> Stateful<gpui::Div> {
    let name: SharedString = name.into();
    let foreground = theme.foreground;
    div()
        .id(name.clone())
        .flex()
        .flex_none()
        .min_w_0()
        .items_center()
        .gap_3()
        .px(px(14.))
        .py_2()
        .rounded_full()
        .text_size(px(16.))
        .whitespace_nowrap()
        .cursor_pointer()
        .when(current, |el| {
            el.bg(theme.primary.mix_oklch(12.0, theme.panel))
                .text_color(theme.foreground)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!current, |el| {
            el.text_color(theme.mist)
                .font_weight(FontWeight::MEDIUM)
                .hover(move |s| s.text_color(foreground))
        })
        .child(icon(glyph).size_4().flex_none().text_color(if current {
            theme.primary
        } else {
            theme.mist
        }))
        .child(div().overflow_hidden().text_ellipsis().child(name))
}

pub const STACK: f32 = 640.0;

#[derive(Default)]
struct Stacks(HashMap<EntityId, Stack>);

impl Global for Stacks {}

#[derive(Default)]
struct Stack {
    narrow: bool,
    page: Option<SharedString>,
    shown: bool,
    list: Point<Pixels>,
}

pub fn show(owner: EntityId, title: impl Into<SharedString>, cx: &mut App) {
    cx.default_global::<Stacks>().0.entry(owner).or_default().page = Some(title.into());
}

pub fn back(owner: EntityId, cx: &mut App) {
    if let Some(stack) = cx.default_global::<Stacks>().0.get_mut(&owner) {
        stack.page = None;
    }
    cx.notify(owner);
}

pub fn retitle(owner: EntityId, title: Option<SharedString>, cx: &mut App) {
    let Some(stack) = cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)) else {
        return;
    };
    if stack.page.is_none() || stack.page == title {
        return;
    }
    cx.global_mut::<Stacks>().0.get_mut(&owner).unwrap().page = title;
    cx.defer(move |cx| cx.notify(owner));
}

pub(crate) fn layout(owner: EntityId, width: f32, scroll: &gpui::ScrollHandle, cx: &mut App) -> Option<SharedString> {
    let stack = cx.default_global::<Stacks>().0.entry(owner).or_default();
    stack.narrow = width < STACK;
    let page = stack.page.clone().filter(|_| stack.narrow);
    if page.is_some() != stack.shown {
        stack.shown = page.is_some();
        if stack.shown {
            stack.list = scroll.offset();
            scroll.set_offset(Point::default());
        } else {
            scroll.set_offset(stack.list);
        }
    }
    page
}

pub(crate) fn forget(owner: EntityId, cx: &mut App) {
    if let Some(stacks) = cx.try_global::<Stacks>()
        && stacks.0.contains_key(&owner)
    {
        cx.global_mut::<Stacks>().0.remove(&owner);
    }
}

fn listing(owner: EntityId, cx: &App) -> bool {
    cx.try_global::<Stacks>()
        .and_then(|s| s.0.get(&owner))
        .is_some_and(|s| s.narrow && s.page.is_none())
}

pub fn nav_item(
    owner: EntityId,
    name: impl Into<SharedString>,
    glyph: &str,
    current: bool,
    theme: &Theme,
    cx: &App,
) -> Stateful<gpui::Div> {
    let listing = listing(owner, cx);
    sidebar_item(name, glyph, current && !listing, theme).when(listing, |el| {
        el.relative().pr(px(40.)).child(
            div()
                .absolute()
                .right(px(14.))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(icon("chevron-right").size_3().text_color(theme.mist)),
        )
    })
}

pub fn split(owner: EntityId, sidebar: Vec<AnyElement>, body: AnyElement, theme: &Theme, cx: &App) -> AnyElement {
    split_with(owner, sidebar, body, true, theme, cx)
}

/// Like [`split`], but the body sits straight on the window instead of on a sheet when `sheet` is false.
pub fn split_with(
    owner: EntityId,
    sidebar: Vec<AnyElement>,
    body: AnyElement,
    sheet: bool,
    theme: &Theme,
    cx: &App,
) -> AnyElement {
    let (narrow, open) = cx
        .try_global::<Stacks>()
        .and_then(|s| s.0.get(&owner))
        .map_or((false, false), |s| (s.narrow, s.page.is_some()));
    if narrow && !open {
        return div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .gap_1()
            .ml(px(-14.))
            .children(sidebar)
            .into_any_element();
    }
    let panel = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .when(sheet, |el| el.mr(px(-8.)).rounded(px(14.)).bg(theme.sheet).p_4())
        .when(!sheet, |el| el.pb_4())
        .child(body);
    if narrow {
        return div().flex().flex_grow(1.).when(sheet, |el| el.ml(px(-8.))).child(panel).into_any_element();
    }
    div()
        .flex()
        .flex_grow(1.)
        .gap_x_3()
        .child(
            div().flex_none().self_start().ml(px(-14.)).child(sticky(
                "sidebar",
                div().flex().flex_col().gap_1().w(px(176.)).pb_4().children(sidebar),
                BAR + 6.0,
                TRAVEL,
            )),
        )
        .child(panel)
        .into_any_element()
}

pub fn sidebar_label(text: &'static str, theme: &Theme) -> AnyElement {
    sidebar_heading(text, false, theme)
}

pub fn sidebar_heading(text: &'static str, first: bool, theme: &Theme) -> AnyElement {
    div()
        .px(px(14.))
        .when(!first, |el| el.pt(px(14.)))
        .pb_1()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.mist)
        .child(text.to_uppercase())
        .into_any_element()
}
