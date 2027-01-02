use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{ResizeEdge, State as ToplevelState},
    utils::{Logical, Point, Rectangle, Size},
    wayland::shell::xdg::ToplevelSurface,
};

use crate::{
    bridge::Event,
    state::State,
    wm::{self, MIN, Rect},
};

const GRIP: f64 = 40.0;
/// How far the pointer goes before a press on a title bar becomes a move, so clicks don't.
const SLOP: f64 = 4.0;

pub enum Grab {
    Move { id: u32, from: Rect, start: Point<f64, Logical>, size: Size<i32, Logical>, grip: (f64, f64), loose: bool, moved: bool },
    Resize { id: u32, edges: ResizeEdge, from: Rect, start: Point<f64, Logical> },
}

impl Grab {
    pub fn id(&self) -> u32 {
        match self {
            Grab::Move { id, .. } | Grab::Resize { id, .. } => *id,
        }
    }
}

impl State {
    fn frameless_target(&self, surface: &ToplevelSurface) -> Option<(u32, Point<f64, Logical>)> {
        let pointer = self.seat.get_pointer()?;
        if !pointer.is_grabbed() {
            return None;
        }
        let native = self.natives.iter().find(|n| n.window.toplevel() == Some(surface))?;
        if native.headed() {
            return None;
        }
        Some((native.id, pointer.current_location()))
    }

    pub fn client_move(&mut self, surface: &ToplevelSurface) {
        if let Some((id, start)) = self.frameless_target(surface) {
            self.start_move(id, start);
        }
    }

    pub fn client_resize(&mut self, surface: &ToplevelSurface, edges: ResizeEdge) {
        if let Some((id, start)) = self.frameless_target(surface) {
            self.start_resize(id, edges, start);
        }
    }

    pub fn start_move(&mut self, id: u32, start: Point<f64, Logical>) {
        if self.locked {
            return;
        }
        let Some(native) = self.native(id) else { return };
        let Some((area, bars, _)) = self.screen(native.screen) else { return };
        let Some(from) = native.rect else { return };
        if wm::compact(area.size) || native.fullscreen {
            return;
        }
        let loose = native.layout.loose();
        let size = match (loose, native.natural || native.fixed()) {
            (true, _) => from.size,
            (false, true) => native.natural_size().unwrap_or(from.size),
            (false, false) => wm::frame_for(native.float, native.free, native.width(), area.size, bars).size,
        };
        let grip = ((start.x - from.loc.x as f64) / from.size.w as f64, (start.y - from.loc.y as f64).min(GRIP));
        self.grab = Some(Grab::Move { id, from, start, size, grip, loose, moved: false });
    }

    pub fn start_resize(&mut self, id: u32, edges: ResizeEdge, start: Point<f64, Logical>) {
        if self.locked {
            return;
        }
        let Some(native) = self.native(id) else { return };
        if native.max || native.fullscreen || native.fixed() {
            return;
        }
        let (Some(from), Some(toplevel)) = (native.rect, native.window.toplevel()) else { return };
        toplevel.with_pending_state(|state| state.states.set(ToplevelState::Resizing));
        toplevel.send_pending_configure();
        if let Some(native) = self.natives.iter_mut().find(|n| n.id == id) {
            native.natural = false;
        }
        self.grab = Some(Grab::Resize { id, edges, from, start });
    }

    pub fn grab_motion(&mut self, location: Point<f64, Logical>) {
        let Some((area, bars, output)) = self.screen(self.screen_at(location)) else { return };
        let output = output.clone();
        if let Some(Grab::Move { start, moved: moved @ false, .. }) = &mut self.grab {
            let delta = location - *start;
            if delta.x.hypot(delta.y) < SLOP {
                return;
            }
            *moved = true;
        }
        let Some(grab) = &self.grab else { return };
        let own = self.native(grab.id()).is_some_and(|n| n.natural || n.fixed() || crate::confine::is_question(n));
        let width = self.native(grab.id()).map_or(wm::Width::DEFAULT, |n| n.width());
        let on_screen = |rect: Rect| {
            let local = Rectangle::new(rect.loc - area.loc, rect.size);
            let local = if own { wm::reach(local, area.size, bars) } else { wm::clamp(local, area.size, bars) };
            Rectangle::new(local.loc + area.loc, local.size)
        };
        let (id, rect, resized) = match *grab {
            Grab::Move { id, from, start, size, grip, loose, .. } => {
                let rect = if loose {
                    Rectangle::new(from.loc + (location - start).to_i32_round(), from.size)
                } else {
                    let x = location.x - grip.0 * size.w as f64;
                    Rectangle::new((x.round() as i32, (location.y - grip.1).round() as i32).into(), size)
                };
                (id, on_screen(rect), !loose)
            }
            Grab::Resize { id, edges, from, start } => {
                let screen = self.native(id).and_then(|n| self.screen(n.screen));
                let ceiling = screen.map_or(i32::MIN / 2, |(area, bars, _)| area.loc.y + bars.top);
                let most = screen.map_or(i32::MAX, |(area, ..)| wm::most(width, area.size));
                (id, resized(from, edges, (location - start).to_i32_round(), ceiling, most), true)
            }
        };
        if matches!(grab, Grab::Move { .. }) {
            let local = location - area.loc.to_f64();
            self.preview = wm::zone_at(local.x, local.y, area.size).map(|zone| {
                let frame = wm::frame_for(zone, None, width, area.size, bars);
                Rectangle::new(frame.loc + area.loc, frame.size)
            });
        }
        let Some(native) = self.natives.iter_mut().find(|n| n.id == id) else { return };
        let was = native.content().map(|c| c.size);
        native.rect = Some(rect);
        if native.max || native.square {
            native.max = false;
            native.square = false;
            if native.view {
                self.send_to(id, &Event::State { max: false, square: false, fullscreen: false });
            }
        }
        let Some(native) = self.natives.iter().find(|n| n.id == id) else { return };
        if resized && native.content().map(|c| c.size) != was {
            native.configure(Some(&output));
            self.size_header(id);
        }
    }

