use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, ElementId, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::FluentBuilder, px, relative,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{parts, theme::Theme, widgets::icon};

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
