use std::{collections::HashMap, sync::Arc};

use gpui::{BoxShadow, Image, ImageFormat, IntoElement, Styled, div, px};

use crate::{
    color::Color,
    glyphs,
    theme::{IconPack, Theme},
};

pub struct Glyph {
    pub width: f32,
    pub height: f32,
    pub secondary: &'static str,
    pub primary: &'static str,
}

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

    fn glyph(self) -> &'static Glyph {
        match self {
            Self::Files => &glyphs::FOLDER_OPEN,
            Self::Store => &glyphs::BAG_SHOPPING,
            Self::System => &glyphs::GAUGE_HIGH,
            Self::Settings => &glyphs::GEAR,
            Self::Deploy => &glyphs::ROCKET_LAUNCH,
            Self::Secrets => &glyphs::KEY,
            Self::Terminal => &glyphs::TERMINAL,
            Self::Manual => &glyphs::BOOK_OPEN,
        }
    }

    fn swapped(self) -> bool {
        self == Self::Store
    }
}

const SQUIRCLE: &str = include_str!("squircle.txt");
const GLYPH: f32 = 38.0;
pub const BLEED: f32 = 8.0;

fn duotone(glyph: &Glyph, primary: &str, secondary: &str, fade: f32, swap: bool) -> String {
    let k = GLYPH / glyph.width.max(glyph.height);
    let (x, y) = (32.0 - glyph.width * k / 2.0, 32.0 - glyph.height * k / 2.0);
    let (back, front) = if swap {
        (primary, secondary)
    } else {
        (secondary, primary)
    };
    let (back_fade, front_fade) = if swap { (1.0, fade) } else { (fade, 1.0) };
    format!(
        r#"<g transform="translate({x} {y}) scale({k})"><path d="{}" fill="{back}" opacity="{back_fade}"/><path d="{}" fill="{front}" opacity="{front_fade}"/></g>"#,
        glyph.secondary, glyph.primary
    )
}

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
struct Hue {
    soft: Color,
    color: Color,
}

impl Hue {
    fn of(hex: Option<&str>) -> Hue {
        let parsed = hex
            .and_then(|h| h.strip_prefix('#'))
            .filter(|h| h.len() == 6)
            .and_then(|h| u32::from_str_radix(h, 16).ok());
        let Some(value) = parsed else {
            return Builtin::Files.hue(false);
        };
        let channel = |shift: u32| ((value >> shift) & 0xff) as f32;
        let soft = |shift: u32| (channel(shift) * 0.55 + 255.0 * 0.45).round() as u32;
        Hue {
            soft: Color::hex((soft(16) << 16) | (soft(8) << 8) | soft(0)),
            color: Color::hex(value),
        }
    }
}

enum Art<'a> {
    Builtin(Builtin),
    Glyph { image: &'a str, hue: Hue },
}

impl Art<'_> {
    fn hue(&self, dark: bool) -> Hue {
        match self {
            Art::Builtin(app) => app.hue(dark),
            Art::Glyph { hue, .. } => *hue,
        }
    }

    fn swapped(&self) -> bool {
        matches!(self, Art::Builtin(app) if app.swapped())
    }

    fn can_tint(&self) -> bool {
        !matches!(self, Art::Builtin(Builtin::Files))
    }

    fn draw(&self, primary: &str, secondary: &str, fade: f32, swap: bool) -> String {
        match self {
            Art::Builtin(app) => duotone(app.glyph(), primary, secondary, fade, swap),
            Art::Glyph { image, .. } => {
                let at = 32.0 - GLYPH / 2.0;
                format!(
                    r#"<mask id="gm" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64" mask-type="alpha"><image href="{}" x="{at}" y="{at}" width="{GLYPH}" height="{GLYPH}"/></mask><rect x="{at}" y="{at}" width="{GLYPH}" height="{GLYPH}" fill="{primary}" mask="url(#gm)"/>"#,
                    attr(image)
                )
            }
        }
    }
}

