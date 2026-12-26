use std::{collections::HashMap, rc::Rc};

use innos_look::Color;
use swash::{
    FontRef,
    scale::{Render, ScaleContext, Source, image::Image},
    shape::ShapeContext,
    zeno::{Format, Vector},
};
use tiny_skia::{
    FillRule, FilterQuality, LineCap, LineJoin, Paint, Path, PathBuilder, Pattern, Pixmap, SpreadMode, Stroke, Transform,
};

pub const ACCENT: Color = Color::hex(0x1e6feb);
pub const BACKGROUND: Color = Color::hex(0x020a1b);
const BLUR: f32 = 12.0;
/// How much smaller the blurred backdrop is.
const SOFT: f32 = 4.0;

const SLOPE: &str = "M-30 685 L132.9 145.8 C141.2 118.9 160.5 95.7 186 83.7 L900 -247";
const LOGO: &str = include_str!("../assets/logo.svg");
const CAPS: &str = include_str!("../assets/caps-lock.svg");

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn grow(&self, by: f32) -> Self {
        Self::new(self.x - by, self.y - by, self.w + by * 2.0, self.h + by * 2.0)
    }

    pub fn middle(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Face {
    Regular,
    Medium,
    Display,
    DisplayBold,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Type {
    pub face: Face,
    pub size: f32,
}

impl Type {
    pub const fn new(face: Face, size: f32) -> Self {
        Self { face, size }
    }
}

type GlyphKey = (Face, u16, u32, u8);

pub struct Fonts {
    faces: [FontRef<'static>; 4],
    shape: ShapeContext,
    scale: ScaleContext,
    glyphs: HashMap<GlyphKey, Option<Image>>,
}

impl Default for Fonts {
    fn default() -> Self {
        let load = |data: &'static [u8]| FontRef::from_index(data, 0).expect("a built-in font");
        Self {
            faces: [
                load(include_bytes!("../assets/Inter-Regular.ttf")),
                load(include_bytes!("../assets/Inter-Medium.ttf")),
                load(include_bytes!("../assets/Allo-Medium.ttf")),
                load(include_bytes!("../assets/Allo-ExtraBold.ttf")),
            ],
            shape: ShapeContext::new(),
            scale: ScaleContext::new(),
            glyphs: HashMap::new(),
        }
    }
}

impl Fonts {
    fn shape(&mut self, style: Type, text: &str) -> (Vec<(u16, f32, f32)>, f32) {
        let mut shaper = self.shape.builder(self.faces[style.face as usize]).size(style.size).build();
        shaper.add_str(text);
        let mut glyphs = Vec::new();
        let mut x = 0.0;
        shaper.shape_with(|cluster| {
            for glyph in cluster.glyphs {
                glyphs.push((glyph.id, x + glyph.x, glyph.y));
                x += glyph.advance;
            }
        });
        (glyphs, x)
    }

    pub fn width(&mut self, style: Type, text: &str) -> f32 {
        self.shape(style, text).1
    }

    fn baseline(&self, style: Type) -> f32 {
        let metrics = self.faces[style.face as usize].metrics(&[]).scale(style.size);
        (metrics.ascent - metrics.descent) / 2.0
    }

    fn glyph(&mut self, key: GlyphKey) -> Option<&Image> {
        let (face, id, size, step) = key;
        let (faces, scale) = (&self.faces, &mut self.scale);
        self.glyphs
            .entry(key)
            .or_insert_with(|| {
                let mut scaler = scale.builder(faces[face as usize]).size(f32::from_bits(size)).build();
                Render::new(&[Source::Outline])
                    .format(Format::Alpha)
                    .offset(Vector::new(f32::from(step) / 4.0, 0.0))
                    .render(&mut scaler, id)
            })
            .as_ref()
    }
}

pub struct Canvas {
    pub pixels: Pixmap,
    soft: Option<Rc<Pixmap>>,
    scale: f32,
}

fn paint(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    if let Some(color) = tiny_skia::Color::from_rgba(color.r, color.g, color.b, color.a) {
        paint.set_color(color);
    }
    paint
}

fn rounded(rect: Rect, radius: f32) -> Option<Path> {
    const ROUND: f32 = 0.552_284_8;
    let Rect { x, y, w, h } = rect;
    let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);
    let k = r * (1.0 - ROUND);
    let (right, bottom) = (x + w, y + h);
    let mut path = PathBuilder::new();
    path.move_to(x + r, y);
    path.line_to(right - r, y);
    path.cubic_to(right - k, y, right, y + k, right, y + r);
    path.line_to(right, bottom - r);
    path.cubic_to(right, bottom - k, right - k, bottom, right - r, bottom);
    path.line_to(x + r, bottom);
    path.cubic_to(x + k, bottom, x, bottom - k, x, bottom - r);
    path.line_to(x, y + r);
    path.cubic_to(x, y + k, x + k, y, x + r, y);
    path.close();
    path.finish()
}

/// Reads the absolute M, L, H, V, C and Z commands our icons use.
fn outline(data: &str) -> Option<Path> {
    let mut path = PathBuilder::new();
    let mut at = (0.0, 0.0);
    let mut rest = data.trim();
    while let Some(command) = rest.chars().next() {
        let body = &rest[1..];
        let end = body.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(body.len());
        let numbers: Vec<f32> =
            body[..end].split([' ', ',']).filter(|n| !n.is_empty()).map(str::parse).collect::<Result<_, _>>().ok()?;
        match command {
            'M' | 'L' => {
                for (i, p) in numbers.as_chunks::<2>().0.iter().enumerate() {
                    if command == 'M' && i == 0 { path.move_to(p[0], p[1]) } else { path.line_to(p[0], p[1]) }
                    at = (p[0], p[1]);
                }
            }
            'H' | 'V' => {
                for n in numbers {
                    at = if command == 'H' { (n, at.1) } else { (at.0, n) };
                    path.line_to(at.0, at.1);
                }
            }
            'C' => {
                for p in numbers.as_chunks::<6>().0 {
                    path.cubic_to(p[0], p[1], p[2], p[3], p[4], p[5]);
                    at = (p[4], p[5]);
                }
            }
            'Z' => path.close(),
            _ => return None,
        }
        rest = &body[end..];
    }
    path.finish()
}

fn outlines(svg: &str) -> impl Iterator<Item = Path> {
    svg.split(" d=\"").skip(1).filter_map(|part| outline(part.split('"').next()?))
}

impl Canvas {
    pub fn new(width: u32, height: u32, scale: f32) -> Option<Self> {
        Some(Self { pixels: Pixmap::new(width, height)?, soft: None, scale })
    }

    pub fn size(&self) -> (f32, f32) {
        (self.pixels.width() as f32 / self.scale, self.pixels.height() as f32 / self.scale)
    }

    fn view(&self) -> Transform {
        Transform::from_scale(self.scale, self.scale)
    }

    fn fill(&mut self, path: Option<Path>, color: Color, transform: Transform) {
        if let Some(path) = path {
            self.pixels.fill_path(&path, &paint(color), FillRule::Winding, transform, None);
        }
    }

    fn stroke(&mut self, path: Option<Path>, color: Color, width: f32, transform: Transform) {
        if let Some(path) = path {
            let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
            self.pixels.stroke_path(&path, &paint(color), &stroke, transform, None);
        }
    }

    pub fn block(&mut self, rect: Rect, radius: f32, color: Color) {
        self.fill(rounded(rect, radius), color, self.view());
    }

    /// Shows the backdrop blurred behind `rect` and tints it.
    pub fn glass(&mut self, rect: Rect, radius: f32, tint: Color) {
        let scale = self.scale;
        let place = Rect::new(rect.x * scale, rect.y * scale, rect.w * scale, rect.h * scale);
        if let Some(soft) = &self.soft
            && let Some(path) = rounded(place, radius * scale)
        {
            let grow = Transform::from_scale(SOFT, SOFT);
            let shader = Pattern::new((**soft).as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, grow);
            let paint = Paint { shader, ..Paint::default() };
            self.pixels.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
        self.block(rect, radius, tint);
    }

    /// A border drawn inside the edge of `rect`.
    pub fn border(&mut self, rect: Rect, radius: f32, width: f32, color: Color) {
        self.stroke(rounded(rect.grow(-width / 2.0), radius - width / 2.0), color, width, self.view());
    }

    pub fn line(&mut self, points: &[(f32, f32)], width: f32, color: Color) {
        let mut path = PathBuilder::new();
        for (i, (x, y)) in points.iter().enumerate() {
            if i == 0 { path.move_to(*x, *y) } else { path.line_to(*x, *y) }
        }
        self.stroke(path.finish(), color, width, self.view());
    }

    pub fn spinner(&mut self, x: f32, y: f32, time: f32) {
        const RADIUS: f32 = 8.0;
        let arc = |from: f32, sweep: f32| -> Vec<_> {
            (0..=32)
                .map(|i| from + sweep * i as f32 / 32.0)
                .map(|angle| (x + RADIUS * angle.cos(), y + RADIUS * angle.sin()))
                .collect()
        };
        self.line(&arc(0.0, std::f32::consts::TAU), 2.0, Color::WHITE.alpha(0.25));
        self.line(&arc(time * 7.0, 1.7), 2.0, Color::WHITE);
    }

    /// Text centered on the line `middle`, starting at `x`. Returns how wide it is.
    pub fn text(&mut self, fonts: &mut Fonts, x: f32, middle: f32, style: Type, color: Color, text: &str) -> f32 {
        let real = Type::new(style.face, style.size * self.scale);
        let (glyphs, width) = fonts.shape(real, text);
        let baseline = (middle * self.scale + fonts.baseline(real)).round() as i32;
        let left = x * self.scale;
        for (id, dx, dy) in glyphs {
            let quarters = ((left + dx) * 4.0).round() as i32;
            let key = (real.face, id, real.size.to_bits(), quarters.rem_euclid(4) as u8);
            if let Some(image) = fonts.glyph(key) {
                let place = image.placement;
                let (gx, gy) = (quarters.div_euclid(4) + place.left, baseline - dy.round() as i32 - place.top);
                stamp(&mut self.pixels, gx, gy, place.width as i32, place.height as i32, &image.data, color);
            }
        }
        width / self.scale
    }

    pub fn centered(&mut self, fonts: &mut Fonts, rect: Rect, style: Type, color: Color, text: &str) {
        let width = fonts.width(style, text);
        self.text(fonts, rect.x + (rect.w - width) / 2.0, rect.middle(), style, color, text);
    }

    pub fn caps_lock(&mut self, x: f32, y: f32, size: f32, color: Color) {
        let place = self.view().pre_translate(x, y).pre_scale(size / 24.0, size / 24.0);
        for path in outlines(CAPS) {
            self.fill(Some(path), color, place);
        }
    }

    pub fn wordmark(&mut self, fonts: &mut Fonts, x: f32, middle: f32) {
        const SIZE: f32 = 28.0;
        let mark = SIZE * 0.84;
        let place = self
            .view()
            .pre_translate(x, middle - mark / 2.0)
            .pre_scale(mark / 649.0, mark / 649.0)
            .pre_translate(258.4768 - 265.0, 186.0927 - 187.0);
        for (path, shift) in outlines(LOGO).zip([0.0, 26.0]) {
            self.fill(Some(path), ACCENT, place.pre_translate(shift, 0.0));
        }
        let x = x + mark * 511.0 / 649.0 + SIZE * 0.2;
        let tint = Color::WHITE.mix_oklch(88.0, ACCENT);
        let width = self.text(fonts, x, middle, Type::new(Face::Display, SIZE), tint, "innatical");
        self.text(fonts, x + width, middle, Type::new(Face::DisplayBold, SIZE), Color::WHITE, "OS");
    }

    /// The sign-in screen's backdrop.
    pub fn backdrop(&mut self) {
        let (width, height) = (self.pixels.width(), self.pixels.height());
        self.lines(width as f32, height as f32, 1.0);
        self.soft = Self::new(width.div_ceil(SOFT as u32), height.div_ceil(SOFT as u32), 1.0).map(|mut soft| {
            soft.lines(width as f32, height as f32, 1.0 / SOFT);
            blur(&mut soft.pixels, BLUR * self.scale / SOFT);
            Rc::new(soft.pixels)
        });
    }

    /// Starts over from a canvas of the same size that only has the backdrop on it.
    pub fn start(&mut self, backdrop: &Self) {
        self.pixels.data_mut().copy_from_slice(backdrop.pixels.data());
        self.soft.clone_from(&backdrop.soft);
    }

    fn lines(&mut self, width: f32, height: f32, shrink: f32) {
        if let Some(color) = tiny_skia::Color::from_rgba(BACKGROUND.r, BACKGROUND.g, BACKGROUND.b, 1.0) {
            self.pixels.fill(color);
        }
        let cover = (width / 1600.0).max(height / 1000.0);
        let place = Transform::from_scale(shrink, shrink)
            .pre_translate((width - 1600.0 * cover) / 2.0, (height - 1000.0 * cover) / 2.0)
            .pre_scale(cover, cover)
            .pre_translate(580.0, 46.0)
            .pre_scale(1.775, 1.775);
        for index in 0..14 {
            let step = index as f32;
            let color = ACCENT.mix_oklch((100.0 - step * 6.8).max(8.0), BACKGROUND);
            self.stroke(outline(SLOPE), color, 1.6, place.pre_translate(step * 24.8, step * 9.0));
        }
    }

    pub fn arrow(&mut self, x: f32, y: f32) {
        const SHAPE: &str = "M0 0 L0 17 L4.6 12.9 L7.6 19.6 L10.6 18.3 L7.7 11.7 L13.4 11.7 Z";
        let place = self.view().pre_translate(x, y);
        self.stroke(outline(SHAPE), Color::BLACK.alpha(0.75), 2.4, place);
        self.fill(outline(SHAPE), Color::WHITE, place);
    }
}

/// Three box blurs each way, which is close to a Gaussian.
fn blur(pixels: &mut Pixmap, sigma: f32) {
    let reach = (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).round() as usize;
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    let mut line = vec![[0u8; 4]; width.max(height)];
    let pixels = pixels.data_mut().as_chunks_mut::<4>().0;
    for _ in 0..3 {
        for row in pixels.chunks_exact_mut(width) {
            line[..width].copy_from_slice(row);
            average(&line[..width], reach, |x, color| row[x] = color);
        }
        for x in 0..width {
            for y in 0..height {
                line[y] = pixels[y * width + x];
            }
            average(&line[..height], reach, |y, color| pixels[y * width + x] = color);
        }
    }
}

fn average(line: &[[u8; 4]], reach: usize, mut put: impl FnMut(usize, [u8; 4])) {
    let last = line.len() - 1;
    let count = (reach * 2 + 1) as u32;
    let mut sum = [0u32; 4];
    let add = |sum: &mut [u32; 4], at: usize, sign: bool| {
        for (sum, part) in sum.iter_mut().zip(line[at]) {
            *sum = if sign { *sum + u32::from(part) } else { *sum - u32::from(part) };
        }
    };
    for at in 0..reach * 2 + 1 {
        add(&mut sum, at.saturating_sub(reach).min(last), true);
    }
    for at in 0..line.len() {
        put(at, sum.map(|part| ((part + count / 2) / count) as u8));
        add(&mut sum, (at + reach + 1).min(last), true);
        add(&mut sum, at.saturating_sub(reach), false);
    }
}

fn stamp(pixels: &mut Pixmap, x: i32, y: i32, w: i32, h: i32, mask: &[u8], color: Color) {
    let (width, height) = (pixels.width() as i32, pixels.height() as i32);
    let ink = [color.r, color.g, color.b].map(|c| (c * 255.0).round() as u32);
    let strength = (color.a * 255.0).round() as u32;
    let data = pixels.data_mut();
    for row in y.max(0)..(y + h).min(height) {
        for column in x.max(0)..(x + w).min(width) {
            let cover = u32::from(mask[((row - y) * w + column - x) as usize]) * strength / 255;
            if cover == 0 {
                continue;
            }
            let at = ((row * width + column) * 4) as usize;
            for (under, ink) in data[at..at + 3].iter_mut().zip(ink) {
                *under = ((u32::from(*under) * (255 - cover) + ink * cover + 127) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_icon() {
        assert_eq!(outlines(LOGO).count(), 2);
        assert_eq!(outlines(CAPS).count(), 1);
        assert!(outline(SLOPE).is_some());
    }

    #[test]
    fn blurring_spreads_light_without_adding_any() {
        let mut pixels = Pixmap::new(61, 41).unwrap();
        pixels.fill(tiny_skia::Color::from_rgba8(40, 40, 40, 255));
        blur(&mut pixels, 4.0);
        assert!(pixels.data().as_chunks::<4>().0.iter().all(|p| *p == [40, 40, 40, 255]));
        pixels.data_mut()[(20 * 61 + 30) * 4] = 255;
        blur(&mut pixels, 4.0);
        let red = |x: usize, y: usize| pixels.data()[(y * 61 + x) * 4];
        assert!((40..60).contains(&red(30, 20)));
        assert_eq!(red(25, 20), red(35, 20));
    }

    #[test]
    fn glass_reaches_past_the_screens_edge() {
        let mut canvas = Canvas::new(40, 30, 1.0).unwrap();
        canvas.backdrop();
        canvas.glass(Rect::new(-5.0, -5.0, 60.0, 60.0), 8.0, Color::WHITE.alpha(0.1));
        canvas.glass(Rect::new(100.0, 100.0, 10.0, 10.0), 8.0, Color::WHITE.alpha(0.1));
    }

    #[test]
    fn measures_text() {
        let mut fonts = Fonts::default();
        let style = Type::new(Face::Regular, 14.0);
        assert!(fonts.width(style, "Password") > fonts.width(style, "Pass"));
        assert_eq!(fonts.width(style, ""), 0.0);
    }
}
