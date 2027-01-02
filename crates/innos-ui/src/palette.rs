use std::{ops::Range, sync::Arc};

use api::WallpaperImage;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gpui::{App, Image, ImageFormat};
use innos_look::Photo;
use serde::{Deserialize, Serialize};

use crate::{color::Color, prefs::{self, Prefs}, theme::{Theme, Wallpaper}};

const HUES: [f32; 12] = [20., 45., 75., 110., 145., 175., 205., 235., 260., 285., 315., 345.];
const BINS: usize = 36;
const MOST: usize = 4;

pub fn vivid() -> impl Iterator<Item = Color> {
    HUES.into_iter().map(|h| Color::from_oklch(0.62, 0.19, h))
}

pub fn muted() -> impl Iterator<Item = Color> {
    HUES.into_iter().map(|h| Color::from_oklch(0.56, 0.07, h))
}

#[derive(Clone, Copy, Default)]
struct Bin {
    weight: f32,
    l: f32,
    a: f32,
    b: f32,
}

#[cfg(test)]
fn colors_of(bytes: &[u8]) -> Vec<Color> {
    read(bytes).map(|r| r.colors).unwrap_or_default()
}

/// What's drawn straight on the wallpaper.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Bar,
    Greeting,
    Names,
}

/// Whether dark text reads better than white over each part of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Light {
    bar: bool,
    greeting: bool,
    names: bool,
}

pub fn ink(light_behind: bool) -> Color {
    if light_behind { Color::hex(0x020a1b) } else { Color::WHITE }
}

struct Read {
    colors: Vec<Color>,
    light: Light,
    edge: Color,
    small: Vec<u8>,
}

fn read(bytes: &[u8]) -> Option<Read> {
    let small = image::load_from_memory(bytes).ok()?.thumbnail(96, 96).to_rgb8();
    let mut blurred = std::io::Cursor::new(Vec::new());
    image::imageops::blur(&small, 1.5).write_to(&mut blurred, image::ImageFormat::Jpeg).ok()?;
    Some(Read {
        colors: colors_in(&small),
        light: Light {
            bar: mostly_light(&small, 0.0..1.0, 0.0..0.1),
            greeting: mostly_light(&small, 0.2..0.8, 0.05..0.45),
            names: mostly_light(&small, 0.0..1.0, 0.25..0.95),
        },
        edge: top_edge(&small),
        small: blurred.into_inner(),
    })
}

/// What a page is colored where it carries on past the top of the picture.
fn top_edge(small: &image::RgbImage) -> Color {
    let mut sum = [0u32; 3];
    for x in 0..small.width() {
        let p = small.get_pixel(x, 0);
        for (sum, part) in sum.iter_mut().zip(p.0) {
            *sum += u32::from(part);
        }
    }
    let [r, g, b] = sum.map(|s| (s / small.width().max(1)) as u8);
    Color::rgb8(r, g, b)
}

fn mostly_light(small: &image::RgbImage, across: Range<f32>, down: Range<f32>) -> bool {
    // WCAG crossover: above this, dark text out-contrasts white.
    const CROSSOVER: f32 = 0.18;

    let (w, h) = small.dimensions();
    let pixels = |part: Range<f32>, side: u32| {
        let start = (part.start * side as f32) as u32;
        start..((part.end * side as f32) as u32).clamp(start + 1, side.max(start + 1))
    };
    let lin = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let (mut light, mut count) = (0, 0);
    for y in pixels(down, h) {
        for x in pixels(across.clone(), w) {
            let p = small.get_pixel(x, y);
            let luminance = 0.2126 * lin(p[0]) + 0.7152 * lin(p[1]) + 0.0722 * lin(p[2]);
            light += u32::from(luminance > CROSSOVER);
            count += 1;
        }
    }
    light * 2 >= count
}

