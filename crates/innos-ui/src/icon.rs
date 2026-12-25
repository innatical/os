use std::{collections::HashMap, sync::Arc};

use gpui::{BoxShadow, DevicePixels, Image, ImageFormat, IntoElement, Styled, SvgRenderer, SvgSize, div, px, size};

use crate::{
    app_icon::{Drawing, Shipped, Showing, Shown, two_tones},
    apps::files::looks::Look,
    color::Color,
    icon_set,
    picture::{Picture, STANDING},
    theme::{IconPack, Theme},
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Builtin {
    Files,
    Store,
    System,
    Settings,
    Deploy,
    Secrets,
    Terminal,
    Manual,
}

impl Builtin {
    pub const ALL: [Self; 8] = [
        Self::Files,
        Self::Store,
        Self::System,
        Self::Deploy,
        Self::Secrets,
        Self::Terminal,
        Self::Settings,
        Self::Manual,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Store => "Apps",
            Self::System => "Stats",
            Self::Settings => "Settings",
            Self::Deploy => "Deploy",
            Self::Secrets => "Secrets",
            Self::Terminal => "Terminal",
            Self::Manual => "Manual",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Store => "store",
            Self::System => "system",
            Self::Settings => "settings",
            Self::Deploy => "deploy",
            Self::Secrets => "secrets",
            Self::Terminal => "terminal",
            Self::Manual => "manual",
        }
    }
}

const SQUIRCLE: &str = include_str!("squircle.txt");
const GLYPH: f32 = 64.0 * STANDING;
pub const BLEED: f32 = 8.0;

fn tile(fill: &str, shade: Color, extra: &str) -> String {
    let shade = shade.alpha(1.0).css();
    format!(
        r##"<defs><filter id="t" x="-25%" y="-25%" width="150%" height="160%"><feDropShadow dx="0" dy="0.6" stdDeviation="0.6" flood-color="{shade}" flood-opacity=".07"/><feDropShadow dx="0" dy="3" stdDeviation="3.5" flood-color="{shade}" flood-opacity=".14"/></filter></defs><path d="{SQUIRCLE}" {fill} filter="url(#t)"/>{extra}"##
    )
}

/// The shadow under icons: the theme's darkest accent, so it reads as part of the scene rather than grey.
pub fn shade_of(theme: &Theme) -> Color {
    if theme.dark { Color::BLACK } else { theme.accent.dark }
}

fn svg(body: String) -> Arc<Image> {
    svg_at(64.0, body)
}

/// Drawn for a tile shown at `tile` points: gpui rasterizes at the SVG's own size, and scaling that down breaks up thin borders.
fn svg_at(tile: f32, body: String) -> Arc<Image> {
    let (min, size) = (-BLEED, 64.0 + BLEED * 2.0);
    let shown = size * tile / 64.0;
    let text = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{min} {min} {size} {size}" width="{shown}" height="{shown}">{body}</svg>"#
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, text.into_bytes()))
}

#[derive(Clone, Copy)]
pub(crate) struct Hue {
    pub soft: Color,
    pub color: Color,
}

impl Hue {
    fn of(hex: Option<&str>) -> Hue {
        let parsed = hex
            .and_then(|h| h.strip_prefix('#'))
            .filter(|h| h.len() == 6)
            .and_then(|h| u32::from_str_radix(h, 16).ok());
        let Some(value) = parsed else {
            return Hue { soft: Color::hex(0x6cb4ff), color: Color::hex(0x1f6bea) };
        };
        let channel = |shift: u32| ((value >> shift) & 0xff) as f32;
        let soft = |shift: u32| (channel(shift) * 0.55 + 255.0 * 0.45).round() as u32;
        Hue {
            soft: Color::hex((soft(16) << 16) | (soft(8) << 8) | soft(0)),
            color: Color::hex(value),
        }
    }
}

