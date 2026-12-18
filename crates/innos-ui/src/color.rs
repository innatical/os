use gpui::{Hsla, Rgba};
use innos_look::Color as Look;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn hex(hex: u32) -> Self {
        Self::from_look(Look::hex(hex))
    }

    pub fn parse(text: &str) -> Option<Self> {
        Look::parse(text).map(Self::from)
    }

    pub fn rgb8(r: u8, g: u8, b: u8) -> Self {
        Look::rgb8(r, g, b).into()
    }

    pub fn from_oklch(l: f32, c: f32, h: f32) -> Self {
        Look::from_oklch(l, c, h).into()
    }

    pub const WHITE: Self = Self::hex(0xffffff);
    pub const BLACK: Self = Self::hex(0x000000);

    pub fn alpha(self, a: f32) -> Self {
        Look::from(self).alpha(a).into()
    }

    pub fn css(self) -> String {
        Look::from(self).css()
    }

    pub fn mix_oklch(self, percent: f32, other: Self) -> Self {
        Look::from(self).mix_oklch(percent, other.into()).into()
    }

    pub fn mix_oklab(self, percent: f32, other: Self) -> Self {
        Look::from(self).mix_oklab(percent, other.into()).into()
    }

    pub fn oklch(self) -> (f32, f32, f32) {
        Look::from(self).oklch()
    }

    pub fn oklab(self) -> (f32, f32, f32) {
        Look::from(self).oklab()
    }

    pub fn from_oklab(l: f32, a: f32, b: f32, alpha: f32) -> Self {
        Look::from_oklab(l, a, b, alpha).into()
    }

    const fn from_look(c: Look) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
        }
    }
}

impl From<Look> for Color {
    fn from(c: Look) -> Self {
        Self::from_look(c)
    }
}

impl From<Color> for Look {
    fn from(c: Color) -> Self {
        Look {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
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