fn attr(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

const BASE_TOP: Color = Color::hex(0x1a1d24);
const BASE_BOTTOM: Color = Color::hex(0x111419);

fn dark_base(tint: Color, fade_to: Color, strength: f32, extra_defs: &str) -> String {
    let over = |base: Color, tint: Color| Color {
        r: base.r + (tint.r - base.r) * strength,
        g: base.g + (tint.g - base.g) * strength,
        b: base.b + (tint.b - base.b) * strength,
        a: 1.0,
    };
    let top = over(BASE_TOP, tint);
    let bottom = over(BASE_BOTTOM, tint.mix_oklch(55.0, fade_to));
    format!(
        r##"<defs>{}<linearGradient id="r" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".1"/><stop offset=".45" stop-color="#fff" stop-opacity="0"/></linearGradient><clipPath id="q"><path d="{SQUIRCLE}"/></clipPath>{extra_defs}</defs><image href="{}" x=".5" y=".5" width="63" height="63" preserveAspectRatio="none" image-rendering="optimizeSpeed" clip-path="url(#q)"/><path d="{SQUIRCLE}" fill="none" stroke="url(#r)" stroke-width="1.2" transform="translate(.6 .6) scale(.981)"/>"##,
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
        let body = dark_base(accent.color, accent.dark, 0.3, "") + &picture;
        let fill = r#"fill="url(#b)""#;
        return svg_at(size, tile(fill, shade_of(theme), &body).replace(SQUIRCLE, shape));
    }
    let fill = format!(r##"fill="#fff" stroke="{}" stroke-width="{}""##, theme.outline.css(), 64.0 / size);
    svg_at(size, tile(&fill, shade_of(theme), &picture).replace(SQUIRCLE, shape))
}

/// A tile covered edge to edge by `art`, a square picture with a background of its own.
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
        (edge, String::new())
    };
    let body = format!(
        r##"<defs><filter id="t" color-interpolation-filters="sRGB" x="-25%" y="-25%" width="150%" height="160%"><feDropShadow dx="0" dy="0.6" stdDeviation="0.6" flood-color="{shade}" flood-opacity=".07"/><feDropShadow dx="0" dy="3" stdDeviation="3.5" flood-color="{shade}" flood-opacity=".14"/></filter><linearGradient id="r" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".1"/><stop offset=".45" stop-color="#fff" stop-opacity="0"/></linearGradient><clipPath id="q"><path d="{SQUIRCLE}"/></clipPath></defs>{under}<g filter="url(#t)"><image href="{}" width="64" height="64" clip-path="url(#q)"/></g>{over}"##,
        attr(art)
    );
    svg_at(size, body.replace(SQUIRCLE, shape))
}

impl Builtin {
    fn hue(self, dark: bool) -> Hue {
        let (soft, color) = match (self, dark) {
            (Self::Files, _) => (0x6cb4ff, 0x1f6bea),
            (Self::Store, _) => (0xff8fb6, 0xe2367c),
            (Self::System, _) => (0x4fe0b6, 0x0f9e7a),
            (Self::Settings, false) => (0x4a505c, 0x22262e),
            (Self::Settings, true) => (0x9aa3b2, 0x5b6372),
            (Self::Deploy, _) => (0xffb766, 0xef6a1d),
            (Self::Secrets, _) => (0xb9a2ff, 0x6a3fe0),
            (Self::Terminal, _) => (0xffd866, 0xc98a00),
            (Self::Manual, _) => (0xff9f94, 0xd63d34),
        };
        Hue {
            soft: Color::hex(soft),
            color: Color::hex(color),
        }
    }
}

fn gradient(id: &str, top: Color, bottom: Color) -> String {
    format!(
        r#"<linearGradient id="{id}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient>"#,
        top.css(),
        bottom.css()
    )
}

