mod color;
mod photos;
mod wallpaper;

pub use color::Color;
pub use photos::{PHOTOS, Photo};
pub use wallpaper::{H, W, svg};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Accent {
    pub color: Color,
    pub soft: Color,
    pub dark: Color,
    pub light: Color,
}

impl Accent {
    pub fn param(&self) -> String {
        [self.color, self.soft, self.dark, self.light]
            .map(|c| c.css().trim_start_matches('#').to_owned())
            .join(",")
    }

    pub fn from_param(text: &str) -> Option<Self> {
        let mut colors = text.split(',').map(|hex| Color::parse(&format!("#{hex}")));
        let accent = Self {
            color: colors.next()??,
            soft: colors.next()??,
            dark: colors.next()??,
            light: colors.next()??,
        };
        colors.next().is_none().then_some(accent)
    }
}

pub fn sky(accent: &Accent, dark: bool) -> (Color, Color) {
    if dark {
        (accent.dark, accent.color.mix_oklch(14.0, accent.dark))
    } else {
        (accent.soft, accent.soft.mix_oklab(55.0, accent.light))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Wallpaper {
    #[default]
    Lines,
    Edge,
    Glow,
    Aurora,
    Contours,
    Waves,
    Halftone,
    Grain,
    Plain,
    Photo(&'static Photo),
    Custom,
}

impl Wallpaper {
    pub fn named(name: &str) -> Self {
        match name {
            "edge" => Self::Edge,
            "glow" => Self::Glow,
            "aurora" => Self::Aurora,
            "contours" => Self::Contours,
            "waves" => Self::Waves,
            "halftone" => Self::Halftone,
            "grain" => Self::Grain,
            "plain" => Self::Plain,
            "custom" => Self::Custom,
            _ => Photo::named(name).map_or(Self::Lines, Self::Photo),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::Edge => "edge",
            Self::Glow => "glow",
            Self::Aurora => "aurora",
            Self::Contours => "contours",
            Self::Waves => "waves",
            Self::Halftone => "halftone",
            Self::Grain => "grain",
            Self::Plain => "plain",
            Self::Photo(photo) => photo.id,
            Self::Custom => "custom",
        }
    }

    pub fn photo(self) -> Option<&'static Photo> {
        match self {
            Self::Photo(photo) => Some(photo),
            _ => None,
        }
    }
}

pub const WIDTHS: [u32; 6] = [480, 960, 1440, 1920, 2560, 3840];

pub fn snap(width: f32) -> u32 {
    WIDTHS
        .into_iter()
        .find(|&w| w as f32 >= width)
        .unwrap_or(WIDTHS[WIDTHS.len() - 1])
}

const STEP: u32 = 240;
const LARGEST: u32 = 3840;

/// The size in pixels to ask for a wallpaper in, to fill a screen. Few sizes means few to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shape {
    pub across: u32,
    pub down: u32,
}

impl Shape {
    pub fn covering(across: f32, down: f32) -> Self {
        let up = |side: f32| ((side.max(1.) as u32).div_ceil(STEP) * STEP).min(LARGEST);
        Self { across: up(across), down: up(down) }
    }

    pub fn known(self) -> bool {
        [self.across, self.down]
            .iter()
            .all(|side| (STEP..=LARGEST).contains(side) && side % STEP == 0)
    }
}

#[cfg(feature = "render")]
fn jpeg(image: &image::RgbImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(image)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Keeps the middle that a screen this shape shows, and never enlarges it.
#[cfg(feature = "render")]
fn fill(image: image::RgbImage, shape: Shape) -> image::RgbImage {
    use image::imageops;

    let (width, height) = image.dimensions();
    let (across, down) = (f64::from(shape.across), f64::from(shape.down));
    let scale = (across / f64::from(width)).max(down / f64::from(height));
    let w = ((across / scale).round() as u32).clamp(1, width);
    let h = ((down / scale).round() as u32).clamp(1, height);
    let cut = imageops::crop_imm(&image, (width - w) / 2, (height - h) / 2, w, h);
    if scale >= 1. {
        return cut.to_image();
    }
    imageops::resize(&*cut, shape.across, shape.down, imageops::FilterType::Triangle)
}

/// Someone's own picture, made to fill a screen. Animated and see-through ones are left to be shown as they are.
#[cfg(feature = "render")]
pub fn picture(bytes: &[u8], shape: Shape) -> Result<Vec<u8>, String> {
    use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, codecs::webp::WebPDecoder};
    use std::io::Cursor;

    const MOST: u64 = 200 * 1024 * 1024;

    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let still = match reader.format() {
        Some(ImageFormat::Jpeg | ImageFormat::Png) => true,
        Some(ImageFormat::WebP) => WebPDecoder::new(Cursor::new(bytes)).is_ok_and(|d| !d.has_animation()),
        _ => false,
    };
    if !still {
        return Err("not a still picture".into());
    }
    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    if decoder.total_bytes() > MOST {
        return Err("too many pixels".into());
    }
    let turned = decoder.orientation().map_err(|e| e.to_string())?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    if image.color().has_alpha() && image.to_rgba8().pixels().any(|p| p[3] < 255) {
        return Err("see-through".into());
    }
    image.apply_orientation(turned);
    jpeg(&fill(image.into_rgb8(), shape), 85)
}

/// One of the photos that come with the desktop, this wide or made to fill a screen.
#[cfg(feature = "render")]
pub fn photo(bytes: Vec<u8>, width: u32, shape: Option<Shape>) -> Result<Vec<u8>, String> {
    use image::{ImageFormat, ImageReader};

    let (w, h) = ImageReader::with_format(std::io::Cursor::new(&bytes), ImageFormat::Jpeg)
        .into_dimensions()
        .map_err(|e| e.to_string())?;
    let shape = match shape {
        Some(shape) => shape,
        None if width >= w => return Ok(bytes),
        None => Shape { across: width, down: (h * width).div_ceil(w) },
    };
    let image = image::load_from_memory_with_format(&bytes, ImageFormat::Jpeg).map_err(|e| e.to_string())?;
    jpeg(&fill(image.into_rgb8(), shape), 90)
}

#[cfg(feature = "render")]
pub fn render(
    accent: &Accent,
    dark: bool,
    kind: Wallpaper,
    width: u32,
    shape: Option<Shape>,
) -> Result<Vec<u8>, String> {
    if !WIDTHS.contains(&width) || matches!(kind, Wallpaper::Photo(_) | Wallpaper::Custom) {
        return Err("no such wallpaper".into());
    }
    let text = svg(accent, dark, kind, width as f32);
    let tree = resvg::usvg::Tree::from_str(&text, &resvg::usvg::Options::default())
        .map_err(|e| e.to_string())?;
    let size = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height())
        .ok_or("the wallpaper has no size")?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixmap.as_mut(),
    );
    let rgb: Vec<u8> = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let p = p.demultiply();
            [p.red(), p.green(), p.blue()]
        })
        .collect();
    let image = image::RgbImage::from_raw(size.width(), size.height(), rgb).ok_or("the wallpaper has no size")?;
    let image = match shape {
        Some(shape) => fill(image, shape),
        None => image,
    };
    jpeg(&image, 90)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOSS: Accent = Accent {
        color: Color::hex(0x1f9a5c),
        soft: Color::hex(0x7fd9a4),
        dark: Color::hex(0x03110a),
        light: Color::hex(0xf2fbf5),
    };

    #[test]
    fn accents_round_trip_through_a_query() {
        assert_eq!(MOSS.param(), "1f9a5c,7fd9a4,03110a,f2fbf5");
        assert_eq!(Accent::from_param(&MOSS.param()), Some(MOSS));
        assert_eq!(Accent::from_param("1f9a5c,7fd9a4,03110a"), None);
        assert_eq!(
            Accent::from_param("1f9a5c,7fd9a4,03110a,f2fbf5,000000"),
            None
        );
        assert_eq!(Accent::from_param("1f9a5c,7fd9a4,03110a,nothex"), None);
    }

    #[test]
    fn photos_go_by_their_names() {
        for photo in PHOTOS {
            let kind = Wallpaper::named(photo.id);
            assert_eq!(kind, Wallpaper::Photo(photo));
            assert_eq!(kind.name(), photo.id);
        }
        assert_eq!(Wallpaper::named("nope"), Wallpaper::Lines);
    }

    #[test]
    fn widths_snap_up() {
        assert_eq!(snap(100.0), 480);
        assert_eq!(snap(1441.0), 1920);
        assert_eq!(snap(9000.0), 3840);
    }

    #[test]
    #[cfg(feature = "render")]
    fn renders_every_wallpaper() {
        for kind in [
            Wallpaper::Lines,
            Wallpaper::Edge,
            Wallpaper::Glow,
            Wallpaper::Aurora,
            Wallpaper::Contours,
            Wallpaper::Waves,
            Wallpaper::Halftone,
            Wallpaper::Grain,
            Wallpaper::Plain,
        ] {
            for dark in [false, true] {
                let jpeg = render(&MOSS, dark, kind, 480, None).unwrap();
                assert_eq!(&jpeg[..3], [0xff, 0xd8, 0xff], "{kind:?}");
            }
        }
        assert!(render(&MOSS, true, Wallpaper::Custom, 480, None).is_err());
        assert!(render(&MOSS, true, Wallpaper::Lines, 500, None).is_err());
    }

    #[test]
    fn shapes_come_in_few_sizes() {
        assert_eq!(Shape::covering(1005., 2185.), Shape { across: 1200, down: 2400 });
        assert_eq!(Shape::covering(9000., 0.), Shape { across: 3840, down: 240 });
        assert!(Shape::covering(1005., 2185.).known());
        assert!(!Shape { across: 1201, down: 2400 }.known());
        assert!(!Shape { across: 0, down: 2400 }.known());
    }

    #[cfg(feature = "render")]
    fn size(jpeg: &[u8]) -> (u32, u32) {
        image::load_from_memory(jpeg).unwrap().to_rgb8().dimensions()
    }

    #[test]
    #[cfg(feature = "render")]
    fn wallpapers_are_cut_to_the_screen() {
        let tall = Shape { across: 480, down: 960 };
        let cut = render(&MOSS, true, Wallpaper::Lines, 960, Some(tall)).unwrap();
        assert_eq!(size(&cut), (300, 600));
    }

    #[test]
    #[cfg(feature = "render")]
    fn pictures_shrink_to_the_screen_but_never_grow() {
        let image = image::RgbImage::from_fn(1600, 1000, |x, _| match x {
            600..1000 => image::Rgb([240, 20, 20]),
            _ => image::Rgb([20, 20, 240]),
        });
        let bytes = jpeg(&image, 90).unwrap();
        let tall = picture(&bytes, Shape { across: 240, down: 720 }).unwrap();
        assert_eq!(size(&tall), (240, 720));
        let shown = image::load_from_memory(&tall).unwrap().to_rgb8();
        assert!([5, 120, 235].iter().all(|x| shown.get_pixel(*x, 360)[0] > 200));
        assert_eq!(size(&picture(&bytes, Shape { across: 3840, down: 2400 }).unwrap()), (1600, 1000));
        assert!(picture(b"GIF89a", tall_shape()).is_err());
    }

    #[test]
    #[cfg(feature = "render")]
    fn see_through_pictures_stay_as_they_are() {
        let png = |alpha| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(8, 8, image::Rgba([9, 9, 9, alpha]))
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        assert!(picture(&png(255), tall_shape()).is_ok());
        assert!(picture(&png(90), tall_shape()).is_err());
    }

    #[cfg(feature = "render")]
    fn tall_shape() -> Shape {
        Shape { across: 480, down: 960 }
    }
}
