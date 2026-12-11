use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::kit::{ask, notice, slider};
use crate::{
    parts::{pending, problem, section},
    select::Select,
    theme::Theme,
    widgets::{icon, icon_button},
};

#[derive(Deserialize, Clone, Default)]
struct Device {
    id: u32,
    name: String,
    #[serde(default)]
    default: bool,
}

#[derive(Deserialize, Clone, Copy, Default)]
struct Level {
    volume: f32,
    muted: bool,
}

#[derive(Deserialize, Clone, Default)]
struct State {
    available: bool,
    volume: f32,
    muted: bool,
    #[serde(default)]
    outputs: Vec<Device>,
    #[serde(default)]
    input: Option<Level>,
    #[serde(default)]
    inputs: Vec<Device>,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Output,
    Input,
}

pub struct Sound {
    state: Option<Result<State, String>>,
    open: Option<Side>,
    sent: (f32, f32),
}

impl Sound {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state: None,
            open: None,
            sent: (-1.0, -1.0),
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(
            json!({ "type": "sound" }),
            cx,
            |this: &mut Self, state, _| this.state = Some(state),
        );
    }

    fn set(&mut self, body: Value, reload: bool, cx: &mut Context<Self>) {
        let mut body = body;
        body["type"] = "set_sound".into();
        ask(
            body,
            cx,
            move |this: &mut Self, result: Result<Value, String>, cx| match result {
                Err(error) => this.state = Some(Err(error)),
                Ok(_) if reload => this.refresh(cx),
                Ok(_) => {}
            },
        );
    }

    fn volume(&mut self, side: Side, value: f32, done: bool, cx: &mut Context<Self>) {
        let Some(Ok(state)) = &mut self.state else {
            return;
        };
        let volume = (value * 100.0).round() / 100.0;
        let sent = match side {
            Side::Output => {
                state.volume = volume;
                state.muted = false;
                &mut self.sent.0
            }
            Side::Input => {
                if let Some(level) = &mut state.input {
                    level.volume = volume;
                    level.muted = false;
                }
                &mut self.sent.1
            }
        };
        cx.notify();
        if !done && (volume - *sent).abs() < 0.03 {
            return;
        }
        *sent = volume;
        let body = match side {
            Side::Output => json!({ "volume": volume, "muted": false }),
            Side::Input => json!({ "input_volume": volume, "input_muted": false }),
        };
        self.set(body, false, cx);
    }

    fn mute(&mut self, side: Side, cx: &mut Context<Self>) {
        let Some(Ok(state)) = &mut self.state else {
            return;
        };
        let body = match side {
            Side::Output => {
                state.muted = !state.muted;
                json!({ "muted": state.muted })
            }
            Side::Input => {
                let Some(level) = &mut state.input else {
                    return;
                };
                level.muted = !level.muted;
                json!({ "input_muted": level.muted })
            }
        };
        self.set(body, false, cx);
        cx.notify();
    }

    fn device_picker(
        &self,
        side: Side,
        devices: &[Device],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if devices.len() < 2 {
            let name = devices
                .first()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "None found".into());
            return div().text_color(theme.mist).child(name).into_any_element();
        }
        let current = devices
            .iter()
            .find(|d| d.default)
            .or(devices.first())
            .map(|d| d.id.to_string())
            .unwrap_or_default();
        let mut select = Select::new(
            if side == Side::Output {
                "sound-output"
            } else {
                "sound-input"
            },
            devices
                .iter()
                .map(|d| {
                    (
                        SharedString::from(d.id.to_string()),
                        SharedString::from(d.name.clone()),
                    )
                })
                .collect(),
            current,
        );
        select.open = self.open == Some(side);
        select.width = 320.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        select.render(
            theme,
            move |open, _, cx| {
                let _ = toggle.update(cx, |this, cx| {
                    this.open = open.then_some(side);
                    cx.notify();
                });
            },
            move |id, _, cx| {
                let Ok(id) = id.parse::<u32>() else { return };
                let _ = pick.update(cx, |this, cx| {
                    this.open = None;
                    let key = if side == Side::Output {
                        "output"
                    } else {
                        "input"
                    };
                    this.set(json!({ key: id }), true, cx);
                });
            },
        )
    }

    fn level(
        &self,
        side: Side,
        level: Level,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let glyph = match (side, level.muted) {
            (Side::Output, true) => "volume-xmark",
            (Side::Output, false) if level.volume < 0.4 => "volume-low",
            (Side::Output, false) => "volume-high",
            (Side::Input, true) => "microphone-slash",
            (Side::Input, false) => "microphone",
        };
        let id = if side == Side::Output {
            "mute-output"
        } else {
            "mute-input"
        };
        let this = cx.entity().downgrade();
        let track = slider(
            if side == Side::Output {
                "output-volume"
            } else {
                "input-volume"
            },
            if level.muted {
                0.0
            } else {
                level.volume.min(1.0)
            },
            false,
            theme,
            window,
            cx,
            move |value, done, _, cx| {
                let _ = this.update(cx, |this, cx| this.volume(side, value, done, cx));
            },
        );
        div()
            .flex()
            .items_center()
            .gap_3()
            .max_w(px(480.))
            .child(
                icon_button(id, glyph, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.mute(side, cx))),
            )
            .child(div().flex_1().child(track))
            .child(
                div()
                    .w(px(44.))
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(if level.muted {
                        "Off".to_owned()
                    } else {
                        format!("{}%", (level.volume * 100.0).round())
                    }),
            )
            .into_any_element()
    }
}

impl Render for Sound {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let state = match &self.state {
            None => return pending("sound-loading", "Looking for speakers…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(state)) => state.clone(),
        };
        if !state.available {
            return notice(
                "volume-xmark",
                "Sound isn't available. No speakers or headphones were found.",
                &theme,
            )
            .into_any_element();
        }
        let output = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.device_picker(Side::Output, &state.outputs, &theme, cx))
            .child(self.level(
                Side::Output,
                Level {
                    volume: state.volume,
                    muted: state.muted,
                },
                &theme,
                window,
                cx,
            ));
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .child(section("Output", None, output));
        match state.input {
            Some(level) => {
                let input = div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.device_picker(Side::Input, &state.inputs, &theme, cx))
                    .child(self.level(Side::Input, level, &theme, window, cx));
                page = page.child(section("Input", None, input));
            }
            None => {
                let none = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(theme.mist)
                    .child(icon("microphone-slash").size_4().text_color(theme.mist))
                    .child("No microphone found");
                page = page.child(section("Input", None, none));
            }
        }
        page.into_any_element()
    }
}
