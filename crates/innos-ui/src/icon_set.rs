//! The interface's icons, drawn at any thickness from icons.txt and solid.txt or from an icon pack.

use std::{
    collections::HashMap,
    fmt::Write,
    sync::{Arc, LazyLock, RwLock},
};

use gpui::{SharedString, Svg, SvgRenderer, svg};
use serde::Deserialize;

/// How thick lines are on the 16 unit square an icon fills. They look right from about 1 to 2.5.
pub const REGULAR: f32 = 1.75;

const CUT: f32 = 6.0 / 7.0;
/// Shapes without a solid version are drawn with lines this much thicker instead.
const BOLD: f32 = 1.3;
/// Where a folder's symbol goes: its middle and size.
const MARK: [f32; 3] = [12.0, 13.4, 8.0];
const MAX_PACK: usize = 4 * 1024 * 1024;

type Shapes = HashMap<&'static str, &'static str>;

static LINE: LazyLock<Shapes> = LazyLock::new(|| shapes(include_str!("../icons.txt")));
static SOLID: LazyLock<Shapes> = LazyLock::new(|| shapes(include_str!("../solid.txt")));

static SHOWN: RwLock<Shown> = RwLock::new(Shown { pack: None, version: 0 });

struct Shown {
    pack: Option<Arc<Pack>>,
    version: u32,
}

fn shapes(text: &'static str) -> Shapes {
    text.lines().filter_map(|line| line.split_once(' ')).collect()
}

/// Icons somebody made, to use instead of the built-in ones.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Pack {
    pub name: String,
    pub author: String,
    pub license: String,
    /// The square its shapes are drawn in, or none for the same one as the built-in icons.
    pub view_box: Option<String>,
    /// How thick its lines are at the regular weight, in its own units.
    pub thickness: Option<f32>,
    pub line: HashMap<String, String>,
    pub solid: HashMap<String, String>,
    pub apps: HashMap<String, PackApp>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PackApp {
    /// An SVG, or a picture as a `data:` URL.
    pub image: String,
    pub background: Option<[String; 2]>,
}

impl Pack {
    pub fn read(bytes: &[u8], svgs: &SvgRenderer) -> Result<Self, String> {
        if bytes.len() > MAX_PACK {
            return Err("That icon pack is over 4 MB.".into());
        }
        let mut pack: Self =
            serde_json::from_slice(bytes).map_err(|error| format!("That isn't an icon pack: {error}."))?;
        pack.name = pack.name.trim().chars().take(60).collect();
        pack.author = pack.author.trim().chars().take(60).collect();
        if pack.name.is_empty() {
            return Err("That icon pack doesn't have a name.".into());
        }
        if pack.view_box.as_deref().is_some_and(|view| square(view).is_none()) {
            return Err("The icon pack's viewBox should be four numbers, like \"0 0 24 24\".".into());
        }
        if pack.thickness.is_some_and(|thickness| !(0.01..=1000.0).contains(&thickness)) {
            return Err("The icon pack's thickness is out of range.".into());
        }
        let drawable = |svg: &str| safe(svg) && svgs.parse_svg(svg.as_bytes()).is_ok();
        let grid = pack.grid();
        for (name, shapes) in &pack.line {
            if !drawable(&document(&grid.view(REGULAR), &line(shapes, &grid, REGULAR, "#000"))) {
                return Err(format!("The icon pack's \"{name}\" line icon can't be drawn."));
            }
        }
        for (name, shapes) in &pack.solid {
            if !drawable(&document(&grid.view(REGULAR), &solid("check", shapes, &grid, REGULAR, "#000"))) {
                return Err(format!("The icon pack's \"{name}\" solid icon can't be drawn."));
            }
        }
        for (name, app) in &mut pack.apps {
            let wrong = || format!("The icon pack's picture for \"{name}\" can't be drawn.");
            if app.image.trim_start().starts_with("data:") {
                let image = crate::dock::image_from_data_url(app.image.trim()).ok_or_else(wrong)?;
                if image.format == gpui::ImageFormat::Svg && !std::str::from_utf8(&image.bytes).is_ok_and(drawable) {
                    return Err(wrong());
                }
                app.image = app.image.trim().to_owned();
            } else {
                use base64::Engine;
                if !drawable(&app.image) {
                    return Err(wrong());
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(&app.image);
                app.image = format!("data:image/svg+xml;base64,{encoded}");
            }
        }
        Ok(pack)
    }

    fn grid(&self) -> Grid {
        Grid {
            square: self.view_box.as_deref().and_then(square),
            thickness: self.thickness.unwrap_or(REGULAR),
        }
    }
}

/// Refuses SVG that points at anything outside itself.
fn safe(svg: &str) -> bool {
    let svg = svg.to_ascii_lowercase();
    let links_out = |mark: &str| {
        svg.split(mark).skip(1).any(|rest| {
            let target = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '=' | '"' | '\'' | '('));
            !target.starts_with('#') && !target.starts_with("data:image/png") && !target.starts_with("data:image/jpeg")
        })
    };
    !svg.contains("<!") && !svg.contains("<style") && !links_out("href") && !links_out("url(")
}