fn themed(art: &Art, theme: &Theme, bright: bool, pack: IconPack) -> Arc<Image> {
    let accent = theme.accent;
    let vivid = pack == IconPack::Duo;
    let swap = art.swapped();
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
        let top = if bright {
            hue.soft.mix_oklch(45.0, Color::WHITE)
        } else {
            hue.soft
        };
        let bottom = if bright { hue.soft } else { hue.color };
        let base = dark_base(hue.color, fade_to, strength, &gradient("m", top, bottom));
        let body = format!(
            "{base}{}",
            art.draw(
                "url(#m)",
                &hue.soft.css(),
                if bright { 0.85 } else { 0.5 },
                false
            )
        );
        return svg(tile(r#"fill="url(#b)""#, shade_of(theme), &body));
    }
    let tinted = vivid && art.can_tint();
    let hue = if vivid {
        art.hue(false)
    } else {
        Hue {
            soft: accent.soft,
            color: accent.color,
        }
    };
    let defs = format!(
        r##"<defs>{}<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".35"/><stop offset=".5" stop-color="#fff" stop-opacity="0"/></linearGradient><filter id="s" x="-30%" y="-30%" width="160%" height="160%"><feDropShadow dx="0" dy="1.2" stdDeviation="1.2" flood-color="#000" flood-opacity=".22"/></filter></defs>"##,
        gradient("m", hue.soft, hue.color)
    );
    let primary = if tinted {
        "#fff".to_owned()
    } else {
        "url(#m)".to_owned()
    };
    let secondary = match (swap, tinted) {
        (_, true) => "#fff".to_owned(),
        (true, false) => hue.color.css(),
        (false, false) => hue.soft.css(),
    };
    let fade = match (swap, tinted) {
        (true, true) => 0.6,
        (true, false) => 1.0,
        (false, true) => 0.5,
        (false, false) => 0.55,
    };
    let sheen = if tinted {
        format!(r#"<path d="{SQUIRCLE}" fill="url(#g)"/>"#)
    } else {
        String::new()
    };
    let filter = if tinted { r#" filter="url(#s)""# } else { "" };
    let body = format!(
        "{defs}{sheen}<g{filter}>{}</g>",
        art.draw(&primary, &secondary, fade, swap)
    );
    let fill = if tinted {
        r#"fill="url(#m)""#.to_owned()
    } else {
        format!(r##"fill="#fff" stroke="{}""##, theme.outline.css())
    };
    svg(tile(&fill, shade_of(theme), &body))
}

#[derive(Default)]
pub struct Icons {
    cache: HashMap<(Builtin, bool, bool, IconPack, [u32; 3]), Arc<Image>>,
    apps: HashMap<u64, Arc<Image>>,
}

impl Icons {
    pub fn builtin(&mut self, app: Builtin, theme: &Theme, bright: bool) -> Arc<Image> {
        self.packed(app, theme, bright, theme.icons)
    }

    pub fn packed(
        &mut self,
        app: Builtin,
        theme: &Theme,
        bright: bool,
        pack: IconPack,
    ) -> Arc<Image> {
        let c = theme.accent.color;
        let key = (
            app,
            theme.dark,
            bright,
            pack,
            [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()],
        );
        self.cache
            .entry(key)
            .or_insert_with(|| themed(&Art::Builtin(app), theme, bright, pack))
            .clone()
    }

    pub fn app(&mut self, image: Option<&str>, glyph: bool, hue: Option<&str>, theme: &Theme) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (image, glyph, hue, theme.dark, theme.icons, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]).hash(&mut hasher);
        self.apps
            .entry(hasher.finish())
            .or_insert_with(|| match image {
                Some(image) if glyph => themed(&Art::Glyph { image, hue: Hue::of(hue) }, theme, true, theme.icons),
                other => plain_tile(theme, other, SQUIRCLE, 64.0),
            })
            .clone()
    }

    /// An app's tile with its own [`squircle`] power, drawn for the size it's shown at.
    pub fn shaped(&mut self, image: Option<&str>, size: f32, power: f32, theme: &Theme) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("shaped", image, size.to_bits(), power.to_bits(), theme.dark, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]).hash(&mut hasher);
        self.apps.entry(hasher.finish()).or_insert_with(|| plain_tile(theme, image, &squircle(power), size)).clone()
    }

    /// An app's own [`full_tile`], with the usual shape unless it has a [`squircle`] power.
    pub fn full(&mut self, art: &str, size: f32, power: Option<f32>, theme: &Theme) -> Arc<Image> {
        use std::hash::{Hash, Hasher};
        let c = theme.accent.color;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("full", art, size.to_bits(), power.map(f32::to_bits), theme.dark, [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]).hash(&mut hasher);
        self.apps
            .entry(hasher.finish())
            .or_insert_with(|| full_tile(theme, art, &power.map_or_else(|| SQUIRCLE.to_owned(), squircle), size))
            .clone()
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