fn colors_in(small: &image::RgbImage) -> Vec<Color> {
    let pixels = small.pixels().len().max(1) as f32;
    let mut bins = [Bin::default(); BINS];
    let mut gray = Bin::default();
    for p in small.pixels() {
        let (l, a, b) = Color::rgb8(p[0], p[1], p[2]).oklab();
        let c = a.hypot(b);
        if !(0.22..0.94).contains(&l) {
            continue;
        }
        if c < 0.04 {
            gray.weight += 1.0;
            gray.a += a;
            gray.b += b;
            continue;
        }
        let hue = b.atan2(a).to_degrees().rem_euclid(360.0);
        let bin = &mut bins[(hue / (360.0 / BINS as f32)) as usize % BINS];
        let w = c * c;
        bin.weight += w;
        bin.l += l * w;
        bin.a += a * w;
        bin.b += b * w;
    }

    let near = |i: usize, d: isize| bins[(i as isize + d).rem_euclid(BINS as isize) as usize];
    let score: Vec<f32> = (0..BINS)
        .map(|i| near(i, -1).weight * 0.5 + bins[i].weight + near(i, 1).weight * 0.5)
        .collect();
    let total: f32 = bins.iter().map(|b| b.weight).sum();
    let mut order: Vec<usize> = (0..BINS).collect();
    order.sort_by(|x, y| score[*y].total_cmp(&score[*x]));

    let mut picked: Vec<(f32, Color)> = Vec::new();
    if total / pixels > 0.0004 {
        for i in order {
            if picked.len() == MOST || score[i] < total * 0.06 {
                break;
            }
            let sum = [near(i, -1), bins[i], near(i, 1)].into_iter().fold(Bin::default(), |s, b| Bin {
                weight: s.weight + b.weight,
                l: s.l + b.l,
                a: s.a + b.a,
                b: s.b + b.b,
            });
            let (l, a, b) = (sum.l / sum.weight, sum.a / sum.weight, sum.b / sum.weight);
            let hue = b.atan2(a).to_degrees().rem_euclid(360.0);
            if picked.iter().any(|(h, _)| (h - hue).abs().min(360.0 - (h - hue).abs()) < 35.0) {
                continue;
            }
            let c = a.hypot(b).clamp(0.1, 0.22);
            picked.push((hue, Color::from_oklch(l.clamp(0.52, 0.68), c, hue)));
        }
    }
    if picked.is_empty() {
        let hue = gray.b.atan2(gray.a).to_degrees().rem_euclid(360.0);
        let tint = if gray.weight > 0.0 { (gray.a.hypot(gray.b) / gray.weight).min(0.03) } else { 0.0 };
        picked.push((hue, Color::from_oklch(0.56, tint, hue)));
    }
    picked.into_iter().map(|(_, c)| c).collect()
}

#[derive(Default)]
pub struct WallpaperColors {
    pub source: Option<WallpaperImage>,
    pub colors: Vec<Color>,
    light: Option<Light>,
    edge: Option<Color>,
    /// A small blurred copy from last time, to show until the real one has loaded.
    preview: Option<Arc<Image>>,
}

impl gpui::Global for WallpaperColors {}

/// Set when someone picks a picture here. Other screens cut it differently, so they'd each pick another accent.
#[derive(Default)]
struct Picked(bool);

impl gpui::Global for Picked {}

pub fn picked(cx: &mut App) {
    cx.set_global(Picked(true));
}

/// What's kept in the browser about someone's own wallpaper.
#[derive(Serialize, Deserialize)]
struct Remembered {
    source: WallpaperImage,
    colors: Vec<String>,
    light: Light,
    edge: String,
    small: String,
}

pub fn recall(text: &str, cx: &mut App) {
    let Ok(known) = serde_json::from_str::<Remembered>(text) else { return };
    let Ok(small) = BASE64.decode(&known.small) else { return };
    cx.set_global(WallpaperColors {
        source: Some(known.source),
        colors: known.colors.iter().filter_map(|c| Color::parse(c)).collect(),
        light: Some(known.light),
        edge: Color::parse(&known.edge),
        preview: Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, small))),
    });
}

