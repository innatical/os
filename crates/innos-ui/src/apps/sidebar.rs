use std::collections::HashMap;

use gpui::{
    AnyElement, App, CursorStyle, DispatchPhase, EntityId, FontWeight, Global, InteractiveElement, IntoElement,
    MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, SharedString, Stateful, Styled, canvas,
    div, prelude::FluentBuilder, px,
};

use crate::{
    prefs::{self, Prefs},
    sticky::sticky,
    theme::Theme,
    widgets::icon,
    wm::BAR,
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

pub const MIN_WIDTH: f32 = 176.0;
const MAX_WIDTH: f32 = 360.0;
const WIDTH: f32 = 224.0;
/// The space on each side of the sidebar, the same as around the sheet.
pub const GAP: f32 = 12.0;
/// How far the sidebar reaches into the window's 20px padding, leaving [`GAP`].
pub const OUTSET: f32 = 20.0 - GAP;
/// Where a window's title starts beside a sidebar, in line with its icons.
pub const TITLE: f32 = GAP + 14.0;

pub fn width(app: &str, cx: &App) -> f32 {
    cx.try_global::<Prefs>()
        .and_then(|p| p.sidebars.get(app).copied())
        .unwrap_or(WIDTH)
        .clamp(MIN_WIDTH, MAX_WIDTH)
}

#[derive(Default)]
struct Grip(Option<(SharedString, Pixels, f32)>);

impl Global for Grip {}

/// A handle filling the gap that starts `left` from the row's content edge, for dragging the sidebar wider.
pub fn grip(app: impl Into<SharedString>, left: f32, cx: &App) -> AnyElement {
    let app: SharedString = app.into();
    let dragging = cx.try_global::<Grip>().is_some_and(|g| g.0.is_some());
    div()
        .id("sidebar-grip")
        .absolute()
        .top_0()
        .bottom_0()
        .left(px(left + GAP / 2. - 6.))
        .w(px(12.))
        .cursor(CursorStyle::ResizeLeftRight)
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            cx.stop_propagation();
            cx.set_global(Grip(Some((app.clone(), event.position.x, width(&app, cx)))));
            window.refresh();
        })
        .when(dragging, |el| {
            el.child(
                canvas(
                    |_, _, _| {},
                    |_, _, window, _| {
                        window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                        window.on_mouse_event(|event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            let Some((app, grab, from)) = cx.try_global::<Grip>().and_then(|g| g.0.clone()) else {
                                return;
                            };
                            let to = (from + f32::from(event.position.x - grab)).clamp(MIN_WIDTH, MAX_WIDTH);
                            prefs::set_sidebar(&app, to, false, cx);
                            window.refresh();
                        });
                        window.on_mouse_event(|_: &MouseUpEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            let Some((app, ..)) = cx.try_global::<Grip>().and_then(|g| g.0.clone()) else {
                                return;
                            };
                            cx.set_global(Grip(None));
                            prefs::set_sidebar(&app, width(&app, cx), true, cx);
                            window.refresh();
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
        })
        .into_any_element()
}

#[derive(Default)]
struct Stacks(HashMap<EntityId, Stack>);

impl Global for Stacks {}

#[derive(Default)]
struct Stack {
    narrow: bool,
    beside: bool,
    page: Option<SharedString>,
    shown: bool,
    scroll: gpui::ScrollHandle,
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
    stack.scroll = scroll.clone();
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

/// Whether the window's content has scrolled under its header.
pub(crate) fn scrolled(owner: EntityId, cx: &App) -> bool {
    cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)).is_some_and(|s| {
        // The offset can briefly pass the end, or outlive a longer page.
        (-s.scroll.offset().y).min(s.scroll.max_offset().y) > px(4.)
    })
}

/// Starts a newly opened page at its top. A narrow window's list keeps its place, for going back to.
pub(crate) fn to_top(owner: EntityId, cx: &App) {
    if !listing(owner, cx) && let Some(scroll) = scroll(owner, cx) {
        scroll.set_offset(Point::default());
    }
}

/// How the window's content scrolls.
pub(crate) fn scroll(owner: EntityId, cx: &App) -> Option<gpui::ScrollHandle> {
    cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)).map(|s| s.scroll.clone())
}

pub(crate) fn forget(owner: EntityId, cx: &mut App) {
    if let Some(stacks) = cx.try_global::<Stacks>()
        && stacks.0.contains_key(&owner)
    {
        cx.global_mut::<Stacks>().0.remove(&owner);
    }
}

/// Whether the window's sidebar is showing next to its page.
pub(crate) fn beside(owner: EntityId, cx: &App) -> bool {
    cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)).is_some_and(|s| s.beside && !s.narrow)
}

fn mark(owner: EntityId) -> impl IntoElement {
    canvas(
        move |_, window, cx| {
            let stack = cx.default_global::<Stacks>().0.entry(owner).or_default();
            if !std::mem::replace(&mut stack.beside, true) {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Whether a narrow window is showing its sidebar instead of a page.
pub(crate) fn listing(owner: EntityId, cx: &App) -> bool {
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

pub fn split(
    owner: EntityId,
    app: &str,
    sidebar: Vec<AnyElement>,
    body: AnyElement,
    theme: &Theme,
    cx: &App,
) -> AnyElement {
    split_with(owner, app, sidebar, body, true, theme, cx)
}

/// Like [`split`], but the body sits straight on the window instead of on a sheet when `sheet` is false.
pub fn split_with(
    owner: EntityId,
    app: &str,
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
        .when(!sheet, |el| el.pb_4().when(!narrow, |el| el.mr(px(-OUTSET))))
        .child(body);
    if narrow {
        return div().flex().flex_grow(1.).when(sheet, |el| el.ml(px(-8.))).child(panel).into_any_element();
    }
    let width = width(app, cx);
    div()
        .relative()
        .flex()
        .flex_grow(1.)
        .gap_x(px(GAP))
        .child(mark(owner))
        .child(
            div().flex_none().self_start().ml(px(-OUTSET)).child(sticky(
                "sidebar",
                div().flex().flex_col().gap_1().w(px(width)).pb_4().children(sidebar),
                BAR,
                0.0,
            )),
        )
        .child(panel)
        .child(grip(app.to_owned(), width - OUTSET, cx))
        .into_any_element()
}

pub fn sidebar_label(text: &'static str, theme: &Theme) -> AnyElement {
    sidebar_heading(text, false, theme)
}

pub fn sidebar_heading(text: &'static str, first: bool, theme: &Theme) -> AnyElement {
    section_heading(text, first, None, theme)
}

/// A section's heading, with the button that adds to it at the right.
pub fn section_heading(text: &str, first: bool, add: Option<AnyElement>, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .px(px(14.))
        .when(!first, |el| el.pt(px(14.)))
        .pb_1()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.mist)
        .child(div().flex_1().min_w_0().truncate().child(text.to_uppercase()))
        .children(add)
        .into_any_element()
}

/// The button for a [`section_heading`].
pub fn heading_button(id: impl Into<SharedString>, glyph: &str, theme: &Theme) -> Stateful<gpui::Div> {
    let id: SharedString = id.into();
    let (lit, ink) = (theme.hover, theme.foreground);
    div()
        .id(id.clone())
        .group(id.clone())
        .flex()
        .flex_none()
        .size_6()
        .my(px(-4.))
        .mr(px(-6.))
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(move |s| s.bg(lit))
        .child(icon(glyph).size_3().text_color(theme.mist).group_hover(id, move |s| s.text_color(ink)))
}
