use innos_look::Color;

use crate::{
    keys::Key,
    paint::{ACCENT, BACKGROUND, Canvas, Face, Fonts, Rect, Type},
    words::{self, COUNT},
};

const LAYOUTS: &str = include_str!("../../../image/keyboards");
const LONGEST: usize = 256;
const COLUMN: f32 = 360.0;
const FIELD: f32 = 44.0;
const LINE: f32 = 20.0;
const GAP: f32 = 20.0;
const BETWEEN: f32 = 8.0;
const WIDE: f32 = 584.0;
const ROWS: usize = 8;
const ROW: f32 = 39.0;
const PICKER: f32 = 88.0;
const SLIDE_SECONDS: f32 = 0.18;
const TRIES: usize = 5;

const TITLE: Type = Type::new(Face::DisplayBold, 28.0);
const TEXT: Type = Type::new(Face::Regular, 14.0);
const LABEL: Type = Type::new(Face::Medium, 14.0);
const NUMBER: Type = Type::new(Face::Medium, 11.0);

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
            field: Color::hex(0x6aa8ff).alpha(0.1),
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
    Field(usize),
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
    missed: usize,
    layout: usize,
    texts: [Vec<char>; COUNT],
    at: usize,
    columns: usize,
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
            missed: 0,
            layout: layouts().position(|(code, _)| code == layout).unwrap_or(0),
            texts: Default::default(),
            at: 0,
            columns: 2,
            caret: 0,
            focus: Target::Field(0),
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
        if self.asking == Asking::Recovery || self.texts[0].is_empty() { 0.0 } else { 1.0 }
    }

    fn fields(&self) -> usize {
        if self.asking == Asking::Password { 1 } else { COUNT }
    }

    fn typed(&self, field: usize) -> String {
        self.texts[field].iter().collect()
    }

    fn ready(&self) -> bool {
        match self.asking {
            Asking::Password => !self.texts[0].is_empty(),
            Asking::Recovery => (0..COUNT).all(|field| self.finished(field)),
        }
    }

    fn finished(&self, field: usize) -> bool {
        let typed = self.typed(field);
        words::known(&typed) || words::completion(&typed).is_some()
    }

    fn complete(&mut self) {
        if self.asking == Asking::Recovery
            && let Some(word) = words::completion(&self.typed(self.at))
        {
            self.texts[self.at] = word.chars().collect();
            self.caret = word.len();
        }
    }

    fn focus_on(&mut self, target: Target) {
        if target != self.focus {
            self.complete();
        }
        if let Target::Field(field) = target
            && field != self.at
        {
            self.at = field;
            self.caret = self.texts[field].len();
        }
        self.focus = target;
    }

    pub fn wrong(&mut self, problem: &str) {
        self.state = State::Ready;
        self.problem = Some(problem.to_owned());
        self.focus = Target::Field(self.at);
        if self.asking == Asking::Password {
            self.missed += 1;
            self.clear();
        }
    }

    fn can_switch(&self) -> bool {
        self.has_password && self.missed >= TRIES
    }

    pub fn leave(&mut self, text: &'static str) {
        self.state = State::Leaving(text);
        self.menu = None;
        self.pointer = None;
        self.clear();
    }

    fn clear(&mut self) {
        self.texts = Default::default();
        (self.at, self.caret) = (0, 0);
    }

    fn submit(&mut self) -> Option<Action> {
        if !self.ready() {
            return None;
        }
        self.complete();
        self.state = State::Checking;
        self.problem = None;
        let typed: Vec<String> = (0..self.fields()).map(|field| self.typed(field)).collect();
        Some(Action::Try(self.asking, typed.join("-")))
    }

    fn switch(&mut self) {
        self.asking = match self.asking {
            Asking::Password => Asking::Recovery,
            Asking::Recovery => Asking::Password,
        };
        self.problem = None;
        self.focus = Target::Field(0);
        self.clear();
    }

    fn open_menu(&mut self) {
        let last = layouts().count().saturating_sub(ROWS);
        self.menu = Some(Menu { at: self.layout, first: self.layout.saturating_sub(ROWS / 2).min(last) });
    }

    fn pick(&mut self, index: usize) -> Option<Action> {
        self.menu = None;
        self.focus = Target::Field(self.at);
        self.layout = index;
        layouts().nth(index).map(|(code, _)| Action::Layout(code))
    }

    fn activate(&mut self, target: Target) -> Option<Action> {
        match target {
            Target::Field(_) | Target::Menu => None,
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
            Key::Enter | Key::Char(' ') if self.focus != Target::Field(self.at) => return self.activate(self.focus),
            Key::Down if self.focus == Target::Keyboard => return self.activate(Target::Keyboard),
            Key::Char(_) | Key::Backspace => self.focus = Target::Field(self.at),
            _ => {}
        }
        if self.focus != Target::Field(self.at) {
            return None;
        }
        if key == Key::Enter && self.ready() {
            return self.submit();
        }
        match self.asking {
            Asking::Password => self.edit(key, LONGEST),
            Asking::Recovery => self.word_key(key),
        }
        None
    }

    fn word_key(&mut self, key: Key) {
        let last = self.texts[self.at].len();
        let to = match key {
            Key::Char(c) if c.is_alphabetic() => {
                for c in c.to_lowercase() {
                    self.edit(Key::Char(c), words::LONGEST);
                }
                return;
            }
            Key::Char(' ' | '-' | ',' | '.') if last > 0 => self.at + 1,
            Key::Char(_) => return,
            Key::Enter => (1..=COUNT).map(|n| (self.at + n) % COUNT).find(|field| !self.finished(*field)).unwrap_or(self.at),
            Key::Backspace | Key::Left if self.caret == 0 => self.at.saturating_sub(1),
            Key::Right if self.caret == last => self.at + 1,
            Key::Up => self.at.checked_sub(self.columns).unwrap_or(self.at),
            Key::Down if self.at + self.columns < COUNT => self.at + self.columns,
            Key::Down => return,
            _ => return self.edit(key, words::LONGEST),
        };
        if to < COUNT {
            self.focus_on(Target::Field(to));
        } else {
            self.complete();
        }
    }

    fn edit(&mut self, key: Key, longest: usize) {
        let text = &mut self.texts[self.at];
        match key {
            Key::Char(c) if text.len() < longest => {
                text.insert(self.caret, c);
                self.caret += 1;
            }
            Key::Backspace if self.caret > 0 => {
                self.caret -= 1;
                text.remove(self.caret);
            }
            Key::Delete if self.caret < text.len() => {
                text.remove(self.caret);
            }
            Key::Clear => {
                text.clear();
                self.caret = 0;
            }
            Key::Left => self.caret = self.caret.saturating_sub(1),
            Key::Right => self.caret = (self.caret + 1).min(text.len()),
            Key::Home => self.caret = 0,
            Key::End => self.caret = text.len(),
            _ => {}
        }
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
        let mut stops: Vec<Target> = (0..self.fields()).map(Target::Field).collect();
        if self.ready() {
            stops.push(Target::Go);
        }
        if self.can_switch() {
            stops.push(Target::Switch);
        }
        stops.extend([Target::Restart, Target::ShutDown, Target::Keyboard]);
        let at = stops.iter().position(|t| *t == self.focus).unwrap_or(0);
        self.focus_on(stops[(at + if forward { 1 } else { stops.len() - 1 }) % stops.len()]);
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
        if visible {
            self.hover(x, y);
        } else {
            self.hover = None;
        }
    }

    pub fn hover(&mut self, x: f32, y: f32) {
        if matches!(self.state, State::Leaving(_)) {
            return;
        }
        self.hover = self.target((x, y));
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
        if let Some(field @ Target::Field(_)) = self.pressed {
            self.focus_on(field);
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
        self.slide = if self.slid() == 0.0 { (self.slide - step).max(0.0) } else { (self.slide + step).min(1.0) };
        self.still = self.slide == self.slid();
        let edge = 24.0 + ((width - 48.0 - 896.0) / 2.0).max(0.0);
        canvas.wordmark(fonts, edge, 42.0);
        let middle = 84.0 + (height - 164.0) / 2.0;
        if let State::Leaving(text) = self.state {
            canvas.centered(fonts, Rect::new(0.0, middle - 10.0, width, 20.0), Type::new(Face::Medium, 16.0), colors.mist, text);
            return;
        }

        match self.asking {
            Asking::Password => self.password(canvas, fonts, middle, time, caret, &colors),
            Asking::Recovery => self.recovery(canvas, fonts, middle, time, caret, &colors),
        }

        let labels = [(Target::Restart, "Restart"), (Target::ShutDown, "Shut down")];
        let widths = labels.map(|(_, label)| fonts.width(LABEL, label) + 24.0);
        let mut x = (width - widths[0] - widths[1] - 8.0) / 2.0;
        for ((target, label), w) in labels.into_iter().zip(widths) {
            self.button(canvas, fonts, target, Rect::new(x, height - 56.0, w, 32.0), label, &colors);
            x += w + 8.0;
        }

        self.keyboard(canvas, fonts, Rect::new(width - edge - PICKER, 24.0, PICKER, 36.0), &colors);
        if let Some((x, y)) = self.pointer {
            canvas.arrow(x, y);
        }
    }

    fn password(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, middle: f32, time: f32, caret: bool, colors: &Colors) {
        let (width, _) = canvas.size();
        let link = if self.can_switch() { GAP + 36.0 } else { 0.0 };
        let left = (width - COLUMN) / 2.0;
        let y = middle - (40.0 + LINE + GAP + FIELD + link) / 2.0;
        let mut y = heading(canvas, fonts, y, "Enter your password", "This unlocks the disk and signs you in.", colors);

        let out = 1.0 - (1.0 - self.slide).powi(3);
        self.field(canvas, fonts, Rect::new(left, y, COLUMN - (FIELD + 8.0) * out, FIELD), caret, colors);
        if self.ready() {
            self.go(canvas, Rect::new(left + COLUMN - FIELD, y, FIELD, FIELD), time, out);
        }
        y += FIELD + GAP;
        y += self.show_problem(canvas, fonts, left, y, COLUMN, colors);

        if self.can_switch() {
            let label = "Use recovery key";
            let w = fonts.width(LABEL, label) + 32.0;
            self.button(canvas, fonts, Target::Switch, Rect::new((width - w) / 2.0, y, w, 36.0), label, colors);
        }
    }

    fn recovery(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, middle: f32, time: f32, caret: bool, colors: &Colors) {
        let (width, height) = canvas.size();
        let short = height < 660.0 && width >= WIDE + 48.0;
        self.columns = if short { 4 } else { 2 };
        let column = if short { WIDE } else { COLUMN };
        let left = (width - column) / 2.0;
        let rows = (COUNT / self.columns) as f32;
        let grid = rows * FIELD + (rows - 1.0) * BETWEEN;
        let total = 40.0 + LINE + GAP + grid + GAP + FIELD;
        let warning = self.problem_lines(fonts, column).map_or(0.0, |(_, lines)| lines.len() as f32 * LINE + 24.0 + GAP);
        let y = (middle - total / 2.0).min(height - 72.0 - total - warning);
        let note = "The 8 words you saved when you set up this computer.";
        let mut y = heading(canvas, fonts, y, "Enter your recovery key", note, colors);

        let w = (column - BETWEEN * (self.columns - 1) as f32) / self.columns as f32;
        for field in 0..COUNT {
            let (row, at) = ((field / self.columns) as f32, (field % self.columns) as f32);
            let rect = Rect::new(left + at * (w + BETWEEN), y + row * (FIELD + BETWEEN), w, FIELD);
            self.word(canvas, fonts, field, rect, caret, colors);
        }
        y += grid + GAP;
        y += self.show_problem(canvas, fonts, left, y, column, colors);

        let mut unlock = Rect::new(left, y, column, FIELD);
        if self.can_switch() {
            let label = "Use password";
            let w = fonts.width(LABEL, label) + 32.0;
            self.button(canvas, fonts, Target::Switch, Rect::new(left, y, w, FIELD), label, colors);
            unlock = Rect::new(left + w + BETWEEN, y, column - w - BETWEEN, FIELD);
        }
        self.unlock(canvas, fonts, unlock, time);
    }

    fn unlock(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, rect: Rect, time: f32) {
        let checking = self.state == State::Checking;
        let ready = self.ready();
        let strength = match (ready, self.hover == Some(Target::Go) && !checking) {
            (false, _) => 0.5,
            (true, true) => 0.9,
            (true, false) => 1.0,
        };
        canvas.block(rect, FIELD / 2.0, BACKGROUND);
        canvas.block(rect, FIELD / 2.0, ACCENT.alpha(strength));
        if checking {
            canvas.spinner(rect.x + rect.w / 2.0, rect.middle(), time);
        } else {
            canvas.centered(fonts, rect, LABEL, Color::WHITE.alpha(if ready { 1.0 } else { 0.5 }), "Unlock");
        }
        if ready {
            self.place(canvas, Target::Go, rect);
        }
    }

    fn problem_lines(&self, fonts: &mut Fonts, width: f32) -> Option<(Vec<char>, Vec<(usize, usize)>)> {
        let text: Vec<char> = self.problem.as_ref()?.chars().collect();
        let lines = wrap(&text, width - 56.0, |text| fonts.width(TEXT, text));
        Some((text, lines))
    }

    /// Returns how much room it took.
    fn show_problem(&self, canvas: &mut Canvas, fonts: &mut Fonts, left: f32, y: f32, width: f32, colors: &Colors) -> f32 {
        let Some((text, lines)) = self.problem_lines(fonts, width) else { return 0.0 };
        let rect = Rect::new(left, y, width, lines.len() as f32 * LINE + 24.0);
        canvas.glass(rect, 16.0, colors.red.alpha(0.1));
        let (x, top) = (left + 16.0, y + 15.0);
        canvas.line(&[(x + 7.0, top + 0.8), (x + 13.2, top + 12.4), (x + 0.8, top + 12.4), (x + 7.0, top + 0.8)], 1.6, colors.red);
        canvas.line(&[(x + 7.0, top + 5.0), (x + 7.0, top + 7.8)], 1.5, colors.red);
        canvas.line(&[(x + 7.0, top + 10.1), (x + 7.0, top + 10.2)], 1.6, colors.red);
        for (i, line) in lines.iter().enumerate() {
            let line: String = text[line.0..line.1].iter().collect();
            canvas.text(fonts, left + 40.0, y + 12.0 + LINE * (i as f32 + 0.5), TEXT, colors.red, line.trim_end());
        }
        rect.h + GAP
    }

    fn frame(&mut self, canvas: &mut Canvas, field: usize, rect: Rect, radius: f32, typo: bool, colors: &Colors) {
        let color = if typo { colors.red } else { ACCENT };
        canvas.glass(rect, radius, colors.field);
        if self.focus == Target::Field(field) && self.state != State::Checking {
            canvas.border(rect, radius, 1.0, color);
            canvas.border(rect.grow(-1.0), radius - 1.0, 3.0, color.alpha(0.5));
        } else if typo {
            canvas.border(rect, radius, 1.0, color);
        }
        self.places.push((Target::Field(field), rect));
    }

    fn word(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, field: usize, rect: Rect, caret: bool, colors: &Colors) {
        let checking = self.state == State::Checking;
        let focused = self.focus == Target::Field(field) && !checking;
        let typed = self.typed(field);
        let fine = if focused { words::possible(&typed) } else { typed.is_empty() || self.finished(field) };
        self.frame(canvas, field, rect, 16.0, !fine, colors);

        canvas.text(fonts, rect.x + 14.0, rect.middle(), NUMBER, colors.mist, &(field + 1).to_string());
        let left = rect.x + 34.0;
        let ink = match (fine, checking) {
            (false, _) => colors.red,
            (true, true) => Color::WHITE.alpha(0.5),
            (true, false) => Color::WHITE,
        };
        let end = left + canvas.text(fonts, left, rect.middle(), TEXT, ink, &typed);
        if let Some(word) = words::completion(&typed) {
            canvas.text(fonts, end, rect.middle(), TEXT, Color::WHITE.alpha(0.35), &word[typed.len()..]);
        }
        if focused && caret {
            let before: String = self.texts[field][..self.caret].iter().collect();
            canvas.block(Rect::new(left + fonts.width(TEXT, &before), rect.middle() - 9.0, 1.5, 18.0), 0.0, Color::WHITE);
        }
    }

    fn field(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, rect: Rect, caret: bool, colors: &Colors) {
        let checking = self.state == State::Checking;
        self.frame(canvas, 0, rect, FIELD / 2.0, false, colors);

        let ink = if checking { Color::WHITE.alpha(0.5) } else { Color::WHITE };
        let caret = caret && self.focus == Target::Field(0) && !checking;
        let left = rect.x + 17.0;
        let mut inner = rect.w - 34.0;
        if self.caps_lock {
            canvas.caps_lock(rect.x + rect.w - 31.0, rect.middle() - 7.0, 14.0, colors.mist);
            inner -= 22.0;
        }
        let mut mark = |x: f32| canvas.block(Rect::new(x, rect.middle() - 9.0, 1.5, 18.0), 0.0, Color::WHITE);
        let count = self.texts[0].len();
        if count == 0 {
            if caret {
                mark(left - 1.5);
            }
            canvas.text(fonts, left, rect.middle(), TEXT, colors.mist, "Password");
        } else {
            let dot = fonts.width(TEXT, "••••••••••") / 10.0;
            let fits = (inner / dot) as usize;
            let first = self.caret.saturating_sub(fits);
            if caret {
                mark(left + (self.caret - first) as f32 * dot);
            }
            canvas.text(fonts, left, rect.middle(), TEXT, ink, &"•".repeat((count - first).min(fits)));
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

        canvas.glass(rect, 18.0, colors.field);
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

fn heading(canvas: &mut Canvas, fonts: &mut Fonts, y: f32, title: &str, note: &str, colors: &Colors) -> f32 {
    let (width, _) = canvas.size();
    canvas.centered(fonts, Rect::new(0.0, y, width, 34.0), TITLE, Color::WHITE, title);
    canvas.centered(fonts, Rect::new(0.0, y + 40.0, width, LINE), TEXT, colors.mist, note);
    y + 40.0 + LINE + GAP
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

    const KEY: &str = "wrongdoer-wronged-wrongful-wrongly-wrongness-wrongdoer-wronged-wrongly";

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
        assert!(view.texts[0].is_empty());
        draw(&mut view, 1440, 900, 1.0);
        assert!(!view.places.iter().any(|(t, _)| *t == Target::Go));
        assert!(!view.moving());
        typed(&mut view, "again");
        assert!(view.moving());
        assert_eq!(click(&mut view, Target::Go), Some(Action::Try(Asking::Password, "again".into())));
    }

    fn miss(view: &mut View, times: usize) {
        for _ in 0..times {
            typed(view, "nope");
            view.key(Key::Enter);
            view.wrong("That password didn't work.");
        }
    }

    #[test]
    fn the_recovery_key_is_offered_after_five_wrong_passwords() {
        let mut view = View::new(true, "us");
        let offered = |view: &mut View| {
            draw(view, 1440, 900, 1.0);
            view.places.iter().any(|(t, _)| *t == Target::Switch)
        };
        miss(&mut view, 4);
        assert!(!offered(&mut view));
        view.key(Key::Tab);
        assert_eq!(view.focus, Target::Restart);
        miss(&mut view, 1);
        assert!(offered(&mut view));
        view.key(Key::Tab);
        assert_eq!(view.focus, Target::Switch);
        view.key(Key::Enter);
        assert_eq!(view.asking, Asking::Recovery);
        view.key(Key::Escape);
        assert!(offered(&mut view));
    }

    #[test]
    fn a_wrong_recovery_key_stays_to_be_fixed() {
        let mut view = View::new(true, "us");
        miss(&mut view, TRIES);
        assert_eq!(click(&mut view, Target::Switch), None);
        typed(&mut view, KEY);
        assert_eq!(view.key(Key::Enter), Some(Action::Try(Asking::Recovery, KEY.into())));
        view.wrong("no");
        assert_eq!(view.typed(0), "wrongdoer");
        assert!(view.ready());
        view.key(Key::Escape);
        assert_eq!(view.asking, Asking::Password);
        assert!(view.texts.iter().all(Vec::is_empty));
    }

    #[test]
    fn words_finish_themselves_and_move_on() {
        let mut view = View::new(false, "us");
        typed(&mut view, "WRONGDO  wrongly, ");
        assert_eq!((view.typed(0), view.typed(1), view.at), ("wrongdoer".into(), "wrongly".into(), 2));
        view.key(Key::Backspace);
        assert_eq!((view.at, view.caret), (1, 7));
        view.key(Key::Up);
        assert_eq!(view.at, 1);
        view.key(Key::Down);
        assert_eq!(view.at, 3);
    }

    #[test]
    fn enter_goes_to_the_word_that_needs_fixing() {
        let mut view = View::new(false, "us");
        typed(&mut view, &KEY.replacen("wrongful", "wrongfxl", 1));
        assert_eq!(view.at, 7);
        assert_eq!(view.key(Key::Enter), None);
        assert_eq!(view.at, 2);
        view.key(Key::Clear);
        typed(&mut view, "wrongful");
        assert_eq!(click(&mut view, Target::Go), Some(Action::Try(Asking::Recovery, KEY.into())));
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
        assert_eq!(view.focus, Target::Field(0));
        view.key(Key::Tab);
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
            miss(&mut view, TRIES);
            let screen = Rect::new(0.0, 0.0, width as f32 / scale, height as f32 / scale);
            for recovery in [false, true] {
                if recovery {
                    view.switch();
                    typed(&mut view, KEY);
                    view.wrong("That recovery key didn't work.");
                }
                draw(&mut view, width, height, scale);
                for (i, (target, r)) in view.places.iter().enumerate() {
                    assert!(screen.contains(r.x, r.y) && screen.contains(r.x + r.w - 1.0, r.y + r.h - 1.0), "{target:?} on {width}×{height}");
                    for (other, o) in &view.places[i + 1..] {
                        let apart = r.x + r.w <= o.x || o.x + o.w <= r.x || r.y + r.h <= o.y || o.y + o.h <= r.y;
                        assert!(apart, "{target:?} is over {other:?} on {width}×{height}");
                    }
                }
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
        miss(&mut view, TRIES - 1);
        save("recovery-offered", &mut view, 1920, 1080, 1.0);
        view.activate(Target::Keyboard);
        save("keyboards", &mut view, 1920, 1080, 1.0);
        view.key(Key::Escape);
        view.switch();
        save("recovery-empty", &mut view, 1920, 1080, 1.0);
        typed(&mut view, "stadium-violet-harbxr-wrongly-wrongdo");
        save("recovery-typing", &mut view, 1920, 1080, 1.0);
        view.clear();
        typed(&mut view, KEY);
        save("recovery-ready", &mut view, 1920, 1080, 1.0);
        view.wrong("That recovery key didn't work.");
        save("recovery-wrong", &mut view, 1920, 1080, 1.0);
        save("recovery-small", &mut view, 640, 480, 1.0);
        view.leave("Starting…");
        save("done", &mut view, 1024, 768, 1.0);
    }
}
