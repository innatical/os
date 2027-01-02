use gpui::{Bounds, Pixels, ScrollHandle, Window, point, px, size};

use crate::wm::COMPACT;

/// How far down an area is scrolled. GPUI only limits the offset after a view has rendered, so until
/// then it can be past either end.
pub fn scrolled(scroll: &ScrollHandle) -> f32 {
    (-f32::from(scroll.offset().y)).min(scroll.max_offset().y.into()).max(0.)
}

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
    use std::{cell::Cell, rc::Rc};

    use gpui::{
        Context, InteractiveElement, IntoElement, ParentElement, Render, ScrollDelta, ScrollEvent,
        StatefulInteractiveElement, Styled, TestAppContext, div,
    };

    use super::*;

    struct Page {
        scroll: ScrollHandle,
        tall: f32,
        furthest: Rc<Cell<f32>>,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.furthest.set(self.furthest.get().max(scrolled(&self.scroll)));
            div()
                .id("page")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(div().flex_none().h(px(self.tall)))
        }
    }

    #[gpui::test]
    fn a_page_never_renders_scrolled_past_its_end(cx: &mut TestAppContext) {
        for (tall, most) in [(200., 0.), (450., 50.)] {
            let furthest = Rc::new(Cell::new(0.));
            let page = Page { scroll: ScrollHandle::new(), tall, furthest: furthest.clone() };
            let (_, cx) = cx.add_window_view(|_, _| page);
            cx.simulate_resize(size(px(400.), px(400.)));
            cx.run_until_parked();
            cx.simulate_event(ScrollEvent {
                position: point(px(100.), px(100.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
                ..Default::default()
            });
            cx.run_until_parked();
            assert_eq!(furthest.get(), most);
        }
    }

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