impl Hue {
    /// The accent as it's drawn on a light tile. The grayer it is, the darker it has to be to stand out.
    pub(crate) fn ink(theme: &Theme) -> Hue {
        let accent = theme.accent;
        let gray = ((0.1 - accent.color.oklch().1) / 0.06).clamp(0.0, 1.0);
        let deepen = |color: Color, most: f32| {
            let (l, c, h) = color.oklch();
            Color::from_oklch(l + (l.min(most) - l) * gray, c, h)
        };
        Hue { soft: deepen(accent.soft, 0.64), color: deepen(accent.color, 0.38) }
    }
}

/// What goes on an icon's tile: a drawing of our own, or an app's icon in two tones, from [`Picture::glyph`].
enum Art<'a> {
    Ours(Drawing, Option<Showing>),
    Glyph { image: &'a str, hue: Hue },
}

impl Art<'_> {
    fn hue(&self, dark: bool) -> Hue {
        match self {
            Art::Ours(drawing, _) => drawing.hue(dark).0,
            Art::Glyph { hue, .. } => *hue,
        }
    }

    fn draw(&self, theme: &Theme, pack: IconPack) -> String {
        match self {
            Art::Ours(drawing, showing) => {
                let (art, defs) = drawing.draw(*showing, theme, pack);
                format!(r##"<defs>{defs}<clipPath id="edge"><path d="{SQUIRCLE}"/></clipPath></defs><g clip-path="url(#edge)">{art}</g>"##)
            }
            Art::Glyph { image, hue } => {
                let at = 32.0 - GLYPH / 2.0;
                let (image, defs) = (attr(image), two_tones(*hue, theme, pack));
                let layer = |tone: &str, by: &str| {
                    format!(
                        r#"<mask id="in-{tone}" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64" mask-type="{by}"><image href="{image}" x="{at}" y="{at}" width="{GLYPH}" height="{GLYPH}"/></mask><rect x="{at}" y="{at}" width="{GLYPH}" height="{GLYPH}" fill="url(#tone-{tone})" mask="url(#in-{tone})"/>"#
                    )
                };
                format!("<defs>{defs}</defs>{}{}", layer("mid", "alpha"), layer("main", "luminance"))
            }
        }
    }
}

fn attr(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

const BASE_TOP: Color = Color::hex(0x1a1d24);
const BASE_BOTTOM: Color = Color::hex(0x111419);

fn dark_base(tint: Color, fade_to: Color, strength: f32) -> String {
    let over = |base: Color, tint: Color| Color {
        r: base.r + (tint.r - base.r) * strength,
        g: base.g + (tint.g - base.g) * strength,
        b: base.b + (tint.b - base.b) * strength,
        a: 1.0,
    };
    let top = over(BASE_TOP, tint);
    let bottom = over(BASE_BOTTOM, tint.mix_oklch(55.0, fade_to));
    format!(
        r##"<defs>{}<linearGradient id="r" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".1"/><stop offset=".45" stop-color="#fff" stop-opacity="0"/></linearGradient><clipPath id="q"><path d="{SQUIRCLE}"/></clipPath></defs><image href="{}" x=".5" y=".5" width="63" height="63" preserveAspectRatio="none" image-rendering="optimizeSpeed" clip-path="url(#q)"/><path d="{SQUIRCLE}" fill="none" stroke="url(#r)" stroke-width="1.2" transform="translate(.6 .6) scale(.981)"/>"##,
        gradient("b", BASE_TOP, BASE_BOTTOM),
        dithered_gradient(top, bottom),
    )
}

/// SVG gradients rasterize to 8 bits without dithering, which bands across a dark tile.
fn dithered_gradient(top: Color, bottom: Color) -> String {
    use base64::Engine;
    use image::{
        ImageEncoder,
        codecs::png::{CompressionType, FilterType, PngEncoder},
    };
    const SIZE: u32 = 252;
    const BAYER: [[f32; 4]; 4] = [
        [0., 8., 2., 10.],
        [12., 4., 14., 6.],
        [3., 11., 1., 9.],
        [15., 7., 13., 5.],
    ];
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 3) as usize);
    for y in 0..SIZE {
        let t = (y as f32 + 0.5) / SIZE as f32;
        let row = [
            top.r + (bottom.r - top.r) * t,
            top.g + (bottom.g - top.g) * t,
            top.b + (bottom.b - top.b) * t,
        ];
        for x in 0..SIZE {
            let threshold = (BAYER[(y % 4) as usize][(x % 4) as usize] + 0.5) / 16.0;
            pixels.extend(row.map(|c| (c * 255.0 + threshold).floor().clamp(0.0, 255.0) as u8));
        }
    }
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Best, FilterType::Adaptive)
        .write_image(&pixels, SIZE, SIZE, image::ExtendedColorType::Rgb8)
        .expect("encoding an in-memory png");
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    )
}

