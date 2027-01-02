use std::{cell::Cell, collections::HashMap, time::Duration};

use gpui::{
    AnyElement, App, BoxShadow, CursorStyle, DispatchPhase, Entity, EntityId, FocusHandle, Focusable, FontWeight,
    Global, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder, px,
};
use web_time::Instant;

use crate::{
    DISPLAY,
    color::Color,
    prefs::{self, Prefs},
    sticky::sticky,
    theme::Theme,
    widgets::{TextInput, icon},
    wm::{BAR, CONTROL, lit},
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

/// Windows narrower than this show their sidebar and page one at a time: the sidebar is at its
/// narrowest and the page has no more than [`PAGE`] left.
pub const STACK: f32 = MIN_WIDTH + GAP * 3.0 + PAGE;
/// The width a page keeps while the sidebar beside it shrinks.
const PAGE: f32 = 380.0;

const LIFT: Duration = Duration::from_millis(700);
const OPEN: Duration = Duration::from_millis(220);
const MIN_WIDTH: f32 = 176.0;
const MAX_WIDTH: f32 = 360.0;
const WIDTH: f32 = 224.0;
/// The space on each side of the sidebar, the same as around the sheet.
pub const GAP: f32 = 12.0;
/// The space between the sidebar and a page without a sheet, wider on the page's side of the line so it looks even.
pub const APART: f32 = GAP + 21.0;/// How far the sidebar reaches into the window's 20px padding, leaving [`GAP`].
pub const OUTSET: f32 = 20.0 - GAP;
/// Room for a field's focus ring at the edges of a sidebar that scrolls.
const RING: f32 = 4.0;
/// Where a window's title starts beside a sidebar, in line with its icons.
pub const TITLE: f32 = GAP + 14.0;

fn chosen(app: &str, cx: &App) -> f32 {
    cx.try_global::<Prefs>()
        .and_then(|p| p.sidebars.get(app).copied())
        .unwrap_or(WIDTH)
        .clamp(MIN_WIDTH, MAX_WIDTH)
}

/// The widest a sidebar can be in a window `window` wide.
fn room(window: f32) -> f32 {
    (window - GAP * 3.0 - PAGE).clamp(MIN_WIDTH, MAX_WIDTH)
}

fn room_in(owner: EntityId, cx: &App) -> f32 {
    cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)?.window).map_or(MAX_WIDTH, room)
}

pub(crate) fn window_width(owner: EntityId, cx: &App) -> f32 {
    cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)?.window).unwrap_or(STACK)
}

/// How wide the app's sidebar is: what was chosen, or less when the window is short on space.
pub fn width(owner: EntityId, app: &str, cx: &App) -> f32 {
    chosen(app, cx).min(room_in(owner, cx))
}

/// The width to remember when a sidebar is dragged to `to`. One stopped by the window's size
/// keeps a wider width chosen earlier, for when there's space again.
fn dragged(to: f32, room: f32, chosen: f32) -> f32 {
    if to >= room { chosen.max(room) } else { to.max(MIN_WIDTH) }
}

#[derive(Clone)]
struct Drag {
    owner: EntityId,
    app: SharedString,
    grab: Pixels,
    from: f32,
    chosen: f32,
}

#[derive(Default)]
struct Grip(Option<Drag>);

impl Global for Grip {}

/// A handle filling the gap that starts `left` from the row's content edge, for dragging the sidebar wider.
pub fn grip(owner: EntityId, app: impl Into<SharedString>, left: f32, cx: &App) -> AnyElement {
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
            cx.set_global(Grip(Some(Drag {
                owner,
                app: app.clone(),
                grab: event.position.x,
                from: width(owner, &app, cx),
                chosen: chosen(&app, cx),
            })));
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
                            let Some(drag) = cx.try_global::<Grip>().and_then(|g| g.0.clone()) else {
                                return;
                            };
                            let to = drag.from + f32::from(event.position.x - drag.grab);
                            let to = dragged(to, room_in(drag.owner, cx), drag.chosen);
                            prefs::set_sidebar(&drag.app, to, false, cx);
                            window.refresh();
                        });
                        window.on_mouse_event(|_: &MouseUpEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            let Some(Drag { app, .. }) = cx.try_global::<Grip>().and_then(|g| g.0.clone()) else {
                                return;
                            };
                            cx.set_global(Grip(None));
                            prefs::set_sidebar(&app, chosen(&app, cx), true, cx);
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
    window: Option<f32>,
    narrow: bool,
    beside: bool,
    /// The app, when a line sets its sidebar apart from the page.
    lined: Option<SharedString>,
    searches: bool,
    page: Option<SharedString>,
    shown: bool,
    scroll: gpui::ScrollHandle,
    list: Point<Pixels>,
    lift: Cell<Option<(f32, Instant)>>,
    tools: Tools,
    search: Option<(FocusHandle, bool)>,
    opened: Option<(f32, Instant)>,
}

