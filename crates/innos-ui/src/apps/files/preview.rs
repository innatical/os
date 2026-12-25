use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use api::{FileEntry, FilesAt};
use gpui::{
    AnyElement, App, AppContext, Context, FocusHandle, Focusable, FontWeight, Image, ImageFormat,
    ImageSource, InteractiveElement, IntoElement, KeyDownEvent, ObjectFit, ParentElement, Render,
    RenderImage, SharedString, StatefulInteractiveElement, Styled, StyledImage, Task, Window, div,
    img, prelude::FluentBuilder, px, relative,
};

use crate::{
    MONO, data, dialog,
    format::bytes,
    session::{Session, ThisMac},
    theme::Theme,
    widgets::{Size, Variant, button, icon},
};

const TEXT_LIMIT: usize = 1024 * 1024;
const TEXT_NAMES: [&str; 26] = [
    "md", "txt", "log", "csv", "tsv", "json", "yml", "yaml", "toml", "ini", "conf", "cfg", "env",
    "sh", "py", "rs", "go", "js", "ts", "tsx", "jsx", "css", "html", "htm", "xml", "sql",
];

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Image(ImageFormat),
    Video,
    Audio,
    Pdf,
    Text,
}

pub fn kind(entry: &FileEntry) -> Option<Kind> {
    let mime = entry.mime.as_str();
    let ext = entry
        .name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let image = match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::Webp),
        "image/svg+xml" => Some(ImageFormat::Svg),
        "image/bmp" => Some(ImageFormat::Bmp),
        "image/tiff" => Some(ImageFormat::Tiff),
        _ => None,
    };
    let text = mime.starts_with("text/")
        || [
            "json",
            "xml",
            "javascript",
            "x-sh",
            "toml",
            "yaml",
            "x-yaml",
            "sql",
        ]
        .iter()
        .any(|t| mime == format!("application/{t}"))
        || TEXT_NAMES.contains(&ext.as_str());
    match () {
        _ if image.is_some() => image.map(Kind::Image),
        _ if mime.starts_with("video/") => Some(Kind::Video),
        _ if mime.starts_with("audio/") => Some(Kind::Audio),
        _ if mime == "application/pdf" => Some(Kind::Pdf),
        _ if text => Some(Kind::Text),
        _ => None,
    }
}

enum Body {
    Loading,
    Failed,
    Image(Arc<Image>),
    Text(SharedString),
    None,
}

pub struct Preview {
    at: FilesAt,
    entries: Vec<FileEntry>,
    index: usize,
    body: Body,
    focus: FocusHandle,
    focused: bool,
    _load: Option<Task<()>>,
}

impl Preview {
    pub fn new(at: FilesAt, entries: Vec<FileEntry>, index: usize, cx: &mut Context<Self>) -> Self {
        let mut preview = Self {
            at,
            entries,
            index,
            body: Body::Loading,
            focus: cx.focus_handle(),
            focused: false,
            _load: None,
        };
        cx.on_release(|this: &mut Self, cx| this.set_body(Body::None, cx))
            .detach();
        preview.load(cx);
        preview
    }

    fn set_body(&mut self, body: Body, cx: &mut App) {
        if let Body::Image(image) = &body {
            image.claim_asset(cx);
        }
        if let Body::Image(old) = std::mem::replace(&mut self.body, body) {
            old.release_asset(cx);
        }
    }

    fn entry(&self) -> &FileEntry {
        &self.entries[self.index]
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let entry = self.entry().clone();
        let found = kind(&entry);
        let limit = match found {
            Some(Kind::Image(_)) => None,
            Some(Kind::Text) => Some(TEXT_LIMIT),
            _ => {
                self.set_body(Body::None, cx);
                self._load = None;
                return;
            }
        };
        self.set_body(Body::Loading, cx);
        let (api, at) = (cx.global::<Session>().api.clone(), self.at.clone());
        self._load = Some(cx.spawn(async move |this, cx| {
            let result = api.file_bytes(&at, &entry.path, limit).await;
            let _ = this.update(cx, |this, cx| {
                let body = match (result, found) {
                    (Ok(data), Some(Kind::Image(format))) => {
                        Body::Image(Arc::new(Image::from_bytes(format, data)))
                    }
                    (Ok(data), _) => Body::Text(String::from_utf8_lossy(&data).into_owned().into()),
                    (Err(_), _) => Body::Failed,
                };
                this.set_body(body, cx);
                cx.notify();
            });
        }));
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let next = self.index as isize + by;
        if next < 0 || next as usize >= self.entries.len() {
            return;
        }
        self.index = next as usize;
        self.load(cx);
        cx.notify();
    }