fn known(cx: &App) -> Option<&WallpaperColors> {
    let look = &cx.try_global::<Prefs>()?.look;
    let known = cx.try_global::<WallpaperColors>()?;
    (look.wallpaper == "custom" && known.source.is_some() && known.source == look.image).then_some(known)
}

fn photo(cx: &App) -> Option<&'static Photo> {
    cx.try_global::<Theme>()?.wallpaper.photo()
}

/// The accent that goes best with a photo.
pub fn photo_accent(photo: &Photo) -> Color {
    Color::hex(photo.colors[0])
}

pub fn preview(cx: &App) -> Option<Arc<Image>> {
    known(cx)?.preview.clone()
}

/// The color along the top of a photo or someone's own wallpaper.
pub fn top_color(cx: &App) -> Option<Color> {
    match photo(cx) {
        Some(photo) => Some(Color::hex(photo.edge)),
        None => known(cx)?.edge,
    }
}

/// Accents that go with the wallpaper, if it's a picture.
pub fn wallpaper_colors(cx: &App) -> Vec<Color> {
    match cx.try_global::<Theme>().map(|theme| theme.wallpaper) {
        Some(Wallpaper::Photo(photo)) => photo.colors.iter().map(|&color| Color::hex(color)).collect(),
        Some(Wallpaper::Custom) => own_colors(cx).to_vec(),
        _ => Vec::new(),
    }
}

/// Accents that go with someone's own picture, even while it isn't the wallpaper.
pub fn own_colors(cx: &App) -> &[Color] {
    let wanted = cx.try_global::<Prefs>().and_then(|p| p.look.image.as_ref());
    match cx.try_global::<WallpaperColors>() {
        Some(known) if known.source.as_ref() == wanted => &known.colors,
        _ => &[],
    }
}

/// Whether a picture is light behind a part of the desktop. The theme suits the patterns already.
pub fn light_behind(part: Part, cx: &App) -> Option<bool> {
    let light = match photo(cx) {
        Some(photo) => {
            let [bar, greeting, names] = photo.light;
            Light { bar, greeting, names }
        }
        None => known(cx)?.light?,
    };
    Some(match part {
        Part::Bar => light.bar,
        Part::Greeting => light.greeting,
        Part::Names => light.names,
    })
}

