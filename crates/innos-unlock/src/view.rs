use innos_look::Color;

use crate::{
    keys::Key,
    paint::{ACCENT, BACKGROUND, Canvas, Face, Fonts, Rect, Type},
};

const LAYOUTS: &str = include_str!("../../../image/keyboards");
const LONGEST: usize = 256;
const COLUMN: f32 = 360.0;
const FIELD: f32 = 44.0;
const LINE: f32 = 20.0;
const GAP: f32 = 20.0;
const ROWS: usize = 8;
const ROW: f32 = 39.0;
const PICKER: f32 = 88.0;
const SLIDE_SECONDS: f32 = 0.18;

const TITLE: Type = Type::new(Face::DisplayBold, 28.0);
const TEXT: Type = Type::new(Face::Regular, 14.0);
const LABEL: Type = Type::new(Face::Medium, 14.0);

struct Colors {
    mist: Color,
    raised: Color,
    panel: Color,
    field: Color,
    border: Color,
    red: Color,
}

impl Colors {
    fn new() -> Self {
        let (_, chroma, hue) = ACCENT.oklch();
        Self {
            mist: Color::from_oklch(0.77, (chroma * 0.16).min(0.035), hue),
            raised: ACCENT.mix_oklch(22.0, BACKGROUND),
            panel: ACCENT.mix_oklch(9.0, BACKGROUND),
            field: Color::WHITE.alpha(0.07),
            border: Color::WHITE.alpha(0.14),
            red: Color::hex(0xef4444),
        }
    }
}

fn short(code: &str) -> String {
    code[..2].to_uppercase()
}

