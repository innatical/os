use std::{collections::HashMap, sync::Arc};

use gpui::{
    AnyElement, App, AppContext, Bounds, ElementId, Entity, FontWeight, Image, ImageFormat, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, Point, StatefulInteractiveElement, Styled, StyledImage, canvas, div, img,
    prelude::FluentBuilder, px, relative,
};
use innos_look::Photo;

use crate::{
    icon::{Builtin, Icons},
    icon_pack, icon_set,
    color::Color,
    input::TextInput,
    palette,
    prefs::{self, Mode, Prefs},
    session::Session,
    theme::{Accent, IconPack, Theme, Wallpaper},
    wallpaper::{self, Served, THUMBNAIL, Upload, wallpaper_svg},
    widgets::{Size, Variant, button, icon},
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
    match wallpaper::served(&theme.with_wallpaper(kind), THUMBNAIL as f32, None, cx) {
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
        .text_size(px(18.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// A small picture of the desktop with a window open, in the light or the dark look.
fn mode_picture(theme: &Theme, dark: bool, cx: &mut App) -> gpui::Div {
    let look = Theme::new(theme.accent, dark).with_wallpaper(theme.wallpaper).with_icons(theme.icons);
    let wall = look.wall;
    let bar = |width: f32, color: Color| div().h(px(5.)).w(relative(width)).rounded_full().bg(color);
    let image = (theme.dark == dark || theme.wallpaper.photo().is_some()).then(|| thumb(theme.wallpaper, &look, cx)).flatten();
    let (ink, faint) = (look.foreground.alpha(0.5), look.foreground.alpha(0.18));
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .rounded(px(12.))
        .bg(wall)
        .children(image.map(|image| {
            img(image).absolute().inset_0().size_full().rounded(px(12.)).object_fit(ObjectFit::Cover)
        }))
        .child(
            div()
                .absolute()
                .left(relative(0.14))
                .right(relative(0.14))
                .top(relative(0.2))
                .bottom(relative(0.14))
                .p_2()
                .flex()
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .border_color(look.border)
                .bg(look.panel)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .w(relative(0.28))
                        .child(bar(0.8, look.primary))
                        .child(bar(0.9, faint))
                        .child(bar(0.6, faint)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .gap(px(6.))
                        .p_2()
                        .rounded(px(5.))
                        .bg(look.sheet)
                        .child(bar(0.5, ink))
                        .child(bar(0.9, faint))
                        .child(bar(0.7, faint)),
                ),
        )
}

fn mode_card(mode: Mode, name: &'static str, current: bool, theme: &Theme, cx: &mut App) -> gpui::Stateful<gpui::Div> {
    let hover = theme.foreground.alpha(0.3);
    let picture = match mode {
        Mode::Light => mode_picture(theme, false, cx).into_any_element(),
        Mode::Dark => mode_picture(theme, true, cx).into_any_element(),
        Mode::System => div()
            .flex()
            .gap_1()
            .size_full()
            .child(div().flex_1().h_full().child(mode_picture(theme, false, cx)))
            .child(div().flex_1().h_full().child(mode_picture(theme, true, cx)))
            .into_any_element(),
    };
    div()
        .id(name)
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(130.))
        .max_w(px(260.))
        .gap_2()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .on_click(move |_, _, cx| prefs::set_mode(mode, cx))
        .child(
            div()
                .p(px(3.))
                .rounded_2xl()
                .border_2()
                .border_color(if current { theme.primary } else { theme.foreground.alpha(0.1) })
                .when(!current, |el| el.hover(move |s| s.border_color(hover)))
                .child(div().w_full().h(px(118.)).child(picture)),
        )
        .child(name)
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

fn show_hex(accent: &str, cx: &mut App) {
    if let Some(field) = cx.try_global::<HexField>().map(|f| f.0.clone()) {
        let shown = Color::parse(accent).unwrap_or(Accent::named(accent).color).css();
        field.update(cx, |field, cx| field.set_value(shown, cx));
    }
}

/// The photo whose accent is offered to someone who chose their own.
#[derive(Default)]
struct Offer(Option<&'static Photo>);

impl gpui::Global for Offer {}

fn pick_photo(photo: &'static Photo, cx: &mut App) {
    let accent = palette::photo_accent(photo).css();
    let prefs = cx.global::<Prefs>();
    let keep = prefs.picked_accent();
    let offer = keep && prefs.look.accent != accent;
    cx.set_global(Offer(offer.then_some(photo)));
    if !keep {
        show_hex(&accent, cx);
    }
    prefs::set_look(
        |look| {
            look.wallpaper = photo.id.into();
            if !keep {
                look.accent = accent;
                look.match_wallpaper = true;
            }
        },
        cx,
    );
}

fn pick_own_image(cx: &mut App) {
    let matching = cx.global::<Prefs>().look.match_wallpaper;
    let accent = palette::own_colors(cx).first().map(|c| c.css()).filter(|_| matching);
    if let Some(accent) = &accent {
        show_hex(accent, cx);
    }
    prefs::set_look(
        |look| {
            look.wallpaper = "custom".into();
            if let Some(accent) = accent {
                look.accent = accent;
            }
        },
        cx,
    );
}

fn offer(photo: &'static Photo, theme: &Theme) -> gpui::Div {
    let color = palette::photo_accent(photo);
    let dot = |color: Color| div().size_5().flex_none().rounded_full().bg(color);
    div()
        .col_span_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .p_3()
        .pl_4()
        .rounded_2xl()
        .bg(theme.card)
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(dot(theme.accent.color))
                .child(icon("arrow-right").size_4().text_color(theme.mist))
                .child(dot(color))
                .child(div().ml_1().child("It looks better with this accent")),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .gap_2()
                .child(button("keep-accent", "Keep mine", Variant::Outline, Size::Small, theme).on_click(|_, _, cx| {
                    cx.set_global(Offer(None));
                    cx.refresh_windows();
                }))
                .child(
                    button("use-accent", "Use it", Variant::Primary, Size::Small, theme)
                        .on_click(move |_, _, cx| pick_accent(color.css(), true, cx)),
                ),
        )
}

fn pick_accent(accent: String, matching: bool, cx: &mut App) {
    cx.set_global(Offer(None));
    show_hex(&accent, cx);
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
    let accent = cx.global::<Prefs>().accent_name(look);
    let preset = ACCENTS.iter().find(|(id, ..)| accent == *id).map(|(id, ..)| *id);
    let custom = Color::parse(&look.accent).filter(|_| preset.is_none());
    let walled = match Wallpaper::named(&look.wallpaper) {
        Wallpaper::Photo(_) => true,
        Wallpaper::Custom => look.image.is_some(),
        _ => false,
    };
    let found = if walled { palette::wallpaper_colors(cx) } else { Vec::new() };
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

const SAMPLES: [&str; 9] =
    ["house", "folder", "bell", "gear", "lock", "calendar", "envelope", "wifi", "magnifying-glass"];

fn interface_icons(look: &api::LookPrefs, theme: &Theme, cx: &mut App) -> gpui::Div {
    let row = |solid: bool| {
        div().flex().justify_between().children(SAMPLES.map(|name| {
            let name = if solid { format!("solid-{name}") } else { name.to_owned() };
            icon(&name).size(px(22.)).text_color(theme.foreground)
        }))
    };
    let samples = div()
        .flex()
        .flex_col()
        .gap_5()
        .p_5()
        .rounded_2xl()
        .bg(theme.card)
        .child(row(false))
        .child(row(true));
    let pack = icon_set::pack();
    let detail = match &pack {
        Some(pack) if pack.author.is_empty() => pack.name.clone(),
        Some(pack) => format!("{} by {}", pack.name, pack.author),
        None => "Default".into(),
    };
    let can_choose = icon_pack::can_choose(cx);
    let buttons = div()
        .flex()
        .flex_none()
        .gap_2()
        .when(look.icon_pack.is_some(), |el| {
            el.child(
                button("remove-pack", "Remove", Variant::Outline, Size::Small, theme)
                    .on_click(|_, _, cx| icon_pack::forget(cx)),
            )
        })
        .when(can_choose, |el| {
            el.child(
                button("choose-pack", "Choose…", Variant::Outline, Size::Small, theme)
                    .on_click(|_, _, cx| icon_pack::choose(cx)),
            )
        });
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(heading("Icons"))
        .child(samples)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).child("Icon pack"))
                        .child(div().text_size(px(14.)).text_color(theme.mist).child(detail)),
                )
                .child(buttons),
        )
        .children(icon_pack::problem(cx).map(|p| div().text_size(px(14.)).text_color(theme.destructive).child(p)))
}

fn picture(image: Arc<Image>, current: bool) -> AnyElement {
    img(image)
        .absolute()
        .inset_0()
        .size_full()
        .rounded(px(if current { 14. } else { 15. }))
        .object_fit(ObjectFit::Cover)
        .into_any_element()
}

/// A photo's thumbnail, which isn't asked for until it's nearly in view.
fn lazy_picture(photo: &'static Photo, current: bool, theme: &Theme, cx: &App) -> AnyElement {
    const NEARLY: f32 = 200.;

    if let Some(image) = wallpaper::held_thumbnail(photo, cx) {
        return picture(image, current);
    }
    let theme = *theme;
    div()
        .absolute()
        .inset_0()
        .rounded(px(if current { 14. } else { 15. }))
        .bg(Color::hex(photo.edge))
        .child(
            canvas(
                move |bounds, window, cx| {
                    let shown = Bounds { origin: Point::default(), size: window.viewport_size() };
                    if shown.dilate(px(NEARLY)).intersects(&bounds) {
                        thumb(Wallpaper::Photo(photo), &theme, cx);
                    }
                },
                |_, _, _, _| {},
            )
            .size_full(),
        )
        .into_any_element()
}

/// A wallpaper to choose, with its name under it.
fn tile(
    id: &'static str,
    name: &'static str,
    picture: Option<AnyElement>,
    current: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_2()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(
            div()
                .w_full()
                .rounded_2xl()
                .overflow_hidden()
                .when(current, |el| el.border_2().border_color(theme.primary))
                .when(!current, |el| {
                    el.border_1().border_color(theme.foreground.alpha(0.1))
                })
                .child(div().w_full().relative().pt(relative(0.625)).children(picture)),
        )
        .child(name)
}

fn photo_grid(columns: u16, look: &api::LookPrefs, theme: &Theme, cx: &mut App) -> Option<gpui::Div> {
    let photos = wallpaper::photos(cx);
    if photos.is_empty() {
        return None;
    }
    let shown = Wallpaper::named(&look.wallpaper).photo();
    let at = photos.iter().position(|&photo| shown == Some(photo));
    let offered = cx.try_global::<Offer>().and_then(|offer| offer.0);
    let offered = offered.filter(|_| offered == shown && cx.global::<Prefs>().picked_accent());
    let row_end = at.map(|at| ((at / columns as usize + 1) * columns as usize).min(photos.len()) - 1);

    let mut grid = div().grid().grid_cols(columns).gap_x_4().gap_y_5();
    for (i, photo) in photos.into_iter().enumerate() {
        let current = at == Some(i);
        let picture = lazy_picture(photo, current, theme, cx);
        let credit = div()
            .mt(px(-6.))
            .truncate()
            .text_size(px(13.))
            .font_weight(FontWeight::NORMAL)
            .text_color(theme.mist)
            .child(format!("by {}", photo.by));
        grid = grid
            .child(
                tile(photo.id, photo.name, Some(picture), current, theme)
                    .child(credit)
                    .on_click(move |_, _, cx| pick_photo(photo, cx)),
            )
            .children(offered.filter(|_| row_end == Some(i)).map(|photo| offer(photo, theme)));
    }
    Some(grid)
}

pub fn appearance(panel: f32, theme: &Theme, cx: &mut App) -> AnyElement {
    let prefs = cx.global::<Prefs>();
    let look = prefs.look.clone();
    let on_desktop = prefs.on_desktop;
    let selected = if on_desktop && prefs.mode == Mode::System {
        if prefs.dark() {
            Mode::Dark
        } else {
            Mode::Light
        }
    } else {
        prefs.mode
    };

    let mut modes = div().flex().flex_wrap().gap_4();
    for (mode, name) in [(Mode::Light, "Light"), (Mode::Dark, "Dark"), (Mode::System, "Match this device")] {
        if on_desktop && mode == Mode::System {
            continue;
        }
        modes = modes.child(mode_card(mode, name, selected == mode, theme, cx));
    }

    let colors = color_section(&look, theme, cx);

    let columns = if panel >= 576.0 { 3 } else { 2 };
    let mut walls = div().grid().grid_cols(columns).gap_x_4().gap_y_5();
    for (id, name) in WALLPAPERS {
        let kind = Wallpaper::named(id);
        let current = Wallpaper::named(&look.wallpaper) == kind;
        let image = thumb(kind, theme, cx);
        walls = walls.child(
            tile(id, name, image.map(|image| picture(image, current)), current, theme)
                .on_click(move |_, _, cx| prefs::set_look(|look| look.wallpaper = id.into(), cx)),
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
                    (false, true) => pick_own_image(cx),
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

    let photos = photo_grid(columns, &look, theme, cx);

    let icons = interface_icons(&look, theme, cx);
    let mut packs = div().flex().flex_col().gap_2();
    for (id, name, pack) in PACKS {
        let current = IconPack::named(&look.icons) == pack;
        let hover = theme.card_hover;
        let mut preview = div()
            .flex()
            .flex_1()
            .flex_wrap()
            .justify_end()
            .min_w_0()
            .h(px(50.))
            .m(px(-5.))
            .p(px(5.))
            .gap_x_2()
            .gap_y(px(20.))
            .overflow_hidden();
        for app in Builtin::ALL {
            let image = cx.global_mut::<Icons>().packed(app, theme, pack);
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
                .bg(theme.card)
                .border_2()
                .border_color(theme.primary.alpha(if current { 1. } else { 0. }))
                .when(!current, |el| el.hover(move |s| s.bg(hover)))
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
        .children(photos.map(|photos| div().flex().flex_col().gap_4().child(heading("Photos")).child(photos)))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(heading("App icons"))
                .child(packs),
        )
        .child(icons)
        .into_any_element()
}
