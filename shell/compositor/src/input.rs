use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
        PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        keyboard::{FilterResult, Keysym, ModifiersState},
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
    Left,
    Right,
    Up,
    Down,
}

const VT_ACTIVATE: libc::c_ulong = 0x5606;
const VT_FIRST: u32 = 0x1008_fe01;
const VT_LAST: u32 = 0x1008_fe0c;

fn shortcut(modifiers: &ModifiersState, sym: Keysym) -> Option<Shortcut> {
    if (VT_FIRST..=VT_LAST).contains(&sym.raw()) {
        return Some(Shortcut::Vt((sym.raw() - VT_FIRST + 1) as i32));
    }
    if modifiers.logo || !modifiers.ctrl {
        return None;
    }
    if !modifiers.alt {
        return (sym == Keysym::k).then_some(Shortcut::Search);
    }
    Some(match sym {
        Keysym::Left => Shortcut::Left,
        Keysym::Right => Shortcut::Right,
        Keysym::Up => Shortcut::Up,
        Keysym::Down => Shortcut::Down,
        _ => return None,
    })
}

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

impl State {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => {
                let keyboard = self.seat.get_keyboard().unwrap();
                let pressed = event.state() == KeyState::Pressed;
                let shortcut = keyboard.input::<Option<Shortcut>, _>(
                    self,
                    event.key_code(),
                    event.state(),
                    SERIAL_COUNTER.next_serial(),
                    event.time_msec(),
                    |_, modifiers, handle| match shortcut(modifiers, handle.modified_sym()) {
                        Some(shortcut) => FilterResult::Intercept(pressed.then_some(shortcut)),
                        None => FilterResult::Forward,
                    },
                );
                if let Some(Some(shortcut)) = shortcut {
                    self.run(shortcut);
                }
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let Some((area, ..)) = self.screen(0) else { return };
                self.pointer_to(event.position_transformed(area.size) + area.loc.to_f64(), event.time_msec());
            }
            InputEvent::PointerMotion { event } => {
                let at = self.seat.get_pointer().unwrap().current_location() + event.delta();
                self.pointer_to(self.keep_on_screen(at), event.time_msec());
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
                    &ButtonEvent { button: event.button_code(), state: event.state(), serial, time: event.time_msec() },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event } => {
                let source = event.source();
                let mut frame = AxisFrame::new(event.time_msec()).source(source);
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
            _ => {}
        }
    }
}

impl State {
    fn pointer_to(&mut self, location: Point<f64, Logical>, time: u32) {
        let hit = self.under(location);
        let under = hit.and_then(|(_, surface)| surface);
        if self.seat.get_pointer().is_some_and(|p| !p.is_grabbed()) {
            self.grab_release(location);
        }
        self.grab_motion(location);
        let pointer = self.seat.get_pointer().unwrap();
        pointer.motion(self, under, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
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
        if let Shortcut::Search = shortcut {
            if let Some(id) = self.layers.iter().find(|l| l.name == "dock").map(|l| l.id) {
                self.focus(Target::Layer(id));
                self.send_to(id, &ShellEvent::Shortcut { name: "search".into() });
            }
            return;
        }
        let Some(id) = self.focused_window() else { return };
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
            Shortcut::Search | Shortcut::Vt(_) => {}
        }
    }
}
