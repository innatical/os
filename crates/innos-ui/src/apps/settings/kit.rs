use std::{rc::Rc, time::Duration};

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, DispatchPhase, ElementId, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder, px, relative,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    DISPLAY, MONO,
    color::Color,
    context_menu, format, menu, parts,
    theme::Theme,
    widgets::{Size, Variant, button, icon, icon_button},
};

pub fn ask<T: DeserializeOwned + 'static, V: 'static>(
    body: Value,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Result<T, String>, &mut Context<V>) + 'static,
) {
    let call = crate::compositor::request(body, cx);
    cx.spawn(async move |this, cx| {
        let result = call
            .await
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()));
        let _ = this.update(cx, |view, cx| {
            done(view, result, cx);
            cx.notify();
        });
    })
    .detach();
}

pub fn notice(
    glyph: &'static str,
    text: impl Into<SharedString>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px_4()
        .py_3()
        .rounded_2xl()
        .bg(theme.foreground.alpha(0.05))
        .text_size(px(14.))
        .text_color(theme.mist)
        .child(icon(glyph).size(px(13.)).flex_none().text_color(theme.mist))
        .child(div().min_w_0().child(text.into()))
}

/// The least width a row's text keeps before the controls beside it move below it.
pub const TEXT: f32 = 180.;

/// Like [`parts::pills`], but they wrap when there's no room for them in one line.
pub fn pills<T: Copy + PartialEq + 'static>(
    id: &'static str,
    value: T,
    options: &[(T, &'static str)],
    theme: &Theme,
    pick: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let buttons: Vec<_> = options
        .iter()
        .map(|&(option, text)| {
            let pick = pick.clone();
            parts::segment(text, option == value, true, theme)
                .on_click(move |_, window, cx| pick(option, window, cx))
                .child(text)
        })
        .collect();
    parts::segments(theme)
        .id(id)
        .max_w_full()
        .flex_wrap()
        .rounded(px(18.))
        .children(buttons)
}

pub fn setting(
    title: impl Into<SharedString>,
    detail: Option<&'static str>,
    control: impl IntoElement,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .min_w_0()
                .child(div().font_weight(FontWeight::MEDIUM).child(title.into()))
                .children(detail.map(|d| div().text_size(px(14.)).text_color(theme.mist).child(d))),
        )
        .child(control)
}

const CORNER: f32 = 16.;

/// A list with a line between its rows.
pub fn card(rows: Vec<AnyElement>, theme: &Theme) -> gpui::Div {
    let line = theme.foreground.alpha(0.1);
    div()
        .flex()
        .flex_col()
        .rounded(px(CORNER))
        .bg(theme.card)
        .children(rows.into_iter().enumerate().map(|(i, row)| {
            div().when(i > 0, |el| el.border_t_1().border_color(line)).child(row)
        }))
}

/// Rounds the first and last rows of a [`card`], so a highlight follows its corners.
pub fn fitted<E: Styled + FluentBuilder>(row: E, first: bool, last: bool) -> E {
    row.when(first, |el| el.rounded_t(px(CORNER))).when(last, |el| el.rounded_b(px(CORNER)))
}

pub fn line() -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_4()
        .gap_y_2()
        .min_h(px(56.))
        .px_4()
        .py(px(10.))
}

/// A row's name, with a second line only when there's something to say.
pub fn named(title: impl Into<SharedString>, detail: Option<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(TEXT))
        .child(div().font_weight(FontWeight::MEDIUM).child(title.into()))
        .children(detail.map(|d| div().text_size(px(14.)).text_color(theme.mist).child(d)))
}

pub fn item(
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    control: impl IntoElement,
    theme: &Theme,
) -> AnyElement {
    line().child(named(title, detail, theme)).child(control).into_any_element()
}

/// A row that only states a fact.
pub fn fact(title: impl Into<SharedString>, value: impl Into<SharedString>, theme: &Theme) -> AnyElement {
    line()
        .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(title.into()))
        .child(div().flex_1().min_w_0().truncate().text_right().text_color(theme.mist).child(value.into()))
        .into_any_element()
}

/// A [`card`] with nothing in it yet.
pub fn nothing(glyph: &str, text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    let row = line()
        .gap_x_3()
        .text_color(theme.mist)
        .child(icon(glyph).size_4().flex_none().text_color(theme.mist))
        .child(div().flex_1().min_w_0().child(text.into()));
    card(vec![row.into_any_element()], theme)
}

