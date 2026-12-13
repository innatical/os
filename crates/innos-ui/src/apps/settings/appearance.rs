use std::{collections::HashMap, sync::Arc};

use api::GreetingPrefs;
use gpui::{
    AnyElement, App, AppContext, ElementId, Entity, FontWeight, Image, ImageFormat, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, StatefulInteractiveElement, Styled, StyledImage, div, img,
    prelude::FluentBuilder, px, relative,
};

use crate::{
    greeting::{self, ALIGNS, COLORS, CUSTOM_LIMIT, FONTS, SIZES, TEXTS},
    icon::{Builtin, Icons},
    input::TextInput,
    prefs::{self, Mode, Prefs},
    session::Session,
    theme::{Accent, IconPack, Theme, Wallpaper},
    wallpaper::{self, Upload, wallpaper_svg},
    widgets::icon,
};

pub(crate) const ACCENTS: [(&str, &str, Accent); 5] = [
    ("inndigo", "Inndigo", Accent::INNDIGO),
    ("ember", "Ember", Accent::EMBER),
    ("moss", "Moss", Accent::MOSS),
    ("plum", "Plum", Accent::PLUM),
    ("graphite", "Graphite", Accent::GRAPHITE),
];

const WALLPAPERS: [(&str, &str); 9] = [
    ("lines", "Lines"),
    ("edge", "Lines, edge"),
    ("glow", "Lines, glow"),
    ("aurora", "Aurora"),
    ("contours", "Contours"),
    ("waves", "Waves"),
    ("halftone", "Halftone"),
    ("grain", "Grain"),
    ("plain", "Plain"),
];

const PACKS: [(&str, &str, IconPack); 2] = [
    ("paper", "Default", IconPack::Paper),
    ("duo", "Vivid", IconPack::Duo),
];

const THUMB_WIDTH: f32 = 240.0;

#[derive(Default)]
struct Thumbs {
    key: Option<(bool, [u32; 3])>,
    images: HashMap<Wallpaper, Arc<Image>>,
}

impl gpui::Global for Thumbs {}

fn thumb(kind: Wallpaper, theme: &Theme, cx: &mut App) -> Arc<Image> {
    let c = theme.accent.color;
    let key = Some((theme.dark, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]));
    let thumbs = cx.default_global::<Thumbs>();
    if thumbs.key != key {
        thumbs.key = key;
        let stale: Vec<_> = thumbs.images.drain().map(|(_, image)| image).collect();
        for image in stale {
            image.remove_asset(cx);
        }
    }
    let theme = theme.with_wallpaper(kind);
    cx.global_mut::<Thumbs>()
        .images
        .entry(kind)
        .or_insert_with(|| {
            Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                wallpaper_svg(&theme, THUMB_WIDTH).into_bytes(),
            ))
        })
        .clone()
}

fn heading(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .child(text)
}

fn chip(id: impl Into<ElementId>, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.foreground.alpha(0.3);
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .py(px(6.))
        .rounded_full()
        .border_1()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(on, |el| el.border_color(theme.foreground))
        .when(!on, |el| {
            el.border_color(theme.foreground.alpha(0.1))
                .hover(move |s| s.border_color(hover))
        })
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
    let current = greeting::chosen(current, options);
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

fn greeting_section(look: &api::LookPrefs, theme: &Theme, cx: &mut App) -> impl IntoElement {
    let prefs = look.greeting.clone();
    let kind = Wallpaper::named(&look.wallpaper);
    let backdrop = match kind {
        Wallpaper::Custom => wallpaper::custom_image(cx),
        _ => Some(thumb(kind, theme, cx)),
    };
    let name = greeting::username(cx);
    let words = greeting::view(&prefs, name.as_deref(), theme, 0.5);
    let preview = div()
        .w_full()
        .h(px(150.))
        .relative()
        .rounded_2xl()
        .overflow_hidden()
        .border_1()
        .border_color(theme.foreground.alpha(0.1))
        .bg(theme.wall)
        .children(backdrop.map(|image| {
            img(image).absolute().inset_0().size_full().object_fit(ObjectFit::Cover)
        }))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .px_6()
                .child(match words {
                    Some(words) => words.into_any_element(),
                    None => div()
                        .w_full()
                        .text_center()
                        .text_size(px(14.))
                        .text_color(theme.chip_muted)
                        .child("Nothing shows above your apps")
                        .into_any_element(),
                }),
        );
    let custom = (greeting::chosen(&prefs.text, &TEXTS) == "custom").then(|| custom_words(&prefs.custom, cx));
    let styled = !greeting::hidden(&prefs);
    div()
        .flex()
        .flex_col()
        .gap_5()
        .child(preview)
        .child(option_row("Shows", &TEXTS, &prefs.text, |g, v| g.text = v, theme))
        .children(custom)
        .when(styled, |el| {
            el.child(option_row("Font", &FONTS, &prefs.font, |g, v| g.font = v, theme))
                .child(option_row("Size", &SIZES, &prefs.size, |g, v| g.size = v, theme))
                .child(option_row("Color", &COLORS, &prefs.color, |g, v| g.color = v, theme))
                .child(option_row("Position", &ALIGNS, &prefs.align, |g, v| g.align = v, theme))
        })
}

