use std::time::Duration;

use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::kit::ask;
use crate::{
    parts::{pending, pills, problem},
    select::Select,
    theme::Theme,
    widgets::{Size, Variant, button, icon},
};

const SCALES: [(u32, &str); 6] = [
    (100, "100%"),
    (125, "125%"),
    (150, "150%"),
    (175, "175%"),
    (200, "200%"),
    (250, "250%"),
];
const REVERT_AFTER: u32 = 15;

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
struct Mode {
    width: u32,
    height: u32,
    refresh: u32,
}

impl Mode {
    fn key(self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.refresh)
    }

    fn label(self) -> String {
        let hz = (self.refresh as f64 / 1000.0).round();
        if hz > 0.0 {
            format!("{} × {}, {hz} Hz", self.width, self.height)
        } else {
            format!("{} × {}", self.width, self.height)
        }
    }
}

#[derive(Deserialize, Clone)]
struct Display {
    name: String,
    make: Option<String>,
    model: Option<String>,
    width: u32,
    height: u32,
    refresh: u32,
    scale: f64,
    #[serde(default)]
    modes: Vec<Mode>,
    #[serde(default)]
    builtin: bool,
}

impl Display {
    fn mode(&self) -> Mode {
        Mode {
            width: self.width,
            height: self.height,
            refresh: self.refresh,
        }
    }

    fn title(&self) -> String {
        if self.builtin {
            return "Built-in display".into();
        }
        let named = [self.make.as_deref(), self.model.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if named.is_empty() {
            self.name.clone()
        } else {
            named
        }
    }
}

struct Trial {
    name: String,
    back: Mode,
    left: u32,
}

pub struct Displays {
    state: Option<Result<Vec<Display>, String>>,
    open: Option<String>,
    trial: Option<Trial>,
    problem: Option<SharedString>,
}

impl Displays {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    let Some(trial) = &mut this.trial else { return };
                    trial.left = trial.left.saturating_sub(1);
                    if trial.left == 0 {
                        this.revert(cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            state: None,
            open: None,
            trial: None,
            problem: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(
            json!({ "type": "displays" }),
            cx,
            |this: &mut Self, state, _| this.state = Some(state),
        );
    }

    fn set(&mut self, name: String, change: Value, cx: &mut Context<Self>) {
        let mut body = change;
        body["type"] = "set_display".into();
        body["name"] = name.into();
        self.problem = None;
        ask(
            body,
            cx,
            |this: &mut Self, result: Result<Value, String>, cx| {
                if let Err(error) = result {
                    this.problem = Some(error.into());
                    this.trial = None;
                }
                this.refresh(cx);
            },
        );
    }

    fn pick_mode(&mut self, name: String, mode: Mode, cx: &mut Context<Self>) {
        self.open = None;
        let Some(Ok(displays)) = &self.state else {
            return;
        };
        let Some(display) = displays.iter().find(|d| d.name == name) else {
            return;
        };
        if display.mode() == mode {
            return;
        }
        let back = self
            .trial
            .take()
            .filter(|t| t.name == name)
            .map(|t| t.back)
            .unwrap_or(display.mode());
        self.trial = Some(Trial {
            name: name.clone(),
            back,
            left: REVERT_AFTER,
        });
        self.set(name, json!({ "mode": mode }), cx);
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        if let Some(trial) = self.trial.take() {
            self.set(trial.name, json!({ "mode": trial.back }), cx);
        }
    }

    fn card(&self, display: &Display, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = display.name.clone();
        let mut modes = display.modes.clone();
        if !modes.contains(&display.mode()) {
            modes.insert(0, display.mode());
        }
        let mut select = Select::new(
            SharedString::from(format!("mode-{name}")),
            modes
                .iter()
                .map(|m| (SharedString::from(m.key()), SharedString::from(m.label())))
                .collect(),
            display.mode().key(),
        );
        select.open = self.open.as_deref() == Some(name.as_str());
        select.width = 280.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let (toggle_name, pick_name) = (name.clone(), name.clone());
        let select = select.render(
            theme,
            move |open, _, cx| {
                let name = toggle_name.clone();
                let _ = toggle.update(cx, |this, cx| {
                    this.open = open.then_some(name);
                    cx.notify();
                });
            },
            move |key, _, cx| {
                let Some(mode) = modes.iter().copied().find(|m| m.key() == key.as_ref()) else {
                    return;
                };
                let name = pick_name.clone();
                let _ = pick.update(cx, |this, cx| this.pick_mode(name, mode, cx));
            },
        );
        let scale = (display.scale * 100.0).round() as u32;
        let this = cx.entity().downgrade();
        let scale_name = name.clone();
        let scales = pills(
            "scale",
            SCALES
                .iter()
                .map(|(s, _)| *s)
                .min_by_key(|s| s.abs_diff(scale))
                .unwrap_or(100),
            &SCALES,
            theme,
            move |pick, _, cx| {
                let name = scale_name.clone();
                let _ = this.update(cx, |this, cx| {
                    this.set(name, json!({ "scale": pick as f64 / 100.0 }), cx)
                });
            },
        );
        let trial = self.trial.as_ref().filter(|t| t.name == name).map(|t| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_2xl()
                .bg(theme.primary.alpha(0.12))
                .child(format!(
                    "Keep this resolution? Going back in {} seconds.",
                    t.left
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("revert", "Go back", Variant::Ghost, Size::Small, theme)
                                .on_click(cx.listener(|this, _, _, cx| this.revert(cx))),
                        )
                        .child(
                            button("keep", "Keep", Variant::Primary, Size::Small, theme).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.trial = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
        });
        let label =
            |text: &'static str| div().text_size(px(14.)).text_color(theme.mist).child(text);
        div()
            .flex()
            .flex_col()
            .gap_5()
            .p_5()
            .rounded(px(18.))
            .border_1()
            .border_color(theme.foreground.alpha(0.08))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        icon(if display.builtin { "laptop" } else { "display" })
                            .size_5()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(display.title()),
                    )
                    .when(!display.builtin, |el| {
                        el.child(div().text_color(theme.mist).child(display.name.clone()))
                    }),
            )
            .children(trial)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Resolution"))
                    .child(select),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Size of text and apps"))
                    .child(scales),
            )
            .into_any_element()
    }
}

impl Render for Displays {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let displays = match &self.state {
            None => return pending("displays-loading", "Looking for displays…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(displays)) => displays.clone(),
        };
        div()
            .flex()
            .flex_col()
            .gap_5()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(displays.iter().map(|d| self.card(d, &theme, cx)))
            .into_any_element()
    }
}
