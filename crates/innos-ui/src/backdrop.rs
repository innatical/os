use std::sync::Arc;

use gpui::{
    App, FontWeight, Image, ImageFormat, IntoElement, ObjectFit, ParentElement, Styled,
    StyledImage, Window, div, img, px, svg,
};

use crate::{DISPLAY, color::Color, theme::Theme, wallpaper::raster_width};

const SLOPE: &str = "M-30 685 L132.9 145.8 C141.2 118.9 160.5 95.7 186 83.7 L900 -247";
const W: f32 = 1600.0;
const H: f32 = 1000.0;
fn lines_svg(background: Color, accent: Color, width: f32) -> Arc<Image> {
    let mut paths = String::new();
    for index in 0..14 {
        let stroke = accent.mix_oklch((100.0 - index as f32 * 6.8).max(8.0), background);
        paths.push_str(&format!(
            r#"<path d="{SLOPE}" transform="translate({} {})" stroke="{}"/>"#,
            index as f32 * 24.8,
            index * 9,
            stroke.css()
        ));
    }
    let height = width * H / W;
    let text = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{width}" height="{height}"><rect width="{W}" height="{H}" fill="{}"/><g transform="translate(580 46) scale(1.775)" fill="none" stroke-width="1.6">{paths}</g></svg>"#,
        background.css()
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, text.into_bytes()))
}

#[derive(Default)]
pub struct Backdrops {
    cached: Option<((u32, u32), f32, Arc<Image>)>,
    shown: Option<Arc<Image>>,
}

impl gpui::Global for Backdrops {}

pub fn backdrop(window: &mut Window, cx: &mut App) -> impl IntoElement {
    let theme = *cx.global::<Theme>();
    let (background, accent) = (theme.background, theme.accent.color);
    let pack = |c: Color| ((c.r * 255.0) as u32) << 16 | ((c.g * 255.0) as u32) << 8 | (c.b * 255.0) as u32;
    let key = (pack(background), pack(accent));
    let width = raster_width(window, W, H);
    let image = match &cx.default_global::<Backdrops>().cached {
        Some((k, w, image)) if *k == key && *w == width => image.clone(),
        _ => {
            let image = lines_svg(background, accent, width);
            let backdrops = cx.global_mut::<Backdrops>();
            let old = backdrops.cached.replace((key, width, image.clone()));
            let shown = backdrops.shown.as_ref().map(|shown| shown.id());
            if let Some((_, _, old)) = old
                && Some(old.id()) != shown
            {
                old.remove_asset(cx);
            }
            image
        }
    };
    let image = if image.clone().use_render_image(window, cx).is_some() {
        let old = cx.global_mut::<Backdrops>().shown.replace(image.clone());
        if let Some(old) = old
            && old.id() != image.id()
        {
            old.remove_asset(cx);
        }
        image
    } else {
        cx.global::<Backdrops>().shown.clone().unwrap_or(image)
    };
    div()
        .absolute()
        .inset_0()
        .bg(background)
        .child(img(image).size_full().object_fit(ObjectFit::Cover))
}

pub fn release(cx: &mut App) {
    let Backdrops { cached, shown } = std::mem::take(cx.default_global::<Backdrops>());
    let shown_id = shown.as_ref().map(|shown| shown.id());
    if let Some((_, _, image)) = cached
        && Some(image.id()) != shown_id
    {
        image.remove_asset(cx);
    }
    if let Some(image) = shown {
        image.remove_asset(cx);
    }
}

pub fn wordmark(product: Option<&'static str>, accent: Color) -> impl IntoElement {
    let size = 28.0;
    let mark = size * 0.84;
    let mut row = div()
        .flex()
        .items_center()
        .font_family(DISPLAY)
        .font_weight(FontWeight::EXTRA_BOLD)
        .text_size(px(size))
        .line_height(px(size))
        .whitespace_nowrap()
        .child(
            svg()
                .path("icons/logo.svg")
                .w(px(mark * 511.0 / 649.0))
                .h(px(mark))
                .mr(px(size * 0.2))
                .text_color(accent),
        )
        .child("innatical");
    if let Some(product) = product {
        row = row
            .child(
                svg()
                    .path("icons/seam.svg")
                    .w(px(mark * 9.2 / 23.5))
                    .h(px(mark))
                    .mx(px(size * 0.26))
                    .text_color(accent),
            )
            .child(div().font_weight(FontWeight::MEDIUM).child(product));
    }
    row
}
