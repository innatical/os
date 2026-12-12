use std::sync::Arc;

use gpui::{
    AnimationExt, AnyElement, App, ElementId, FontFeatures, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px, relative,
};

use crate::{DISPLAY, color::Color, motion, theme::Theme, widgets::icon};

pub fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

pub fn display(size: f32, line: f32) -> gpui::Div {
    div()
        .font_family(DISPLAY)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(px(size))
        .line_height(px(line))
}

pub fn label(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .text_size(px(15.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.mist)
        .child(text.into())
}

pub fn big(text: impl Into<SharedString>) -> impl IntoElement {
    display(60., 60.)
        .font_features(tabular())
        .child(text.into())
}

pub fn section(
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    body: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .children(action),
        )
        .child(body)
}

pub fn facts(rows: Vec<(&'static str, String)>, theme: &Theme) -> impl IntoElement {
    let mut names = div().flex().flex_col().gap(px(10.)).flex_none();
    let mut values = div().flex().flex_col().gap(px(10.)).min_w_0().flex_1();
    for (name, value) in rows {
        names = names.child(div().text_color(theme.mist).child(name));
        values = values.child(div().font_features(tabular()).child(value));
    }
    div().flex().gap_x_10().child(names).child(values)
}

pub fn meter(id: impl Into<ElementId>, percent: f64, height: f32, theme: &Theme) -> impl IntoElement {
    let fraction = (percent / 100.0).clamp(0.0, 1.0) as f32;
    div()
        .id(id)
        .h(px(height))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(theme.foreground.alpha(0.1))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(theme.primary)
                .with_spring("fill", motion::smooth().to(fraction), |el, f| el.w(relative(f.clamp(0.0, 1.0)))),
        )
}

/// Text standing in for something that is still loading.
pub fn pending(id: impl Into<ElementId>, text: impl Into<SharedString>, theme: &Theme) -> AnyElement {
    div()
        .id(id)
        .text_color(theme.mist)
        .child(text.into())
        .with_animation("pulse", motion::pulse(), |el, t| el.opacity(t))
        .into_any_element()
}

pub fn swatch(color: Color) -> impl IntoElement {
    div().w_3().h(px(2.)).flex_none().rounded_full().bg(color)
}

pub fn problem(text: impl Into<SharedString>, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .px_4()
        .py_3()
        .rounded_2xl()
        .bg(theme.destructive.alpha(0.1))
        .text_color(theme.destructive)
        .text_size(px(14.))
        .child(
            icon("triangle-exclamation")
                .size(px(14.))
                .mt(px(2.))
                .flex_none()
                .text_color(theme.destructive),
        )
        .child(div().min_w_0().child(text.into()))
}

pub fn pills<T: Copy + PartialEq + 'static>(
    id: &'static str,
    value: T,
    options: &[(T, &'static str)],
    theme: &Theme,
    on_change: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let mut row = div()
        .id(id)
        .flex()
        .w_auto()
        .gap(px(2.))
        .p(px(2.))
        .rounded_full()
        .bg(theme.foreground.alpha(0.05));
    for (option, text) in options.iter().copied() {
        let on = option == value;
        let foreground = theme.foreground;
        let on_change = on_change.clone();
        row = row.child(
            div()
                .id(ElementId::Name(text.into()))
                .px_3()
                .py_1()
                .rounded_full()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .cursor_pointer()
                .when(on, |el| {
                    el.bg(theme.background)
                        .text_color(theme.foreground)
                        .shadow_sm()
                })
                .when(!on, |el| {
                    el.text_color(theme.mist)
                        .hover(move |s| s.text_color(foreground))
                })
                .on_click(move |_, window, cx| on_change(option, window, cx))
                .child(text),
        );
    }
    row
}

pub fn link(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let primary = theme.primary;
    div()
        .id(id)
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(primary)
        .cursor_pointer()
        .child(text.into())
}