    fn open_url(&self, download: bool, cx: &mut Context<Self>) {
        if !download && cx.has_global::<ThisMac>() {
            cx.open_with_system(&super::on_disk(&self.entry().path));
            return;
        }
        let key = data::query_ref::<data::Status>(cx).and_then(|s| s.media_key.clone());
        let url = cx.global::<Session>().api.file_url(
            &self.at,
            &self.entry().path,
            download,
            key.as_deref(),
        );
        cx.open_url(&url);
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "left" => self.step(-1, cx),
            "right" => self.step(1, cx),
            "escape" | "space" => dialog::close(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn message(title: &'static str, text: &'static str, theme: &Theme) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().text_color(theme.mist).child(text))
            .into_any_element()
    }

    fn body(&self, theme: &Theme) -> AnyElement {
        let entry = self.entry();
        match &self.body {
            Body::Loading => crate::parts::pending("opening", "Opening…", theme),
            Body::Failed => div()
                .text_color(theme.mist)
                .child("This file couldn't be opened.")
                .into_any_element(),
            Body::Image(image) => img(image.clone())
                .max_w_full()
                .max_h_full()
                .object_fit(ObjectFit::Contain)
                .rounded(px(12.))
                .into_any_element(),
            Body::Text(text) => div()
                .id("preview-text")
                .size_full()
                .overflow_scroll()
                .rounded(px(16.))
                .bg(theme.foreground.alpha(0.05))
                .p_5()
                .font_family(MONO)
                .text_size(px(13.))
                .line_height(relative(1.6))
                .child(text.clone())
                .when(entry.size as usize > TEXT_LIMIT, |el| {
                    el.child(
                        div()
                            .pt_4()
                            .text_color(theme.mist)
                            .child("Only the first 1 MB is shown."),
                    )
                })
                .into_any_element(),
            Body::None => match kind(entry) {
                Some(Kind::Video) => {
                    Self::message("Open it to watch", "Videos play in a new tab.", theme)
                }
                Some(Kind::Audio) => {
                    Self::message("Open it to listen", "Audio plays in a new tab.", theme)
                }
                Some(Kind::Pdf) => {
                    Self::message("No preview", "Open it in a new tab to read it.", theme)
                }
                _ => Self::message("No preview", "Download it to open it.", theme),
            },
        }
    }
}

impl Focusable for Preview {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

fn arrow(id: &'static str, glyph: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, "", Variant::Outline, Size::Default, theme)
        .w(px(36.))
        .px_0()
        .bg(theme.background)
        .child(icon(glyph).size(px(14.)).text_color(theme.foreground))
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused {
            self.focused = true;
            window.focus(&self.focus, cx);
        }
        let theme = *cx.global::<Theme>();
        let entry = self.entry().clone();
        let openable = cx.has_global::<ThisMac>() || matches!(kind(&entry), Some(Kind::Pdf | Kind::Video | Kind::Audio));
        let count = self.entries.len();
        dialog::card(1152., &theme)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .h(px(896.))
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(px(18.))
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(bytes(entry.size as f64)),
                            ),
                    )
                    .when(openable, |el| {
                        el.child(
                            button("preview-open", "", Variant::Outline, Size::Default, &theme)
                                .child(
                                    icon("arrow-up-right-from-square")
                                        .size(px(13.))
                                        .text_color(theme.foreground),
                                )
                                .child("Open")
                                .on_click(cx.listener(|this, _, _, cx| this.open_url(false, cx))),
                        )
                    })
                    .child(
                        button(
                            "preview-download",
                            "",
                            Variant::Outline,
                            Size::Default,
                            &theme,
                        )
                        .child(icon("download").size(px(13.)).text_color(theme.foreground))
                        .child("Download")
                        .on_click(cx.listener(|this, _, _, cx| this.open_url(true, cx))),
                    )
                    .child(
                        button(
                            "preview-close",
                            "Close",
                            Variant::Ghost,
                            Size::Default,
                            &theme,
                        )
                        .on_click(|_, _, cx| dialog::close(cx)),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .child(self.body(&theme))
                    .when(self.index > 0, |el| {
                        el.child(
                            div().absolute().left_0().child(
                                arrow("preview-prev", "chevron-left", &theme)
                                    .on_click(cx.listener(|this, _, _, cx| this.step(-1, cx))),
                            ),
                        )
                    })
                    .when(self.index + 1 < count, |el| {
                        el.child(
                            div().absolute().right_0().child(
                                arrow("preview-next", "chevron-right", &theme)
                                    .on_click(cx.listener(|this, _, _, cx| this.step(1, cx))),
                            ),
                        )
                    }),
            )
    }
}

