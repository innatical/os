use gpui::{
    AnyElement, CursorStyle, Decorations, InteractiveElement, IntoElement, MouseButton, ParentElement, ResizeEdge, StatefulInteractiveElement, Styled,
    Window, WindowControlArea, div, svg, prelude::FluentBuilder, px,
};
use ui::{color::Color, theme::Theme};

const BAR: f32 = 32.;
const EDGE: f32 = 6.;

pub fn wrap(content: AnyElement, theme: &Theme, window: &Window) -> AnyElement {
    let client = match window.window_decorations() {
        Decorations::Client { .. } => true,
        Decorations::Server => cfg!(windows),
    };
    if cfg!(target_os = "macos") || !client {
        return content;
    }
    let controls = window.window_controls();
    let linux = cfg!(target_os = "linux");
    let bar = div()
        .id("titlebar")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(BAR))
        .flex()
        .child(
            div()
                .id("drag")
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag)
                .when(linux, |this| {
                    this.on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                        } else {
                            window.start_window_move();
                        }
                    })
                    .on_mouse_down(MouseButton::Right, |event, window, _| window.show_window_menu(event.position))
                }),
        )
        .when(controls.minimize, |this| {
            this.child(button("min", Some("icons/window-minimize.svg"), WindowControlArea::Min, theme, |window| window.minimize_window()))
        })
        .when(controls.maximize, |this| {
            this.child(button("max", None, WindowControlArea::Max, theme, |window| window.zoom_window()))
        })
        .child(button("close", Some("icons/window-close.svg"), WindowControlArea::Close, theme, |window| window.remove_window()));
    div()
        .size_full()
        .relative()
        .child(content)
        .child(bar)
        .when(linux && !window.is_maximized(), |this| this.children(edges()))
        .into_any_element()
}

fn button(
    id: &'static str,
    path: Option<&'static str>,
    area: WindowControlArea,
    theme: &Theme,
    act: fn(&mut Window),
) -> impl IntoElement {
    let close = matches!(area, WindowControlArea::Close);
    let hover = if close { Color::hex(0xc42b1c) } else { theme.foreground.alpha(0.1) };
    div()
        .id(id)
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.mist)
        .window_control_area(area)
        .group(id)
        .hover(move |this| this.bg(hover))
        .when(cfg!(target_os = "linux"), |this| {
            this.on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, _| act(window))
        })
        .child(match path {
            Some(path) => svg()
                .path(path)
                .size(px(16.))
                .text_color(theme.mist)
                .when(close, |this| this.group_hover(id, |this| this.text_color(Color::WHITE)))
                .into_any_element(),
            None => div().size(px(10.)).border_1().border_color(theme.mist).rounded(px(1.5)).into_any_element(),
        })
}

fn edges() -> Vec<AnyElement> {
    use ResizeEdge::*;
    [Top, TopRight, Right, BottomRight, Bottom, BottomLeft, Left, TopLeft]
        .into_iter()
        .map(|edge| {
            let side = |this: gpui::Div| match edge {
                Top => this.top_0().left(px(EDGE)).right(px(EDGE)).h(px(EDGE)),
                Bottom => this.bottom_0().left(px(EDGE)).right(px(EDGE)).h(px(EDGE)),
                Left => this.left_0().top(px(EDGE)).bottom(px(EDGE)).w(px(EDGE)),
                Right => this.right_0().top(px(EDGE)).bottom(px(EDGE)).w(px(EDGE)),
                TopLeft => this.top_0().left_0().size(px(EDGE)),
                TopRight => this.top_0().right_0().size(px(EDGE)),
                BottomLeft => this.bottom_0().left_0().size(px(EDGE)),
                BottomRight => this.bottom_0().right_0().size(px(EDGE)),
            };
            let cursor = match edge {
                Top | Bottom => CursorStyle::ResizeUpDown,
                Left | Right => CursorStyle::ResizeLeftRight,
                TopLeft | BottomRight => CursorStyle::ResizeUpLeftDownRight,
                TopRight | BottomLeft => CursorStyle::ResizeUpRightDownLeft,
            };
            side(div().absolute())
                .cursor(cursor)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    window.start_window_resize(edge);
                })
                .into_any_element()
        })
        .collect()
}
