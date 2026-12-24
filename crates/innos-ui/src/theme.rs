use std::ops::{Deref, DerefMut};

use gpui::App;
pub use innos_look::Wallpaper;
pub use innui::Accent;

use crate::color::Color;

/// innui's theme plus the desktop's own look: the wallpaper and the icon pack.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub kit: innui::Theme,
    pub wallpaper: Wallpaper,
    pub icons: IconPack,
    pub card_hover: Color,
    /// A wash over things with no fill of their own.
    pub hover: Color,
}

impl Theme {
    pub fn new(accent: Accent, dark: bool) -> Self {
        let mut kit = innui::Theme::new(accent, dark);
        kit.field = if dark { accent.soft.alpha(0.1) } else { accent.color.alpha(0.07) };
        if !dark {
            kit.card = accent.color.alpha(0.07);
            kit.outline = accent.color.alpha(0.1);
        }
        Self {
            kit,
            wallpaper: Wallpaper::Lines,
            icons: IconPack::Paper,
            card_hover: if dark { accent.color.mix_oklch(28.0, accent.dark) } else { accent.color.alpha(0.13) },
            hover: if dark { accent.soft.alpha(0.1) } else { accent.color.alpha(0.08) },
        }
    }

    pub fn sky(&self) -> (Color, Color) {
        let (top, bottom) = innos_look::sky(&look(&self.accent), self.dark);
        (from_look(top), from_look(bottom))
    }

    /// The theme for something filled with `color` instead of the panel.
    pub fn over(&self, color: [f32; 3]) -> Self {
        let [r, g, b] = color;
        let panel = Color { r, g, b, a: 1.0 };
        let mut theme = Self::new(self.accent, !innos_desktop_protocol::dark_ink(color))
            .with_icons(self.icons)
            .with_wallpaper(self.wallpaper);
        theme.panel = panel;
        theme
    }

    pub fn with_icons(mut self, icons: IconPack) -> Self {
        self.icons = icons;
        self
    }

    pub fn with_wallpaper(mut self, wallpaper: Wallpaper) -> Self {
        self.wallpaper = wallpaper;
        self
    }
}

impl Deref for Theme {
    type Target = innui::Theme;

    fn deref(&self) -> &innui::Theme {
        &self.kit
    }
}

impl DerefMut for Theme {
    fn deref_mut(&mut self) -> &mut innui::Theme {
        &mut self.kit
    }
}

impl gpui::Global for Theme {}

/// Sets the theme, and innui's part of it for the kit's own widgets.
pub fn set(theme: Theme, cx: &mut App) {
    cx.set_global(theme.kit);
    cx.set_global(theme);
}

pub fn look(accent: &Accent) -> innos_look::Accent {
    innos_look::Accent {
        color: to_look(accent.color),
        soft: to_look(accent.soft),
        dark: to_look(accent.dark),
        light: to_look(accent.light),
    }
}

fn to_look(c: Color) -> innos_look::Color {
    innos_look::Color { r: c.r, g: c.g, b: c.b, a: c.a }
}

fn from_look(c: innos_look::Color) -> Color {
    Color { r: c.r, g: c.g, b: c.b, a: c.a }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum IconPack {
    #[default]
    Paper,
    Duo,
}

impl IconPack {
    pub fn named(name: &str) -> Self {
        if name == "duo" { Self::Duo } else { Self::Paper }
    }
}