fn square(view: &str) -> Option<[f32; 4]> {
    let sides: Vec<f32> = view.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
    let [_, _, w, h] = sides[..] else { return None };
    (sides.iter().all(|side| side.is_finite()) && w > 0.0 && h > 0.0).then(|| [sides[0], sides[1], w, h])
}

struct Grid {
    square: Option<[f32; 4]>,
    thickness: f32,
}

const OURS: Grid = Grid { square: None, thickness: REGULAR };

impl Grid {
    /// The built-in icons are drawn between 5 and 19, and take up the same space however thick they are.
    fn view(&self, weight: f32) -> [f32; 4] {
        self.square.unwrap_or_else(|| {
            let half = 7.125 + self.thickness * weight / REGULAR / 2.0;
            [12.0 - half, 12.0 - half, half * 2.0, half * 2.0]
        })
    }
}

/// Scales the lines that have a width of their own along with the rest.
fn scaled(shapes: &str, by: f32) -> String {
    const WIDTH: &str = "stroke-width=\"";
    let mut parts = shapes.split(WIDTH);
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (width, rest) = part.split_once('"').unwrap_or((part, ""));
        match width.trim().parse::<f32>() {
            Ok(width) => _ = write!(out, "{WIDTH}{:.3}\"{rest}", width * by),
            Err(_) => _ = write!(out, "{WIDTH}{width}\"{rest}"),
        }
    }
    out
}

fn group(shapes: &str, fill: &str, color: &str, width: f32, by: f32) -> String {
    format!(
        r#"<g fill="{fill}" stroke="{color}" color="{color}" stroke-width="{width:.3}" stroke-linecap="round" stroke-linejoin="round">{}</g>"#,
        scaled(shapes, by)
    )
}

fn line(shapes: &str, grid: &Grid, weight: f32, ink: &str) -> String {
    let by = weight / REGULAR;
    group(shapes, "none", ink, grid.thickness * by, by)
}

