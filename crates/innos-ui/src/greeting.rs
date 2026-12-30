use std::time::Duration;

use api::GreetingPrefs;
use gpui::{
    App, AppContext, Context, Div, ElementId, Entity, Font, FontWeight, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, TextRun, Window, div, font,
    prelude::FluentBuilder, px,
};

use crate::{
    DISPLAY, FONT, MONO,
    apps::settings::appearance::chip,
    color::Color,
    input::TextInput,
    measure::Width,
    prefs::{self, Prefs},
    theme::Theme,
};

pub const TEXTS: [(&str, &str); 5] = [
    ("greeting", "Greeting"),
    ("name", "Greeting and name"),
    ("time", "Time"),
    ("date", "Date"),
    ("custom", "Your own words"),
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

const SMALLEST: f32 = 28.;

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

pub fn turned_off(prefs: &GreetingPrefs) -> bool {
    prefs.text == "none"
}

fn words(prefs: &GreetingPrefs, name: Option<&str>) -> String {
    let now = jiff::Zoned::now();
    let hello = greeting(now.hour());
    match chosen(&prefs.text, &TEXTS) {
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
        _ => hello.to_owned(),
    }
}

fn ink(light_behind: bool) -> Color {
    if light_behind { Color::hex(0x020a1b) } else { Color::WHITE }
}

fn first_name(name: &str) -> &str {
    let local = name.split('@').next().unwrap_or(name);
    local.split(['.', '_', '+']).next().unwrap_or(local)
}

/// How wide text is on one line.
fn measured(text: &str, family: &'static str, weight: FontWeight, size: f32, window: &Window) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: Font { weight, ..font(family) },
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(window.text_system().shape_line(text.to_owned().into(), px(size), &[run], None).width)
}

/// Shrinks text that's `wide` to fit in `room`, but not so much that it's hard to read.
fn fitted(size: f32, wide: f32, room: f32) -> f32 {
    if room <= 0. || wide <= room { size } else { (size * room / wide).floor().max(SMALLEST.min(size)) }
}

fn view(
    prefs: &GreetingPrefs,
    name: Option<&str>,
    light_behind: Option<bool>,
    room: f32,
    theme: &Theme,
    window: &Window,
) -> Div {
    let text = words(prefs, name);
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
    };
    let size = fitted(size, measured(&text, family, weight, size, window), room);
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
    div()
        .flex()
        .w_full()
        .min_w_0()
        .when(left, |el| el.justify_start().text_left())
        .when(!left, |el| el.justify_center().text_center())
        .font_family(family)
        .font_weight(weight)
        .text_size(px(size))
        .line_height(px(size * 1.05))
        .text_color(color)
        .child(div().min_w_0().truncate().child(text))
}

struct CustomWords(Entity<TextInput>);

impl gpui::Global for CustomWords {}

fn custom_words(saved: &str, cx: &mut App) -> Entity<TextInput> {
    if let Some(words) = cx.try_global::<CustomWords>() {
        return words.0.clone();
    }
    let input = cx.new(|cx| {
        let mut input = TextInput::new(cx).placeholder("Say anything");
        input.set_value(saved, cx);
        input
    });
    let typed = input.downgrade();
    input.update(cx, |input, _| {
        input.on_change(move |_, cx| {
            let Some(text) = typed.upgrade().map(|t| t.read(cx).value().to_owned()) else { return };
            let text: String = text.chars().take(CUSTOM_LIMIT).collect();
            prefs::set_look(|look| look.greeting.custom = text, cx);
        });
    });
    cx.set_global(CustomWords(input.clone()));
    input
}

fn option_row(
    label: &'static str,
    options: &'static [(&'static str, &'static str)],
    current: &str,
    set: fn(&mut GreetingPrefs, String),
    theme: &Theme,
) -> impl IntoElement {
    let current = chosen(current, options);
    let mut chips = div().flex().flex_wrap().gap_2();
    for (id, name) in options {
        let id: &'static str = id;
        chips = chips.child(
            chip(ElementId::Name(format!("greeting-{label}-{id}").into()), current == id, theme)
                .px_4()
                .on_click(move |_, _, cx| prefs::set_look(|look| set(&mut look.greeting, id.into()), cx))
                .child(*name),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_size(px(13.)).text_color(theme.mist).child(label))
        .child(chips)
}

pub fn editor(theme: &Theme, cx: &mut App) -> impl IntoElement {
    let prefs = cx.global::<Prefs>().look.greeting.clone();
    let custom = (chosen(&prefs.text, &TEXTS) == "custom").then(|| custom_words(&prefs.custom, cx));
    div()
        .flex()
        .flex_col()
        .gap_5()
        .child(option_row("Shows", &TEXTS, &prefs.text, |g, v| g.text = v, theme))
        .children(custom)
        .child(option_row("Font", &FONTS, &prefs.font, |g, v| g.font = v, theme))
        .child(option_row("Size", &SIZES, &prefs.size, |g, v| g.size = v, theme))
        .child(option_row("Color", &COLORS, &prefs.color, |g, v| g.color = v, theme))
        .child(option_row("Position", &ALIGNS, &prefs.align, |g, v| g.align = v, theme))
}

pub struct Greeting {
    room: Width,
}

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
        Self { room: Width::default() }
    }
}

pub fn username(cx: &gpui::App) -> Option<String> {
    crate::data::query_ref::<crate::data::Status>(cx)
        .and_then(|s| s.user)
        .map(|u| u.username)
}

impl Render for Greeting {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let prefs = cx.global::<Prefs>().look.greeting.clone();
        let name = username(cx);
        let light = crate::palette::light_behind_greeting(cx);
        view(&prefs, name.as_deref(), light, self.room.get(), &theme, window)
            .relative()
            .child(self.room.probe(cx.entity_id()))
    }
}

#[cfg(test)]
mod tests {
    use super::{first_name, fitted};

    #[test]
    fn greetings_shrink_to_fit_a_phone() {
        assert_eq!(fitted(60., 300., 400.), 60.);
        assert_eq!(fitted(60., 400., 300.), 45.);
        assert_eq!(fitted(60., 4000., 300.), 28.);
        assert_eq!(fitted(60., 400., 0.), 60.);
    }

    #[test]
    fn emails_greet_by_first_name() {
        assert_eq!(first_name("adam@innatical.com"), "adam");
        assert_eq!(first_name("adam.smith@example.com"), "adam");
        assert_eq!(first_name("ada"), "ada");
    }
}