pub fn appearance(panel: f32, theme: &Theme, cx: &mut App) -> AnyElement {
    let prefs = cx.global::<Prefs>();
    let look = prefs.look.clone();
    let shell = prefs.shell;
    let selected = if shell && prefs.mode == Mode::System {
        if prefs.dark() {
            Mode::Dark
        } else {
            Mode::Light
        }
    } else {
        prefs.mode
    };

    let mut modes = div().flex().flex_wrap().gap_2();
    for (mode, name, glyph) in [
        (Mode::System, "System", "display"),
        (Mode::Light, "Light", "sun"),
        (Mode::Dark, "Dark", "moon"),
    ] {
        if shell && mode == Mode::System {
            continue;
        }
        modes = modes.child(
            chip(name, selected == mode, theme)
                .px_4()
                .on_click(move |_, _, cx| prefs::set_mode(mode, cx))
                .child(icon(glyph).size_4().text_color(theme.foreground))
                .child(name),
        );
    }

    let mut colors = div().flex().flex_wrap().gap_2();
    for (id, name, accent) in ACCENTS {
        let current = look.accent == id || (look.accent.is_empty() && id == "inndigo");
        colors = colors.child(
            chip(id, current, theme)
                .pl_2()
                .pr_4()
                .on_click(move |_, _, cx| prefs::set_look(|look| look.accent = id.into(), cx))
                .child(div().size_5().rounded_full().bg(accent.color))
                .child(name),
        );
    }

    let columns = if panel >= 576.0 { 3 } else { 2 };
    let mut walls = div().grid().grid_cols(columns).gap_x_4().gap_y_5();
    for (id, name) in WALLPAPERS {
        let kind = Wallpaper::named(id);
        let current = Wallpaper::named(&look.wallpaper) == kind;
        let image = thumb(kind, theme, cx);
        walls = walls.child(
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .on_click(move |_, _, cx| prefs::set_look(|look| look.wallpaper = id.into(), cx))
                .child(
                    div()
                        .w_full()
                        .rounded_2xl()
                        .overflow_hidden()
                        .when(current, |el| el.border_2().border_color(theme.primary))
                        .when(!current, |el| {
                            el.border_1().border_color(theme.foreground.alpha(0.1))
                        })
                        .child(
                            div().w_full().relative().pt(relative(0.625)).child(
                                img(image)
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .rounded(px(if current { 14. } else { 15. }))
                                    .object_fit(ObjectFit::Cover),
                            ),
                        ),
                )
                .child(name),
        );
    }
    let can_pick = cx.try_global::<Session>().is_some_and(|s| s.pick_file.is_some());
    let saved = look.image.is_some();
    let (busy, problem) = cx
        .try_global::<Upload>()
        .map_or((false, None), |u| (u.busy, u.problem.clone()));
    if can_pick || saved {
        let current = Wallpaper::named(&look.wallpaper) == Wallpaper::Custom && saved;
        let image = saved.then(|| wallpaper::custom_image(cx)).flatten();
        let preview = match image {
            Some(image) => img(image)
                .absolute()
                .inset_0()
                .size_full()
                .rounded(px(if current { 14. } else { 15. }))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.foreground.alpha(0.04))
                .child(icon("plus").size_6().text_color(theme.mist))
                .into_any_element(),
        };
        let label = if busy {
            "Uploading…"
        } else if saved {
            "Your image"
        } else {
            "Choose image"
        };
        walls = walls.child(
            div()
                .id("custom")
                .flex()
                .flex_col()
                .gap_2()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .on_click(move |_, _, cx| match (busy, saved) {
                    (true, _) => {}
                    (false, true) => prefs::set_look(|look| look.wallpaper = "custom".into(), cx),
                    (false, false) => wallpaper::choose_image(cx),
                })
                .child(
                    div()
                        .w_full()
                        .rounded_2xl()
                        .overflow_hidden()
                        .when(current, |el| el.border_2().border_color(theme.primary))
                        .when(!current && saved, |el| el.border_1().border_color(theme.foreground.alpha(0.1)))
                        .when(!saved, |el| el.border_1().border_dashed().border_color(theme.foreground.alpha(0.2)))
                        .child(div().w_full().relative().pt(relative(0.625)).child(preview)),
                )
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .child(label)
                        .when(saved && can_pick && !busy, |el| {
                            el.child(
                                div()
                                    .id("change-image")
                                    .text_color(theme.primary)
                                    .hover(|s| s.underline())
                                    .on_click(|_, _, cx| {
                                        cx.stop_propagation();
                                        wallpaper::choose_image(cx)
                                    })
                                    .child("Change"),
                            )
                        }),
                ),
        );
    }
    let walls = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(walls)
        .children(problem.map(|p| div().text_size(px(14.)).text_color(theme.destructive).child(p)));

    let mut packs = div().flex().flex_col().gap_2();
    for (id, name, pack) in PACKS {
        let current = IconPack::named(&look.icons) == pack;
        let hover = theme.foreground.alpha(0.3);
        let mut preview = div().flex().gap_2();
        for app in Builtin::ALL {
            let image = cx.global_mut::<Icons>().packed(app, theme, false, pack);
            preview = preview.child(img(image).size(px(40. + 10.)).m(px(-5.)));
        }
        packs = packs.child(
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .p_3()
                .pl_4()
                .rounded_2xl()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(current, |el| el.border_2().border_color(theme.primary).p(px(11.)).pl(px(15.)))
                .when(!current, |el| {
                    el.border_1()
                        .border_color(theme.foreground.alpha(0.1))
                        .hover(move |s| s.border_color(hover))
                })
                .on_click(move |_, _, cx| prefs::set_look(|look| look.icons = id.into(), cx))
                .child(name)
                .child(preview),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap_10()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(heading("Theme"))
                .child(modes),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(heading("Color"))
                .child(colors),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(heading("Wallpaper"))
                .child(walls),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(heading("Home greeting"))
                .child(greeting_section(&look, theme, cx)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(heading("App icons"))
                .child(packs),
        )
        .into_any_element()
}
