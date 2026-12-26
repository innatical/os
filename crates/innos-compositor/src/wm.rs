pub use innos_desktop_protocol::{Layout, Width};
use smithay::utils::{Logical, Rectangle, Size};

pub type Rect = Rectangle<i32, Logical>;

pub const TOP: i32 = 36;
const GAP: i32 = 8;
const DOCK: i32 = 82;
pub const MIN: (i32, i32) = (380, 300);
const COMPACT: i32 = 640;
const CORNER: f64 = 120.0;
const EDGE: f64 = 12.0;

pub fn compact(view: Size<i32, Logical>) -> bool {
    view.w < COMPACT
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rectangle::new((x, y).into(), (w.max(1), h.max(1)).into())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Bars {
    pub top: i32,
    pub dock: i32,
}

impl Bars {
    pub const MAIN: Bars = Bars { top: TOP, dock: DOCK };
    pub const NONE: Bars = Bars { top: 0, dock: GAP };
}

/// The widest a window can be on this screen.
pub fn most(width: Width, view: Size<i32, Logical>) -> i32 {
    width.most(view.w as f32, GAP as f32) as i32
}

pub fn frame_for(layout: Layout, free: Option<Rect>, width: Width, view: Size<i32, Logical>, bars: Bars) -> Rect {
    let (vw, vh) = (view.w, view.h);
    if compact(view) {
        return rect(0, bars.top, vw, vh - bars.top);
    }
    let top = bars.top.max(GAP);
    if layout == Layout::Max {
        let w = (vw - GAP * 2).min(most(width, view));
        return rect((vw - w) / 2, top, w, vh - top - GAP);
    }
    let half = (vw - GAP * 3) / 2;
    let tall = vh - top - bars.dock;
    let short = (tall - GAP) / 2;
    let right = GAP * 2 + half;
    let lower = top + GAP + short;
    match (layout, free) {
        (Layout::Left, _) => rect(GAP, top, half, tall),
        (Layout::Right, _) => rect(right, top, half, tall),
        (Layout::TopLeft, _) => rect(GAP, top, half, short),
        (Layout::TopRight, _) => rect(right, top, half, short),
        (Layout::BottomLeft, _) => rect(GAP, lower, half, short),
        (Layout::BottomRight, _) => rect(right, lower, half, short),
        (Layout::Free, Some(free)) => {
            let size = (free.size.w.min(most(width, view)), free.size.h).into();
            clamp(Rectangle::new(free.loc, size), view, bars)
        }
        _ => {
            let w = (vw - 64).min(width.usual as i32);
            let margin = (vh as f64 * 0.07).round() as i32;
            let y = margin.max(top);
            rect((vw - w) / 2, y, w, vh - y - margin.max(bars.dock))
        }
    }
}

pub fn clamp(r: Rect, view: Size<i32, Logical>, bars: Bars) -> Rect {
    reach(Rectangle::new(r.loc, (r.size.w.max(MIN.0), r.size.h.max(MIN.1)).into()), view, bars)
}

/// Keeps a window within reach: below the top bar, with enough of it on screen to drag.
pub fn reach(r: Rect, view: Size<i32, Logical>, bars: Bars) -> Rect {
    let w = r.size.w.min(view.w);
    let h = r.size.h.min(view.h - bars.top);
    let x = r.loc.x.max(96 - w).min(view.w - 96);
    let y = r.loc.y.min(view.h - 64).max(bars.top);
    rect(x, y, w, h)
}

/// Where a window the app sizes itself goes: where it was moved to, or centered on `around`
/// (its parent, for a dialog) or the screen.
pub fn natural(size: Size<i32, Logical>, at: Option<Rect>, around: Option<Rect>, view: Size<i32, Logical>, bars: Bars) -> Rect {
    let top = bars.top.max(GAP);
    if let Some(at) = at {
        return reach(Rectangle::new(at.loc, size), view, bars);
    }
    let (cx, cy) = match around {
        Some(r) => (r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2),
        None => (view.w / 2, top + (view.h - top - bars.dock) / 2),
    };
    let y = (cy - size.h / 2).max(top).min((view.h - bars.dock - size.h).max(top));
    reach(rect(cx - size.w / 2, y, size.w, size.h), view, bars)
}

pub fn zone_at(x: f64, y: f64, view: Size<i32, Logical>) -> Option<Layout> {
    let (vw, vh) = (view.w as f64, view.h as f64);
    let side = if x <= EDGE { Some(false) } else if x >= vw - EDGE { Some(true) } else { None };
    if let Some(right) = side {
        return Some(match (right, y <= CORNER, y >= vh - CORNER) {
            (false, true, _) => Layout::TopLeft,
            (true, true, _) => Layout::TopRight,
            (false, _, true) => Layout::BottomLeft,
            (true, _, true) => Layout::BottomRight,
            (false, ..) => Layout::Left,
            (true, ..) => Layout::Right,
        });
    }
    if y > 6.0 {
        return None;
    }
    Some(if x <= CORNER {
        Layout::TopLeft
    } else if x >= vw - CORNER {
        Layout::TopRight
    } else {
        Layout::Max
    })
}

pub fn free_snap(others: impl Iterator<Item = Layout>) -> Layout {
    let snapped: Vec<Layout> = others.filter(|l| *l == Layout::Max || !l.quarters().is_empty()).collect();
    if snapped.is_empty() || snapped.contains(&Layout::Max) {
        return Layout::Default;
    }
    let taken: Vec<Layout> = snapped.iter().flat_map(|l| l.quarters().iter().copied()).collect();
    use Layout::*;
    [Left, Right, TopLeft, TopRight, BottomLeft, BottomRight]
        .into_iter()
        .find(|l| l.quarters().iter().all(|q| !taken.contains(q)))
        .unwrap_or(Default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capped_window_never_passes_its_width_or_half_the_screen() {
        let settings = Width::of("settings");
        let wide = Some(rect(100, 100, 1800, 600));
        for (vw, most) in [(1440, 860), (1920, 948)] {
            let view = Size::from((vw, 1000));
            let frame = |layout| frame_for(layout, wide, settings, view, Bars::MAIN);
            assert_eq!(frame(Layout::Default).size.w, 860);
            assert_eq!((frame(Layout::Max).loc.x, frame(Layout::Max).size.w), ((vw - most) / 2, most));
            assert_eq!(frame(Layout::Free).size.w, most);
            assert_eq!(frame(Layout::Left).size.w, (vw - GAP * 3) / 2);
            assert_eq!(frame_for(Layout::Max, None, Width::DEFAULT, view, Bars::MAIN).size.w, vw - GAP * 2);
        }
        assert_eq!(frame_for(Layout::Default, None, settings, (800, 600).into(), Bars::MAIN).size.w, 736);
    }

    #[test]
    fn windows_stay_below_the_top_bar() {
        let view = Size::from((1280, 800));
        for y in [-500, 0, 20] {
            let r = clamp(rect(100, y, 600, 800), view, Bars::MAIN);
            assert_eq!((r.loc.y, r.size.h), (TOP, 800 - TOP));
            assert_eq!(natural((400, 300).into(), Some(rect(100, y, 400, 300)), None, view, Bars::MAIN).loc.y, TOP);
        }
        assert_eq!(clamp(rect(100, 0, 600, 400), view, Bars::NONE).loc.y, 0);
        assert_eq!(clamp(rect(100, 790, 600, 400), view, Bars::MAIN).loc.y, 736);
    }
}