/// The room a narrow window's header has for its search field.
#[derive(Clone, Copy, Default)]
struct Tools {
    full: f32,
    end: f32,
    shut: f32,
}

const SEARCH: f32 = 36.;

/// Records that a narrow window's search field can be `full` wide, ends `end` from the window's edge and
/// has shrunk toward its icon by `shrunk`. Returns how much of the title the opened field covers.
pub(crate) fn fit_search(
    owner: EntityId,
    full: f32,
    end: f32,
    shrunk: f32,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let still = cx.reduce_motion();
    let stack = cx.default_global::<Stacks>().0.entry(owner).or_default();
    let target = match stack.search.take() {
        Some((focus, filtering)) if filtering || focus.is_focused(window) => 1.,
        _ => 0.,
    };
    let now = Instant::now();
    let at = match stack.opened {
        Some((at, last)) if !still => eased(at, target, now.saturating_duration_since(last), OPEN),
        _ => target,
    };
    stack.opened = Some((at, now));
    if at != target {
        window.request_animation_frame();
    }
    let open = at * at * (3. - 2. * at);
    stack.tools = Tools { full, end, shut: shrunk * (1. - open) };
    open * shrunk
}

/// The search field in a window's header.
pub(crate) struct SearchField {
    pub width: f32,
    /// Where the list of results starts from the field's left.
    pub start: f32,
    shut: f32,
}

/// Lays out the search field in the window's header, with `beside` kept free next to it and a list of
/// results `list` wide. A narrow window keeps it open while it's `filtering` the page.
pub(crate) fn search_field(
    owner: EntityId,
    input: &Entity<TextInput>,
    filtering: bool,
    beside: f32,
    list: f32,
    cx: &mut App,
) -> SearchField {
    let focus = input.focus_handle(cx);
    let window = window_width(owner, cx);
    let line = line(owner, cx);
    let stack = cx.default_global::<Stacks>().0.entry(owner).or_default();
    stack.search = Some((focus, filtering));
    if stack.narrow {
        let Tools { full, end, shut } = stack.tools;
        let full = (full - beside).max(SEARCH);
        let width = full + (SEARCH - full) * shut;
        SearchField { width, start: width + end - GAP - list, shut }
    } else if let Some(line) = line {
        SearchField { width: line - GAP * 2., start: 0., shut: 0. }
    } else {
        let width = (window - 360.).clamp(150., 420.);
        SearchField { width, start: (width - list) / 2., shut: 0. }
    }
}

/// Draws a [`SearchField`], which fades to a bare icon as it shuts.
pub(crate) fn search_box(
    owner: EntityId,
    input: &Entity<TextInput>,
    field: &SearchField,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let theme = *cx.global::<Theme>();
    let shut = field.shut;
    div()
        .relative()
        .w_full()
        .child(search_back(owner, window, cx).opacity(1. - shut))
        .child(div().opacity(1. - shut).child(input.clone()))
        .when(shut > 0., |el| {
            el.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .size(px(SEARCH))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(shut)
                    .child(icon("magnifying-glass").size(px(16.)).text_color(theme.foreground.alpha(0.75))),
            )
        })
        .into_any_element()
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
    stack.window = Some(width);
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

/// Moves `at` toward `target`. A long wait since the last frame counts as one frame, so a fade starts at its beginning.
fn eased(at: f32, target: f32, since: Duration, over: Duration) -> f32 {
    let step = since.min(Duration::from_millis(34)).as_secs_f32() / over.as_secs_f32();
    if at < target { (at + step).min(target) } else { (at - step).max(target) }
}

