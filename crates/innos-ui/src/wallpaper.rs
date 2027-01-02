use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{
    App, Image, ImageFormat, IntoElement, ObjectFit, ParentElement, Styled, StyledImage, Window,
    div, img,
};

use api::{FilesAt, WallpaperImage};

use innos_look::{H, Photo, Shape, W};

use crate::{
    color::Color,
    errors::error_text,
    palette,
    picker::{self, Pick, PickFilter},
    prefs::{self, Prefs},
    session::Session,
    compositor,
    theme::{Accent, Theme, Wallpaper},
};

pub fn wallpaper_svg(theme: &Theme, width: f32) -> String {
    innos_look::svg(&crate::theme::look(&theme.accent), theme.dark, theme.wallpaper, width)
}

pub(crate) enum Served {
    Unavailable,
    Loading,
    Ready(Arc<Image>),
}

type ServedKey = (String, bool, Wallpaper, u32, Option<Shape>);

/// Browsers get wallpapers sized for the window. More detail than this isn't seen on a phone, but takes longer to load.
const DENSEST: f32 = 2.5;

fn shape(window: &Window) -> Shape {
    let (view, scale) = (window.viewport_size(), window.scale_factor().min(DENSEST));
    Shape::covering(f32::from(view.width) * scale, f32::from(view.height) * scale)
}

#[derive(Default)]
struct Fetched {
    images: HashMap<ServedKey, Option<Arc<Image>>>,
    failed: bool,
    /// Photos this computer doesn't have.
    missing: HashSet<Wallpaper>,
}

impl gpui::Global for Fetched {}

pub(crate) const THUMBNAIL: u32 = 480;

/// The colors a wallpaper is drawn in. Photos are the same in all of them.
fn drawn_in(theme: &Theme) -> (String, bool) {
    match theme.wallpaper {
        Wallpaper::Photo(_) => (crate::theme::look(&Accent::INNDIGO).param(), false),
        _ => (crate::theme::look(&theme.accent).param(), theme.dark),
    }
}

/// Whether a wallpaper can go, now that another one is wanted.
fn outdated(held: &ServedKey, wanted: &ServedKey) -> bool {
    match (held.2, wanted.2) {
        (Wallpaper::Photo(held_photo), Wallpaper::Photo(photo)) => {
            held.3 > THUMBNAIL && wanted.3 > THUMBNAIL && held_photo != photo
        }
        (Wallpaper::Photo(_), _) | (_, Wallpaper::Photo(_)) => false,
        _ => held.0 != wanted.0 || held.1 != wanted.1,
    }
}