const THUMB_LIMIT: u64 = 25 * 1024 * 1024;
const THUMBS_AT_ONCE: usize = 4;

enum Thumb {
    Pixels(Arc<RenderImage>),
    Svg(Arc<Image>),
}

#[derive(Default)]
pub struct Thumbs {
    images: HashMap<String, Option<Thumb>>,
    pixels: u32,
    queue: VecDeque<Wanted>,
    running: usize,
    /// Keeps a picture's proportions instead of cropping it to a square.
    whole: bool,
}

struct Wanted {
    key: String,
    at: FilesAt,
    path: String,
    format: ImageFormat,
}

fn thumb_key(at: &FilesAt, entry: &FileEntry, pixels: u32) -> String {
    format!("{:?}:{}:{}:{pixels}", at.server, entry.path, entry.modified)
}

fn shrink(format: ImageFormat, data: &[u8], pixels: u32, whole: bool) -> Option<RenderImage> {
    use image::{ImageDecoder, ImageReader, imageops::FilterType};
    let format = match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        _ => return None,
    };
    let mut decoder = ImageReader::with_format(std::io::Cursor::new(data), format)
        .into_decoder()
        .ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    let picture = match whole {
        true => picture.resize(pixels, pixels, FilterType::Triangle),
        false => picture.resize_to_fill(pixels, pixels, FilterType::Triangle),
    };
    let mut pixels = picture.into_rgba8();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(RenderImage::new(vec![image::Frame::new(pixels)]))
}

impl Thumbs {
    pub fn whole() -> Self {
        Self { whole: true, ..Self::default() }
    }

    pub fn get(&self, at: &FilesAt, entry: &FileEntry) -> Option<ImageSource> {
        match self.images.get(&thumb_key(at, entry, self.pixels))? {
            Some(Thumb::Pixels(image)) => Some(ImageSource::Render(image.clone())),
            Some(Thumb::Svg(image)) => Some(ImageSource::Image(image.clone())),
            None => None,
        }
    }

    fn forget(thumb: Option<Thumb>, cx: &mut App) {
        match thumb {
            Some(Thumb::Svg(image)) => image.release_asset(cx),
            Some(Thumb::Pixels(image)) => cx.defer(move |cx| cx.drop_image(image, None)),
            None => {}
        }
    }

    pub fn release(&mut self, cx: &mut App) {
        for (_, thumb) in self.images.drain() {
            Self::forget(thumb, cx);
        }
    }

    pub fn want(&mut self, at: &FilesAt, entries: &[FileEntry], pixels: u32, cx: &mut Context<Self>) {
        self.pixels = pixels;
        let keep: HashSet<String> = entries.iter().map(|e| thumb_key(at, e, pixels)).collect();
        self.queue.retain(|wanted| keep.contains(&wanted.key));
        let stale: Vec<String> = self
            .images
            .keys()
            .filter(|key| !keep.contains(*key))
            .cloned()
            .collect();
        for key in stale {
            let thumb = self.images.remove(&key).flatten();
            Self::forget(thumb, cx);
        }
        for entry in entries {
            let Some(Kind::Image(format)) = kind(entry) else {
                continue;
            };
            let key = thumb_key(at, entry, pixels);
            if entry.locked || entry.size >= THUMB_LIMIT || self.images.contains_key(&key) {
                continue;
            }
            self.images.insert(key.clone(), None);
            self.queue.push_back(Wanted { key, at: at.clone(), path: entry.path.clone(), format });
        }
        self.start(cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        while self.running < THUMBS_AT_ONCE
            && let Some(Wanted { key, at, path, format }) = self.queue.pop_front()
        {
            self.running += 1;
            let (api, pixels, whole) = (cx.global::<Session>().api.clone(), self.pixels, self.whole);
            cx.spawn(async move |this, cx| {
                let thumb = match api.file_bytes(&at, &path, None).await {
                    Ok(data) if format == ImageFormat::Svg => {
                        Some(Thumb::Svg(Arc::new(Image::from_bytes(format, data))))
                    }
                    Ok(data) => cx
                        .background_spawn(async move { shrink(format, &data, pixels, whole) })
                        .await
                        .map(|image| Thumb::Pixels(Arc::new(image))),
                    Err(_) => None,
                };
                let _ = this.update(cx, |this, cx| {
                    this.running -= 1;
                    if let (Some(slot @ None), Some(thumb)) = (this.images.get_mut(&key), thumb) {
                        if let Thumb::Svg(image) = &thumb {
                            image.claim_asset(cx);
                        }
                        *slot = Some(thumb);
                        cx.notify();
                    }
                    this.start(cx);
                });
            })
            .detach();
        }
    }
}
