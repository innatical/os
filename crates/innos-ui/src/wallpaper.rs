use std::{fmt::Write, sync::Arc};

use gpui::{
    App, Image, ImageFormat, IntoElement, ObjectFit, ParentElement, Styled, StyledImage, Window,
    div, img,
};

use api::{FilesAt, WallpaperImage};

use crate::{
    color::Color,
    errors::error_text,
    palette,
    picker::{self, Pick, PickFilter},
    prefs::{self, Prefs},
    session::Session,
    shell,
    theme::{Theme, Wallpaper},
};

const W: f32 = 1440.0;
const H: f32 = 900.0;
const SLOPE: &str = "M-30 685 L132.9 145.8 C141.2 118.9 160.5 95.7 186 83.7 L900 -247";

struct Paint {
    color: Color,
    soft: Color,
    dark_accent: Color,
    base: Color,
    dark: bool,
}

impl Paint {
    fn ink(&self, percent: f32) -> String {
        if self.dark {
            self.color.mix_oklch(percent, self.base).css()
        } else {
            self.color
                .mix_oklab(80.0, self.dark_accent)
                .alpha(percent * 0.64 / 100.0)
                .css()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn slopes(
    out: &mut String,
    p: &Paint,
    count: usize,
    x: f32,
    y: f32,
    scale: f32,
    step: (f32, f32),
    fade: f32,
) {
    let width = if p.dark { 1.9 } else { 2.2 };
    let floor = if p.dark { 10.0 } else { 14.0 };
    let _ = write!(
        out,
        r#"<g transform="translate({x} {y}) scale({scale})" fill="none" stroke-width="{}">"#,
        width / scale
    );
    for i in 0..count {
        let i = i as f32;
        let _ = write!(
            out,
            r#"<path d="{SLOPE}" transform="translate({} {})" stroke="{}"/>"#,
            i * step.0,
            i * step.1,
            p.ink((100.0 - i * fade).max(floor))
        );
    }
    out.push_str("</g>");
}

fn glow(out: &mut String, id: &str, cx: f32, cy: f32, r: f32, color: &str, opacity: f32) {
    let _ = write!(
        out,
        r#"<defs><radialGradient id="{id}" cx="{cx}" cy="{cy}" r="{r}"><stop offset="0" stop-color="{color}" stop-opacity="{opacity}"/><stop offset="1" stop-color="{color}" stop-opacity="0"/></radialGradient></defs><rect width="{W}" height="{H}" fill="url(#{id})"/>"#
    );
}

fn draw(out: &mut String, kind: Wallpaper, p: &Paint) {
    match kind {
        Wallpaper::Lines => {
            slopes(out, p, 22, 300.0, -120.0, 1.6, (30.0, 11.0), 3.6);
            if p.dark {
                let base = p.base.css();
                let _ = write!(
                    out,
                    r#"<defs><radialGradient id="f" cx=".5" cy=".42" r=".62"><stop offset=".25" stop-color="{base}" stop-opacity=".92"/><stop offset="1" stop-color="{base}" stop-opacity="0"/></radialGradient></defs><rect width="{W}" height="{H}" fill="url(#f)"/>"#
                );
            } else {
                glow(out, "f", 0.5, 0.45, 0.6, "#ffffff", 0.28);
            }
        }
        Wallpaper::Edge => slopes(out, p, 16, 880.0, 40.0, 1.7, (24.8, 9.0), 5.6),
        Wallpaper::Glow => {
            let color = if p.dark {
                p.color.css()
            } else {
                "#ffffff".into()
            };
            glow(
                out,
                "g",
                0.82,
                0.1,
                0.9,
                &color,
                if p.dark { 0.45 } else { 0.4 },
            );
            slopes(out, p, 18, 640.0, -60.0, 1.75, (26.0, 9.5), 4.8);
        }
        Wallpaper::Aurora => {
            let first = if p.dark {
                p.color.css()
            } else {
                "#ffffff".into()
            };
            let _ = write!(
                out,
                r#"<defs><filter id="b" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="120"/></filter></defs><g filter="url(#b)" opacity="{}"><ellipse cx="260" cy="760" rx="420" ry="260" fill="{first}"/><ellipse cx="1180" cy="160" rx="420" ry="240" fill="{}" opacity=".7"/><ellipse cx="900" cy="820" rx="300" ry="200" fill="{}" opacity=".45"/></g>"#,
                if p.dark { 0.75 } else { 0.7 },
                p.soft.css(),
                p.color.mix_oklch(60.0, Color::WHITE).css()
            );
        }
        Wallpaper::Contours => {
            out.push_str(r#"<g fill="none" stroke-width="1.8">"#);
            for k in 1..=30 {
                let kf = k as f32;
                let mut d = String::new();
                for t in (0..=360).step_by(4) {
                    let a = (t as f32).to_radians();
                    let r = kf * 46.0
                        + 22.0 * (3.0 * a + kf * 0.35).sin()
                        + 14.0 * (5.0 * a - kf * 0.2).cos()
                        + 8.0 * (7.0 * a + kf).sin();
                    let _ = write!(
                        d,
                        "{}{:.1} {:.1}",
                        if t == 0 { "M" } else { "L" },
                        1180.0 + r * a.cos(),
                        780.0 + r * 0.72 * a.sin()
                    );
                }
                let _ = write!(
                    out,
                    r#"<path d="{d}Z" stroke="{}"/>"#,
                    p.ink((95.0 - kf * 2.2).max(22.0))
                );
            }
            out.push_str("</g>");
        }
        Wallpaper::Waves => {
            for k in 0..6 {
                let kf = k as f32;
                let mut d = format!("M0 {H}");
                let mut x = 0.0;
                while x <= W {
                    let y = 520.0
                        + kf * 62.0
                        + 40.0 * (x / (210.0 + kf * 30.0) + kf * 1.3).sin()
                        + 18.0 * (x / 90.0 + kf).sin();
                    let _ = write!(d, "L{x} {y:.1}");
                    x += 20.0;
                }
                let fill = if p.dark {
                    p.color.mix_oklch(22.0 + kf * 11.0, p.base).css()
                } else {
                    "rgba(255,255,255,.08)".into()
                };
                let _ = write!(out, r#"<path d="{d}L{W} {H}Z" fill="{fill}"/>"#);
            }
        }
        Wallpaper::Halftone => {
            let _ = write!(out, r#"<g fill="{}">"#, p.ink(70.0));
            let diagonal = W.hypot(H);
            let mut y = 12.0;
            while y < H {
                let mut x = 12.0;
                while x < W {
                    let r = 7.5 * (1.0 - ((x - W).hypot(y - H) / diagonal) * 1.35);
                    if r > 0.6 {
                        let _ = write!(out, r#"<circle cx="{x}" cy="{y}" r="{r:.2}"/>"#);
                    }
                    x += 24.0;
                }
                y += 24.0;
            }
            out.push_str("</g>");
        }
        Wallpaper::Grain => {
            let stops = if p.dark {
                [
                    p.base,
                    p.color.mix_oklch(30.0, p.base),
                    p.soft.mix_oklch(55.0, p.base),
                ]
            } else {
                [
                    p.soft.mix_oklab(35.0, p.base),
                    p.soft.mix_oklab(75.0, p.base),
                    p.color.mix_oklab(55.0, p.soft),
                ]
            };
            let _ = write!(
                out,
                r#"<defs><linearGradient id="l" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="{}"/><stop offset=".55" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient><filter id="n"><feTurbulence type="fractalNoise" baseFrequency=".9" numOctaves="2" stitchTiles="stitch"/><feColorMatrix values="0 0 0 0 0.5 0 0 0 0 0.5 0 0 0 0 0.5 0 0 0 .5 0"/></filter></defs><rect width="{W}" height="{H}" fill="url(#l)"/><rect width="{W}" height="{H}" filter="url(#n)" opacity=".35"/>"#,
                stops[0].css(),
                stops[1].css(),
                stops[2].css()
            );
        }
        Wallpaper::Custom => {}
        Wallpaper::Plain => {
            let fill = if p.dark {
                p.color.mix_oklch(12.0, p.base)
            } else {
                p.soft.mix_oklab(60.0, p.base)
            };
            let _ = write!(
                out,
                r#"<rect width="{W}" height="{H}" fill="{}"/>"#,
                fill.css()
            );
        }
    }
}

pub fn wallpaper_svg(theme: &Theme, width: f32) -> String {
    let accent = theme.accent;
    let p = Paint {
        color: accent.color,
        soft: accent.soft,
        dark_accent: accent.dark,
        base: if theme.dark {
            accent.dark
        } else {
            accent.light
        },
        dark: theme.dark,
    };
    let height = width * H / W;
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{width}" height="{height}">"#
    );
    if p.dark {
        let _ = write!(
            out,
            r#"<rect width="{W}" height="{H}" fill="{}"/>"#,
            p.base.css()
        );
    } else {
        let (top, bottom) = theme.sky();
        let _ = write!(
            out,
            r#"<defs><linearGradient id="s" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient></defs><rect width="{W}" height="{H}" fill="url(#s)"/>"#,
            top.css(),
            bottom.css()
        );
    }
    draw(&mut out, theme.wallpaper, &p);
    out.push_str("</svg>");
    out
}

#[derive(Default)]
struct Wallpapers {
    cached: Option<(Theme, f32, Arc<Image>)>,
    shown: Option<Arc<Image>>,
}

impl gpui::Global for Wallpapers {}

// GPUI rasterizes SVG images at twice their declared size.
pub(crate) fn raster_width(window: &Window, width: f32, height: f32) -> f32 {
    let viewport = window.viewport_size();
    let cover = (f32::from(viewport.width) / width).max(f32::from(viewport.height) / height)
        * window.scale_factor();
    let step = ((cover * 4.0).ceil() / 4.0).max(0.25);
    width * step / 2.0
}

const IMAGE_TYPES: &str = "image/png,image/jpeg,image/gif,image/webp";
const MAX_IMAGE: usize = 25 * 1024 * 1024;

fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xff, 0xd8, 0xff, ..] => Some(ImageFormat::Jpeg),
        [b'G', b'I', b'F', b'8', ..] => Some(ImageFormat::Gif),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
        _ => None,
    }
}

#[derive(Default)]
struct Custom {
    source: Option<WallpaperImage>,
    image: Option<Arc<Image>>,
}

impl gpui::Global for Custom {}

#[derive(Default)]
pub struct Upload {
    pub busy: bool,
    pub problem: Option<String>,
}

impl gpui::Global for Upload {}

pub fn custom_image(cx: &mut App) -> Option<Arc<Image>> {
    let wanted = cx.try_global::<Prefs>().and_then(|p| p.look.image.clone());
    let custom = cx.default_global::<Custom>();
    if custom.source != wanted {
        custom.source = wanted.clone();
        if let Some(old) = custom.image.take() {
            old.remove_asset(cx);
        }
        if let (Some(source), Some(session)) = (wanted, cx.try_global::<Session>()) {
            let api = session.api.clone();
            cx.spawn(async move |cx| {
                if source.server.is_some() && api.me().is_none() {
                    let _ = api.servers().await;
                }
                let at = FilesAt { server: source.server.clone(), system: false };
                let Ok(bytes) = api.file_bytes(&at, &source.path, None).await else {
                    return;
                };
                let Some(format) = format_of(&bytes) else {
                    return;
                };
                cx.update(|cx| {
                    let custom = cx.default_global::<Custom>();
                    if custom.source.as_ref() == Some(&source) {
                        custom.image = Some(Arc::new(Image::from_bytes(format, bytes.clone())));
                        palette::learn(source, bytes, cx);
                        cx.refresh_windows();
                    }
                });
            })
            .detach();
        }
    }
    cx.global::<Custom>().image.clone()
}

fn upload_failed(problem: impl Into<String>, cx: &mut App) {
    let upload = cx.default_global::<Upload>();
    upload.busy = false;
    upload.problem = Some(problem.into());
    cx.refresh_windows();
}

/// Inside innatical OS, picks an image from the person's files and uses it where it is.
fn choose_local_image(cx: &mut App) {
    let images = PickFilter {
        name: "Images".into(),
        globs: ["*.png", "*.jpg", "*.jpeg", "*.gif", "*.webp"].map(String::from).to_vec(),
        mimes: IMAGE_TYPES.split(',').map(String::from).collect(),
    };
    let pick = Pick {
        title: Some("Choose a wallpaper".into()),
        accept_label: Some("Choose".into()),
        filters: vec![images],
        ..Default::default()
    };
    let picked = picker::pick(pick, None, cx);
    let api = cx.global::<Session>().api.clone();
    cx.spawn(async move |cx| {
        let path = match picked.await {
            Ok(Some(paths)) => match paths.into_iter().next() {
                Some(path) => path,
                None => return,
            },
            Ok(None) => return,
            Err(error) => return cx.update(|cx| upload_failed(error, cx)),
        };
        let at = FilesAt::default();
        let bytes = match api.file_bytes(&at, &path, Some(MAX_IMAGE + 1)).await {
            Ok(bytes) => bytes,
            Err(error) => return cx.update(|cx| upload_failed(error_text(&error), cx)),
        };
        if bytes.len() > MAX_IMAGE {
            return cx.update(|cx| upload_failed("That image is over 25 MB.", cx));
        }
        let Some(format) = format_of(&bytes) else {
            return cx.update(|cx| upload_failed("Choose a PNG, JPEG, GIF or WebP image.", cx));
        };
        let source = WallpaperImage { server: api.me(), path };
        cx.update(|cx| {
            *cx.default_global::<Upload>() = Upload::default();
            let custom = cx.default_global::<Custom>();
            if let Some(old) = custom.image.take() {
                old.remove_asset(cx);
            }
            let custom = cx.default_global::<Custom>();
            custom.source = Some(source.clone());
            custom.image = Some(Arc::new(Image::from_bytes(format, bytes.clone())));
            palette::learn(source.clone(), bytes, cx);
            prefs::set_look(
                |look| {
                    look.wallpaper = "custom".into();
                    look.image = Some(source);
                },
                cx,
            );
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Makes a picked image the wallpaper. In a browser it's uploaded to the Wallpapers folder in the
/// person's home first.
pub fn choose_image(cx: &mut App) {
    if shell::present(cx) {
        return choose_local_image(cx);
    }
    let Some(session) = cx.try_global::<Session>() else {
        return;
    };
    let Some(pick) = session.pick_file.clone() else {
        return;
    };
    let api = session.api.clone();
    cx.spawn(async move |cx| {
        let Some((name, bytes)) = pick(IMAGE_TYPES, false).await.into_iter().next() else {
            return;
        };
        if format_of(&bytes).is_none() {
            return cx.update(|cx| upload_failed("Choose a PNG, JPEG, GIF or WebP image.", cx));
        }
        if bytes.len() > MAX_IMAGE {
            return cx.update(|cx| upload_failed("That image is over 25 MB.", cx));
        }
        cx.update(|cx| {
            *cx.default_global::<Upload>() = Upload { busy: true, problem: None };
            cx.refresh_windows();
        });
        let at = FilesAt::default();
        let home = match api.file_places(&at).await {
            Ok(places) => places.home,
            Err(error) => return cx.update(|cx| upload_failed(error_text(&error), cx)),
        };
        let Some(home) = home else {
            return cx.update(|cx| upload_failed("You don't have a home folder to keep it in.", cx));
        };
        let folder = format!("{}/Wallpapers", home.trim_end_matches('/'));
        let _ = api.create_folder(&at, &folder).await;
        let path = format!("{folder}/{name}");
        if let Err(error) = api.upload_file(&at, &path, bytes, true).await {
            return cx.update(|cx| upload_failed(error_text(&error), cx));
        }
        let source = WallpaperImage { server: api.me(), path };
        cx.update(|cx| {
            cx.default_global::<Upload>().busy = false;
            cx.default_global::<Custom>().source = None;
            prefs::set_look(
                |look| {
                    look.wallpaper = "custom".into();
                    look.image = Some(source);
                },
                cx,
            );
            cx.refresh_windows();
        });
    })
    .detach();
}

pub fn wallpaper(window: &mut Window, cx: &mut App) -> impl IntoElement {
    let theme = *cx.global::<Theme>();
    if theme.wallpaper == Wallpaper::Custom {
        if let Some(image) = custom_image(cx) {
            return div()
                .absolute()
                .inset_0()
                .bg(base_of(&theme))
                .child(img(image).size_full().object_fit(ObjectFit::Cover));
        }
    }
    let width = raster_width(window, W, H);
    let image = match &cx.default_global::<Wallpapers>().cached {
        Some((t, w, image)) if *t == theme && *w == width => image.clone(),
        _ => {
            let image = Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                wallpaper_svg(&theme, width).into_bytes(),
            ));
            let wallpapers = cx.global_mut::<Wallpapers>();
            let old = wallpapers.cached.replace((theme, width, image.clone()));
            let shown = wallpapers.shown.as_ref().map(|shown| shown.id());
            if let Some((_, _, old)) = old
                && Some(old.id()) != shown
            {
                old.remove_asset(cx);
            }
            image
        }
    };
    let image = if image.clone().use_render_image(window, cx).is_some() {
        let old = cx.global_mut::<Wallpapers>().shown.replace(image.clone());
        if let Some(old) = old
            && old.id() != image.id()
        {
            old.remove_asset(cx);
        }
        image
    } else {
        cx.global::<Wallpapers>().shown.clone().unwrap_or(image)
    };
    div()
        .absolute()
        .inset_0()
        .bg(base_of(&theme))
        .child(img(image).size_full().object_fit(ObjectFit::Cover))
}

fn base_of(theme: &Theme) -> Color {
    if theme.dark { theme.accent.dark } else { theme.accent.light }
}