/// The background of a search field in the window's header, which lifts once the page scrolls under it.
fn search_back(owner: EntityId, window: &mut Window, cx: &App) -> gpui::Div {
    let theme = *cx.global::<Theme>();
    let target = if scrolled(owner, cx) && line(owner, cx).is_none() { 1. } else { 0. };
    let mut lift = target;
    if let Some(stack) = cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)) {
        let now = Instant::now();
        if let Some((at, last)) = stack.lift.get().filter(|_| !cx.reduce_motion()) {
            lift = eased(at, target, now.saturating_duration_since(last), LIFT);
        }
        stack.lift.set(Some((lift, now)));
        if lift != target {
            window.request_animation_frame();
        }
    }
    let lift = lift * lift * (3. - 2. * lift);
    let (fill, edge, shade) = if theme.dark {
        (theme.line, theme.accent.soft.alpha(0.25), 0.45)
    } else {
        (theme.panel, theme.line, 0.14)
    };
    let shadow = BoxShadow::new(px(0.), px(4.), Color::BLACK.alpha(shade * lift).into()).blur_radius(px(14.));
    div()
        .absolute()
        .inset_0()
        .rounded_full()
        .bg(fill.mix_oklab(lift * 100., theme.panel))
        .border_1()
        .border_color(edge.alpha(lift))
        .when(lift > 0., |el| el.shadow(vec![shadow]))
}

/// Whether the window's content has scrolled under its header.
fn scrolled(owner: EntityId, cx: &App) -> bool {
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

/// How the window's page scrolls.
pub(crate) fn scroll(owner: EntityId, cx: &App) -> Option<gpui::ScrollHandle> {
    Some(cx.try_global::<Stacks>()?.0.get(&owner)?.scroll.clone())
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

/// Where the line between the window's sidebar and a page without a sheet is, from the window's left.
pub(crate) fn line(owner: EntityId, cx: &App) -> Option<f32> {
    let stack = cx.try_global::<Stacks>()?.0.get(&owner).filter(|s| s.beside && !s.narrow)?;
    Some(GAP * 2. + width(owner, stack.lined.as_ref()?, cx))
}

/// Keeps room for the app's search field at the top of its sidebar. See [`search_bar`].
pub(crate) fn searches(owner: EntityId, cx: &mut App) {
    cx.default_global::<Stacks>().0.entry(owner).or_default().searches = true;
}

/// How much of the sidebar's top its search field takes.
pub(crate) fn search_room(owner: EntityId, cx: &App) -> f32 {
    let searches = cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)).is_some_and(|s| s.searches && !s.narrow);
    if searches { SEARCH + GAP } else { 0. }
}