pub(crate) fn served(theme: &Theme, pixels: f32, cut: Option<Shape>, cx: &mut App) -> Served {
    let fetched = cx.default_global::<Fetched>();
    let unavailable = match theme.wallpaper {
        Wallpaper::Custom => true,
        Wallpaper::Photo(_) => fetched.missing.contains(&theme.wallpaper),
        _ => !cfg!(target_family = "wasm") || fetched.failed,
    };
    if unavailable {
        return Served::Unavailable;
    }
    let Some(api) = cx.try_global::<Session>().map(|s| s.api.clone()) else {
        return Served::Unavailable;
    };
    let (accent, dark) = drawn_in(theme);
    let key = (accent.clone(), dark, theme.wallpaper, innos_look::snap(pixels), cut);
    if let Some(held) = cx.global::<Fetched>().images.get(&key) {
        return held.clone().map_or(Served::Loading, Served::Ready);
    }
    let stale: Vec<Arc<Image>> = {
        let fetched = cx.global_mut::<Fetched>();
        let old: Vec<ServedKey> = fetched
            .images
            .keys()
            .filter(|held| outdated(held, &key))
            .cloned()
            .collect();
        old.iter().filter_map(|k| fetched.images.remove(k).flatten()).collect()
    };
    for image in stale {
        drop_unshown(Some(image), cx);
    }
    cx.global_mut::<Fetched>().images.insert(key.clone(), None);
    cx.spawn(async move |cx| {
        let (_, dark, kind, width, cut) = &key;
        let cut = cut.map(|c| (c.across, c.down));
        let fetched = api.wallpaper(kind.name(), &accent, *dark, *width, cut).await;
        cx.update(|cx| {
            let held = cx.global_mut::<Fetched>();
            match fetched {
                Ok(bytes) => {
                    let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                    held.images.insert(key, Some(image));
                }
                Err(_) => {
                    held.images.remove(&key);
                    if key.2.photo().is_some() {
                        held.missing.insert(key.2);
                    } else {
                        held.failed = true;
                    }
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
    Served::Loading
}

/// A photo's thumbnail if it's here already, without asking for it.
pub(crate) fn held_thumbnail(photo: &'static Photo, cx: &App) -> Option<Arc<Image>> {
    let images = &cx.try_global::<Fetched>()?.images;
    let held = images.iter().find(|(key, _)| key.2 == Wallpaper::Photo(photo) && key.3 == THUMBNAIL && key.4.is_none());
    held?.1.clone()
}

#[derive(Default)]
struct Wallpapers {
    cached: Option<(Theme, f32, Arc<Image>)>,
    shown: Option<Arc<Image>>,
}

impl gpui::Global for Wallpapers {}

#[derive(Default)]
struct Thumbnail(Option<(Theme, Arc<Image>)>);

impl gpui::Global for Thumbnail {}

pub fn thumbnail(cx: &mut App) -> Arc<Image> {
    let theme = *cx.global::<Theme>();
    if theme.wallpaper == Wallpaper::Custom
        && let Some(image) = custom_image(cx)
    {
        return image;
    }
    if theme.wallpaper.photo().is_some()
        && let Served::Ready(image) = served(&theme, THUMBNAIL as f32, None, cx)
    {
        return image;
    }
    if let Some((t, image)) = &cx.default_global::<Thumbnail>().0
        && *t == theme
    {
        return image.clone();
    }
    let image = Arc::new(Image::from_bytes(ImageFormat::Svg, wallpaper_svg(&theme, 480.0).into_bytes()));
    if let Some((_, old)) = cx.global_mut::<Thumbnail>().0.replace((theme, image.clone())) {
        old.remove_asset(cx);
    }
    image
}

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
    /// What to size it for, in browsers.
    screen: Option<Shape>,
    asked: Option<Shape>,
}

impl Custom {
    fn fits(&self) -> bool {
        match (self.asked, self.screen) {
            (Some(asked), Some(screen)) => asked.across >= screen.across && asked.down >= screen.down,
            (asked, screen) => asked == screen,
        }
    }
}

/// Lets go of a picture, unless it's still on the screen until the next one is ready.
fn drop_unshown(image: Option<Arc<Image>>, cx: &mut App) {
    let shown = cx.default_global::<Wallpapers>().shown.as_ref().map(|shown| shown.id());
    if let Some(image) = image
        && Some(image.id()) != shown
    {
        image.remove_asset(cx);
    }
}

async fn fetch_custom(api: &api::Api, source: &WallpaperImage, shape: Option<Shape>) -> Option<Vec<u8>> {
    if source.server.is_some() && api.me().is_none() {
        let _ = api.servers().await;
    }
    let at = FilesAt { server: source.server.clone(), system: false };
    if let Some(shape) = shape
        && let Ok(bytes) = api.picture(&at, &source.path, (shape.across, shape.down)).await
    {
        return Some(bytes);
    }
    api.file_bytes(&at, &source.path, None).await.ok()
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
    if custom.source != wanted || !custom.fits() {
        let asked = custom.screen;
        custom.asked = asked;
        if custom.source != wanted {
            custom.source = wanted.clone();
            let old = custom.image.take();
            drop_unshown(old, cx);
        }
        if let (Some(source), Some(session)) = (wanted, cx.try_global::<Session>()) {
            let api = session.api.clone();
            cx.spawn(async move |cx| {
                let Some(bytes) = fetch_custom(&api, &source, asked).await else {
                    return;
                };
                let Some(format) = format_of(&bytes) else {
                    return;
                };
                cx.update(|cx| {
                    let custom = cx.default_global::<Custom>();
                    if custom.source.as_ref() == Some(&source) && custom.asked == asked {
                        let image = Arc::new(Image::from_bytes(format, bytes.clone()));
                        let old = custom.image.replace(image.clone()).filter(|old| old.id() != image.id());
                        drop_unshown(old, cx);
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

/// Inside innaticalOS, picks an image from the person's files and uses it where it is.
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
            custom.asked = custom.screen;
            custom.image = Some(Arc::new(Image::from_bytes(format, bytes.clone())));
            palette::picked(cx);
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
    if compositor::present(cx) {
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
            palette::picked(cx);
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

#[derive(Default)]
struct Photos(Option<Vec<&'static Photo>>);

impl gpui::Global for Photos {}

/// The photos that came with the computer. Servers and older versions don't have any.
pub(crate) fn photos(cx: &mut App) -> Vec<&'static Photo> {
    if let Some(photos) = &cx.default_global::<Photos>().0 {
        return photos.clone();
    }
    let Some(api) = cx.try_global::<Session>().map(|s| s.api.clone()) else {
        return Vec::new();
    };
    cx.set_global(Photos(Some(Vec::new())));
    cx.spawn(async move |cx| {
        let found = api.wallpapers().await.unwrap_or_default();
        cx.update(|cx| {
            cx.set_global(Photos(Some(found.iter().filter_map(|id| Photo::named(id)).collect())));
            cx.refresh_windows();
        });
    })
    .detach();
    Vec::new()
}

#[derive(Clone, PartialEq)]
enum ScreenKey {
    Custom(u64),
    Builtin(String, bool, Wallpaper),
}

#[derive(Default)]
struct Screens(Option<ScreenKey>);

impl gpui::Global for Screens {}

const SCREEN_WIDTH: u32 = 3840;

fn share_with_screens(theme: &Theme, cx: &mut App) {
    if !compositor::present(cx) {
        return;
    }
    let custom = (theme.wallpaper == Wallpaper::Custom).then(|| custom_image(cx)).flatten();
    let key = match &custom {
        Some(image) => ScreenKey::Custom(image.id()),
        None if theme.wallpaper == Wallpaper::Custom => return,
        None => {
            let (accent, dark) = drawn_in(theme);
            ScreenKey::Builtin(accent, dark, theme.wallpaper)
        }
    };
    if cx.default_global::<Screens>().0.as_ref() == Some(&key) {
        return;
    }
    cx.global_mut::<Screens>().0 = Some(key.clone());
    let api = cx.global::<Session>().api.clone();
    cx.spawn(async move |cx| {
        let bytes = match (&key, custom) {
            (_, Some(image)) if image.format == ImageFormat::Gif => {
                let Ok(decoded) = image::load_from_memory(&image.bytes) else { return };
                let mut png = std::io::Cursor::new(Vec::new());
                if decoded.write_to(&mut png, image::ImageFormat::Png).is_err() {
                    return;
                }
                png.into_inner()
            }
            (_, Some(image)) => image.bytes.clone(),
            (ScreenKey::Builtin(accent, dark, kind), None) => {
                match api.wallpaper(kind.name(), accent, *dark, SCREEN_WIDTH, None).await {
                    Ok(bytes) => bytes,
                    Err(_) => return,
                }
            }
            (ScreenKey::Custom(_), None) => return,
        };
        cx.update(|cx| {
            if cx.global::<Screens>().0.as_ref() != Some(&key) {
                return;
            }
            use base64::Engine;
            let image = base64::engine::general_purpose::STANDARD.encode(bytes);
            compositor::send(serde_json::json!({ "type": "wallpaper", "image": image }), cx);
        });
    })
    .detach();
}

pub fn wallpaper(window: &mut Window, cx: &mut App) -> impl IntoElement {
    let theme = *cx.global::<Theme>();
    share_with_screens(&theme, cx);
    let shape = shape(window);
    if cfg!(target_family = "wasm") {
        cx.default_global::<Custom>().screen = Some(shape);
    }
    let own = theme.wallpaper == Wallpaper::Custom
        && cx.try_global::<Prefs>().is_some_and(|prefs| prefs.look.image.is_some());
    let image = if own {
        custom_image(cx)
    } else {
        let pixels = (shape.across as f32).max(shape.down as f32 * W / H);
        let cut = (theme.wallpaper.photo().is_some() || shape.across < shape.down).then_some(shape);
        match served(&theme, pixels, cut, cx) {
            Served::Ready(image) => Some(image),
            Served::Loading => None,
            Served::Unavailable => Some(rendered(&theme, raster_width(window, W, H), cx)),
        }
    };
    let preview = if own { palette::preview(cx) } else { None };
    let image = match image {
        Some(image) if image.clone().use_render_image(window, cx).is_some() => {
            let old = cx.default_global::<Wallpapers>().shown.replace(image.clone());
            if let Some(old) = old
                && old.id() != image.id()
            {
                old.remove_asset(cx);
            }
            Some(image)
        }
        image => cx.default_global::<Wallpapers>().shown.clone().or(preview).or(image),
    };
    div()
        .absolute()
        .inset_0()
        .bg(base_of(&theme))
        .children(image.map(|image| img(image).size_full().object_fit(ObjectFit::Cover)))
}

fn rendered(theme: &Theme, width: f32, cx: &mut App) -> Arc<Image> {
    match &cx.default_global::<Wallpapers>().cached {
        Some((t, w, image)) if t == theme && *w == width => image.clone(),
        _ => {
            let image = Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                wallpaper_svg(theme, width).into_bytes(),
            ));
            let wallpapers = cx.global_mut::<Wallpapers>();
            let old = wallpapers.cached.replace((*theme, width, image.clone()));
            let shown = wallpapers.shown.as_ref().map(|shown| shown.id());
            if let Some((_, _, old)) = old
                && Some(old.id()) != shown
            {
                old.remove_asset(cx);
            }
            image
        }
    }
}

fn base_of(theme: &Theme) -> Color {
    if theme.dark { theme.accent.dark } else { theme.accent.light }
}