    pub fn grab_release(&mut self, location: Point<f64, Logical>) {
        let Some(grab) = self.grab.take() else { return };
        self.preview = None;
        if let Grab::Move { moved: false, .. } = grab {
            return;
        }
        let id = grab.id();
        let Some(native) = self.native(id) else { return };
        let Some(rect) = native.rect else { return };
        if let Grab::Resize { .. } = grab {
            let toplevel = native.window.toplevel().unwrap();
            toplevel.with_pending_state(|state| state.states.unset(ToplevelState::Resizing));
            toplevel.send_pending_configure();
        }
        let screen = match grab {
            Grab::Move { .. } => self.screen_at(location),
            Grab::Resize { .. } => native.screen,
        };
        let Some((area, ..)) = self.screen(screen) else { return };
        let local = location - area.loc.to_f64();
        let zone = match grab {
            Grab::Move { .. } => wm::zone_at(local.x, local.y, area.size),
            Grab::Resize { .. } => None,
        };
        if let Some(native) = self.natives.iter_mut().find(|n| n.id == id) {
            native.screen = screen;
        }
        match zone {
            Some(zone) => self.snap(id, zone),
            None => self.place_free(id, Rectangle::new(rect.loc - area.loc, rect.size)),
        }
    }
}

fn resized(from: Rect, edges: ResizeEdge, delta: Point<i32, Logical>, ceiling: i32, most: i32) -> Rect {
    let (left, right, top, bottom) = match edges {
        ResizeEdge::Left => (true, false, false, false),
        ResizeEdge::Right => (false, true, false, false),
        ResizeEdge::Top => (false, false, true, false),
        ResizeEdge::Bottom => (false, false, false, true),
        ResizeEdge::TopLeft => (true, false, true, false),
        ResizeEdge::TopRight => (false, true, true, false),
        ResizeEdge::BottomLeft => (true, false, false, true),
        ResizeEdge::BottomRight => (false, true, false, true),
        _ => (false, false, false, false),
    };
    let (mut x, mut y, mut w, mut h) = (from.loc.x, from.loc.y, from.size.w, from.size.h);
    if left {
        w = (from.size.w - delta.x).min(most).max(MIN.0);
        x = from.loc.x + from.size.w - w;
    }
    if right {
        w = (from.size.w + delta.x).min(most).max(MIN.0);
    }
    if top {
        h = (from.size.h - delta.y).min(from.loc.y + from.size.h - ceiling).max(MIN.1);
        y = from.loc.y + from.size.h - h;
    }
    if bottom {
        h = (from.size.h + delta.y).max(MIN.1);
    }
    Rectangle::new((x, y).into(), (w, h).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_stops_at_the_top_bar() {
        let from = Rectangle::new((100, 100).into(), (500, 400).into());
        let up = |by: i32| resized(from, ResizeEdge::Top, (0, -by).into(), wm::TOP, i32::MAX);
        assert_eq!(up(20), Rectangle::new((100, 80).into(), (500, 420).into()));
        assert_eq!(up(300), Rectangle::new((100, wm::TOP).into(), (500, 500 - wm::TOP).into()));
    }

    #[test]
    fn resizing_stops_at_the_widest() {
        let from = Rectangle::new((400, 100).into(), (500, 400).into());
        let to = |edges, by: i32| resized(from, edges, (by, 0).into(), wm::TOP, 600);
        assert_eq!(to(ResizeEdge::Right, 300), Rectangle::new((400, 100).into(), (600, 400).into()));
        assert_eq!(to(ResizeEdge::Left, -300), Rectangle::new((300, 100).into(), (600, 400).into()));
    }
}
