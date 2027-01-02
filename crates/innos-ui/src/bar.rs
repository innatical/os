use std::rc::Rc;

use gpui::{
    AnimationExt, AnyElement, App, AppContext, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder, px, svg,
};

use crate::{
    clock::Clock,
    color::Color,
    motion::{self, Change},
    palette::{self, Part},
    screen::Screen,
    theme::Theme,
    wm::TOP,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarState {
    pub under_bar: bool,
    /// An app is open, which fills narrow screens, so the bar there takes its background.
    pub app: bool,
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
    filled: Change<bool>,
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
            filled: Change::default(),
            on_status: None,
        }
    }

    /// Makes the logo a button for opening the control center.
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

pub(crate) fn fade(id: &'static str, el: Div, on: bool, change: &Change<bool>) -> AnyElement {
    let (from, to) = if on { (0., 1.) } else { (1., 0.) };
    if !change.moved() {
        return el.opacity(to).into_any_element();
    }
    el.opacity(from)
        .with_animation((id, change.generation), motion::ease(), move |el, t| el.opacity(from + (to - from) * t))
        .into_any_element()
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let screen = Screen::of(window);
        let filled = self.state.app && screen.compact();
        let under = self.state.under_bar && !filled;
        self.under.track(under);
        self.filled.track(filled);
        let ink = if filled || under { None } else { palette::light_behind(Part::Bar, cx).map(palette::ink) };
        let (text, muted) = match ink {
            Some(ink) => (ink, ink.alpha(0.8)),
            None if filled => (theme.foreground, theme.mist),
            None => (theme.chip_foreground, theme.chip_muted),
        };
        let fill = div().absolute().top_0().left_0().right_0().h(px(screen.top + TOP)).bg(theme.panel);
        let band = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(screen.top + 40.))
            .bg(linear_gradient(
                180.,
                linear_color_stop(theme.wall.alpha(0.5), 0.),
                linear_color_stop(theme.wall.alpha(0.), 1.),
            ));
        let band = fade("bar-band", band, under, &self.under);
        let fill = fade("bar-fill", fill, filled, &self.filled);

        let logo_color = if let Some(ink) = ink {
            ink
        } else if theme.dark {
            theme.primary
        } else {
            theme.chip_foreground
        };
        let logo_lit = if logo_color == theme.primary {
            theme.primary.mix_oklch(50., Color::WHITE)
        } else {
            theme.primary
        };
        let host = self.state.host.clone().map(|name| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(muted)
                .when(self.state.at_home, |el| {
                    el.child(
                        crate::widgets::icon("house")
                            .size_3()
                            .text_color(muted),
                    )
                })
                .child(name)
        });

        let mark = svg()
            .path("icons/logo.svg")
            .w(px(LOGO_WIDTH))
            .h(px(LOGO_HEIGHT))
            .text_color(logo_color);
        let logo = match self.on_status.clone() {
            Some(open) => div()
                .id("bar-controls")
                .group("bar-controls")
                .occlude()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .h(px(28.))
                .px(px(8.))
                .mx(px(-8.))
                .cursor_pointer()
                .on_click(move |_, _, cx| open(cx))
                .child(
                    mark.when(self.state.control_open, |el| el.text_color(logo_lit))
                        .group_hover("bar-controls", move |s| s.text_color(logo_lit)),
                )
                .when(self.state.attention, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .right(px(3.))
                            .size(px(7.))
                            .rounded_full()
                            .bg(theme.destructive),
                    )
                })
                .into_any_element(),
            None => mark.into_any_element(),
        };

        div()
            .size_full()
            .relative()
            .font_family(crate::FONT)
            .child(band)
            .child(fill)
            .child(
                div()
                    .absolute()
                    .top(px(screen.top))
                    .left(px(screen.left))
                    .right(px(screen.right))
                    .flex()
                    .h_9()
                    .items_center()
                    .px_4()
                    .child(logo)
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .gap_4()
                            .px_1()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text)
                            .children(host)
                            .items_center()
                            .child(self.clock.clone()),
                    ),
            )
    }
}

impl Bar {
    pub fn state(&self) -> &BarState {
        &self.state
    }
}