pub fn badge(glyph: &str, size: f32, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(size * 0.28))
        .bg(theme.primary.alpha(0.15))
        .child(icon(glyph).size(px(size * 0.42)).text_color(theme.primary))
}

pub fn avatar(name: &str, size: f32, theme: &Theme) -> gpui::Div {
    let initial: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.accent.color)
        .text_color(gpui::white())
        .font_family(DISPLAY)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(px(size * 0.42))
        .child(initial)
}

/// What a page is about, in large type beside a picture of it.
pub fn hero(
    picture: impl IntoElement,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    theme: &Theme,
) -> gpui::Div {
    div().flex().flex_wrap().items_center().gap_4().child(picture).child(
        div()
            .flex_1()
            .min_w(px(TEXT))
            .child(parts::display(28., 34.).truncate().child(title.into()))
            .child(div().text_color(theme.mist).child(detail.into())),
    )
}

/// A date and time as it reads in the middle of a line.
pub fn moment(ms: i64) -> String {
    let text = format::when(ms);
    for day in ["Today", "Yesterday"] {
        if let Some(rest) = text.strip_prefix(day) {
            return format!("{}{rest}", day.to_lowercase());
        }
    }
    text
}

/// A number worth a glance, with a bar when it's part of a whole.
pub fn tile(
    id: &'static str,
    name: impl Into<SharedString>,
    value: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    percent: Option<f64>,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(TEXT))
        .gap_1()
        .p_4()
        .rounded(px(CORNER))
        .bg(theme.card)
        .child(div().text_size(px(14.)).text_color(theme.mist).child(name.into()))
        .child(parts::display(24., 30.).font_features(parts::tabular()).child(value.into()))
        .child(
            div()
                .truncate()
                .text_size(px(14.))
                .text_color(theme.mist)
                .font_features(parts::tabular())
                .child(detail.into()),
        )
        .children(percent.map(|percent| div().pt_2().child(parts::meter(id, percent, 6., theme))))
}

pub fn tiles(tiles: impl IntoIterator<Item = gpui::Div>) -> gpui::Div {
    div().flex().flex_wrap().gap_3().children(tiles)
}

pub const GREEN: u32 = 0x10b981;
pub const AMBER: u32 = 0xf59e0b;
pub const RED: u32 = 0xef4444;

pub fn dot(color: Color) -> gpui::Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color)
}

pub fn quiet(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div().flex_none().text_size(px(14.)).text_color(theme.mist).child(text.into())
}

/// The button a row or a section's heading uses.
pub fn action(id: impl Into<ElementId>, label: impl Into<SharedString>, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, label, Variant::Outline, Size::Small, theme)
}

#[derive(Default)]
struct Copied(Option<SharedString>);

impl gpui::Global for Copied {}

/// A button that copies `text` and says so for a moment.
pub fn copy(
    id: impl Into<SharedString>,
    label: &'static str,
    text: impl Into<String>,
    theme: &Theme,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    copy_button(id, label, text, cx, |id, label| action(id, label, theme))
}

/// Like [`copy`], for a button that `draw` makes.
pub fn copy_button(
    id: impl Into<SharedString>,
    label: &'static str,
    text: impl Into<String>,
    cx: &App,
    draw: impl FnOnce(ElementId, &'static str) -> gpui::Stateful<gpui::Div>,
) -> gpui::Stateful<gpui::Div> {
    let (id, text): (SharedString, String) = (id.into(), text.into());
    let done = cx.try_global::<Copied>().is_some_and(|c| c.0.as_ref() == Some(&id));
    draw(ElementId::Name(id.clone()), if done { "Copied" } else { label }).on_click(move |_, _, cx| {
        cx.stop_propagation();
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        cx.set_global(Copied(Some(id.clone())));
        cx.refresh_windows();
        let id = id.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = cx.update(|cx| {
                if cx.global::<Copied>().0.as_ref() == Some(&id) {
                    cx.set_global(Copied(None));
                    cx.refresh_windows();
                }
            });
        })
        .detach();
    })
}

pub fn mono(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(TEXT))
        .truncate()
        .px_3()
        .py_2()
        .rounded_xl()
        .bg(theme.foreground.alpha(0.05))
        .font_family(MONO)
        .text_size(px(14.))
        .child(text.into())
}