pub fn layouts() -> impl Iterator<Item = (&'static str, &'static str)> {
    LAYOUTS.lines().filter_map(|line| line.split_once(' '))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Asking {
    Password,
    Recovery,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Ready,
    Checking,
    Leaving(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    Field,
    Go,
    Switch,
    Restart,
    ShutDown,
    Keyboard,
    Layout(usize),
    Menu,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Try(Asking, String),
    Layout(&'static str),
    Restart,
    ShutDown,
}

struct Menu {
    at: usize,
    first: usize,
}

pub struct View {
    asking: Asking,
    has_password: bool,
    layout: usize,
    text: Vec<char>,
    caret: usize,
    focus: Target,
    ring: bool,
    problem: Option<String>,
    state: State,
    menu: Option<Menu>,
    pointer: Option<(f32, f32)>,
    hover: Option<Target>,
    pressed: Option<Target>,
    places: Vec<(Target, Rect)>,
    slide: f32,
    painted: f32,
    still: bool,
    pub caps_lock: bool,
}

impl View {
    pub fn new(has_password: bool, layout: &str) -> Self {
        Self {
            asking: if has_password { Asking::Password } else { Asking::Recovery },
            has_password,
            layout: layouts().position(|(code, _)| code == layout).unwrap_or(0),
            text: Vec::new(),
            caret: 0,
            focus: Target::Field,
            ring: false,
            problem: None,
            state: State::Ready,
            menu: None,
            pointer: None,
            hover: None,
            pressed: None,
            places: Vec::new(),
            slide: 0.0,
            painted: 0.0,
            still: true,
            caps_lock: false,
        }
    }

    pub fn moving(&self) -> bool {
        self.state == State::Checking || self.slide != self.slid()
    }

    /// How far the arrow is out once it stops: it only shows when there's something to submit.
    fn slid(&self) -> f32 {
        if self.text.is_empty() { 0.0 } else { 1.0 }
    }

    pub fn wrong(&mut self, problem: &str) {
        self.state = State::Ready;
        self.problem = Some(problem.to_owned());
        self.focus = Target::Field;
        if self.asking == Asking::Password {
            self.clear();
        }
    }

    pub fn leave(&mut self, text: &'static str) {
        self.state = State::Leaving(text);
        self.menu = None;
        self.pointer = None;
        self.clear();
    }

    fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
    }

    fn submit(&mut self) -> Option<Action> {
        if self.text.is_empty() {
            return None;
        }
        self.state = State::Checking;
        self.problem = None;
        Some(Action::Try(self.asking, self.text.iter().collect()))
    }

    fn switch(&mut self) {
        self.asking = match self.asking {
            Asking::Password => Asking::Recovery,
            Asking::Recovery => Asking::Password,
        };
        self.problem = None;
        self.focus = Target::Field;
        self.clear();
    }

    fn open_menu(&mut self) {
        let last = layouts().count().saturating_sub(ROWS);
        self.menu = Some(Menu { at: self.layout, first: self.layout.saturating_sub(ROWS / 2).min(last) });
    }

    fn pick(&mut self, index: usize) -> Option<Action> {
        self.menu = None;
        self.focus = Target::Field;
        self.layout = index;
        layouts().nth(index).map(|(code, _)| Action::Layout(code))
    }

    fn activate(&mut self, target: Target) -> Option<Action> {
        match target {
            Target::Field | Target::Menu => None,
            Target::Go => self.submit(),
            Target::Switch => {
                self.switch();
                None
            }
            Target::Keyboard => {
                if self.menu.take().is_none() {
                    self.open_menu();
                }
                None
            }
            Target::Layout(index) => self.pick(index),
            Target::Restart => {
                self.leave("Restarting…");
                Some(Action::Restart)
            }
            Target::ShutDown => {
                self.leave("Shutting down…");
                Some(Action::ShutDown)
            }
        }
    }

    pub fn key(&mut self, key: Key) -> Option<Action> {
        if self.state != State::Ready {
            return None;
        }
        if self.menu.is_some() {
            return self.menu_key(key);
        }
        match key {
            Key::Tab | Key::BackTab => {
                self.ring = true;
                self.step(key == Key::Tab);
                return None;
            }
            Key::Escape if self.asking == Asking::Recovery && self.has_password => {
                self.switch();
                return None;
            }
            Key::Enter | Key::Char(' ') if self.focus != Target::Field => return self.activate(self.focus),
            Key::Down if self.focus == Target::Keyboard => return self.activate(Target::Keyboard),
            Key::Char(_) | Key::Backspace => self.focus = Target::Field,
            _ => {}
        }
        if self.focus != Target::Field {
            return None;
        }
        match key {
            Key::Enter => return self.submit(),
            Key::Char(c) if self.text.len() < LONGEST => {
                self.text.insert(self.caret, c);
                self.caret += 1;
            }
            Key::Backspace if self.caret > 0 => {
                self.caret -= 1;
                self.text.remove(self.caret);
            }
            Key::Delete if self.caret < self.text.len() => {
                self.text.remove(self.caret);
            }
            Key::Clear => self.clear(),
            Key::Left => self.caret = self.caret.saturating_sub(1),
            Key::Right => self.caret = (self.caret + 1).min(self.text.len()),
            Key::Home => self.caret = 0,
            Key::End => self.caret = self.text.len(),
            _ => {}
        }
        None
    }

    fn menu_key(&mut self, key: Key) -> Option<Action> {
        let count = layouts().count();
        let menu = self.menu.as_mut()?;
        match key {
            Key::Up => menu.at = menu.at.saturating_sub(1),
            Key::Down => menu.at = (menu.at + 1).min(count - 1),
            Key::Home => menu.at = 0,
            Key::End => menu.at = count - 1,
            Key::Enter | Key::Char(' ') => {
                let at = menu.at;
                return self.pick(at);
            }
            Key::Char(c) => {
                let starts = |code: &str| code.chars().next().is_some_and(|n| n.eq_ignore_ascii_case(&c));
                let next = (1..=count).map(|n| (menu.at + n) % count).find(|i| layouts().nth(*i).is_some_and(|(code, _)| starts(code)));
                menu.at = next.unwrap_or(menu.at);
            }
            Key::Escape | Key::Tab | Key::BackTab => self.menu = None,
            _ => {}
        }
        if let Some(menu) = &mut self.menu {
            menu.first = menu.first.clamp((menu.at + 1).saturating_sub(ROWS), menu.at);
        }
        None
    }

    fn step(&mut self, forward: bool) {
        let mut stops = vec![Target::Field];
        if !self.text.is_empty() {
            stops.push(Target::Go);
        }
        if self.has_password {
            stops.push(Target::Switch);
        }
        stops.extend([Target::Restart, Target::ShutDown, Target::Keyboard]);
        let at = stops.iter().position(|t| *t == self.focus).unwrap_or(0);
        self.focus = stops[(at + if forward { 1 } else { stops.len() - 1 }) % stops.len()];
    }

    fn target(&self, (x, y): (f32, f32)) -> Option<Target> {
        self.places.iter().rev().find(|(_, rect)| rect.contains(x, y)).map(|(target, _)| *target)
    }

    /// Moves the pointer, which only shows if `visible`.
    pub fn point(&mut self, x: f32, y: f32, visible: bool) {
        if matches!(self.state, State::Leaving(_)) {
            return;
        }
        self.pointer = visible.then_some((x, y));
        self.hover = self.target((x, y)).filter(|_| visible);
        if let (Some(menu), Some(Target::Layout(index))) = (&mut self.menu, self.hover) {
            menu.at = index;
        }
    }

    pub fn press(&mut self, x: f32, y: f32) {
        if self.state != State::Ready {
            return;
        }
        self.ring = false;
        self.pressed = self.target((x, y));
        if self.menu.is_some() && !matches!(self.pressed, Some(Target::Layout(_) | Target::Menu | Target::Keyboard)) {
            self.menu = None;
            self.pressed = None;
        }
        if self.pressed == Some(Target::Field) {
            self.focus = Target::Field;
        }
    }

    pub fn release(&mut self, x: f32, y: f32) -> Option<Action> {
        let pressed = self.pressed.take()?;
        if self.state != State::Ready || self.target((x, y)) != Some(pressed) {
            return None;
        }
        self.activate(pressed)
    }

    pub fn scroll(&mut self, rows: i32) {
        if let Some(menu) = &mut self.menu {
            let last = layouts().count().saturating_sub(ROWS);
            menu.first = menu.first.saturating_add_signed(rows as isize).min(last);
            menu.at = menu.at.clamp(menu.first, menu.first + ROWS - 1);
        }
    }

    fn button(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, target: Target, rect: Rect, label: &str, colors: &Colors) {
        if self.hover == Some(target) && self.state == State::Ready {
            canvas.block(rect, rect.h / 2.0, colors.raised);
        }
        canvas.centered(fonts, rect, LABEL, Color::WHITE, label);
        self.place(canvas, target, rect);
    }

    fn place(&mut self, canvas: &mut Canvas, target: Target, rect: Rect) {
        if self.ring && self.focus == target && self.state == State::Ready {
            canvas.border(rect.grow(3.0), rect.h / 2.0 + 3.0, 2.0, ACCENT);
        }
        self.places.push((target, rect));
    }

    pub fn paint(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, time: f32, caret: bool) {
        let colors = Colors::new();
        let (width, height) = canvas.size();
        self.places.clear();
        let step = if self.still { 0.0 } else { (time - self.painted).max(0.0) / SLIDE_SECONDS };
        self.painted = time;
        self.slide = if self.text.is_empty() { (self.slide - step).max(0.0) } else { (self.slide + step).min(1.0) };
        self.still = self.slide == self.slid();
        let edge = 24.0 + ((width - 48.0 - 1152.0) / 2.0).max(0.0);
        canvas.wordmark(fonts, edge, 38.0);
        let middle = 76.0 + (height - 156.0) / 2.0;
        if let State::Leaving(text) = self.state {
            canvas.centered(fonts, Rect::new(0.0, middle - 10.0, width, 20.0), Type::new(Face::Medium, 16.0), colors.mist, text);
            return;
        }

        self.form(canvas, fonts, middle, time, caret, &colors);

        let labels = [(Target::Restart, "Restart"), (Target::ShutDown, "Shut down")];
        let widths = labels.map(|(_, label)| fonts.width(LABEL, label) + 24.0);
        let mut x = (width - widths[0] - widths[1] - 8.0) / 2.0;
        for ((target, label), w) in labels.into_iter().zip(widths) {
            self.button(canvas, fonts, target, Rect::new(x, height - 56.0, w, 32.0), label, &colors);
            x += w + 8.0;
        }

        self.keyboard(canvas, fonts, Rect::new(width - edge - PICKER, 20.0, PICKER, 36.0), &colors);
        if let Some((x, y)) = self.pointer {
            canvas.arrow(x, y);
        }
    }

    fn form(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, middle: f32, time: f32, caret: bool, colors: &Colors) {
        let (width, _) = canvas.size();
        let (title, note, other) = match self.asking {
            Asking::Password => ("Enter your password", "This unlocks the disk and signs you in.", "Use recovery key"),
            Asking::Recovery => ("Enter your recovery key", "The 8 words you saved when you set up this computer.", "Use password"),
        };
        let inner = COLUMN - FIELD - 8.0 - 34.0;
        let lines = match self.asking {
            Asking::Password => Vec::new(),
            Asking::Recovery => wrap(&self.text, inner, |text| fonts.width(TEXT, text)),
        };
        let field = match self.asking {
            Asking::Password => FIELD,
            Asking::Recovery => lines.len().max(3) as f32 * LINE + 26.0,
        };
        let link = if self.has_password { GAP + 36.0 } else { 0.0 };
        let left = (width - COLUMN) / 2.0;
        let mut y = middle - (34.0 + 6.0 + LINE + GAP + field + link) / 2.0;

        canvas.centered(fonts, Rect::new(left, y, COLUMN, 34.0), TITLE, Color::WHITE, title);
        y += 40.0;
        canvas.centered(fonts, Rect::new(left, y, COLUMN, LINE), TEXT, colors.mist, note);
        y += LINE + GAP;

        let out = 1.0 - (1.0 - self.slide).powi(3);
        let rect = Rect::new(left, y, COLUMN - (FIELD + 8.0) * out, field);
        self.field(canvas, fonts, rect, &lines, caret, colors);
        let go = Rect::new(left + COLUMN - FIELD, y + (field - FIELD) / 2.0, FIELD, FIELD);
        if !self.text.is_empty() {
            self.go(canvas, go, time, out);
        }
        y += field + GAP;

        if let Some(problem) = &self.problem {
            let text: Vec<char> = problem.chars().collect();
            let lines = wrap(&text, COLUMN - 56.0, |text| fonts.width(TEXT, text));
            let rect = Rect::new(left, y, COLUMN, lines.len() as f32 * LINE + 24.0);
            canvas.block(rect, 16.0, BACKGROUND);
            canvas.block(rect, 16.0, colors.red.alpha(0.1));
            let (x, top) = (left + 16.0, y + 15.0);
            canvas.line(&[(x + 7.0, top + 0.8), (x + 13.2, top + 12.4), (x + 0.8, top + 12.4), (x + 7.0, top + 0.8)], 1.6, colors.red);
            canvas.line(&[(x + 7.0, top + 5.0), (x + 7.0, top + 7.8)], 1.5, colors.red);
            canvas.line(&[(x + 7.0, top + 10.1), (x + 7.0, top + 10.2)], 1.6, colors.red);
            for (i, line) in lines.iter().enumerate() {
                let line: String = text[line.0..line.1].iter().collect();
                canvas.text(fonts, left + 40.0, y + 12.0 + LINE * (i as f32 + 0.5), TEXT, colors.red, line.trim_end());
            }
            y += rect.h + GAP;
        }

        if self.has_password {
            let w = fonts.width(LABEL, other) + 32.0;
            self.button(canvas, fonts, Target::Switch, Rect::new((width - w) / 2.0, y, w, 36.0), other, colors);
        }
    }

    fn field(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, rect: Rect, lines: &[(usize, usize)], caret: bool, colors: &Colors) {
        let checking = self.state == State::Checking;
        let radius = (rect.h / 2.0).min(24.0);
        canvas.block(rect, radius, BACKGROUND);
        canvas.block(rect, radius, colors.field);
        if self.focus == Target::Field && !checking {
            canvas.border(rect, radius, 1.0, ACCENT);
            canvas.border(rect.grow(-1.0), radius - 1.0, 3.0, ACCENT.alpha(0.5));
        }
        self.places.push((Target::Field, rect));

        let ink = if checking { Color::WHITE.alpha(0.5) } else { Color::WHITE };
        let caret = caret && self.focus == Target::Field && !checking;
        let left = rect.x + 17.0;
        let mut inner = rect.w - 34.0;
        if self.caps_lock {
            let at = if lines.is_empty() { rect.middle() - 7.0 } else { rect.y + 9.0 };
            canvas.caps_lock(rect.x + rect.w - 31.0, at, 14.0, colors.mist);
            inner -= 22.0;
        }
        let mut mark = |x: f32, middle: f32| canvas.block(Rect::new(x, middle - 9.0, 1.5, 18.0), 0.0, Color::WHITE);
        if self.text.is_empty() {
            let middle = if self.asking == Asking::Password { rect.middle() } else { rect.y + 23.0 };
            if caret {
                mark(left - 1.5, middle);
            }
            let hint = if self.asking == Asking::Password { "Password" } else { "Recovery key" };
            canvas.text(fonts, left, middle, TEXT, colors.mist, hint);
        } else if self.asking == Asking::Password {
            let dot = fonts.width(TEXT, "••••••••••") / 10.0;
            let fits = (inner / dot) as usize;
            let first = self.caret.saturating_sub(fits);
            let shown = (self.text.len() - first).min(fits);
            if caret {
                mark(left + (self.caret - first) as f32 * dot, rect.middle());
            }
            canvas.text(fonts, left, rect.middle(), TEXT, ink, &"•".repeat(shown));
        } else {
            for (i, (start, end)) in lines.iter().enumerate() {
                let middle = rect.y + 23.0 + i as f32 * LINE;
                if caret && self.caret >= *start && (self.caret < *end || i + 1 == lines.len()) {
                    let before: String = self.text[*start..self.caret].iter().collect();
                    canvas.block(Rect::new(left + fonts.width(TEXT, &before), middle - 9.0, 1.5, 18.0), 0.0, Color::WHITE);
                }
                let line: String = self.text[*start..*end].iter().collect();
                canvas.text(fonts, left, middle, TEXT, ink, &line);
            }
        }
    }

    fn go(&mut self, canvas: &mut Canvas, rect: Rect, time: f32, out: f32) {
        let checking = self.state == State::Checking;
        let strength = if self.hover == Some(Target::Go) && !checking { 0.9 } else { 1.0 } * out;
        canvas.block(rect, FIELD / 2.0, BACKGROUND.alpha(out));
        canvas.block(rect, FIELD / 2.0, ACCENT.alpha(strength));
        let (x, y) = (rect.x + rect.w / 2.0, rect.middle());
        if checking {
            canvas.spinner(x, y, time);
        } else {
            canvas.line(&[(x - 6.5, y), (x + 6.5, y), (x + 1.0, y - 5.5), (x + 6.5, y), (x + 1.0, y + 5.5)], 1.9, Color::WHITE.alpha(out));
        }
        self.place(canvas, Target::Go, rect);
    }

    fn keyboard(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, rect: Rect, colors: &Colors) {
        let (x, y) = (rect.x - 31.0, rect.middle() - 6.0);
        canvas.border(Rect::new(x, y, 19.0, 12.0), 2.5, 1.5, colors.mist);
        for (dx, dy) in [(4.0, 4.0), (7.7, 4.0), (11.3, 4.0), (15.0, 4.0)] {
            canvas.block(Rect::new(x + dx - 0.8, y + dy - 0.8, 1.6, 1.6), 0.3, colors.mist);
        }
        canvas.line(&[(x + 5.5, y + 8.2), (x + 13.5, y + 8.2)], 1.5, colors.mist);

        canvas.block(rect, 18.0, BACKGROUND);
        canvas.block(rect, 18.0, colors.field);
        if self.menu.is_some() {
            canvas.border(rect, 18.0, 1.0, ACCENT);
        }
        let name = layouts().nth(self.layout).map_or(String::new(), |(code, _)| short(code));
        canvas.text(fonts, rect.x + 17.0, rect.middle(), TEXT, Color::WHITE, &name);
        let (x, y) = (rect.x + rect.w - 23.0, rect.middle());
        canvas.line(&[(x - 4.5, y - 2.2), (x, y + 2.3), (x + 4.5, y - 2.2)], 1.6, colors.mist);
        self.place(canvas, Target::Keyboard, rect);

        let Some((at, first)) = self.menu.as_ref().map(|menu| (menu.at, menu.first)) else { return };
        let count = layouts().count();
        let menu = Rect::new(rect.x, rect.y + rect.h + 4.0, rect.w, ROWS.min(count) as f32 * ROW + 10.0);
        for spread in 1..=8 {
            let spread = spread as f32;
            let shade = Rect::new(menu.x, menu.y + 6.0, menu.w, menu.h).grow(spread * 1.5);
            canvas.block(shade, 20.0 + spread * 1.5, Color::BLACK.alpha(0.035));
        }
        canvas.block(menu, 20.0, colors.panel);
        canvas.border(menu, 20.0, 1.0, colors.border);
        self.places.push((Target::Menu, menu));
        for (i, (index, (code, _))) in layouts().enumerate().skip(first).take(ROWS).enumerate() {
            let row = Rect::new(menu.x + 5.0, menu.y + 5.0 + i as f32 * ROW, menu.w - 16.0, ROW);
            if index == at {
                canvas.block(row, 14.0, colors.raised);
            }
            let current = index == self.layout;
            canvas.text(fonts, row.x + 12.0, row.middle(), if current { LABEL } else { TEXT }, Color::WHITE, &short(code));
            if current {
                let (x, y) = (row.x + row.w - 21.0, row.middle());
                canvas.line(&[(x, y + 0.5), (x + 3.6, y + 4.0), (x + 10.5, y - 4.0)], 1.8, ACCENT);
            }
            self.places.push((Target::Layout(index), row));
        }
        let track = menu.h - 32.0;
        let thumb = track * ROWS as f32 / count as f32;
        let down = (track - thumb) * first as f32 / (count - ROWS).max(1) as f32;
        canvas.block(Rect::new(menu.x + menu.w - 9.0, menu.y + 16.0 + down, 4.0, thumb), 2.0, Color::WHITE.alpha(0.2));
    }
}

/// Splits text into lines after spaces and dashes, or anywhere when one word is too long.
fn wrap(text: &[char], width: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = start + 1;
        while end < text.len() {
            let next: String = text[start..=end].iter().collect();
            if measure(next.trim_end()) > width {
                break;
            }
            end += 1;
        }
        if end < text.len()
            && let Some(split) = text[start..end].iter().rposition(|c| matches!(c, ' ' | '-'))
        {
            end = start + split + 1;
        }
        lines.push((start, end));
        start = end;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(view: &mut View, width: u32, height: u32, scale: f32) -> Canvas {
        let mut canvas = Canvas::new(width, height, scale).unwrap();
        canvas.backdrop();
        (view.painted, view.still) = (0.0, false);
        view.paint(&mut canvas, &mut Fonts::default(), 0.4, true);
        canvas
    }

    fn typed(view: &mut View, text: &str) {
        for c in text.chars() {
            view.key(Key::Char(c));
        }
    }

    fn click(view: &mut View, target: Target) -> Option<Action> {
        draw(view, 1440, 900, 1.0);
        let rect = view.places.iter().find(|(t, _)| *t == target).unwrap().1;
        let (x, y) = (rect.x + rect.w / 2.0, rect.middle());
        view.press(x, y);
        view.release(x, y)
    }

    #[test]
    fn tries_what_was_typed() {
        let mut view = View::new(true, "fr");
        assert_eq!(view.key(Key::Enter), None);
        typed(&mut view, "mot dé passe");
        view.key(Key::Left);
        view.key(Key::Backspace);
        assert_eq!(view.key(Key::Enter), Some(Action::Try(Asking::Password, "mot dé pase".into())));
        assert_eq!(view.key(Key::Char('x')), None);
        view.wrong("no");
        assert!(view.text.is_empty());
        draw(&mut view, 1440, 900, 1.0);
        assert!(!view.places.iter().any(|(t, _)| *t == Target::Go));
        assert!(!view.moving());
        typed(&mut view, "again");
        assert!(view.moving());
        assert_eq!(click(&mut view, Target::Go), Some(Action::Try(Asking::Password, "again".into())));
    }

    #[test]
    fn a_wrong_recovery_key_stays_to_be_fixed() {
        let mut view = View::new(true, "us");
        assert_eq!(click(&mut view, Target::Switch), None);
        typed(&mut view, "apple pear");
        assert_eq!(view.key(Key::Enter), Some(Action::Try(Asking::Recovery, "apple pear".into())));
        view.wrong("no");
        assert_eq!(view.text.len(), 10);
        view.key(Key::Escape);
        assert_eq!(view.asking, Asking::Password);
        assert!(view.text.is_empty());
    }

    #[test]
    fn disks_without_passwords_only_take_the_recovery_key() {
        let mut view = View::new(false, "us");
        view.key(Key::Escape);
        assert_eq!(view.asking, Asking::Recovery);
        draw(&mut view, 1440, 900, 1.0);
        assert!(!view.places.iter().any(|(t, _)| *t == Target::Switch));
    }

    #[test]
    fn everything_works_from_the_keyboard() {
        let mut view = View::new(true, "us");
        view.key(Key::BackTab);
        view.key(Key::Enter);
        view.key(Key::Char('d'));
        assert_eq!(view.key(Key::Enter), Some(Action::Layout("de")));
        assert_eq!(view.focus, Target::Field);
        for _ in 0..2 {
            view.key(Key::Tab);
        }
        assert_eq!(view.key(Key::Char(' ')), Some(Action::Restart));
        assert_eq!(view.key(Key::Enter), None);
    }

    #[test]
    fn the_pointer_picks_a_layout() {
        let mut view = View::new(true, "us");
        click(&mut view, Target::Keyboard);
        view.scroll(100);
        assert_eq!(click(&mut view, Target::Layout(23)), Some(Action::Layout("jp")));
        click(&mut view, Target::Keyboard);
        assert_eq!(click(&mut view, Target::Restart), None);
        assert!(view.menu.is_none());
        assert_eq!(click(&mut view, Target::ShutDown), Some(Action::ShutDown));
    }

    #[test]
    fn short_layout_names_are_all_different() {
        let names: std::collections::HashSet<_> = layouts().map(|(code, _)| short(code)).collect();
        assert_eq!(names.len(), layouts().count());
    }

    #[test]
    fn wraps_between_words() {
        let text: Vec<char> = "one-two three abcdefghij".chars().collect();
        let lines: Vec<String> =
            wrap(&text, 8.0, |t| t.chars().count() as f32).iter().map(|(a, b)| text[*a..*b].iter().collect()).collect();
        assert_eq!(lines, ["one-two ", "three ", "abcdefgh", "ij"]);
    }

    #[test]
    fn fits_small_and_large_screens() {
        for (width, height, scale) in [(640, 480, 1.0), (1024, 768, 1.0), (3456, 2160, 2.0)] {
            let mut view = View::new(true, "us");
            view.wrong("That password didn't work.");
            draw(&mut view, width, height, scale);
            let screen = Rect::new(0.0, 0.0, width as f32 / scale, height as f32 / scale);
            for (target, r) in &view.places {
                assert!(screen.contains(r.x, r.y) && screen.contains(r.x + r.w - 1.0, r.y + r.h - 1.0), "{target:?} on {width}×{height}");
            }
        }
    }

    #[test]
    #[ignore = "writes pictures to INNOS_PICTURES"]
    fn pictures() {
        let dir = std::env::var("INNOS_PICTURES").unwrap();
        let save = |name: &str, view: &mut View, w, h, scale| draw(view, w, h, scale).pixels.save_png(format!("{dir}/{name}.png")).unwrap();
        let mut view = View::new(true, "us");
        save("empty", &mut view, 1920, 1080, 1.0);
        typed(&mut view, "correct horse battery");
        view.caps_lock = true;
        view.point(800.0, 640.0, true);
        save("typed", &mut view, 1920, 1080, 1.0);
        view.key(Key::Enter);
        save("checking", &mut view, 1920, 1080, 1.0);
        view.wrong("That password didn't work.");
        save("wrong", &mut view, 3024, 1964, 2.0);
        view.activate(Target::Keyboard);
        save("keyboards", &mut view, 1920, 1080, 1.0);
        view.key(Key::Escape);
        view.switch();
        save("recovery-empty", &mut view, 1920, 1080, 1.0);
        typed(&mut view, "stadium-violet-harbor-lantern-pickle-orbit-meadow-quartz");
        view.wrong("“pickel” isn't one of the recovery key words. Check it and try again.");
        view.ring = true;
        view.focus = Target::Switch;
        save("recovery", &mut view, 1920, 1080, 1.0);
        view.leave("Starting…");
        save("done", &mut view, 1024, 768, 1.0);
    }
}
