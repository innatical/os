use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::Read,
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
    path::PathBuf,
    time::Instant,
};

const KEYS: u16 = 1;
const MOVES: u16 = 2;
const PLACES: u16 = 3;
const X: u16 = 0;
const Y: u16 = 1;
const WHEEL: u16 = 8;
const CAPS_LOCK: u16 = 58;
const LEFT: u16 = 0x110;
const FINGER: u16 = 0x145;
const TOUCH: u16 = 0x14a;
const TOOLS: std::ops::RangeInclusive<u16> = 0x140..=0x14f;
const DIRECT: u16 = 1;
const EVENT: usize = size_of::<libc::input_event>();
const TAP_SECONDS: f32 = 0.2;
const TAP_TRAVEL: f32 = 6.0;
const POINTS_PER_MM: f32 = 9.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    By(f32, f32),
    To { x: f32, y: f32, touch: bool },
    Press,
    Release,
    Scroll(i32),
    CapsLock,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Keyboard,
    Mouse,
    Tablet,
    Touchpad,
    Touchscreen,
}

struct Device {
    file: File,
    motion: Motion,
}

struct Motion {
    kind: Kind,
    low: [i32; 2],
    span: [f32; 2],
    speed: [f32; 2],
    moved: [i32; 2],
    at: [i32; 2],
    last: Option<[i32; 2]>,
    touching: bool,
    button: Option<bool>,
    touched: Option<bool>,
    since: Instant,
    travel: f32,
}

#[derive(Default)]
pub struct Pointers {
    devices: HashMap<PathBuf, Device>,
    ignored: HashSet<PathBuf>,
}

fn request(direction: u32, number: u32, size: usize) -> u32 {
    direction << 30 | (size as u32) << 16 | u32::from(b'E') << 8 | number
}

fn bits<const N: usize>(file: &File, number: u32) -> [u8; N] {
    let mut data = [0; N];
    // SAFETY: the request carries the buffer's own size.
    unsafe { libc::ioctl(file.as_raw_fd(), request(2, number, N) as _, data.as_mut_ptr()) };
    data
}

fn has(bits: &[u8], bit: u16) -> bool {
    bits.get(usize::from(bit / 8)).is_some_and(|byte| byte >> (bit % 8) & 1 == 1)
}

fn range(file: &File, axis: u16) -> libc::input_absinfo {
    // SAFETY: input_absinfo is plain data, and the request carries its size.
    unsafe {
        let mut info: libc::input_absinfo = std::mem::zeroed();
        libc::ioctl(file.as_raw_fd(), request(2, 0x40 + u32::from(axis), size_of_val(&info)) as _, &mut info);
        info
    }
}

fn kind(file: &File) -> Option<Kind> {
    let keys = bits::<96>(file, 0x20 + u32::from(KEYS));
    let moves = bits::<2>(file, 0x20 + u32::from(MOVES));
    let places = bits::<8>(file, 0x20 + u32::from(PLACES));
    let properties = bits::<4>(file, 0x09);
    let absolute = has(&places, X) && has(&places, Y);
    if has(&moves, X) && has(&moves, Y) && has(&keys, LEFT) {
        Some(Kind::Mouse)
    } else if absolute && has(&keys, TOUCH) && has(&properties, DIRECT) {
        Some(Kind::Touchscreen)
    } else if absolute && has(&keys, FINGER) {
        Some(Kind::Touchpad)
    } else if absolute && has(&keys, LEFT) {
        Some(Kind::Tablet)
    } else {
        has(&keys, CAPS_LOCK).then_some(Kind::Keyboard)
    }
}

impl Motion {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            low: [0; 2],
            span: [1.0; 2],
            speed: [1.0; 2],
            moved: [0; 2],
            at: [0; 2],
            last: None,
            touching: false,
            button: None,
            touched: None,
            since: Instant::now(),
            travel: 0.0,
        }
    }

    fn event(&mut self, kind: u16, code: u16, value: i32, out: &mut Vec<Input>) {
        match (kind, code) {
            (KEYS, CAPS_LOCK) if value == 1 => out.push(Input::CapsLock),
            (KEYS, LEFT) => self.button = Some(value != 0),
            (KEYS, TOUCH) => self.touched = Some(value != 0),
            (KEYS, code) if TOOLS.contains(&code) => self.last = None,
            (MOVES, X | Y) => self.moved[usize::from(code)] += value,
            (MOVES, WHEEL) => out.push(Input::Scroll(-value)),
            (PLACES, X | Y) => self.at[usize::from(code)] = value,
            (0, 0) => self.settle(out),
            _ => {}
        }
    }

    fn settle(&mut self, out: &mut Vec<Input>) {
        let [dx, dy] = std::mem::take(&mut self.moved);
        if dx != 0 || dy != 0 {
            out.push(Input::By(dx as f32, dy as f32));
        }
        let touched = self.touched.take();
        match self.kind {
            Kind::Tablet | Kind::Touchscreen => {
                let touch = self.kind == Kind::Touchscreen;
                if self.last != Some(self.at) || touched == Some(true) {
                    self.last = Some(self.at);
                    let part = |i: usize| ((self.at[i] - self.low[i]) as f32 / self.span[i]).clamp(0.0, 1.0);
                    out.push(Input::To { x: part(0), y: part(1), touch });
                }
                if touch && let Some(down) = touched {
                    out.push(if down { Input::Press } else { Input::Release });
                }
            }
            Kind::Touchpad => {
                if touched == Some(true) {
                    (self.touching, self.last, self.since, self.travel) = (true, None, Instant::now(), 0.0);
                }
                if self.touching && let Some(last) = self.last.replace(self.at) {
                    let [dx, dy] = [0, 1].map(|i| (self.at[i] - last[i]) as f32 * self.speed[i]);
                    self.travel += dx.abs() + dy.abs();
                    if dx != 0.0 || dy != 0.0 {
                        out.push(Input::By(dx, dy));
                    }
                }
                if touched == Some(false) {
                    self.touching = false;
                    if self.since.elapsed().as_secs_f32() < TAP_SECONDS && self.travel < TAP_TRAVEL {
                        out.extend([Input::Press, Input::Release]);
                    }
                }
            }
            Kind::Mouse | Kind::Keyboard => {}
        }
        if let Some(down) = self.button.take() {
            self.travel = f32::INFINITY;
            out.push(if down { Input::Press } else { Input::Release });
        }
    }
}