/// A secret that can only be seen now.
pub fn once(id: &'static str, title: &'static str, secret: impl Into<SharedString>, theme: &Theme, cx: &App) -> gpui::Div {
    let secret: SharedString = secret.into();
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(CORNER))
        .border_1()
        .border_color(theme.primary.alpha(0.5))
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(mono(secret.clone(), theme))
                .child(copy(id, "Copy", secret.to_string(), theme, cx)),
        )
}

/// A row's button for everything it doesn't have room for.
pub fn more(
    id: impl Into<SharedString>,
    theme: &Theme,
    items: impl Fn(&mut App) -> Vec<menu::Item> + 'static,
) -> gpui::Stateful<gpui::Div> {
    icon_button(ElementId::Name(id.into()), "ellipsis", theme).on_click(move |event, _, cx| {
        cx.stop_propagation();
        let items = items(cx);
        context_menu::show(event.position(), items, cx);
    })
}

#[derive(Default)]
struct Drag {
    on: bool,
    bounds: Bounds<Pixels>,
}

fn fraction(bounds: Bounds<Pixels>, x: Pixels) -> f32 {
    let width = f32::from(bounds.size.width);
    if width <= 0.0 {
        0.0
    } else {
        (f32::from(x - bounds.origin.x) / width).clamp(0.0, 1.0)
    }
}

pub fn slider(
    id: &'static str,
    value: f32,
    disabled: bool,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
    change: impl Fn(f32, bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let value = value.clamp(0.0, 1.0);
    let line = div()
        .relative()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(theme.foreground.alpha(0.1))
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .rounded_full()
                .bg(theme.primary)
                .w(relative(value)),
        );
    let knob = div()
        .absolute()
        .top(px(2.))
        .left(relative(value))
        .ml(px(-8.))
        .size_4()
        .rounded_full()
        .bg(gpui::white())
        .border_1()
        .border_color(theme.foreground.alpha(0.15))
        .shadow_sm();
    draggable(id, disabled, 20., window, cx, change)
        .child(line)
        .child(knob)
        .into_any_element()
}

/// A thick rounded bar that fills with the accent color, with an optional glyph at its start.
pub fn pill_slider(
    id: &'static str,
    value: f32,
    glyph: Option<&'static str>,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
    change: impl Fn(f32, bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    const HEIGHT: f32 = 32.;
    let value = value.clamp(0.0, 1.0);
    let track = if theme.dark { theme.foreground.alpha(0.1) } else { theme.accent.dark.alpha(0.08) };
    draggable(id, false, HEIGHT, window, cx, change)
        .rounded_full()
        .overflow_hidden()
        .bg(track)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .min_w(px(HEIGHT))
                .rounded_full()
                .bg(theme.primary)
                .w(relative(value)),
        )
        .children(glyph.map(|glyph| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .size(px(HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(glyph).size(px(13.)).text_color(gpui::white()))
        }))
        .into_any_element()
}

fn draggable(
    id: &'static str,
    disabled: bool,
    height: f32,
    window: &mut Window,
    cx: &mut App,
    change: impl Fn(f32, bool, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let state = window.use_keyed_state(
        ElementId::Name(format!("slider-{id}").into()),
        cx,
        |_, _| Drag::default(),
    );
    let change = Rc::new(change);
    let dragging = state.read(cx).on;
    let (store, watch_state, watch_change) = (state.clone(), state.clone(), change.clone());
    let area = canvas(
        move |bounds, _, cx| store.update(cx, |d, _| d.bounds = bounds),
        move |_, _, window, _| {
            if !dragging {
                return;
            }
            let (moved, released) = (watch_state.clone(), watch_state.clone());
            let (on_move, on_up) = (watch_change.clone(), watch_change.clone());
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let at = fraction(moved.read(cx).bounds, event.position.x);
                    on_move(at, false, window, cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                    let at = fraction(released.read(cx).bounds, event.position.x);
                    released.update(cx, |d, cx| {
                        d.on = false;
                        cx.notify();
                    });
                    on_up(at, true, window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0();
    div()
        .id(id)
        .relative()
        .w_full()
        .h(px(height))
        .flex()
        .items_center()
        .when(disabled, |el| el.opacity(0.5))
        .when(!disabled, |el| {
            el.cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    let at = fraction(state.read(cx).bounds, event.position.x);
                    state.update(cx, |d, cx| {
                        d.on = true;
                        cx.notify();
                    });
                    change(at, false, window, cx);
                })
        })
        .child(area)
}
