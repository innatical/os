use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, RawFd},
    process::Command,
    time::{Duration, Instant},
};

use innos_unlock::{
    keys::{Decoder, Key},
    paint::{Canvas, Fonts},
    pointer::{Input, Pointers},
    screen::Screen,
    tty::{self, Console, Tty},
    view::{Action, Asking, View},
};

const FRAME: Duration = Duration::from_millis(16);
const SPIN: Duration = Duration::from_millis(33);
const BLINK: Duration = Duration::from_millis(500);

struct Display {
    screen: Screen,
    backdrop: Canvas,
    canvas: Canvas,
    fonts: Fonts,
}

fn canvas(screen: &Screen) -> io::Result<Canvas> {
    let (width, height) = screen.size();
    Canvas::new(width, height, screen.scale()).ok_or_else(|| io::Error::other("the display is too large"))
}

impl Display {
    fn new(screen: Screen) -> io::Result<Self> {
        let mut backdrop = canvas(&screen)?;
        backdrop.backdrop();
        Ok(Self { canvas: canvas(&screen)?, backdrop, screen, fonts: Fonts::default() })
    }

    fn refresh(&mut self) -> io::Result<bool> {
        let changed = self.screen.refresh()?;
        if changed {
            self.backdrop = canvas(&self.screen)?;
            self.backdrop.backdrop();
            self.canvas = canvas(&self.screen)?;
        }
        Ok(changed)
    }

    fn draw(&mut self, view: &mut View, time: f32, caret: bool) -> io::Result<()> {
        self.canvas.pixels.data_mut().copy_from_slice(self.backdrop.pixels.data());
        view.paint(&mut self.canvas, &mut self.fonts, time, caret);
        self.screen.show(self.canvas.pixels.data())
    }
}

/// A serial console, which gets a plain prompt.
struct Line {
    tty: Tty,
    decoder: Decoder,
    typed: String,
}

fn prompt(password: bool) -> &'static str {
    if password { "\r\nEnter your password: " } else { "\r\nEnter the recovery key for innaticalOS: " }
}

fn wait(fds: &[RawFd], timeout: Duration) -> io::Result<()> {
    let mut polls: Vec<libc::pollfd> = fds.iter().map(|fd| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
    // SAFETY: the list outlives the call and its length matches.
    let result = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as _, timeout.as_millis() as _) };
    let e = io::Error::last_os_error();
    if result < 0 && e.kind() != io::ErrorKind::Interrupted { Err(e) } else { Ok(()) }
}

fn say(asking: Asking, typed: &str) -> io::Result<()> {
    let kind = if asking == Asking::Password { "password" } else { "recovery" };
    let mut out = io::stdout().lock();
    writeln!(out, "{kind} {typed}")?;
    out.flush()
}

