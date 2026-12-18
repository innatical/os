use std::rc::Rc;

use gpui::{
    AnimationExt, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder, px, svg,
};

use crate::{
    clock::Clock,
    motion::{self, Change},
    theme::Theme,
    widgets::icon,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarState {
    pub under_bar: bool,
    pub host: Option<SharedString>,
    pub at_home: bool,
    pub control_open: bool,
    /// Something in the control center needs attention.
    pub attention: bool,
}

pub struct Bar {
    state: BarState,
    clock: Entity<Clock>,
    under: Change<bool>,
    on_status: Option<Rc<dyn Fn(&mut App)>>,
}

const LOGO_HEIGHT: f32 = 20.0;
const LOGO_WIDTH: f32 = LOGO_HEIGHT * 511.0 / 649.0;

impl Bar {
    pub fn new(state: BarState, cx: &mut Context<Self>) -> Self {
        Self {
            state,
            clock: cx.new(Clock::new),
            under: Change::default(),
            on_status: None,
        }
    }

    /// Shows a button for opening the control center.
    pub fn on_status(&mut self, open: impl Fn(&mut App) + 'static) {
        self.on_status = Some(Rc::new(open));
    }

    pub fn set_state(&mut self, state: BarState, cx: &mut Context<Self>) {
        if state != self.state {
            self.state = state;
            cx.notify();
        }
    }
}

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let under = self.state.under_bar;
        self.under.track(under);
        let band = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h_10()
            .bg(linear_gradient(
                180.,
                linear_color_stop(theme.wall.alpha(0.5), 0.),
                linear_color_stop(theme.wall.alpha(0.), 1.),
            ));
        let band = if self.under.moved() {
            let (from, to) = if under { (0., 1.) } else { (1., 0.) };
            band.opacity(from)
                .with_animation(
                    ("bar-band", self.under.generation),
                    motion::ease(),
                    move |el, t| el.opacity(from + (to - from) * t),
                )
                .into_any_element()
        } else {
            band.opacity(if under { 1. } else { 0. }).into_any_element()
        };

        let logo_color = if theme.dark {
            theme.primary
        } else {
            theme.chip_foreground
        };
        let host = self.state.host.clone().map(|name| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(theme.chip_muted)
                .when(self.state.at_home, |el| {
                    el.child(
                        svg()
                            .path("icons/house.svg")
                            .size_3()
                            .text_color(theme.chip_muted),
                    )
                })
                .child(name)
        });

        // Blurs whatever slides under the bar, strongest at the top edge like the window headers.
        let blur = under.then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h_10()
                .child(crate::widgets::backdrop_blur(12., 40., gpui::Corners::default()))
        });
        div()
            .size_full()
            .relative()
            .font_family(crate::FONT)
            .children(blur)
            .child(band)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .h_9()
                    .items_center()
                    .px_4()
                    .child(
                        svg()
                            .path("icons/logo.svg")
                            .w(px(LOGO_WIDTH))
                            .h(px(LOGO_HEIGHT))
                            .text_color(logo_color),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .gap_4()
                            .px_1()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.chip_foreground)
                            .children(host)
                            .items_center()
                            .child(self.clock.clone())
                            .children(self.on_status.clone().map(|open| {
                                div()
                                    .id("bar-controls")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(26.))
                                    .mx(px(-6.))
                                    .rounded_full()
                                    .cursor_pointer()
                                    .when(self.state.control_open, |el| el.bg(theme.foreground.alpha(0.12)))
                                    .hover(|s| s.bg(theme.foreground.alpha(0.12)))
                                    .on_click(move |_, _, cx| open(cx))
                                    .relative()
                                    .child(icon("sliders").size(px(13.)).text_color(theme.chip_foreground))
                                    .when(self.state.attention, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .top(px(3.))
                                                .right(px(3.))
                                                .size(px(7.))
                                                .rounded_full()
                                                .bg(theme.destructive),
                                        )
                                    })
                            })),
                    ),
            )
    }
}

impl Bar {
    pub fn state(&self) -> &BarState {
        &self.state
    }
}
