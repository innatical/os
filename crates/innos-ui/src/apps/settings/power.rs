use std::time::Duration;

use api::{ApiError, Battery, Power as State};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use super::kit::notice;
use crate::{
    dialog,
    errors::error_text,
    parts::{display, meter, pending, problem, section, tabular},
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button, icon},
};

const ACTIONS: [(&str, &str, &str, &str); 3] = [
    ("sleep", "Sleep", "", ""),
    (
        "restart",
        "Restart",
        "Restart this computer?",
        "Open apps will close.",
    ),
    (
        "shut_down",
        "Shut down",
        "Shut down this computer?",
        "Open apps will close.",
    ),
];

pub struct Power {
    state: Option<Result<State, ApiError>>,
    problem: Option<SharedString>,
}

fn battery_glyph(percent: u32, charging: bool) -> &'static str {
    match percent {
        _ if charging => "battery-bolt",
        90.. => "battery-full",
        60.. => "battery-three-quarters",
        35.. => "battery-half",
        10.. => "battery-quarter",
        _ => "battery-empty",
    }
}

fn remaining(seconds: u64) -> String {
    let minutes = seconds / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} hr"),
        (h, m) => format!("{h} hr {m} min"),
    }
}

impl Power {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["power"], cx, |this, cx| this.refresh(cx));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            state: None,
            problem: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let state = api.power().await;
            let _ = this.update(cx, |this, cx| {
                this.state = Some(state);
                cx.notify();
            });
        })
        .detach();
    }

    fn act(&mut self, action: &'static str, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        self.problem = None;
        cx.spawn(async move |this, cx| {
            let result = api.power_action(action).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn battery(battery: &Battery, theme: &Theme) -> AnyElement {
        let percent = battery.percent.min(100) as u32;
        let charging = battery.state == "charging";
        let detail = match (battery.state.as_str(), battery.seconds_left) {
            ("charging", Some(s)) => format!("Charging, full in {}", remaining(s)),
            ("charging", None) => "Charging".to_owned(),
            ("discharging", Some(s)) => format!("{} left", remaining(s)),
            ("full", _) => "Fully charged".to_owned(),
            ("not_charging", _) => "Plugged in, not charging".to_owned(),
            _ => "On battery".to_owned(),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(px(480.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        icon(battery_glyph(percent, charging))
                            .size(px(28.))
                            .text_color(theme.primary),
                    )
                    .child(
                        display(40., 44.)
                            .font_features(tabular())
                            .child(format!("{percent}%")),
                    )
                    .child(div().text_color(theme.mist).child(detail)),
            )
            .child(meter(
                SharedString::from(format!("battery-{}", battery.name)),
                percent as f64,
                8.,
                theme,
            ))
            .into_any_element()
    }
}

impl Render for Power {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        match &self.state {
            None => page = page.child(pending("power-loading", "Checking power…", &theme)),
            Some(Err(error)) => page = page.child(problem(error_text(error), &theme)),
            Some(Ok(state)) if state.batteries.is_empty() => {
                page = page.child(notice("plug", "This computer runs on wall power.", &theme));
            }
            Some(Ok(state)) => {
                let mut batteries = div().flex().flex_col().gap_6();
                for battery in &state.batteries {
                    batteries = batteries.child(Self::battery(battery, &theme));
                }
                page = page.child(section("Battery", None, batteries));
            }
        }
        let mut actions = div().flex().flex_wrap().gap_2();
        for (action, label, title, description) in ACTIONS {
            let this = cx.entity().downgrade();
            actions = actions.child(
                button(action, label, Variant::Ghost, Size::Default, &theme)
                    .border_1()
                    .border_color(theme.border)
                    .on_click(move |_, _, cx| {
                        if title.is_empty() {
                            let _ = this.update(cx, |this, cx| this.act(action, cx));
                            return;
                        }
                        let this = this.clone();
                        dialog::confirm(
                            title,
                            description,
                            label,
                            move |_, cx| {
                                let _ = this.update(cx, |this, cx| this.act(action, cx));
                            },
                            cx,
                        );
                    }),
            );
        }
        page.child(section("Turn off or restart", None, actions))
            .into_any_element()
    }
}