pub fn run(password: bool, layout: &str) -> io::Result<()> {
    let mut display = Display::new(Screen::wait(Duration::from_secs(3))?)?;
    let mut console = Console::take()?;
    let mut lines: Vec<Line> =
        tty::others().into_iter().map(|tty| Line { tty, decoder: Decoder::default(), typed: String::new() }).collect();
    for line in &mut lines {
        line.tty.write(prompt(password));
    }
    let mut view = View::new(password, layout);
    let mut decoder = Decoder::default();
    let mut pointers = Pointers::default();
    let mut at = display.canvas.size();
    at = (at.0 / 2.0, at.1 / 2.0);
    let mut hidden_caps = tty::hidden_caps_lock(layout);
    let mut other_caps = false;
    let mut control = Vec::new();
    let control_fd = io::stdin().as_raw_fd();
    let start = Instant::now();
    let mut typed_at = start;
    let mut looked: Option<Instant> = None;
    let mut trying = false;
    let mut dirty = true;
    let mut blink = false;

    loop {
        if looked.is_none_or(|at| at.elapsed() >= BLINK) {
            looked = Some(Instant::now());
            pointers.look();
            dirty |= display.refresh()?;
        }
        let caret = (typed_at.elapsed().as_millis() / BLINK.as_millis()).is_multiple_of(2);
        let caps = console.caps_lock() || other_caps;
        if dirty || view.moving() || caret != blink || caps != view.caps_lock {
            (dirty, blink, view.caps_lock) = (false, caret, caps);
            let began = Instant::now();
            display.draw(&mut view, start.elapsed().as_secs_f32(), caret)?;
            std::thread::sleep(FRAME.saturating_sub(began.elapsed()));
        }

        let mut fds = vec![control_fd, console.tty.fd()];
        fds.extend(lines.iter().map(|line| line.tty.fd()));
        fds.extend(pointers.fds());
        wait(&fds, if view.moving() { SPIN } else { BLINK / 2 })?;

        for message in messages(control_fd, &mut control)? {
            dirty = true;
            match message.split_once(' ') {
                Some(("wrong", why)) => {
                    trying = false;
                    typed_at = Instant::now();
                    view.wrong(why);
                    for line in &mut lines {
                        line.tty.write(&format!("\r\n{why}{}", prompt(password)));
                    }
                }
                _ => {
                    view.leave("Starting…");
                    for line in &mut lines {
                        line.tty.write("\r\n");
                    }
                    return display.draw(&mut view, 0.0, false);
                }
            }
        }

        let mut actions = Vec::new();
        for key in decoder.feed(&console.tty.read()?) {
            (dirty, typed_at) = (true, Instant::now());
            actions.extend(view.key(key));
        }
        let (width, height) = display.canvas.size();
        for input in pointers.read() {
            dirty = true;
            match input {
                Input::By(dx, dy) => {
                    at = ((at.0 + dx).clamp(0.0, width - 1.0), (at.1 + dy).clamp(0.0, height - 1.0));
                    view.point(at.0, at.1, true);
                }
                Input::To { x, y, touch } => {
                    let (x, y) = if touch { display.screen.upright(x, y) } else { (x, y) };
                    at = ((x * width).min(width - 1.0), (y * height).min(height - 1.0));
                    view.point(at.0, at.1, !touch);
                }
                Input::Press => view.press(at.0, at.1),
                Input::Release => actions.extend(view.release(at.0, at.1)),
                Input::Scroll(rows) => view.scroll(rows),
                Input::CapsLock => other_caps ^= hidden_caps,
            }
        }
        for action in actions {
            match action {
                Action::Try(asking, typed) if !trying => {
                    trying = true;
                    say(asking, &typed)?;
                }
                Action::Try(..) => {}
                Action::Layout(layout) => {
                    tty::load(layout);
                    hidden_caps = tty::hidden_caps_lock(layout);
                }
                Action::Restart | Action::ShutDown => {
                    let verb = if action == Action::Restart { "reboot" } else { "poweroff" };
                    display.draw(&mut view, 0.0, false)?;
                    let status = Command::new("systemctl").args(["--no-block", verb]).stdout(io::stderr()).status()?;
                    if !status.success() {
                        return Err(io::Error::other(format!("systemctl {verb}: {status}")));
                    }
                }
            }
        }

        lines.retain_mut(|line| {
            let Ok(bytes) = line.tty.read() else { return false };
            for key in line.decoder.feed(&bytes) {
                match key {
                    Key::Char(c) => line.typed.push(c),
                    Key::Backspace => drop(line.typed.pop()),
                    Key::Clear => line.typed.clear(),
                    Key::Enter if !trying && !line.typed.is_empty() => {
                        trying = true;
                        let asking = if password { Asking::Password } else { Asking::Recovery };
                        if say(asking, &std::mem::take(&mut line.typed)).is_err() {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
            true
        });
    }
}

fn messages(fd: RawFd, partial: &mut Vec<u8>) -> io::Result<Vec<String>> {
    let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid entry.
    if unsafe { libc::poll(&mut poll, 1, 0) } <= 0 {
        return Ok(Vec::new());
    }
    let mut buffer = [0; 1024];
    let n = io::stdin().lock().read(&mut buffer)?;
    if n == 0 {
        return Err(io::Error::other("nobody is waiting for the password"));
    }
    partial.extend_from_slice(&buffer[..n]);
    let mut found = Vec::new();
    while let Some(end) = partial.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = partial.drain(..=end).collect();
        found.push(String::from_utf8_lossy(&line[..end]).into_owned());
    }
    Ok(found)
}
