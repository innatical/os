use gpui::{Hsla, Rgba};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as f32 / 255.0,
            g: ((hex >> 8) & 0xff) as f32 / 255.0,
            b: (hex & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }

    pub const WHITE: Self = Self::hex(0xffffff);
    pub const BLACK: Self = Self::hex(0x000000);

    pub fn alpha(self, a: f32) -> Self {
        Self {
            a: self.a * a,
            ..self
        }
    }

    pub fn css(self) -> String {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        if self.a >= 1.0 {
            format!(
                "#{:02x}{:02x}{:02x}",
                byte(self.r),
                byte(self.g),
                byte(self.b)
            )
        } else {
            format!(
                "rgba({},{},{},{:.3})",
                byte(self.r),
                byte(self.g),
                byte(self.b),
                self.a
            )
        }
    }

    pub fn mix_oklch(self, percent: f32, other: Self) -> Self {
        let p = percent / 100.0;
        let (l1, c1, h1) = self.oklch();
        let (l2, c2, h2) = other.oklch();
        let h1 = if c1 < 1e-4 { h2 } else { h1 };
        let h2 = if c2 < 1e-4 { h1 } else { h2 };
        let mut dh = h2 - h1;
        if dh > 180.0 {
            dh -= 360.0;
        } else if dh < -180.0 {
            dh += 360.0;
        }
        let l = l1 * p + l2 * (1.0 - p);
        let c = c1 * p + c2 * (1.0 - p);
        let h = (h1 + dh * (1.0 - p)).to_radians();
        Self::from_oklab(
            l,
            c * h.cos(),
            c * h.sin(),
            self.a * p + other.a * (1.0 - p),
        )
    }

    pub fn mix_oklab(self, percent: f32, other: Self) -> Self {
        let p = percent / 100.0;
        let (l1, a1, b1) = self.oklab();
        let (l2, a2, b2) = other.oklab();
        Self::from_oklab(
            l1 * p + l2 * (1.0 - p),
            a1 * p + a2 * (1.0 - p),
            b1 * p + b2 * (1.0 - p),
            self.a * p + other.a * (1.0 - p),
        )
    }

    fn oklch(self) -> (f32, f32, f32) {
        let (l, a, b) = self.oklab();
        (
            l,
            (a * a + b * b).sqrt(),
            b.atan2(a).to_degrees().rem_euclid(360.0),
        )
    }

    fn oklab(self) -> (f32, f32, f32) {
        let lin = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = (lin(self.r), lin(self.g), lin(self.b));
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        (
            0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
            1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
            0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
        )
    }

    fn from_oklab(l: f32, a: f32, b: f32, alpha: f32) -> Self {
        let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
        let m_ = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
        let s_ = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
        let gamma = |c: f32| {
            let c = if c <= 0.0031308 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            c.clamp(0.0, 1.0)
        };
        Self {
            r: gamma(4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_),
            g: gamma(-1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_),
            b: gamma(-0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_),
            a: alpha,
        }
    }
}

impl From<Color> for Hsla {
    fn from(c: Color) -> Self {
        Rgba {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
        }
        .into()
    }
}

impl From<Color> for gpui::Fill {
    fn from(c: Color) -> Self {
        Hsla::from(c).into()
    }
}

impl From<Color> for gpui::Background {
    fn from(c: Color) -> Self {
        Hsla::from(c).into()
    }
}
