use gpui::{
    Context, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div,
    px,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::kit::{ask, card, item, quiet, slider};
use crate::{
    parts::{pending, problem, section},
    theme::Theme,
    widgets::switch,
};

#[derive(Deserialize, Clone, Copy)]
struct State {
    speed: f64,
    natural: bool,
    tap: bool,
    touchpad: bool,
}

pub struct Pointer {
    state: Option<Result<State, String>>,
}

impl Pointer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self { state: None };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(
            json!({ "type": "pointer" }),
            cx,
            |this: &mut Self, state, _| this.state = Some(state),
        );
    }

    fn set(&mut self, change: impl FnOnce(&mut State) -> Value, cx: &mut Context<Self>) {
        let Some(Ok(state)) = &mut self.state else {
            return;
        };
        let mut body = change(state);
        body["type"] = "set_pointer".into();
        cx.notify();
        ask(
            body,
            cx,
            |this: &mut Self, result: Result<Value, String>, _| {
                if let Err(error) = result {
                    this.state = Some(Err(error));
                }
            },
        );
    }
}

impl Render for Pointer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let state = match &self.state {
            None => return pending("pointer-loading", "Looking for your mouse…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(state)) => *state,
        };
        let this = cx.entity().downgrade();
        let speed = slider(
            "pointer-speed",
            ((state.speed + 1.0) / 2.0) as f32,
            false,
            &theme,
            window,
            cx,
            move |value, done, _, cx| {
                let speed = ((value as f64) * 2.0 - 1.0).clamp(-1.0, 1.0);
                let _ = this.update(cx, |this, cx| {
                    if let Some(Ok(state)) = &mut this.state {
                        state.speed = speed;
                        cx.notify();
                    }
                    if done {
                        this.set(|s| json!({ "speed": s.speed }), cx);
                    }
                });
            },
        );
        let speed = div()
            .flex()
            .items_center()
            .gap_3()
            .w(px(320.))
            .max_w_full()
            .child(quiet("Slow", &theme))
            .child(div().flex_1().child(speed))
            .child(quiet("Fast", &theme));
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .child(card(vec![item("Pointer speed", None, speed, &theme)], &theme));
        if state.touchpad {
            let natural = switch("natural", state.natural, false, &theme).on_click(cx.listener(
                |this, _, _, cx| {
                    this.set(
                        |s| {
                            s.natural = !s.natural;
                            json!({ "natural": s.natural })
                        },
                        cx,
                    )
                },
            ));
            let tap =
                switch("tap", state.tap, false, &theme).on_click(cx.listener(|this, _, _, cx| {
                    this.set(
                        |s| {
                            s.tap = !s.tap;
                            json!({ "tap": s.tap })
                        },
                        cx,
                    )
                }));
            page = page.child(section(
                "Trackpad",
                None,
                card(
                    vec![
                        item("Natural scrolling", None, natural, &theme),
                        item("Tap to click", None, tap, &theme),
                    ],
                    &theme,
                ),
            ));
        }
        page.into_any_element()
    }
}
