use base64::{Engine, engine::general_purpose::STANDARD};
use image::{Rgba, RgbaImage, imageops};

use crate::{
    color::Color,
    regions::{self, Lab, apart, smooth},
};

/// How much of a tile an app's symbol takes up, with either icon pack.
pub const STANDING: f32 = 0.66;
const LARGEST: u32 = 256;

/// An app's own icon, read closely enough to redraw it in one color or to pick a tile for it.
pub struct Picture {
    image: RgbaImage,
    labs: Vec<Lab>,
    plate: Option<Plate>,
    square: bool,
}

/// The background an icon brings with it, as a color that can change across it.
struct Plate {
    slopes: [Lab; 3],
    plain: bool,
}

impl Plate {
    fn at(&self, x: f32, y: f32) -> Lab {
        let [flat, across, down] = self.slopes;
        std::array::from_fn(|i| flat[i] + across[i] * x + down[i] * y)
    }
}

fn gray(light: f32, shown: f32) -> Rgba<u8> {
    let byte = |v: f32| (v * 255.0).round() as u8;
    let light = byte(light);
    Rgba([light, light, light, byte(shown)])
}

fn png(image: &RgbaImage) -> Option<String> {
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(format!("data:image/png;base64,{}", STANDARD.encode(out.into_inner())))
}

/// The smallest part of the image that holds everything more than faintly visible.
fn trim(image: &RgbaImage, visible: u8) -> Option<RgbaImage> {
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, _) in image.enumerate_pixels().filter(|(_, _, p)| p[3] > visible) {
        (left, right) = (left.min(x), right.max(x));
        (top, bottom) = (top.min(y), bottom.max(y));
    }
    (left <= right).then(|| imageops::crop_imm(image, left, top, right - left + 1, bottom - top + 1).to_image())
}

impl Picture {
    pub fn read(bytes: &[u8]) -> Option<Self> {
        Self::new(image::load_from_memory(bytes).ok()?.to_rgba8())
    }

    pub fn new(image: RgbaImage) -> Option<Self> {
        let most = image.width().max(image.height());
        let image = if most > LARGEST {
            let to = |side: u32| (side * LARGEST / most).max(1);
            imageops::thumbnail(&image, to(image.width()), to(image.height()))
        } else {
            image
        };
        let image = trim(&image, 76)?;
        let labs = image
            .pixels()
            .map(|p| {
                let (l, a, b) = Color::rgb8(p[0], p[1], p[2]).oklab();
                [l, a, b]
            })
            .collect();
        let mut picture = Self { image, labs, plate: None, square: false };
        picture.find_plate();
        Some(picture)
    }

    /// The icon's own background, if it's plain enough to tell the symbol on it apart.
    fn plain_plate(&self) -> Option<&Plate> {
        self.plate.as_ref().filter(|plate| plate.plain)
    }

