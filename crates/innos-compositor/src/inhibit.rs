use std::collections::HashSet;

use smithay::{
    reexports::{calloop::LoopHandle, wayland_server::{DisplayHandle, Resource, protocol::wl_surface::WlSurface}},
    wayland::{
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
            KeyboardShortcutsInhibitorSeat,
        },
    },
};

use crate::state::State;

pub struct Inhibit {
    shortcuts: KeyboardShortcutsInhibitState,
    _idle: IdleInhibitManagerState,
    notifier: IdleNotifierState<State>,
    /// Surfaces keeping the screen awake, like a game or a video.
    awake: HashSet<WlSurface>,
}

impl Inhibit {
    pub fn new(display: &DisplayHandle, handle: LoopHandle<'static, State>) -> Self {
        Self {
            shortcuts: KeyboardShortcutsInhibitState::new::<State>(display),
            _idle: IdleInhibitManagerState::new::<State>(display),
            notifier: IdleNotifierState::new(display, handle),
            awake: HashSet::new(),
        }
    }
}

impl State {
    /// Whether the focused app takes every key, so the desktop's shortcuts go to it instead.
    pub fn shortcuts_inhibited(&self) -> bool {
        let Some(focus) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else { return false };
        self.seat.keyboard_shortcuts_inhibitor_for_surface(&focus).is_some_and(|i| i.is_active())
    }

    /// Hands the desktop's shortcuts back from the focused app, or gives them to it again.
    pub fn toggle_shortcuts_inhibit(&mut self) {
        let Some(focus) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else { return };
        let Some(inhibitor) = self.seat.keyboard_shortcuts_inhibitor_for_surface(&focus) else { return };
        if inhibitor.is_active() {
            inhibitor.inactivate();
        } else {
            inhibitor.activate();
        }
    }

    pub fn active(&mut self) {
        let seat = self.seat.clone();
        self.inhibit.notifier.notify_activity(&seat);
    }

    fn update_awake(&mut self) {
        self.inhibit.awake.retain(|s| s.is_alive());
        let awake = !self.inhibit.awake.is_empty();
        self.inhibit.notifier.set_is_inhibited(awake);
    }
}

impl KeyboardShortcutsInhibitHandler for State {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.inhibit.shortcuts
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        self.inhibit.awake.insert(surface);
        self.update_awake();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.inhibit.awake.remove(&surface);
        self.update_awake();
    }
}

impl IdleNotifierHandler for State {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.inhibit.notifier
    }
}
