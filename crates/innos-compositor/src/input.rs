use smithay::{
    backend::input::{
        AbsolutePositionEvent, InputTime, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
        PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, Switch, SwitchState, SwitchToggleEvent,
    },
    input::{
        keyboard::{FilterResult, KeyboardSource, Keysym, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    utils::SERIAL_COUNTER,
};

use std::time::{Duration, Instant};

use smithay::{backend::session::Session, utils::{Logical, Point}};

use crate::{
    bridge::Event as ShellEvent,
    frame::Part,
    state::{State, Target},
};

#[derive(Clone, Copy)]
enum Shortcut {
    Vt(i32),
    Search,
    Clipboard,
    Lock,
    Fullscreen,
    /// Takes the desktop's shortcuts back from an app that captures every key.
    Release,
    Left,
    Right,
    Up,
    Down,
}

const VT_ACTIVATE: libc::c_ulong = 0x5606;
const VT_FIRST: u32 = 0x1008_fe01;
const VT_LAST: u32 = 0x1008_fe0c;

fn shortcut(modifiers: &ModifiersState, sym: Keysym, latin: Keysym, inhibited: bool) -> Option<Shortcut> {
    if (VT_FIRST..=VT_LAST).contains(&sym.raw()) {
        return Some(Shortcut::Vt((sym.raw() - VT_FIRST + 1) as i32));
    }
    if modifiers.logo {
        let alone = !modifiers.ctrl && !modifiers.alt && !modifiers.shift;
        return match (alone, sym, latin) {
            (true, Keysym::Escape, _) => Some(Shortcut::Release),
            (true, _, Keysym::l | Keysym::L) => Some(Shortcut::Lock),
            _ if inhibited => None,
            (true, Keysym::space, _) => Some(Shortcut::Search),
            (false, _, Keysym::f | Keysym::F) if modifiers.ctrl && !modifiers.alt && !modifiers.shift => Some(Shortcut::Fullscreen),
            _ => None,
        };
    }
    if inhibited || !modifiers.ctrl || !modifiers.alt || modifiers.shift {
        return None;
    }
    Some(match sym {
        _ if matches!(latin, Keysym::v | Keysym::V) => Shortcut::Clipboard,
        Keysym::Left => Shortcut::Left,
        Keysym::Right => Shortcut::Right,
        Keysym::Up => Shortcut::Up,
        Keysym::Down => Shortcut::Down,
        _ => return None,
    })
}

enum Pressed {
    Shortcut(Option<Shortcut>),
    /// Command/Windows with A, C, V or X, which the app gets as Ctrl.
    Copy(ModifiersState),
}

fn copy_key(modifiers: &ModifiersState, latin: Keysym) -> bool {
    modifiers.logo && !modifiers.ctrl && !modifiers.alt && matches!(latin, Keysym::a | Keysym::c | Keysym::v | Keysym::x)
}

/// Terminals copy, paste and select all with Ctrl+Shift, since Ctrl+C stops what's running.
const TERMINALS: [&str; 14] = [
    "foot", "footclient", "kitty", "alacritty", "wezterm", "ghostty", "konsole", "xterm", "urxvt", "tilix",
    "terminator", "st", "kgx", "ptyxis",
];

fn terminal(app_id: &str) -> bool {
    let app_id = app_id.to_ascii_lowercase();
    let name = app_id.rsplit('.').next().unwrap_or(&app_id);
    TERMINALS.contains(&name) || name.contains("terminal") || app_id == "org.gnome.console"
}

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

impl State {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        if !matches!(event, InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }) {
            self.active();
        }
        match event {
            InputEvent::Keyboard { event } => {
                let keyboard = self.seat.get_keyboard().unwrap();
                let (code, state, time) = (event.key_code(), event.state(), event.time());
                let serial = SERIAL_COUNTER.next_serial();
                let pressed = state == KeyState::Pressed;
                if !pressed && self.remapped.remove(&code) {
                    let _ = keyboard.input_intercept(KeyboardSource::MAIN, self, code, state, |_, _, _| ());
                    keyboard.input_forward(self, code, state, serial, time, true);
                    return;
                }
                let inhibited = self.shortcuts_inhibited();
                let copy = self.copy_with_super() && !inhibited;
                let result = keyboard.input::<Pressed, _>(self, code, state, serial, time, |_, modifiers, handle| {
                    let latin = handle.raw_latin_sym_or_raw_current_sym().unwrap_or(handle.modified_sym());
                    match shortcut(modifiers, handle.modified_sym(), latin, inhibited) {
                        Some(shortcut) => FilterResult::Intercept(Pressed::Shortcut(pressed.then_some(shortcut))),
                        None if copy && pressed && copy_key(modifiers, latin) => FilterResult::Intercept(Pressed::Copy(*modifiers)),
                        None => FilterResult::Forward,
                    }
                });
                match result {
                    Some(Pressed::Shortcut(Some(shortcut))) => self.run(shortcut),
                    Some(Pressed::Copy(held)) => {
                        let mut sent = held;
                        sent.logo = false;
                        sent.ctrl = true;
                        sent.shift |= self.typing_in_terminal();
                        keyboard.set_modifier_state(sent);
                        keyboard.input_forward(self, code, state, serial, time, true);
                        keyboard.set_modifier_state(held);
                        self.remapped.insert(code);
                    }
                    _ => {}
                }
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let Some((area, ..)) = self.screen(0) else { return };
                self.pointer_to(event.position_transformed(area.size) + area.loc.to_f64(), event.time());
            }
            InputEvent::PointerMotion { event } => {
                self.pointer_moved(event.delta(), event.delta_unaccel(), event.time());
            }
            InputEvent::PointerButton { event } => {
                let pointer = self.seat.get_pointer().unwrap();
                let serial = SERIAL_COUNTER.next_serial();
                let location = pointer.current_location();
                if event.state() == ButtonState::Released {
                    self.grab_release(location);
                }
                if event.state() == ButtonState::Pressed && !pointer.is_grabbed() {
                    if let Some((target, _)) = self.under(location) {
                        self.clicked(target);
                        if let Target::Frame(id, part) = target {
                            self.frame_press(id, part, location);
                        }
                    }
                }
                pointer.button(
                    self,
                    &ButtonEvent { button: event.button_code(), state: event.state(), serial, time: event.time() },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event } => {
                let source = event.source();
                let mut frame = AxisFrame::new(event.time()).source(source);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let discrete = event.amount_v120(axis);
                    let amount = event.amount(axis).unwrap_or_else(|| discrete.unwrap_or(0.0) * 15.0 / 120.0);
                    if amount != 0.0 {
                        frame = frame.value(axis, amount);
                        if let Some(discrete) = discrete {
                            frame = frame.v120(axis, discrete as i32);
                        }
                    }
                    if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            InputEvent::SwitchToggle { event } if event.switch() == Some(Switch::Lid) => {
                let closed = event.state() == SwitchState::On;
                if closed != self.lid_closed {
                    tracing::info!(closed, "lid");
                    self.lid_closed = closed;
                    if let Some(rescan) = self.rescan.clone() {
                        rescan(self);
                    }
                }
            }
            _ => {}
        }
    }
}

impl State {
    fn typing_in_terminal(&self) -> bool {
        let Some(focus) = self.seat.get_keyboard().and_then(|k| k.current_focus()) else { return false };
        self.natives.iter().any(|n| {
            n.window.toplevel().is_some_and(|t| *t.wl_surface() == focus)
                && n.info.as_ref().and_then(|i| i.app_id.as_deref()).is_some_and(terminal)
        })
    }

    pub(crate) fn pointer_to(&mut self, location: Point<f64, Logical>, time: InputTime) {
        self.update_reveal(location);
        let hit = self.under(location);
        let under = hit.and_then(|(_, surface)| surface);
        if self.seat.get_pointer().is_some_and(|p| !p.is_grabbed()) {
            self.grab_release(location);
        }
        self.grab_motion(location);
        let pointer = self.seat.get_pointer().unwrap();
        pointer.motion(self, under, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        self.constrain();
    }

    fn frame_press(&mut self, id: u32, part: Part, location: Point<f64, Logical>) {
        let Some(max) = self.native(id).map(|n| n.max) else { return };
        match part {
            Part::Header => {
                let double = self.last_header.is_some_and(|(last, at)| last == id && at.elapsed() < DOUBLE_CLICK);
                self.last_header = (!double).then(|| (id, Instant::now()));
                if double {
                    self.toggle_max(id);
                } else {
                    self.start_move(id, location);
                }
            }
            Part::Edge(edges) if !max => self.start_resize(id, edges, location),
            _ => {}
        }
    }

}

impl State {
    fn run(&mut self, shortcut: Shortcut) {
        if let Shortcut::Vt(vt) = shortcut {
            if let Some(session) = self.session.as_mut() {
                if session.change_vt(vt).is_err() && unsafe { libc::ioctl(libc::STDIN_FILENO, VT_ACTIVATE, vt) } != 0 {
                    tracing::warn!("couldn't switch to vt {vt}: {}", std::io::Error::last_os_error());
                }
            }
            return;
        }
        if let Shortcut::Lock = shortcut {
            if let Err(error) = self.lock() {
                tracing::warn!("couldn't lock: {error}");
            }
            return;
        }
        if self.locked {
            return;
        }
        if let Shortcut::Search | Shortcut::Clipboard = shortcut {
            let name = if let Shortcut::Search = shortcut { "search" } else { "clipboard" };
            if let Some(id) = self.layers.iter().find(|l| l.name == "dock").map(|l| l.id) {
                self.focus(Target::Layer(id));
                self.send_to(id, &ShellEvent::Shortcut { name: name.into() });
            }
            return;
        }
        let Some(id) = self.focused_window() else { return };
        if let Shortcut::Release = shortcut {
            return self.toggle_shortcuts_inhibit();
        }
        if let Shortcut::Fullscreen = shortcut {
            let on = self.native(id).is_some_and(|n| !n.fullscreen);
            return self.set_fullscreen(id, on);
        }
        let Some(layout) = self.native(id).map(|n| n.layout) else { return };
        match shortcut {
            Shortcut::Left => self.snap(id, layout.side(false)),
            Shortcut::Right => self.snap(id, layout.side(true)),
            Shortcut::Up => match layout.up() {
                Some(next) => self.snap(id, next),
                None => self.toggle_max(id),
            },
            Shortcut::Down => match layout.down() {
                Some(next) => self.snap(id, next),
                None if layout.loose() => self.minimize(id),
                None => self.change(id, |n| {
                    n.layout = n.float;
                    n.back = None;
                }),
            },
            Shortcut::Search | Shortcut::Clipboard | Shortcut::Lock | Shortcut::Fullscreen | Shortcut::Release | Shortcut::Vt(_) => {}
        }
    }
}
