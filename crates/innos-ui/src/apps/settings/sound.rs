use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::kit::{ask, card, fitted, line, nothing, slider};
use crate::{
    parts::{pending, problem, section, tabular},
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
    sent: (f32, f32),
}

impl Sound {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state: None,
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

    fn devices(&self, side: Side, devices: &[Device], theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = devices.iter().find(|d| d.default).or(devices.first()).map(|d| d.id);
        let (key, glyph) = match side {
            Side::Output => ("output", "speaker"),
            Side::Input => ("input", "microphone"),
        };
        let hover = theme.hover;
        devices
            .iter()
            .enumerate()
            .map(|(i, device)| {
                let (id, chosen) = (device.id, current == Some(device.id));
                fitted(line().id((key, id as usize)), false, i + 1 == devices.len())
                    .flex_nowrap()
                    .when(!chosen, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| this.set(json!({ key: id }), true, cx)))
                    })
                    .child(
                        icon(picture(&device.name).unwrap_or(glyph))
                            .size_4()
                            .flex_none()
                            .text_color(if chosen { theme.primary } else { theme.mist }),
                    )
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(device.name.clone()))
                    .when(chosen, |el| {
                        el.child(icon("check").size(px(14.)).flex_none().text_color(theme.primary))
                    })
                    .into_any_element()
            })
            .collect()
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
        line()
            .flex_nowrap()
            .gap_x_3()
            .child(
                icon_button(id, glyph, theme)
                    .ml(px(-10.))
                    .on_click(cx.listener(move |this, _, _, cx| this.mute(side, cx))),
            )
            .child(div().flex_1().child(track))
            .child(
                div()
                    .w(px(44.))
                    .text_right()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .font_features(tabular())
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
            return nothing("volume-xmark", "No speakers or headphones found", &theme).into_any_element();
        }
        let level = Level { volume: state.volume, muted: state.muted };
        let mut output = vec![self.level(Side::Output, level, &theme, window, cx)];
        output.extend(self.devices(Side::Output, &state.outputs, &theme, cx));
        let input = match state.input {
            Some(level) => {
                let mut rows = vec![self.level(Side::Input, level, &theme, window, cx)];
                rows.extend(self.devices(Side::Input, &state.inputs, &theme, cx));
                card(rows, &theme)
            }
            None => nothing("microphone-slash", "No microphone found", &theme),
        };
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(section("Output", None, card(output, &theme)))
            .child(section("Input", None, input))
            .into_any_element()
    }
}

fn picture(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["headphone", "headset", "airpods", "earbuds", "buds"]) {
        Some("headphones")
    } else if has(&["hdmi", "displayport", "display", "monitor"]) {
        Some("display")
    } else {
        None
    }
}
