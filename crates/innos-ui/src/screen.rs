use gpui::{Bounds, Pixels, Window, point, px, size};

use crate::wm::COMPACT;

/// A window's size, and how much of each edge is behind a notch, the browser's controls or the keyboard.
/// Backgrounds fill the whole window; everything else stays inside.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Screen {
    pub width: f32,
    pub height: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
    pub keyboard: f32,
}

impl Screen {
    pub fn of(window: &Window) -> Self {
        let full = window.viewport_size();
        let (width, height) = (f32::from(full.width), f32::from(full.height));
        let safe = window.insets().safe_area;
        let seen = window.visual_viewport_bounds();
        // Zooming in makes the visible part narrower too, but the keyboard only makes it shorter.
        let zoomed = seen.size.width < full.width - safe.left - safe.right - px(1.);
        let covered = if zoomed { 0. } else { height - f32::from(seen.bottom()) };
        Self {
            width,
            height,
            top: f32::from(safe.top),
            right: f32::from(safe.right),
            bottom: f32::from(safe.bottom),
            left: f32::from(safe.left),
            keyboard: if covered > f32::from(safe.bottom) + 80. { covered } else { 0. },
        }
    }

    pub fn across(&self) -> f32 {
        (self.width - self.left - self.right).max(0.)
    }

    pub fn compact(&self) -> bool {
        self.across() < COMPACT
    }

    /// The space clear of everything but the keyboard.
    pub fn safe(&self) -> Bounds<Pixels> {
        self.above(self.bottom)
    }

    /// The space that's clear right now, above the keyboard when it's open.
    pub fn open(&self) -> Bounds<Pixels> {
        self.above(self.bottom.max(self.keyboard))
    }

    fn above(&self, bottom: f32) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.left), px(self.top)),
            size(px(self.across()), px((self.height - self.top - bottom).max(0.))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keyboard_covers_the_bottom_safe_area() {
        let screen = Screen { width: 400., height: 800., top: 50., bottom: 30., keyboard: 300., ..Default::default() };
        assert_eq!(f32::from(screen.safe().size.height), 720.);
        assert_eq!(f32::from(screen.open().size.height), 450.);
    }

    #[test]
    fn side_insets_count_toward_being_compact() {
        let screen = Screen { width: 700., height: 500., right: 80., ..Default::default() };
        assert!(screen.compact());
        assert!(!Screen { right: 0., ..screen }.compact());
    }
}