pub fn learn(source: WallpaperImage, bytes: Vec<u8>, cx: &mut App) {
    let reading = cx.background_executor().spawn(async move { read(&bytes) });
    cx.spawn(async move |cx| {
        let read = reading.await;
        cx.update(|cx| {
            if cx.try_global::<Prefs>().is_some_and(|p| p.look.image.as_ref() != Some(&source)) {
                return;
            }
            if let Some(read) = &read {
                let remembered = Remembered {
                    source: source.clone(),
                    colors: read.colors.iter().map(|c| c.css()).collect(),
                    light: read.light,
                    edge: read.edge.css(),
                    small: BASE64.encode(&read.small),
                };
                prefs::remember_wallpaper(serde_json::to_string(&remembered).ok(), cx);
            }
            cx.set_global(WallpaperColors {
                source: Some(source),
                light: read.as_ref().map(|r| r.light),
                edge: read.as_ref().map(|r| r.edge),
                colors: read.map(|r| r.colors).unwrap_or_default(),
                preview: None,
            });
            if std::mem::take(&mut cx.default_global::<Picked>().0) {
                follow(cx);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

fn follow(cx: &mut App) {
    let Some(look) = cx.try_global::<Prefs>().map(|p| &p.look) else {
        return;
    };
    if !look.match_wallpaper || look.wallpaper != "custom" {
        return;
    }
    let Some(hex) = own_colors(cx).first().map(|c| c.css()) else {
        return;
    };
    if look.accent != hex {
        prefs::set_look(|look| look.accent = hex, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(pixels: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_fn(64, 64, |x, y| image::Rgb(pixels(x, y)));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn hue(c: Color) -> f32 {
        c.oklch().2
    }

    #[test]
    fn finds_the_dominant_color_first() {
        let bytes = png(|x, _| if x < 48 { [30, 110, 235] } else { [230, 100, 30] });
        let colors = colors_of(&bytes);
        assert_eq!(colors.len(), 2);
        assert!((hue(colors[0]) - 260.0).abs() < 10.0, "{:?}", colors[0].oklch());
        assert!((hue(colors[1]) - 45.0).abs() < 10.0, "{:?}", colors[1].oklch());
    }

    #[test]
    fn gray_images_give_a_neutral() {
        let colors = colors_of(&png(|x, y| [(x + y + 60) as u8; 3]));
        assert_eq!(colors.len(), 1);
        assert!(colors[0].oklch().1 < 0.035);
    }

    #[test]
    fn dark_photos_keep_their_color() {
        let colors = colors_of(&png(|x, _| if x < 60 { [8, 8, 12] } else { [40, 160, 90] }));
        assert!((hue(colors[0]) - 155.0).abs() < 12.0, "{:?}", colors[0].oklch());
    }

    #[test]
    fn each_part_goes_by_what_is_behind_it() {
        let light = |pixels: fn(u32, u32) -> [u8; 3]| read(&png(pixels)).unwrap().light;
        let sunset = light(|_, y| if y < 40 { [245, 170, 80] } else { [225, 95, 40] });
        assert_eq!(sunset, Light { bar: true, greeting: true, names: true });
        let night = light(|x, y| if x < 8 && y < 30 { [255, 255, 255] } else { [30, 40, 60] });
        assert_eq!(night, Light { bar: false, greeting: false, names: false });
        let dark_sky = light(|_, y| if y < 10 { [30, 40, 60] } else { [240, 240, 240] });
        assert_eq!(dark_sky, Light { bar: false, greeting: true, names: true });
    }

    #[test]
    fn the_page_carries_on_the_top_of_the_picture() {
        let read = read(&png(|_, y| if y < 8 { [200, 100, 50] } else { [0, 0, 0] })).unwrap();
        assert_eq!(read.edge.css(), "#c86432");
        assert!(read.small.starts_with(&[0xff, 0xd8, 0xff]) && read.small.len() < 4096);
    }

    #[test]
    fn what_is_kept_about_the_photos_is_right() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../image/layer/usr/share/innos/wallpapers");
        let wrong: Vec<String> = std::thread::scope(|scope| {
            let checks: Vec<_> = innos_look::PHOTOS
                .iter()
                .map(|photo| {
                    scope.spawn(move || {
                        let small = image::image_dimensions(format!("{dir}/small/{}.jpg", photo.id)).unwrap();
                        assert_eq!(small.0, crate::wallpaper::THUMBNAIL);
                        let read = read(&std::fs::read(format!("{dir}/{}.jpg", photo.id)).unwrap()).unwrap();
                        let Light { bar, greeting, names } = read.light;
                        let about = |colors: Vec<Color>, edge: Color, light: [bool; 3]| {
                            let colors: Vec<String> = colors.iter().map(|c| c.css()).collect();
                            format!("{}: {} {} {light:?}", photo.id, colors.join(", "), edge.css())
                        };
                        let right = about(read.colors, read.edge, [bar, greeting, names]);
                        let kept = photo.colors.iter().map(|&c| Color::hex(c)).collect();
                        (about(kept, Color::hex(photo.edge), photo.light) != right).then_some(right)
                    })
                })
                .collect();
            checks.into_iter().filter_map(|check| check.join().unwrap()).collect()
        });
        assert!(wrong.is_empty(), "these should be\n{}", wrong.join("\n"));
    }

    #[test]
    fn junk_gives_nothing() {
        assert!(colors_of(b"not an image").is_empty());
    }

    #[test]
    fn derived_accents_stay_readable() {
        for color in vivid().chain(muted()) {
            let accent = crate::theme::Accent::from_color(color);
            let (l, _, _) = accent.color.oklch();
            assert!((0.49..0.69).contains(&l));
            assert!(accent.dark.oklch().0 < 0.2 && accent.light.oklch().0 > 0.95);
        }
    }
}