/// A squircle on the icon tile's 64-unit grid. [`SQUIRCLE`] is 3.4; a higher power is squarer.
fn squircle(power: f32) -> String {
    let at = |v: f32| 32.0 + 31.5 * v.signum() * v.abs().powf(2.0 / power);
    let points: Vec<String> = (0..128)
        .map(|i| (i as f32 * std::f32::consts::TAU / 128.0).sin_cos())
        .map(|(sin, cos)| format!("{:.2} {:.2}", at(cos), at(sin)))
        .collect();
    format!("M{}Z", points.join("L"))
}

/// A light tile's edge as if lit from above: bright along the top and shaded along the bottom.
fn sunlit_rim(shade: Color, glow: f32) -> String {
    let shade = shade.css();
    format!(
        r##"<defs><linearGradient id="sr" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity="{glow}"/><stop offset=".45" stop-color="#fff" stop-opacity="0"/><stop offset=".55" stop-color="{shade}" stop-opacity="0"/><stop offset="1" stop-color="{shade}" stop-opacity=".2"/></linearGradient></defs><path d="{SQUIRCLE}" fill="none" stroke="url(#sr)" stroke-width="1.2" transform="translate(.6 .6) scale(.981)"/>"##
    )
}

/// The fill of a light tile, white fading into a little of the accent, and what goes over it.
fn sunlit(theme: &Theme, size: f32) -> (String, String) {
    let tint = |white: f32| Color::WHITE.mix_oklab(white, theme.accent.color);
    let defs = format!("<defs>{}</defs>", gradient("sun", tint(97.0), tint(84.0)));
    let fill = format!(r#"fill="url(#sun)" stroke="{}" stroke-width="{}""#, theme.outline.css(), 64.0 / size);
    (fill, defs + &sunlit_rim(theme.accent.color, 1.0))
}

fn plain_tile(theme: &Theme, image: Option<&str>, shape: &str, size: f32) -> Arc<Image> {
    let picture = image
        .map(|image| {
            format!(
                r#"<image href="{}" x="11.52" y="11.52" width="40.96" height="40.96" preserveAspectRatio="xMidYMid meet"/>"#,
                attr(image)
            )
        })
        .unwrap_or_default();
    if theme.dark {
        let accent = theme.accent;
        let body = dark_base(accent.color, accent.dark, 0.3) + &picture;
        let fill = r#"fill="url(#b)""#;
        return svg_at(size, tile(fill, shade_of(theme), &body).replace(SQUIRCLE, shape));
    }
    let (fill, over) = sunlit(theme, size);
    svg_at(size, tile(&fill,shade_of(theme), &(over + &picture)).replace(SQUIRCLE, shape))
}

fn read_picture(url: &str, svgs: &SvgRenderer) -> Option<Picture> {
    let image = crate::dock::image_from_data_url(url)?;
    if image.format != ImageFormat::Svg {
        return Picture::read(&image.bytes);
    }
    let side = DevicePixels(256);
    let drawn = svgs.render_parsed(&svgs.parse_svg(&image.bytes).ok()?, SvgSize::Size(size(side, side))).ok()?;
    let mut pixels = drawn.as_bytes(0)?.to_vec();
    pixels.chunks_exact_mut(4).for_each(|bgra| bgra.swap(0, 2));
    let shown = drawn.size(0);
    Picture::new(image::RgbaImage::from_raw(shown.width.0 as u32, shown.height.0 as u32, pixels)?)
}

/// A tile for an app's own icon: a glyph in the accent color, or with the vivid pack, the icon on its
/// `background`, top and bottom, or on one that suits it.
fn picture_tile(theme: &Theme, url: &str, background: Option<[Color; 2]>, shape: &str, size: f32, svgs: &SvgRenderer) -> Arc<Image> {
    let picture = read_picture(url, svgs);
    if theme.icons == IconPack::Paper {
        return match picture.and_then(|picture| picture.glyph(theme.dark)) {
            Some(glyph) => themed(&Art::Glyph { image: &glyph, hue: Hue::of(None) }, theme, theme.icons),
            None => plain_tile(theme, Some(url), shape, size),
        };
    }
    let Some(picture) = picture else { return plain_tile(theme, Some(url), shape, size) };
    let Some((image, share)) = picture.standing(background.is_some()) else {
        return plain_tile(theme, Some(url), shape, size);
    };
    let [top, bottom] = background.unwrap_or_else(|| picture.background());
    let (side, at) = (64.0 * share, 32.0 - 32.0 * share);
    let art = format!(
        r#"<defs>{}</defs><rect width="64" height="64" fill="url(#bg)"/><image href="{image}" x="{at}" y="{at}" width="{side}" height="{side}"/>"#,
        gradient("bg", top, bottom)
    );
    full_tile(theme, &art, shape, size)
}

/// A tile covered edge to edge by `art`, drawn on its 64-unit grid with a background of its own.
/// The filter is sRGB because linear RGB, the default, bands dark art at 8 bits.
fn full_tile(theme: &Theme, art: &str, shape: &str, size: f32) -> Arc<Image> {
    let shade = shade_of(theme).alpha(1.0).css();
    let line = 64.0 / size;
    let (under, over) = if theme.dark {
        let rim = format!(
            r##"<path d="{SQUIRCLE}" fill="none" stroke="url(#r)" stroke-width="1.2" transform="translate(.6 .6) scale(.981)"/>"##
        );
        (String::new(), rim)
    } else {
        let edge = format!(
            r#"<path d="{SQUIRCLE}" fill="none" stroke="{}" stroke-width="{line}"/>"#,
            theme.outline.css()
        );
        (edge, sunlit_rim(theme.accent.dark, 0.5))
    };
    let body = format!(
        r##"<defs><filter id="t" color-interpolation-filters="sRGB" x="-25%" y="-25%" width="150%" height="160%"><feDropShadow dx="0" dy="0.6" stdDeviation="0.6" flood-color="{shade}" flood-opacity=".07"/><feDropShadow dx="0" dy="3" stdDeviation="3.5" flood-color="{shade}" flood-opacity=".14"/></filter><linearGradient id="r" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".1"/><stop offset=".45" stop-color="#fff" stop-opacity="0"/></linearGradient><clipPath id="q"><path d="{SQUIRCLE}"/></clipPath></defs>{under}<g filter="url(#t)"><g clip-path="url(#q)">{art}</g></g>{over}"##
    );
    svg_at(size, body.replace(SQUIRCLE, shape))
}

/// The shadow under a file or folder, which has no tile. It's sRGB like [`full_tile`]'s.
fn loose_shadow(theme: &Theme) -> String {
    let shade = shade_of(theme).alpha(1.0).css();
    let (near, far) = if theme.dark { (0.3, 0.35) } else { (0.12, 0.2) };
    format!(
        r##"<filter id="t" color-interpolation-filters="sRGB" x="-25%" y="-25%" width="150%" height="160%"><feDropShadow dx="0" dy="0.6" stdDeviation="0.6" flood-color="{shade}" flood-opacity="{near}"/><feDropShadow dx="0" dy="2.5" stdDeviation="2.5" flood-color="{shade}" flood-opacity="{far}"/></filter>"##
    )
}

/// A solid icon in the square of `side` around `x` and `y`.
fn solid_at(name: &str, at: [f32; 3], fill: &str) -> String {
    icon_set::nested(&format!("solid-{name}"), at, fill)
}

fn folder(symbol: Option<&str>, size: f32, theme: &Theme) -> Arc<Image> {
    const BACK: &str = "M2 18.7C2 9.23 3.73 7.5 13.2 7.5H20.98C24.17 7.5 24.76 7.7 27.3 9.64L30.2 11.86C32.74 13.8 33.33 14 36.52 14H50.8C60.27 14 62 15.73 62 25.2V44.8C62 54.27 60.27 56 50.8 56H13.2C3.73 56 2 54.27 2 44.8Z";
    const FRONT: &str = "M2 31.2C2 21.73 3.73 20 13.2 20H50.8C60.27 20 62 21.73 62 31.2V44.8C62 54.27 60.27 56 50.8 56H13.2C3.73 56 2 54.27 2 44.8Z";
    const RIM: &str = "M2.5 30.9C2.5 22.11 4.11 20.5 12.9 20.5H51.1C59.89 20.5 61.5 22.11 61.5 30.9V45.1C61.5 53.89 59.89 55.5 51.1 55.5H12.9C4.11 55.5 2.5 53.89 2.5 45.1Z";
    let color = theme.primary;
    let front = [color.mix_oklab(82.0, Color::WHITE), color];
    let symbol = symbol.map(|name| solid_at(name, [32.0, 38.5, 27.0], &color.mix_oklab(62.0, Color::BLACK).css())).unwrap_or_default();
    let body = format!(
        r##"<defs>{}{}<linearGradient id="r" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".45"/><stop offset=".4" stop-color="#fff" stop-opacity="0"/></linearGradient></defs><g filter="url(#t)"><path d="{BACK}" fill="{}"/><path d="{FRONT}" fill="url(#f)"/></g><path d="{RIM}" fill="none" stroke="url(#r)"/>{symbol}"##,
        loose_shadow(theme),
        gradient("f", front[0], front[1]),
        color.mix_oklab(if theme.dark { 76.0 } else { 86.0 }, Color::BLACK).css(),
    );
    svg_at(size, body)
}

/// A sheet of paper with a file's symbol on it, drawn on a page of 384 by 512.
fn page(look: Look, size: f32, theme: &Theme) -> Arc<Image> {
    const SHEET: &str = "M0 83.2C0 12.88 12.88 0 83.2 0H262L384 122V428.8C384 499.12 371.12 512 300.8 512H83.2C12.88 512 0 499.12 0 428.8Z";
    const FOLD: &str = "M262 0V64.4C262 113.08 270.92 122 319.6 122H384Z";
    const PLACE: &str = "translate(9.5 2) scale(.1172)";
    let accent = theme.accent.color;
    let [top, bottom, fold] = match theme.dark {
        true => [22.0, 14.0, 42.0].map(|tint| accent.mix_oklab(tint, Color::hex(0x23262d))),
        false => [2.0, 9.0, 24.0].map(|tint| accent.mix_oklab(tint, Color::WHITE)),
    };
    let ink = look.color(theme).css();
    let symbol = match look.glyph {
        "file" => String::new(),
        glyph if glyph.starts_with("file-") => icon_set::file_symbol(glyph, &ink)
            .map(|art| format!(r#"<g transform="translate(192 325) scale(35) translate(-12 -14.1)">{art}</g>"#))
            .unwrap_or_default(),
        glyph => solid_at(glyph, [192.0, 325.0, 200.0], &ink),
    };
    let body = format!(
        r#"<defs>{}{}</defs><g filter="url(#t)"><path d="{SHEET}" fill="url(#p)" transform="{PLACE}"/></g><g transform="{PLACE}"><path d="{SHEET}" fill="none" stroke="{}" stroke-width="{}"/><path d="{FOLD}" fill="{}"/>{symbol}</g>"#,
        loose_shadow(theme),
        gradient("p", top, bottom),
        theme.outline.css(),
        512.0 / size,
        fold.css(),
    );
    svg_at(size, body)
}

fn gradient(id: &str, top: Color, bottom: Color) -> String {
    format!(
        r#"<linearGradient id="{id}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient>"#,
        top.css(),
        bottom.css()
    )
}

/// A gradient that runs from `from` to `to` on the tile, however tall what it fills is.
pub(crate) fn gradient_across(id: &str, top: Color, bottom: Color, from: f32, to: f32) -> String {
    format!(
        r#"<linearGradient id="{id}" gradientUnits="userSpaceOnUse" x1="0" y1="{from}" x2="0" y2="{to}"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient>"#,
        top.css(),
        bottom.css()
    )
}

fn themed(art: &Art, theme: &Theme, pack: IconPack) -> Arc<Image> {
    let accent = theme.accent;
    let vivid = pack == IconPack::Duo;
    if theme.dark {
        let hue = if vivid {
            art.hue(true)
        } else {
            Hue {
                soft: accent.soft,
                color: accent.color,
            }
        };
        let fade_to = if vivid { Color::BLACK } else { accent.dark };
        let strength = if vivid { 0.45 } else { 0.3 };
        let body = dark_base(hue.color, fade_to, strength) + &art.draw(theme, pack);
        return svg(tile(r#"fill="url(#b)""#, shade_of(theme), &body));
    }
    let hue = if vivid { art.hue(false) } else { Hue::ink(theme) };
    let defs = format!(
        r##"<defs>{}<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".35"/><stop offset=".5" stop-color="#fff" stop-opacity="0"/></linearGradient></defs>"##,
        gradient("m", hue.soft, hue.color)
    );
    let (fill, sheen, rim) = if vivid {
        let sheen = format!(r#"<path d="{SQUIRCLE}" fill="url(#g)"/>"#);
        (r#"fill="url(#m)""#.to_owned(), sheen, sunlit_rim(theme.accent.dark, 0.5))
    } else {
        let (fill, rim) = sunlit(theme, 64.0);
        (fill, String::new(), rim)
    };
    let art = art.draw(theme, pack);
    svg(tile(&fill, shade_of(theme), &format!("{defs}{sheen}{art}{rim}")))
}

type Colors = (bool, IconPack, [u32; 3]);

fn colors(theme: &Theme, pack: IconPack) -> Colors {
    let c = theme.accent.color;
    (theme.dark, pack, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()])
}

#[derive(Default)]
pub struct Icons {
    drawn: HashMap<(Drawing, Colors), Arc<Image>>,
    live: HashMap<(Shipped, Colors), Shown>,
    pub(crate) ticking: bool,
    apps: HashMap<u64, Arc<Image>>,
}

impl Icons {
    pub fn builtin(&mut self, app: Builtin, theme: &Theme) -> Arc<Image> {
        self.packed(app, theme, theme.icons)
    }

    pub fn packed(&mut self, app: Builtin, theme: &Theme, pack: IconPack) -> Arc<Image> {
        self.drawn(Drawing::App(app), theme, pack)
    }

    pub(crate) fn drawn(&mut self, drawing: Drawing, theme: &Theme, pack: IconPack) -> Arc<Image> {
        self.drawn
            .entry((drawing, colors(theme, pack)))
            .or_insert_with(|| themed(&Art::Ours(drawing, None), theme, pack))
            .clone()
    }

    pub(crate) fn shown(&mut self, app: Shipped, theme: &Theme) -> &mut Shown {
        self.live.entry((app, colors(theme, theme.icons))).or_default()
    }

    pub(crate) fn live(&mut self, app: Shipped, showing: Showing, theme: &Theme) -> Arc<Image> {
        let icon = self.shown(app, theme);
        if let Some((shown, image)) = &icon.wanted
            && *shown == showing
        {
            return image.clone();
        }
        let image = themed(&Art::Ours(Drawing::Shipped(app), Some(showing)), theme, theme.icons);
        let old = icon.wanted.replace((showing, image.clone()));
        icon.stale.extend(old.map(|(_, image)| image));
        image
    }

    pub fn app(&mut self, image: Option<&str>, glyph: bool, hue: Option<&str>, theme: &Theme, svgs: &SvgRenderer) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (image, glyph, hue, theme.dark, theme.icons, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]).hash(&mut hasher);
        self.apps
            .entry(hasher.finish())
            .or_insert_with(|| match image {
                Some(image) if glyph => {
                    let layered = read_picture(image, svgs).and_then(|picture| picture.layered());
                    let Some(image) = layered.as_deref() else { return plain_tile(theme, None, SQUIRCLE, 64.0) };
                    themed(&Art::Glyph { image, hue: Hue::of(hue) }, theme, theme.icons)
                }
                Some(image) => picture_tile(theme, image, None, SQUIRCLE, 64.0, svgs),
                None => plain_tile(theme, None, SQUIRCLE, 64.0),
            })
            .clone()
    }

    /// An app's own icon as a [`picture_tile`], with the usual shape unless it has a [`squircle`] power.
    pub fn pictured(
        &mut self,
        image: Option<&str>,
        background: Option<[&str; 2]>,
        size: f32,
        power: Option<f32>,
        theme: &Theme,
        svgs: &SvgRenderer,
    ) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("pictured", image, background, size.to_bits(), power.map(f32::to_bits), theme.dark, theme.icons, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()])
            .hash(&mut hasher);
        self.apps
            .entry(hasher.finish())
            .or_insert_with(|| {
                let shape = power.map_or_else(|| SQUIRCLE.to_owned(), squircle);
                let background = background.and_then(|[top, bottom]| Some([Color::parse(top)?, Color::parse(bottom)?]));
                match image {
                    Some(image) => picture_tile(theme, image, background, &shape, size, svgs),
                    None => plain_tile(theme, None, &shape, size),
                }
            })
            .clone()
    }

    /// An app's own [`full_tile`], with the usual shape unless it has a [`squircle`] power.
    pub fn full(&mut self, art: &str, size: f32, power: Option<f32>, theme: &Theme) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("full", art, size.to_bits(), power.map(f32::to_bits), theme.dark, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]).hash(&mut hasher);
        self.apps
            .entry(hasher.finish())
            .or_insert_with(|| {
                let art = format!(r#"<image href="{}" width="64" height="64"/>"#, attr(art));
                full_tile(theme, &art, &power.map_or_else(|| SQUIRCLE.to_owned(), squircle), size)
            })
            .clone()
    }

    /// A folder, with what it's for on its front if there's a `symbol`.
    pub fn folder(&mut self, symbol: Option<&'static str>, size: f32, theme: &Theme) -> Arc<Image> {
        self.loose(("folder", symbol, None), size, theme, || folder(symbol, size, theme))
    }

    /// A file that has no picture to show.
    pub fn page(&mut self, look: Look, size: f32, theme: &Theme) -> Arc<Image> {
        self.loose(("page", Some(look.glyph), look.hue), size, theme, || page(look, size, theme))
    }

    fn loose(
        &mut self,
        what: (&str, Option<&str>, Option<u32>),
        size: f32,
        theme: &Theme,
        draw: impl FnOnce() -> Arc<Image>,
    ) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (what, icon_set::version(), size.to_bits(), theme.dark,[c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]).hash(&mut hasher);
        self.apps.entry(hasher.finish()).or_insert_with(draw).clone()
    }
}

impl gpui::Global for Icons {}

/// The width of an icon's SVG stroke at home screen size: one unit of its 64-unit tile.
pub const EDGE: f32 = crate::home::ICON / 64.;

/// The icon tile's drop shadow (its SVG feDropShadow, where stdDeviation is gpui's blur_radius).
pub fn tile_shadow(radius: f32, theme: &Theme) -> impl IntoElement {
    let shade = |alpha: f32| shade_of(theme).alpha(alpha);
    crate::widgets::outer_shadow(
        vec![
            BoxShadow::new(px(0.), px(0.6 * EDGE), shade(0.07).into()).blur_radius(px(0.6 * EDGE)),
            BoxShadow::new(px(0.), px(3. * EDGE), shade(0.14).into()).blur_radius(px(3.5 * EDGE)),
        ],
        radius,
    )
}

/// The icon tile's outline, straddling the edge like an SVG stroke; add it after the content.
pub fn tile_outline(radius: f32, theme: &Theme) -> gpui::Div {
    div()
        .absolute()
        .inset(px(-EDGE / 2.))
        .rounded(px(radius + EDGE / 2.))
        .border(px(EDGE))
        .border_color(theme.outline)
}