fn mark(owner: EntityId, lined: Option<SharedString>) -> impl IntoElement {
    canvas(
        move |_, window, cx| {
            let stack = cx.default_global::<Stacks>().0.entry(owner).or_default();
            let same = std::mem::replace(&mut stack.lined, lined.clone()) == lined;
            if !std::mem::replace(&mut stack.beside, true) || !same {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// Says the window has stopped showing its sidebar.
pub(crate) fn alone(owner: EntityId, window: &Window, cx: &mut App) {
    let stack = cx.default_global::<Stacks>().0.entry(owner).or_default();
    if std::mem::take(&mut stack.beside) {
        window.on_next_frame(|window, _| window.refresh());
    }
}

/// Whether the window is too narrow for its sidebar and page to be side by side.
pub(crate) fn stacked(owner: EntityId, cx: &App) -> bool {
    cx.try_global::<Stacks>().and_then(|s| s.0.get(&owner)).is_some_and(|s| s.narrow)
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

/// The sidebar as a narrow window shows it, in place of the page, with its arrows under the close button.
pub fn list(sidebar: Vec<AnyElement>) -> gpui::Div {
    div().flex().flex_col().flex_grow(1.).gap_1().ml(px(-14.)).mr(px(-10.)).children(sidebar)
}

/// A sidebar beside a sheet. Both keep to the window's height and scroll on their own. A narrow window has no sheet.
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

/// Like [`split`], but without `sheet` the body sits straight on the window and scrolls with it.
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
        return list(sidebar).into_any_element();
    }
    let sheet = sheet && !narrow;
    let panel = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .when(sheet, |el| el.mr(px(-8.)).rounded(px(14.)).bg(theme.sheet).p_4())
        .when(!sheet, |el| el.pb_4().when(!narrow, |el| el.mr(px(-OUTSET))))
        .child(body);
    if narrow {
        return div().flex().flex_grow(1.).child(panel).into_any_element();
    }
    let width = width(owner, app, cx);
    let list = div().flex().flex_col().gap_1().w(px(width)).children(sidebar);
    if sheet {
        return div()
            .relative()
            .flex_grow(1.)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .gap_x(px(GAP))
                    .child(mark(owner, None))
                    .child(
                        div()
                            .id("sidebar-list")
                            .flex_none()
                            .ml(px(-OUTSET - RING))
                            .mr(px(-RING))
                            .my(px(-RING))
                            .p(px(RING))
                            .overflow_y_scroll()
                            .child(list),
                    )
                    .child(panel)
                    .child(grip(owner, app.to_owned(), width - OUTSET, cx)),
            )
            .into_any_element();
    }
    let head = search_room(owner, cx);
    div()
        .relative()
        .flex()
        .flex_grow(1.)
        .gap_x(px(APART))
        .child(mark(owner, Some(app.to_owned().into())))
        .child(
            div()
                .flex_none()
                .self_start()
                .mt(px(head))
                .ml(px(-OUTSET))
                .child(sticky("sidebar", list.pb_4(), BAR + head, 0.0)),
        )
        .child(panel)
        .child(grip(owner, app.to_owned(), width - OUTSET + GAP / 2., cx))
        .into_any_element()
}

/// What an app with a search field puts in the window's bar: its page's heading, with the field hanging
/// over the top of the sidebar. A narrow window has only the field.
pub(crate) fn search_bar(owner: EntityId, heading: impl FnOnce() -> AnyElement, search: AnyElement, cx: &App) -> gpui::Div {
    let bar = div().flex_1().min_w_0();
    let Some(line) = line(owner, cx) else { return bar.child(search) };
    let width = line - GAP * 2.;
    bar.relative().flex().h(px(BAR)).items_center().child(heading()).child(
        div().absolute().top(px(BAR)).left(px(-width - APART)).w(px(width)).occlude().child(search),
    )
}

/// The button before a page's title for going back, outlined like the window's own controls.
pub(crate) fn back_button(theme: &Theme) -> Stateful<gpui::Div> {
    let (fill, ink) = (lit(theme), theme.foreground);
    div()
        .id("back")
        .group("back")
        .flex()
        .flex_none()
        .size(px(CONTROL))
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(ink.alpha(0.1))
        .cursor_pointer()
        .child(
            div()
                .flex()
                .size(px(CONTROL - 6.))
                .items_center()
                .justify_center()
                .rounded_full()
                .group_hover("back", move |s| s.bg(fill))
                .child(
                    icon("chevron-left")
                        .size(px(13.5))
                        .text_color(ink.alpha(0.75))
                        .group_hover("back", move |s| s.text_color(ink)),
                ),
        )
}

/// A [`heading`] with a [`back_button`] before it.
pub(crate) fn headed(back: Option<Stateful<gpui::Div>>, heading: AnyElement) -> AnyElement {
    div()
        .flex()
        .w_full()
        .items_center()
        .gap(px(10.))
        .children(back)
        .child(div().flex_1().min_w_0().child(heading))
        .into_any_element()
}

/// A page's title and controls, for the part of the window's bar that's over the page.
pub(crate) fn heading(title: impl Into<SharedString>, about: Option<SharedString>, tools: Option<AnyElement>, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .w_full()
        .items_center()
        .gap_3()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(DISPLAY)
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_size(px(24.))
                .line_height(px(28.))
                .child(title.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(14.))
                .text_color(theme.mist)
                .children(about),
        )
        .children(tools.map(|tools| div().flex_none().child(tools)))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sidebar_reaches_its_narrowest_before_the_window_stacks() {
        assert_eq!(room(STACK), MIN_WIDTH);
        assert_eq!(room(STACK + 20.), MIN_WIDTH + 20.);
        assert_eq!(room(2000.), MAX_WIDTH);
    }

    #[test]
    fn dragging_against_the_windows_limit_keeps_the_chosen_width() {
        assert_eq!(dragged(210., 200., 300.), 300.);
        assert_eq!(dragged(210., 200., 180.), 200.);
        assert_eq!(dragged(190., 200., 300.), 190.);
        assert_eq!(dragged(50., 200., 300.), MIN_WIDTH);
    }
}
