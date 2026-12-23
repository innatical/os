use std::cell::Cell;

use gpui::{App, Window};
use objc2_app_kit::NSView;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const GAP: f64 = 8.0;

thread_local! {
    /// The frame to go back to, and the one it was last arranged into.
    static ARRANGED: Cell<Option<(NSRect, NSRect)>> = const { Cell::new(None) };
}

fn frame(layout: &str, screen: NSRect) -> Option<NSRect> {
    if layout == "max" {
        return Some(screen);
    }
    let w = (screen.size.width - GAP * 3.0) / 2.0;
    let tall = screen.size.height - GAP * 2.0;
    let short = (tall - GAP) / 2.0;
    let left = screen.origin.x + GAP;
    let right = left + w + GAP;
    let low = screen.origin.y + GAP;
    let high = low + short + GAP;
    let (x, y, h) = match layout {
        "left" => (left, low, tall),
        "right" => (right, low, tall),
        "top-left" => (left, high, short),
        "top-right" => (right, high, short),
        "bottom-left" => (left, low, short),
        "bottom-right" => (right, low, short),
        _ => return None,
    };
    Some(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)))
}

pub fn snap(layout: &str, window: &Window, cx: &mut App) {
    let Ok(RawWindowHandle::AppKit(handle)) = HasWindowHandle::window_handle(window).map(|h| h.as_raw()) else { return };
    // SAFETY: gpui hands out its live NSView, and this runs on the main thread.
    let Some(native) = unsafe { handle.ns_view.cast::<NSView>().as_ref() }.window() else { return };
    let now = native.frame();
    let arranged = ARRANGED.get();
    let back = arranged.filter(|(_, to)| *to == now).map_or(now, |(back, _)| back);
    let to = if layout == "restore" {
        arranged.map(|(back, _)| back)
    } else {
        native.screen().and_then(|screen| frame(layout, screen.visibleFrame()))
    };
    let Some(to) = to else { return };
    // Resizing calls back into gpui, so it can't happen while the app is borrowed.
    cx.spawn(async move |_| {
        native.setFrame_display_animate(to, true, true);
        ARRANGED.set((back != to).then(|| (back, native.frame())));
    })
    .detach();
}
