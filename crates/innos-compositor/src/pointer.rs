use smithay::{
    backend::input::InputTime,
    input::pointer::{PointerHandle, RelativeMotionEvent},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
    wayland::{
        compositor::{RegionAttributes, get_parent},
        pointer_constraints::{PointerConstraint, PointerConstraintsHandler, with_pointer_constraint},
    },
};

use crate::state::State;

enum Held {
    Locked,
    Confined(Option<RegionAttributes>),
}

pub(crate) fn root(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

impl State {
    /// The surface under the pointer, and where it is.
    fn pointer_focus(&self) -> Option<(WlSurface, Point<f64, Logical>)> {
        self.under(self.seat.get_pointer()?.current_location())?.1
    }

    fn has_keys(&self, surface: &WlSurface) -> bool {
        self.seat.get_keyboard().and_then(|k| k.current_focus()).is_some_and(|focus| focus == root(surface))
    }

    /// Moves the pointer by what the mouse reported, sending apps its raw motion too. A locked
    /// pointer stays put, and a confined one stays in its region, like for a game's mouse look.
    pub(crate) fn pointer_moved(&mut self, delta: Point<f64, Logical>, delta_unaccel: Point<f64, Logical>, time: InputTime) {
        let pointer = self.seat.get_pointer().unwrap();
        let from = pointer.current_location();
        let focus = self.pointer_focus();
        let held = focus.as_ref().and_then(|(surface, _)| {
            with_pointer_constraint(surface, &pointer, |c| {
                c.filter(|c| c.is_active()).map(|c| match &*c {
                    PointerConstraint::Locked(_) => Held::Locked,
                    PointerConstraint::Confined(_) => Held::Confined(c.region().cloned()),
                })
            })
        });
        pointer.relative_motion(self, focus.clone(), &RelativeMotionEvent { delta, delta_unaccel, time });
        let to = self.keep_on_screen(from + delta);
        let stays = match (&held, &focus) {
            (Some(Held::Locked), _) => true,
            (Some(Held::Confined(region)), Some((surface, origin))) => {
                let same = self.under(to).and_then(|(_, s)| s).is_some_and(|(s, _)| &s == surface);
                !same || region.as_ref().is_some_and(|r| !r.contains((to - *origin).to_i32_round()))
            }
            _ => false,
        };
        if stays {
            pointer.frame(self);
            return;
        }
        self.pointer_to(to, time);
    }

    /// Windows come and go under a pointer that stays still. Without this, a click would reach the one that was there before.
    pub(crate) fn follow_windows(&mut self) {
        let Some(pointer) = self.seat.get_pointer().filter(|p| !p.is_grabbed()) else { return };
        if self.pointer_focus().map(|(surface, _)| surface) != pointer.current_focus() {
            self.pointer_to(pointer.current_location(), InputTime::now());
        }
    }

    /// Turns on the lock or confinement an app asked for, once the pointer is over its surface and
    /// its window has the keyboard.
    pub(crate) fn constrain(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else { return };
        if pointer.is_grabbed() {
            return;
        }
        let Some((surface, origin)) = self.pointer_focus() else { return };
        if !self.has_keys(&surface) {
            return;
        }
        let local = (pointer.current_location() - origin).to_i32_round();
        with_pointer_constraint(&surface, &pointer, |c| {
            if let Some(c) = c.filter(|c| !c.is_active() && c.region().is_none_or(|r| r.contains(local))) {
                c.activate();
            }
        });
    }

    /// Lets go of the pointer when the app holding it loses the keyboard.
    pub(crate) fn release_pointer(&mut self) {
        let (Some(pointer), Some((surface, _))) = (self.seat.get_pointer(), self.pointer_focus()) else { return };
        if self.has_keys(&surface) {
            return;
        }
        with_pointer_constraint(&surface, &pointer, |c| {
            if let Some(c) = c.filter(|c| c.is_active()) {
                c.deactivate();
            }
        });
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {
        self.constrain();
    }

    fn cursor_position_hint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>, location: Point<f64, Logical>) {
        let active = with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active()));
        if let (true, Some((focus, origin))) = (active, self.pointer_focus()) {
            if &focus == surface {
                pointer.set_location(origin + location);
            }
        }
    }
}
