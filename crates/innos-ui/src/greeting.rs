use std::time::Duration;

use api::GreetingPrefs;
use gpui::{
    Context, Div, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{DISPLAY, FONT, MONO, color::Color, prefs::Prefs, theme::Theme};

pub const TEXTS: [(&str, &str); 6] = [
    ("greeting", "Greeting"),
    ("name", "Greeting and name"),
    ("time", "Time"),
    ("date", "Date"),
    ("custom", "Your own words"),
    ("none", "Nothing"),
];

pub const FONTS: [(&str, &str); 4] = [
    ("bold", "Bold"),
    ("soft", "Soft"),
    ("clean", "Clean"),
    ("mono", "Mono"),
];

pub const SIZES: [(&str, &str); 3] = [("small", "Small"), ("medium", "Medium"), ("large", "Large")];

pub const COLORS: [(&str, &str); 3] = [("default", "Default"), ("accent", "Accent"), ("soft", "Soft")];

pub const ALIGNS: [(&str, &str); 2] = [("center", "Center"), ("left", "Left")];

pub const CUSTOM_LIMIT: usize = 80;

pub fn chosen<'a>(value: &'a str, options: &[(&'a str, &str)]) -> &'a str {
    options
        .iter()
        .find(|(id, _)| *id == value)
        .unwrap_or(&options[0])
        .0
}

pub fn greeting(hour: i8) -> &'static str {
    if !(5..18).contains(&hour) {
        "Good evening"
    } else if hour < 12 {
        "Good morning"
    } else {
        "Good afternoon"
    }
}

pub fn hidden(prefs: &GreetingPrefs) -> bool {
    chosen(&prefs.text, &TEXTS) == "none"
}

fn words(prefs: &GreetingPrefs, name: Option<&str>) -> Option<String> {
    let now = jiff::Zoned::now();
    let hello = greeting(now.hour());
    Some(match chosen(&prefs.text, &TEXTS) {
        "name" => match name.map(first_name).filter(|n| !n.is_empty()) {
            Some(name) => {
                let mut chars = name.chars();
                let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
                format!("{hello}, {first}{}", chars.as_str())
            }
            None => hello.to_owned(),
        },
        "time" => now.strftime(crate::format::time()).to_string(),
        "date" => now.strftime("%a, %b %-d").to_string(),
        "custom" => match prefs.custom.trim() {
            "" => hello.to_owned(),
            text => text.to_owned(),
        },
        "none" => return None,
        _ => hello.to_owned(),
    })
}

fn ink(light_behind: bool) -> Color {
    if light_behind { Color::hex(0x020a1b) } else { Color::WHITE }
}

fn first_name(name: &str) -> &str {
    let local = name.split('@').next().unwrap_or(name);
    local.split(['.', '_', '+']).next().unwrap_or(local)
}

pub fn view(prefs: &GreetingPrefs, name: Option<&str>, light_behind: Option<bool>, theme: &Theme, scale: f32) -> Option<Div> {
    let text = words(prefs, name)?;
    let (family, weight) = match chosen(&prefs.font, &FONTS) {
        "soft" => (DISPLAY, FontWeight::MEDIUM),
        "clean" => (FONT, FontWeight::SEMIBOLD),
        "mono" => (MONO, FontWeight::NORMAL),
        _ => (DISPLAY, FontWeight::EXTRA_BOLD),
    };
    let size = match chosen(&prefs.size, &SIZES) {
        "small" => 40.,
        "large" => 84.,
        _ => 60.,
    } * scale;
    let color = match (chosen(&prefs.color, &COLORS), light_behind) {
        ("accent", None) => theme.primary,
        ("accent", Some(light)) => {
            let (_, c, h) = theme.primary.oklch();
            if light { Color::from_oklch(0.42, c, h) } else { Color::from_oklch(0.86, c * 0.7, h) }
        }
        ("soft", None) => theme.chip_foreground.alpha(0.6),
        ("soft", Some(light)) => ink(light).alpha(0.75),
        (_, None) => theme.chip_foreground,
        (_, Some(light)) => ink(light),
    };
    let left = chosen(&prefs.align, &ALIGNS) == "left";
    Some(
        div()
            .flex()
            .w_full()
            .when(left, |el| el.justify_start().text_left())
            .when(!left, |el| el.justify_center().text_center())
            .font_family(family)
            .font_weight(weight)
            .text_size(px(size))
            .line_height(px(size * 1.05))
            .text_color(color)
            .child(text),
    )
}

pub struct Greeting;

impl Greeting {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(10)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self
    }
}

pub fn username(cx: &gpui::App) -> Option<String> {
    crate::data::query_ref::<crate::data::Status>(cx)
        .and_then(|s| s.user)
        .map(|u| u.username)
}

impl Render for Greeting {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let prefs = cx.global::<Prefs>().look.greeting.clone();
        let name = username(cx);
        let light = crate::palette::light_behind_greeting(cx);
        view(&prefs, name.as_deref(), light, &theme, 1.).unwrap_or_else(div)
    }
}

#[cfg(test)]
mod tests {
    use super::first_name;

    #[test]
    fn emails_greet_by_first_name() {
        assert_eq!(first_name("adam@innatical.com"), "adam");
        assert_eq!(first_name("adam.smith@example.com"), "adam");
        assert_eq!(first_name("ada"), "ada");
    }
}