/// A solid icon's shapes: what's filled, what's cut out of that, and what goes on top.
fn solid(id: &str, shapes: &str, grid: &Grid, weight: f32, ink: &str) -> String {
    let mut parts = shapes.split('|').map(str::trim);
    let mut next = || parts.next().unwrap_or_default();
    let (body, cut, over) = (next(), next(), next());
    let by = weight / REGULAR;
    let width = grid.thickness * by;
    if cut.is_empty() {
        return group(body, ink, ink, width, by) + &group(over, "none", ink, width, by);
    }
    let [x, y, w, h] = grid.view(weight);
    let area = format!(r#"x="{x}" y="{y}" width="{w}" height="{h}""#);
    format!(
        r#"<mask id="{id}" maskUnits="userSpaceOnUse" {area}>{}{}{}</mask><rect {area} fill="{ink}" mask="url(#{id})"/>"#,
        group(body, "white", "white", width, by),
        group(cut, "none", "black", width * CUT, by),
        group(over, "none", "white", width, by),
    )
}

fn document([x, y, w, h]: &[f32; 4], art: &str) -> String {
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {w} {h}">{art}</svg>"#)
}

/// A solid folder with a symbol cut out of its middle.
fn marked(folder: &str, symbol: ([f32; 4], String), weight: f32, ink: &str) -> String {
    let [x, y, w, h] = OURS.view(weight);
    let area = format!(r#"x="{x}" y="{y}" width="{w}" height="{h}""#);
    format!(
        r#"<mask id="marked" maskUnits="userSpaceOnUse" {area}>{}{}</mask><rect {area} fill="{ink}" mask="url(#marked)"/>"#,
        group(folder, "white", "white", weight, weight / REGULAR),
        placed(symbol, MARK),
    )
}

/// An icon's viewBox and what's in it, in `ink`. Names starting with `solid-` are the filled ones, and
/// `solid-folder+music` is a folder with that symbol in the middle.
fn draw(name: &str, weight: f32, ink: &str, pack: Option<&Pack>) -> Option<([f32; 4], String)> {
    let theirs = pack.map(|pack| (pack, pack.grid()));
    let lined = |name: &str, weight: f32, ink: &str| match &theirs {
        Some((pack, grid)) if pack.line.contains_key(name) => {
            Some((grid.view(weight), line(&pack.line[name], grid, weight, ink)))
        }
        _ => LINE.get(name).map(|shapes| (OURS.view(weight), line(shapes, &OURS, weight, ink))),
    };
    let Some(name) = name.strip_prefix("solid-") else { return lined(name, weight, ink) };
    let (name, symbol) = name.split_once('+').map_or((name, None), |(name, symbol)| (name, Some(symbol)));
    if let Some((pack, grid)) = &theirs
        && let Some(shapes) = pack.solid.get(name)
    {
        return Some((grid.view(weight), solid("cut", shapes, grid, weight, ink)));
    }
    if let Some(symbol) = symbol {
        let symbol = lined(symbol, weight * BOLD, "black")?;
        return Some((OURS.view(weight), marked(SOLID.get(name)?, symbol, weight, ink)));
    }
    match SOLID.get(name) {
        Some(shapes) => Some((OURS.view(weight), solid(name, shapes, &OURS, weight, ink))),
        None => lined(name, weight * BOLD, ink),
    }
}

pub fn pack() -> Option<Arc<Pack>> {
    SHOWN.read().unwrap().pack.clone()
}

pub fn set_pack(pack: Option<Arc<Pack>>) {
    let mut shown = SHOWN.write().unwrap();
    if pack.is_some() || shown.pack.is_some() {
        shown.pack = pack;
        shown.version += 1;
    }
}

/// Changes with the icon pack, when icons need drawing again.
pub fn version() -> u32 {
    SHOWN.read().unwrap().version
}

/// An icon with lines of any thickness, like [`REGULAR`]. The path says how it's drawn because gpui
/// keeps what it has drawn for each path.
pub fn icon_at(name: &str, weight: f32) -> Svg {
    svg().path(SharedString::from(format!("icons/{name}@{:.0}.{}", weight * 100.0, version())))
}

pub fn icon(name: &str) -> Svg {
    icon_at(name, REGULAR)
}

/// The picture for a path from [`icon_at`], or one of innui's.
pub(crate) fn load(path: &str) -> Option<Vec<u8>> {
    let shown = SHOWN.read().unwrap();
    let path = path.strip_prefix("icons/")?;
    let (name, weight) = match path.split_once('@') {
        Some((name, drawn)) => (name, drawn.split('.').next()?.parse::<f32>().ok()? / 100.0),
        None => (path.strip_prefix("fa/")?.strip_suffix(".svg")?, REGULAR),
    };
    let (view, art) = draw(name, weight, "#000", shown.pack.as_deref())?;
    Some(document(&view, &art).into_bytes())
}

/// An icon to put in another SVG, in the square of `side` around `x` and `y`.
pub(crate) fn nested(name: &str, weight: f32, at: [f32; 3], ink: &str) -> String {
    let shown = SHOWN.read().unwrap();
    draw(name, weight, ink, shown.pack.as_deref()).map(|icon| placed(icon, at)).unwrap_or_default()
}

fn placed(([left, top, w, h], art): ([f32; 4], String), [x, y, side]: [f32; 3]) -> String {
    format!(
        r#"<svg x="{}" y="{}" width="{side}" height="{side}" viewBox="{left} {top} {w} {h}">{art}</svg>"#,
        x - side / 2.0,
        y - side / 2.0
    )
}

/// The symbol cut out of a built-in file icon like `file-image`, on the built-in icons' grid.
pub(crate) fn file_symbol(name: &str, ink: &str) -> Option<String> {
    let cut = SOLID.get(name)?.split('|').nth(1)?.trim();
    Some(group(cut, "none", ink, REGULAR * CUT, 1.0))
}

/// The icon pack's icon for an app, by the built-in app's key or the app's ID.
pub fn app(key: &str) -> Option<crate::dock::DockIcon> {
    let shown = SHOWN.read().unwrap();
    let app = shown.pack.as_ref()?.apps.get(key)?;
    let image = SharedString::from(app.image.clone());
    Some(match &app.background {
        Some(background) => {
            crate::dock::DockIcon::Backed { image, background: background.clone().map(SharedString::from) }
        }
        None => crate::dock::DockIcon::App { name: key.to_owned().into(), image: Some(image), glyph: false, hue: None },
    })
}

/// Every built-in icon, with the solid ones after the rest.
pub(crate) fn names() -> Vec<String> {
    let mut lines: Vec<&str> = LINE.keys().copied().collect();
    let mut solids: Vec<&str> = SOLID.keys().copied().collect();
    lines.sort_unstable();
    solids.sort_unstable();
    let solids = solids.into_iter().map(|name| format!("solid-{name}"));
    lines.into_iter().map(str::to_owned).chain(solids).collect()
}

#[cfg(test)]
pub(crate) fn has(name: &str) -> bool {
    draw(name, REGULAR, "#000", None).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svgs() -> SvgRenderer {
        SvgRenderer::new(Arc::new(()))
    }

    fn read(json: &str) -> Result<Pack, String> {
        Pack::read(json.as_bytes(), &svgs())
    }

    #[test]
    fn every_icon_can_be_drawn_at_every_thickness() {
        let svgs = svgs();
        for name in names() {
            for weight in [1.0, REGULAR, 2.5] {
                let (view, art) = draw(&name, weight, "#000", None).unwrap();
                let text = document(&view, &art);
                assert!(svgs.parse_svg(text.as_bytes()).is_ok(), "{name} at {weight}: {text}");
            }
        }
    }

    #[test]
    fn lines_get_thicker_together() {
        assert_eq!(scaled(r#"<path stroke-width="2.4" d="M1 1"/>"#, 0.5), r#"<path stroke-width="1.200" d="M1 1"/>"#);
        let (_, thin) = draw("check", 0.875, "#000", None).unwrap();
        assert!(thin.contains(r#"stroke-width="0.875""#) && thin.contains(r#"stroke-width="1.250""#), "{thin}");
    }

    #[test]
    fn icons_without_a_solid_version_get_bolder() {
        let (_, plus) = draw("solid-plus", REGULAR, "#000", None).unwrap();
        assert!(plus.contains(r#"stroke-width="2.275""#), "{plus}");
        assert!(draw("nothing", REGULAR, "#000", None).is_none());
    }

    #[test]
    fn a_pack_replaces_only_what_it_has() {
        let pack = read(include_str!("../../../docs/examples/icon-pack.json")).unwrap();
        let ours = |name| draw(name, REGULAR, "#000", None);
        let with = |name| draw(name, REGULAR, "#000", Some(&pack));
        assert_ne!(with("house"), ours("house"));
        assert_ne!(with("solid-house"), ours("solid-house"));
        assert_eq!(with("gear"), ours("gear"));
        assert!(pack.apps["files"].image.starts_with("data:image/svg+xml;base64,"));
    }

    #[test]
    fn packs_cant_reach_outside_themselves() {
        let pack = |shapes: &str| {
            read(&serde_json::json!({ "name": "Test", "line": { "house": shapes } }).to_string())
        };
        assert!(pack(r#"<path d="M5 5h9"/>"#).is_ok());
        assert!(pack(r#"<image href="/etc/passwd" width="9" height="9"/>"#).is_err());
        assert!(pack(r#"<image xlink:href = 'https://example.com/a.png'/>"#).is_err());
        assert!(pack(r#"<path fill="url(file:///a)" d="M5 5h9"/>"#).is_err());
        assert!(pack(r#"<path d="M5 5h9""#).is_err());
        assert!(read(r#"{ "line": {} }"#).is_err());
        assert!(read("not a pack").is_err());
    }
}
