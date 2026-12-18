mod color;
mod wallpaper;

pub use color::Color;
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
            _ => Self::Lines,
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
            Self::Custom => "custom",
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

#[cfg(feature = "render")]
pub fn render(accent: &Accent, dark: bool, kind: Wallpaper, width: u32) -> Result<Vec<u8>, String> {
    use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};

    if !WIDTHS.contains(&width) || kind == Wallpaper::Custom {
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
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .write_image(&rgb, size.width(), size.height(), ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    Ok(out)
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
                let jpeg = render(&MOSS, dark, kind, 480).unwrap();
                assert_eq!(&jpeg[..3], [0xff, 0xd8, 0xff], "{kind:?}");
            }
        }
        assert!(render(&MOSS, true, Wallpaper::Custom, 480).is_err());
        assert!(render(&MOSS, true, Wallpaper::Lines, 500).is_err());
    }
}