fn open(path: &PathBuf) -> Option<Device> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path).ok()?;
    let mut motion = Motion::new(kind(&file)?);
    for axis in [X, Y] {
        let (i, info) = (usize::from(axis), range(&file, axis));
        let span = (info.maximum - info.minimum).max(1) as f32;
        motion.low[i] = info.minimum;
        motion.span[i] = span;
        motion.at[i] = info.value;
        motion.speed[i] = if info.resolution > 0 { POINTS_PER_MM / info.resolution as f32 } else { [900.0, 550.0][i] / span };
    }
    Some(Device { file, motion })
}

impl Pointers {
    /// Opens devices that showed up since the last call.
    pub fn look(&mut self) {
        let found: HashSet<PathBuf> = fs::read_dir("/dev/input")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"))
            .map(|entry| entry.path())
            .collect();
        self.ignored.retain(|path| found.contains(path));
        self.devices.retain(|path, _| found.contains(path));
        for path in found {
            if self.ignored.contains(&path) || self.devices.contains_key(&path) {
                continue;
            }
            if let Some(device) = open(&path) {
                self.devices.insert(path, device);
            } else {
                self.ignored.insert(path);
            }
        }
    }

    pub fn fds(&self) -> impl Iterator<Item = RawFd> {
        self.devices.values().map(|device| device.file.as_raw_fd())
    }

    pub fn read(&mut self) -> Vec<Input> {
        let mut out = Vec::new();
        self.devices.retain(|_, Device { file, motion }| {
            let mut buffer = [0; EVENT * 64];
            loop {
                match file.read(&mut buffer) {
                    Ok(0) => return false,
                    Ok(n) => {
                        for event in buffer[..n].as_chunks::<EVENT>().0 {
                            let number = |at: usize| u16::from_ne_bytes([event[at], event[at + 1]]);
                            let value = i32::from_ne_bytes([event[EVENT - 4], event[EVENT - 3], event[EVENT - 2], event[EVENT - 1]]);
                            motion.event(number(EVENT - 8), number(EVENT - 6), value, &mut out);
                        }
                    }
                    Err(e) => return matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted),
                }
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(motion: &mut Motion, events: &[(u16, u16, i32)]) -> Vec<Input> {
        let mut out = Vec::new();
        for (kind, code, value) in events {
            motion.event(*kind, *code, *value, &mut out);
        }
        out
    }

    #[test]
    fn a_mouse_moves_and_clicks() {
        let mut mouse = Motion::new(Kind::Mouse);
        assert_eq!(play(&mut mouse, &[(MOVES, X, 3), (MOVES, Y, -2), (0, 0, 0)]), [Input::By(3.0, -2.0)]);
        assert_eq!(play(&mut mouse, &[(KEYS, LEFT, 1), (0, 0, 0), (KEYS, LEFT, 0), (0, 0, 0)]), [Input::Press, Input::Release]);
    }

    #[test]
    fn a_touchpad_only_moves_while_touched() {
        let mut pad = Motion::new(Kind::Touchpad);
        let down = [(KEYS, TOUCH, 1), (PLACES, X, 500), (PLACES, Y, 500), (0, 0, 0)];
        assert_eq!(play(&mut pad, &down), []);
        assert_eq!(play(&mut pad, &[(PLACES, X, 520), (0, 0, 0)]), [Input::By(20.0, 0.0)]);
        assert_eq!(play(&mut pad, &[(KEYS, 0x14d, 1), (PLACES, X, 900), (0, 0, 0)]), []);
        assert_eq!(play(&mut pad, &[(KEYS, TOUCH, 0), (0, 0, 0)]), []);
        play(&mut pad, &down);
        assert_eq!(play(&mut pad, &[(KEYS, TOUCH, 0), (0, 0, 0)]), [Input::Press, Input::Release]);
    }

    #[test]
    fn a_touchscreen_presses_where_its_touched() {
        let mut screen = Motion::new(Kind::Touchscreen);
        screen.span = [1000.0; 2];
        let touch = Input::To { x: 0.5, y: 0.25, touch: true };
        assert_eq!(play(&mut screen, &[(KEYS, TOUCH, 1), (PLACES, X, 500), (PLACES, Y, 250), (0, 0, 0)]), [touch, Input::Press]);
    }
}
