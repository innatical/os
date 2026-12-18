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
    color::Color,
    input::TextInput,
    palette,
    prefs::{self, Mode, Prefs},
    session::Session,
    theme::{Accent, IconPack, Theme, Wallpaper},
    wallpaper::{self, Served, Upload, wallpaper_svg},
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

fn thumb(kind: Wallpaper, theme: &Theme, cx: &mut App) -> Option<Arc<Image>> {
    match wallpaper::served(&theme.with_wallpaper(kind), THUMB_WIDTH * 2.0, cx) {
        Served::Ready(image) => return Some(image),
        Served::Loading => return None,
        Served::Unavailable => {}
    }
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
        .into()
}

fn heading(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .child(text)
}

pub(crate) fn chip(id: impl Into<ElementId>, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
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
        .when(on, |el| el.border_color(theme.primary))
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

struct ColorsOpen(bool);

impl gpui::Global for ColorsOpen {}

struct HexField(Entity<TextInput>);

impl gpui::Global for HexField {}

fn hex_field(accent: &str, cx: &mut App) -> Entity<TextInput> {
    if let Some(field) = cx.try_global::<HexField>() {
        return field.0.clone();
    }
    let shown = Color::parse(accent).map(|c| c.css()).unwrap_or_default();
    let input = cx.new(|cx| {
        let mut input = TextInput::new(cx).placeholder("#1e6feb").mono().height(36.);
        input.set_value(shown, cx);
        input
    });
    let typed = input.downgrade();
    input.update(cx, |input, _| {
        input.on_change(move |_, cx| {
            let Some(text) = typed.upgrade().map(|t| t.read(cx).value().to_owned()) else { return };
            let text = if text.starts_with('#') { text } else { format!("#{text}") };
            if let Some(color) = Color::parse(&text) {
                prefs::set_look(
                    |look| {
                        look.accent = color.css();
                        look.match_wallpaper = false;
                    },
                    cx,
                );
            }
        });
    });
    cx.set_global(HexField(input.clone()));
    input
}

fn pick_accent(accent: String, matching: bool, cx: &mut App) {
    if let Some(field) = cx.try_global::<HexField>().map(|f| f.0.clone()) {
        let shown = Color::parse(&accent).unwrap_or(Accent::named(&accent).color).css();
        field.update(cx, |field, cx| field.set_value(shown, cx));
    }
    prefs::set_look(
        |look| {
            look.accent = accent;
            look.match_wallpaper = matching;
        },
        cx,
    );
}

pub(crate) fn swatch(id: impl Into<ElementId>, color: Color, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.foreground.alpha(0.3);
    div()
        .id(id)
        .size(px(34.))
        .p(px(3.))
        .rounded_full()
        .border_2()
        .cursor_pointer()
        .when(on, |el| el.border_color(theme.primary))
        .when(!on, |el| el.border_color(theme.foreground.alpha(0.)).hover(move |s| s.border_color(hover)))
        .child(div().size_full().rounded_full().bg(color))
}

fn swatches(
    group: &'static str,
    colors: impl IntoIterator<Item = Color>,
    current: Option<Color>,
    theme: &Theme,
) -> gpui::Div {
    let mut row = div().flex().flex_wrap().gap_1();
    for (i, color) in colors.into_iter().enumerate() {
        let hex = color.css();
        row = row.child(
            swatch(ElementId::Name(format!("{group}-{i}").into()), color, current == Some(color), theme)
                .on_click(move |_, _, cx| pick_accent(hex.clone(), false, cx)),
        );
    }
    row
}

fn color_section(look: &api::LookPrefs, theme: &Theme, cx: &mut App) -> gpui::Div {
    let preset = ACCENTS
        .iter()
        .find(|(id, ..)| look.accent == *id || (look.accent.is_empty() && *id == "inndigo"))
        .map(|(id, ..)| *id);
    let custom = Color::parse(&look.accent).filter(|_| preset.is_none());
    let walled = Wallpaper::named(&look.wallpaper) == Wallpaper::Custom && look.image.is_some();
    let found: Vec<Color> = if walled { palette::wallpaper_colors(cx).to_vec() } else { Vec::new() };
    let matching = look.match_wallpaper && walled;
    let open = cx.try_global::<ColorsOpen>().is_some_and(|o| o.0);

    let mut chips = div().flex().flex_wrap().gap_2();
    for (id, name, accent) in ACCENTS {
        chips = chips.child(
            chip(id, preset == Some(id), theme)
                .pl_2()
                .pr_4()
                .on_click(move |_, _, cx| pick_accent(id.into(), false, cx))
                .child(div().size_5().rounded_full().bg(accent.color))
                .child(name),
        );
    }
    if let Some(first) = found.first().copied() {
        let shown = if matching { custom.unwrap_or(first) } else { first };
        chips = chips.child(
            chip("accent-wallpaper", matching, theme)
                .pl_2()
                .pr_4()
                .on_click(move |_, _, cx| pick_accent(first.css(), true, cx))
                .child(div().size_5().rounded_full().bg(shown))
                .child("Wallpaper"),
        );
    }
    let picked = custom.filter(|_| !matching);
    chips = chips.child(
        chip("accent-more", picked.is_some(), theme)
            .pl_2()
            .pr_4()
            .on_click(move |_, _, cx| {
                let open = cx.try_global::<ColorsOpen>().is_some_and(|o| o.0);
                cx.set_global(ColorsOpen(!open));
                cx.refresh_windows();
            })
            .child(match picked {
                Some(color) => div().size_5().rounded_full().bg(color).into_any_element(),
                None => icon("palette").size_5().text_color(theme.mist).into_any_element(),
            })
            .child(if picked.is_some() { "Custom" } else { "More" }),
    );

    let label = |text: &'static str| div().text_size(px(13.)).text_color(theme.mist).child(text);
    let more = open.then(|| {
        let current = if matching { None } else { custom };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .rounded_2xl()
            .bg(theme.card)
            .when(!found.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(label("From your wallpaper"))
                        .child(swatches("accent-found", found.iter().copied(), current, theme)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("More colors"))
                    .child(swatches("accent-vivid", palette::vivid(), current, theme))
                    .child(swatches("accent-muted", palette::muted(), current, theme)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Hex"))
                    .child(div().w(px(160.)).child(hex_field(&look.accent, cx))),
            )
    });

    div().flex().flex_col().gap_4().child(chips).children(more)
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
        _ => thumb(kind, theme, cx),
    };
    let name = greeting::username(cx);
    let light = palette::light_behind_greeting(cx);
    let words = greeting::view(&prefs, name.as_deref(), light, theme, 0.5);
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

    let colors = color_section(&look, theme, cx);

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
                .on_click(move |_, _, cx| {
                    prefs::set_look(
                        |look| {
                            look.wallpaper = id.into();
                            look.match_wallpaper = false;
                        },
                        cx,
                    )
                })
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
                            div().w_full().relative().pt(relative(0.625)).children(image.map(|image| {
                                img(image)
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .rounded(px(if current { 14. } else { 15. }))
                                    .object_fit(ObjectFit::Cover)
                            })),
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