    fn place(&self, i: usize) -> (f32, f32) {
        let (w, h) = self.image.dimensions();
        ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32)
    }

    /// How many pixels in from the icon's outline each pixel is, up to `most`.
    fn depths(&self, most: u32) -> Vec<u32> {
        let (w, h) = (self.image.width() as usize, self.image.height() as usize);
        let mut depths: Vec<u32> = self.image.pixels().map(|p| if p[3] > 229 { most } else { 0 }).collect();
        for y in 0..h {
            for x in 0..w {
                let near = if x == 0 || y == 0 { 0 } else { depths[y * w + x - 1].min(depths[(y - 1) * w + x]) };
                depths[y * w + x] = depths[y * w + x].min(near + 1);
            }
        }
        for y in (0..h).rev() {
            for x in (0..w).rev() {
                let near = if x + 1 == w || y + 1 == h { 0 } else { depths[y * w + x + 1].min(depths[(y + 1) * w + x]) };
                depths[y * w + x] = depths[y * w + x].min(near + 1);
            }
        }
        depths
    }

    fn find_plate(&mut self) {
        let (w, h) = (self.image.width() as f32, self.image.height() as f32);
        let solid = self.image.pixels().filter(|p| p[3] > 229).count() as f32 / (w * h);
        if (0.88..1.14).contains(&(w / h)) && solid > 0.74 {
            self.plate = self.plate_under(solid);
            self.square = self.plate.as_ref().is_some_and(|plate| solid > if plate.plain { 0.9 } else { 0.935 });
        }
    }

    fn plate_under(&self, solid: f32) -> Option<Plate> {
        let (w, h) = (self.image.width() as f32, self.image.height() as f32);
        let (from, to) = ((w * 0.045).ceil() as u32, (w * 0.1).ceil() as u32);
        let ring: Vec<usize> =
            self.depths(to + 1).iter().enumerate().filter(|(_, d)| (from..=to).contains(d)).map(|(i, _)| i).collect();
        let mut kept = ring.clone();
        let mut plate = Plate { slopes: [[0.0; 3]; 3], plain: false };
        for _ in 0..4 {
            plate.slopes = self.fit(&kept)?;
            let mut errors: Vec<f32> = kept.iter().map(|i| self.off(&plate, *i)).collect();
            errors.sort_by(f32::total_cmp);
            let limit = errors[errors.len() * 4 / 5].max(0.04);
            kept.retain(|i| self.off(&plate, *i) <= limit);
        }
        let matching = ring.iter().filter(|i| self.off(&plate, **i) < 0.075).count();
        let symbol: f32 = self.symbol_on(&plate).iter().sum::<f32>() / (w * h * solid);
        plate.plain = matching as f32 > ring.len() as f32 * 0.85 && (0.04..0.7).contains(&symbol);
        Some(plate)
    }

    fn off(&self, plate: &Plate, i: usize) -> f32 {
        let (x, y) = self.place(i);
        apart(self.labs[i], plate.at(x, y))
    }

    /// The least-squares plane through these pixels' colors.
    fn fit(&self, pixels: &[usize]) -> Option<[Lab; 3]> {
        if pixels.len() < 24 {
            return None;
        }
        let n = pixels.len() as f32;
        let (mut mx, mut my, mut mean) = (0.0, 0.0, [0.0; 3]);
        for &i in pixels {
            let (x, y) = self.place(i);
            mx += x / n;
            my += y / n;
            (0..3).for_each(|c| mean[c] += self.labs[i][c] / n);
        }
        let (mut xx, mut xy, mut yy, mut cx, mut cy) = (0.0, 0.0, 0.0, [0.0; 3], [0.0; 3]);
        for &i in pixels {
            let (x, y) = self.place(i);
            let (dx, dy) = (x - mx, y - my);
            xx += dx * dx;
            xy += dx * dy;
            yy += dy * dy;
            for c in 0..3 {
                let d = self.labs[i][c] - mean[c];
                cx[c] += dx * d;
                cy[c] += dy * d;
            }
        }
        let det = xx * yy - xy * xy;
        if det.abs() < 1e-6 {
            return None;
        }
        let across: Lab = std::array::from_fn(|c| (cx[c] * yy - cy[c] * xy) / det);
        let down: Lab = std::array::from_fn(|c| (cy[c] * xx - cx[c] * xy) / det);
        Some([std::array::from_fn(|c| mean[c] - across[c] * mx - down[c] * my), across, down])
    }

    /// How much of each pixel is the symbol on the plate, leaving out any border along its outline.
    fn symbol_on(&self, plate: &Plate) -> Vec<f32> {
        let border = (self.image.width() as f32 * 0.06).ceil() as u32;
        self.depths(border + 1)
            .into_iter()
            .enumerate()
            .map(|(i, depth)| if depth <= border { 0.0 } else { smooth(0.09, 0.19, self.off(plate, i)) })
            .collect()
    }

    /// The icon as a glyph in grays, which run from black for its quiet parts to white for the ones that
    /// stand out. Parts that are quieter still let the tile show through.
    pub fn glyph(&self, dark: bool) -> Option<String> {
        let plate = self.plain_plate();
        let shown: Vec<f32> = match plate {
            Some(plate) => self.symbol_on(plate),
            None => self.image.pixels().map(|p| f32::from(p[3]) / 255.0).collect(),
        };
        let light_stands_out = plate.map_or(dark, |plate| plate.at(0.5, 0.5)[0] < 0.7);
        let levels = regions::levels(&self.labs, &shown, self.image.width() as usize, light_stands_out, dark);
        let mut out = RgbaImage::new(self.image.width(), self.image.height());
        for (pixel, (level, shown)) in out.pixels_mut().zip(levels.into_iter().zip(shown)) {
            *pixel = gray((level * 2.0 - 1.0).max(0.0), shown * (level * 2.0).min(1.0));
        }
        png(&trim(&out, 12)?)
    }

    /// The same as [`Self::glyph`] for an icon that's already a glyph, whose quieter parts are see-through.
    pub fn layered(&self) -> Option<String> {
        let alphas = || self.image.pixels().map(|p| f32::from(p[3]) / 255.0);
        let solid = alphas().filter(|a| *a > 0.9).count();
        let quiet = alphas().filter(|a| (0.2..0.75).contains(a)).count();
        let toned = solid > 0 && quiet * 8 > solid;
        let mut out = RgbaImage::new(self.image.width(), self.image.height());
        for (pixel, alpha) in out.pixels_mut().zip(alphas()) {
            *pixel = if toned { gray(smooth(0.5, 1.0, alpha), (alpha / 0.3).min(1.0)) } else { gray(1.0, alpha) };
        }
        png(&out)
    }

    /// The icon without the empty space around it, and how much of a tile it should take up. One with a
    /// background of its own spreads that over the tile, unless the tile has been given another.
    pub fn standing(&self, backed: bool) -> Option<(String, f32)> {
        let size = match (backed, self.square, self.plain_plate()) {
            (false, true, _) => 1.0,
            (false, false, Some(_)) => 0.9,
            _ => STANDING,
        };
        Some((self.trimmed()?, size))
    }

    /// The image without the empty space around it.
    pub fn trimmed(&self) -> Option<String> {
        png(&self.image)
    }

    /// A tile's colors, top and bottom, for an icon that nobody has picked any for: its own
    /// background if it has one, or a tint of its main color that it stands out from.
    pub fn background(&self) -> [Color; 2] {
        if let Some(plate) = self.plate.as_ref().filter(|plate| plate.plain || self.square) {
            return [0.04, 0.96].map(|y| {
                let [l, a, b] = plate.at(0.5, y);
                Color::from_oklab(l, a, b, 1.0)
            });
        }
        let (mut a, mut b, mut l, mut weight) = (0.0, 0.0, 0.0, 0.0);
        let mut hues = [[0.0_f32; 3]; 24];
        for (p, lab) in self.image.pixels().zip(&self.labs) {
            let shown = f32::from(p[3]) / 255.0;
            l += lab[0] * shown;
            weight += shown;
            let chroma = lab[1].hypot(lab[2]);
            if chroma > 0.03 {
                let hue = lab[2].atan2(lab[1]).to_degrees().rem_euclid(360.0);
                let bin = &mut hues[(hue / 15.0) as usize % 24];
                bin[0] += chroma * shown;
                bin[1] += lab[1] * shown;
                bin[2] += lab[2] * shown;
            }
        }
        if let Some(best) = hues.iter().max_by(|x, y| x[0].total_cmp(&y[0])) {
            (a, b) = (a + best[1], b + best[2]);
        }
        let colorful = smooth(0.0, 0.05, a.hypot(b) / weight.max(1.0));
        let hue = b.atan2(a).to_degrees().rem_euclid(360.0);
        let shades = if l / weight.max(1.0) > 0.66 { [(0.42, 0.1), (0.27, 0.075)] } else { [(0.98, 0.012), (0.89, 0.05)] };
        shades.map(|(l, c)| Color::from_oklch(l, c * colorful, hue))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(pixel: impl Fn(u32, u32) -> [u8; 4]) -> Picture {
        Picture::new(RgbaImage::from_fn(64, 64, |x, y| Rgba(pixel(x, y)))).unwrap()
    }

    fn glyph(picture: &Picture, dark: bool) -> RgbaImage {
        let url = picture.glyph(dark).unwrap();
        let bytes = STANDARD.decode(url.strip_prefix("data:image/png;base64,").unwrap()).unwrap();
        image::load_from_memory(&bytes).unwrap().to_rgba8()
    }

    #[test]
    fn glyphs_have_no_color_and_two_tones() {
        let bottle = drawn(|x, y| match (x, y) {
            (20..44, 0..32) => [255, 255, 255, 255],
            (20..44, _) => [200, 60, 0, 255],
            _ => [0; 4],
        });
        for dark in [true, false] {
            let glyph = glyph(&bottle, dark);
            assert!(glyph.pixels().all(|p| p[0] == p[1] && p[1] == p[2]));
            let (light, deep) = (glyph.get_pixel(12, 10), glyph.get_pixel(12, 50));
            let (loud, quiet) = if dark { (light, deep) } else { (deep, light) };
            assert!(loud[0] == 255 && quiet[0] < 110, "{loud:?} {quiet:?}");
            assert_eq!((light[3], deep[3]), (255, 255));
        }
    }

    #[test]
    fn most_of_an_icon_stands_out_from_its_details() {
        let inside = |x: u32, y: u32, by: u32| (32 - by..32 + by).contains(&x) && (32 - by..32 + by).contains(&y);
        let eye = drawn(|x, y| match () {
            () if inside(x, y, 8) => [35, 85, 135, 255],
            () if inside(x, y, 14) => [255, 255, 255, 255],
            () => [235, 125, 15, 255],
        });
        let sign = drawn(|x, y| if inside(x, y, 14) { [255, 255, 255, 255] } else { [30, 60, 160, 255] });
        let [eye, sign] = [eye, sign].map(|picture| Picture { plate: None, ..picture });
        for dark in [true, false] {
            let eye = glyph(&eye, dark);
            let [body, ring, dot] = [2, 20, 32].map(|x| eye.get_pixel(x, 32).0);
            assert!(body[0] > 215 && body[3] == 255);
            assert!(ring[0] < 5 && ring[3] < 130 && dot[3] == 255);
            let sign = glyph(&sign, dark);
            assert!(sign.get_pixel(2, 32)[0] > 250);
            assert!(sign.get_pixel(32, 32)[0] < 5 && sign.get_pixel(32, 32)[3] < 100);
        }
    }

    #[test]
    fn parts_that_touch_can_be_told_apart() {
        let wheel = drawn(|x, y| {
            let (across, down) = (x as f32 - 31.5, y as f32 - 31.5);
            match (across.hypot(down), down.atan2(across).to_degrees()) {
                (32.0.., _) => [0; 4],
                (..11.0, _) => [26, 115, 232, 255],
                (..16.0, _) => [255, 255, 255, 255],
                (_, ..-30.0) => [217, 48, 37, 255],
                (_, 90.0..) => [30, 142, 62, 255],
                _ => [252, 201, 52, 255],
            }
        });
        for dark in [true, false] {
            let glyph = glyph(&wheel, dark);
            let level = |x, y| {
                let [gray, .., shown] = glyph.get_pixel(x, y).0;
                i32::from(gray) + i32::from(shown)
            };
            let [center, ring, red, green, yellow] =
                [(32, 32), (32, 18), (32, 6), (12, 48), (54, 44)].map(|(x, y)| level(x, y));
            for (a, b) in [(center, ring), (ring, red), (ring, green), (ring, yellow), (red, green), (green, yellow), (yellow, red)] {
                assert!(a.abs_diff(b) > 70, "{:?}", [center, ring, red, green, yellow]);
            }
            assert!([red, green, yellow].iter().all(|segment| *segment >= 230));
        }
    }

    #[test]
    fn parts_that_stand_alone_differ_but_never_sink() {
        let word = drawn(|x, y| match (x, y) {
            (0..40, _) => [255, 255, 255, 255],
            (50..64, 0..14) => [60, 60, 60, 255],
            _ => [0; 4],
        });
        let glyph = glyph(&word, true);
        let ([letter, ..], [dot, .., shown]) = (glyph.get_pixel(5, 5).0, glyph.get_pixel(55, 5).0);
        assert!(letter == 255 && dot < 200 && shown == 255, "{letter} {dot} {shown}");
    }

    #[test]
    fn shades_of_one_color_stay_close() {
        let cube = drawn(|x, y| match (x, y) {
            (16..48, 16..32) => [255, 255, 255, 255],
            (16..48, 32..48) => [218, 218, 218, 255],
            _ => [80, 60, 45, 255],
        });
        let cube = Picture { plate: None, ..cube };
        for dark in [true, false] {
            let glyph = glyph(&cube, dark);
            let [top, front] = [24, 40].map(|y| {
                let [gray, .., shown] = glyph.get_pixel(32, y).0;
                i32::from(gray) + i32::from(shown)
            });
            assert!((10..230).contains(&top.abs_diff(front)), "{top} {front}");
        }
    }

    #[test]
    fn a_gradient_stays_one() {
        let ramp = drawn(|x, y| if y < 40 { [60 + 3 * x as u8, 60 + 3 * x as u8, 60 + 3 * x as u8, 255] } else { [0; 4] });
        let glyph = glyph(&ramp, true);
        let row: Vec<u8> = (0..64).map(|x| glyph.get_pixel(x, 5)[0]).collect();
        assert!(row.is_sorted() && row[0] < 10 && row[63] > 245);
        assert!(row.windows(2).all(|pair| pair[1] - pair[0] < 24));
    }

    #[test]
    fn see_through_parts_of_a_glyph_become_its_quiet_tone() {
        let read = |picture: &Picture| {
            let url = picture.layered().unwrap();
            let bytes = STANDARD.decode(url.strip_prefix("data:image/png;base64,").unwrap()).unwrap();
            image::load_from_memory(&bytes).unwrap().to_rgba8()
        };
        let two = read(&drawn(|x, _| [0, 0, 0, if x < 32 { 255 } else { 102 }]));
        assert_eq!((two.get_pixel(5, 5).0, two.get_pixel(50, 5).0), ([255; 4], [0, 0, 0, 255]));
        let one = read(&drawn(|x, _| [0, 0, 0, if x < 32 { 255 } else { 0 }]));
        assert!(one.pixels().all(|p| p[0] == 255));
    }

    #[test]
    fn one_color_stays_solid() {
        let flat = drawn(|x, _| if x < 40 { [10, 90, 200, 255] } else { [0; 4] });
        assert!(glyph(&flat, true).pixels().all(|p| p.0 == [255; 4]));
    }

    #[test]
    fn a_background_is_taken_off_and_fills_the_tile() {
        let square = |x: u32, y: u32| (22..42).contains(&x) && (22..42).contains(&y);
        let plated = drawn(|x, y| if square(x, y) { [255, 255, 255, 255] } else { [20, 40, 100 + y as u8, 255] });
        assert_eq!(glyph(&plated, true).dimensions(), (20, 20));
        assert_eq!(plated.standing(false).unwrap().1, 1.0);
        assert!(plated.standing(true).unwrap().1 < 1.0);
        let [top, bottom] = plated.background();
        assert!(top.b < bottom.b && bottom.r < 0.2);
    }

    #[test]
    fn nothing_to_draw_is_no_picture() {
        assert!(Picture::new(RgbaImage::new(8, 8)).is_none());
        assert!(Picture::read(b"<svg/>").is_none());
    }
}
