use std::{cell::RefCell, rc::Rc};

use futures::{StreamExt, channel::mpsc};
use gpui::{
    App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, Font, FontStyle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollDelta, ScrollEvent, ShapedLine, SharedString,
    StrikethroughStyle, Styled, TextAlign, TextInputAction, TextRun, UnderlineStyle, Window, canvas, div, fill, point, px, size,
};
use libghostty_vt::{
    Terminal,
    color::Rgb,
    effect,
    fmt::{Format, Formatter},
    key::{self, Key},
    mode::Mode,
    mouse,
    point::{Coordinate, Point as GridPoint},
    render::{CellIterator, RenderState, RowIterator},
    selection::gesture::{DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent},
    terminal::ScrollViewport,
};

use super::{Link, PtyEvent};
use crate::{MONO, color::Color, theme::Theme, typing::Typing};

const FONT_SIZE: f32 = 13.5;
const LINE: f32 = 1.3;
const PAD: f32 = 10.0;
const SCROLLBACK: usize = 10_000;

struct Effects {
    link: Rc<RefCell<Option<Link>>>,
    size: (u16, u16, u32, u32),
}

impl effect::OnPtyWrite for Effects {
    fn on_pty_write(&mut self, _: &Terminal<'_>, data: &[u8]) {
        if let Some(link) = self.link.borrow().as_ref() {
            link.write(data);
        }
    }
}

impl effect::OnSize for Effects {
    fn on_size(&mut self, _: &Terminal<'_>) -> Option<libghostty_vt::report::SizeReportSize> {
        let (cols, rows, cell_width, cell_height) = self.size;
        Some(libghostty_vt::report::SizeReportSize { rows, columns: cols, cell_width, cell_height })
    }
}

impl effect::OnDeviceAttributes for Effects {
    fn on_device_attributes(&mut self, _: &Terminal<'_>) -> Option<effect::DeviceAttributes> {
        Some(effect::DeviceAttributes {
            primary: effect::PrimaryDeviceAttributes::new(
                effect::ConformanceLevel::VT220,
                &[effect::DeviceAttributeFeature::COLUMNS_132, effect::DeviceAttributeFeature::ANSI_COLOR],
            ),
            secondary: effect::SecondaryDeviceAttributes {
                device_type: effect::DeviceType::VT220,
                firmware_version: 1,
                rom_cartridge: 0,
            },
            tertiary: effect::TertiaryDeviceAttributes::default(),
        })
    }
}

impl effect::OnXtversion for Effects {
    fn on_xtversion<'t>(&mut self, _: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(b"innos")
    }
}

struct Selecting {
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    release: ReleaseEvent<'static>,
    drag: DragEvent<'static>,
    started: web_time::Instant,
    held: bool,
}

pub struct TermView {
    focus: FocusHandle,
    typing: Entity<Typing>,
    terminal: Terminal<'static>,
    render: RenderState<'static>,
    rows_it: RowIterator<'static>,
    cells_it: CellIterator<'static>,
    keys: key::Encoder<'static>,
    key: key::Event<'static>,
    mouse: mouse::Encoder<'static>,
    mouse_event: mouse::Event<'static>,
    selecting: Selecting,
    link: Rc<RefCell<Option<Link>>>,
    grid: (u16, u16),
    cell: gpui::Size<Pixels>,
    origin: Point<Pixels>,
    pub process: Option<SharedString>,
    pub ended: Option<SharedString>,
    scheme: Option<(Color, Color, Color)>,
    events: Option<gpui::Task<()>>,
    /// Held down from the row of keys on a phone, until the next key.
    pub holding: Modifiers,
    scrolled: f32,
}

pub enum TermEvent {
    Process,
    Ended,
    Holding,
}

impl gpui::EventEmitter<TermEvent> for TermView {}

impl Focusable for TermView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn rgb(color: Color) -> Rgb {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb { r: byte(color.r), g: byte(color.g), b: byte(color.b) }
}

fn hsla(color: Rgb) -> Hsla {
    gpui::rgb((u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)).into()
}

impl TermView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let link = Rc::new(RefCell::new(None));
        let mut terminal = Terminal::new(80, 24).expect("terminal");
        let _ = terminal.set_scrollback_max_lines(SCROLLBACK);
        let _ = terminal.set_terminfo_name(&b"xterm-256color"[..]);
        let effects = Effects { link: link.clone(), size: (80, 24, 8, 16) };
        if let Ok(registered) = terminal.register_effects(effects) {
            let _ = registered
                .with_on_pty_write()
                .and_then(|e| e.with_on_size())
                .and_then(|e| e.with_on_device_attributes())
                .and_then(|e| e.with_on_xtversion());
        }
        let mut press = PressEvent::new().expect("selection");
        let _ = press.set_repeat_interval(std::time::Duration::from_millis(500));
        let this = cx.entity().downgrade();
        let typing = Typing::new(
            TextInputAction::Enter,
            move |deleted, text, _, cx| {
                let _ = this.update(cx, |this, cx| this.type_text(deleted, text, cx));
            },
            cx,
        );
        let this = cx.entity().downgrade();
        typing.update(cx, |typing, _| {
            typing.on_paste(move |text, _, cx| {
                let _ = this.update(cx, |this, _| this.paste_text(text));
            })
        });
        Self {
            focus: cx.focus_handle(),
            typing,
            terminal,
            render: RenderState::new().expect("render state"),
            rows_it: RowIterator::new().expect("rows"),
            cells_it: CellIterator::new().expect("cells"),
            keys: key::Encoder::new().expect("keys"),
            key: key::Event::new().expect("key"),
            mouse: mouse::Encoder::new().expect("mouse"),
            mouse_event: mouse::Event::new().expect("mouse"),
            selecting: Selecting {
                gesture: Gesture::new().expect("gesture"),
                press,
                release: ReleaseEvent::new().expect("release"),
                drag: DragEvent::new().expect("drag"),
                started: web_time::Instant::now(),
                held: false,
            },
            link,
            grid: (0, 0),
            cell: size(px(8.), px(16.)),
            origin: point(px(0.), px(0.)),
            process: None,
            ended: None,
            scheme: None,
            events: None,
            holding: Modifiers::default(),
            scrolled: 0.,
        }
    }

    pub fn listen(&mut self, link: Link, mut receiver: mpsc::UnboundedReceiver<PtyEvent>, cx: &mut Context<Self>) {
        if self.grid.0 > 0 {
            link.resize(self.grid.0, self.grid.1);
        }
        if let Some(old) = self.link.borrow_mut().replace(link) {
            old.close();
        }
        self.ended = None;
        self.events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.next().await {
                let mut batch = vec![event];
                while let Ok(more) = receiver.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |this, cx| this.receive(batch, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub fn fail(&mut self, reason: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.link.borrow_mut().take();
        self.ended = Some(reason.into());
        cx.emit(TermEvent::Ended);
        cx.notify();
    }

    /// Forgets the screen and scrollback, so a server's replay doesn't draw it twice.
    pub fn reset(&mut self) {
        self.terminal.reset();
        self.scheme = None;
    }


    pub fn grid(&self) -> Option<(u16, u16)> {
        (self.grid.0 > 0).then_some(self.grid)
    }

    pub fn close(&mut self) {
        if let Some(link) = self.link.borrow_mut().take() {
            link.close();
        }
    }

    fn send(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if let Some(link) = self.link.borrow().as_ref() {
            link.write(data);
        }
    }

    fn receive(&mut self, batch: Vec<PtyEvent>, cx: &mut Context<Self>) {
        for event in batch {
            match event {
                PtyEvent::Output(data) => self.terminal.vt_write(&data),
                PtyEvent::Exit(code) => {
                    self.link.borrow_mut().take();
                    self.ended = Some(if code == 0 {
                        "The shell exited.".into()
                    } else {
                        format!("The shell exited with code {code}.").into()
                    });
                    cx.emit(TermEvent::Ended);
                }
                PtyEvent::Lost(reason) => {
                    self.link.borrow_mut().take();
                    self.ended = Some(reason.into());
                    cx.emit(TermEvent::Ended);
                }
                PtyEvent::Process(name) => {
                    self.process = Some(name.into());
                    cx.emit(TermEvent::Process);
                }
            }
        }
        cx.notify();
    }

    fn colors(&mut self, theme: &Theme) {
        let scheme = (theme.foreground, theme.sheet, theme.primary);
        if self.scheme == Some(scheme) {
            return;
        }
        self.scheme = Some(scheme);
        let _ = self
            .terminal
            .set_default_fg_color(Some(rgb(scheme.0)))
            .and_then(|t| t.set_default_bg_color(Some(rgb(scheme.1))))
            .and_then(|t| t.set_default_cursor_color(Some(rgb(scheme.2))));
    }

    fn fit(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        let font = font(false, false);
        let font_size = px(FONT_SIZE);
        let text = window.text_system();
        let id = text.resolve_font(&font);
        let width = text.advance(id, font_size, 'm').map(|s| s.width).unwrap_or(px(8.));
        self.cell = size(width, px((FONT_SIZE * LINE).round()));
        self.origin = point(bounds.origin.x + px(PAD), bounds.origin.y + px(PAD));
        let inner = (bounds.size.width - px(PAD * 2.), bounds.size.height - px(PAD * 2.));
        let cols = (inner.0 / self.cell.width).floor().clamp(10., 1000.) as u16;
        let rows = (inner.1 / self.cell.height).floor().clamp(3., 500.) as u16;
        if (cols, rows) == self.grid {
            return;
        }
        self.grid = (cols, rows);
        let (cw, ch) = (f32::from(self.cell.width) as u32, f32::from(self.cell.height) as u32);
        let _ = self.terminal.resize(cols, rows, cw, ch);
        if let Ok(effects) = self.terminal.effect_handler_mut::<Effects>() {
            effects.size = (cols, rows, cw, ch);
        }
        if let Some(link) = self.link.borrow().as_ref() {
            link.resize(cols, rows);
        }
    }

    fn frame(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> Frame {
        self.colors(cx.global::<Theme>());
        self.fit(bounds, window);
        let mut frame = Frame { cell: self.cell, origin: self.origin, ..Frame::default() };
        let Ok(snapshot) = self.render.update(&self.terminal) else {
            return frame;
        };
        let Ok(colors) = snapshot.colors() else {
            return frame;
        };
        frame.background = hsla(colors.background);
        frame.focused = self.focus.is_focused(window);
        if let Ok(cursor) = snapshot.cursor()
            && cursor.visible
            && let Some(at) = cursor.viewport
        {
            let color = hsla(colors.cursor.unwrap_or(colors.foreground));
            frame.cursor = Some((usize::from(at.x), usize::from(at.y), color));
        }
        let block = frame.cursor.filter(|_| frame.focused).map(|(x, y, _)| (x, y));
        let font_size = px(FONT_SIZE);
        let mut text = String::new();
        let mut cell_text = String::new();
        let Ok(mut rows) = self.rows_it.update(&snapshot) else {
            return frame;
        };
        let mut y = 0usize;
        while let Some(row) = rows.next() {
            let Ok(mut cells) = self.cells_it.update(row) else { break };
            text.clear();
            let mut runs: Vec<TextRun> = Vec::new();
            let mut x = 0usize;
            while let Some(cell) = cells.next() {
                let selected = cell.is_selected().unwrap_or(false);
                let mut fg = cell.fg_color().ok().flatten().unwrap_or(colors.foreground);
                let explicit_bg = cell.bg_color().ok().flatten();
                let mut bg = explicit_bg.unwrap_or(colors.background);
                let mut has_bg = explicit_bg.is_some();
                let (mut bold, mut italic, mut underline, mut strike, mut faint) = (false, false, false, false, false);
                if cell.has_styling().unwrap_or(false)
                    && let Ok(style) = cell.style()
                {
                    if style.inverse {
                        std::mem::swap(&mut fg, &mut bg);
                        has_bg = true;
                    }
                    bold = style.bold;
                    italic = style.italic;
                    faint = style.faint;
                    underline = !matches!(style.underline, libghostty_vt::style::Underline::None);
                    strike = style.strikethrough;
                    if style.invisible {
                        fg = bg;
                    }
                }
                if selected {
                    std::mem::swap(&mut fg, &mut bg);
                    has_bg = true;
                }
                if has_bg {
                    let color = hsla(bg);
                    match frame.quads.last_mut() {
                        Some(last) if last.1 == y && last.0 + last.2 == x && last.3 == color => last.2 += 1,
                        _ => frame.quads.push((x, y, 1, color)),
                    }
                }
                cell_text.clear();
                if cell.graphemes_len().unwrap_or(0) > 0 {
                    let _ = cell.graphemes_utf8(&mut cell_text);
                }
                if cell_text.is_empty() {
                    cell_text.push(' ');
                }
                let mut color = hsla(fg);
                if faint {
                    color.a *= 0.6;
                }
                if block == Some((x, y)) {
                    color = hsla(colors.background);
                }
                let run = TextRun {
                    len: cell_text.len(),
                    font: font(bold, italic),
                    color,
                    background_color: None,
                    underline: underline.then(|| UnderlineStyle { color: Some(color), thickness: px(1.), wavy: false }),
                    strikethrough: strike.then(|| StrikethroughStyle { color: Some(color), thickness: px(1.) }),
                };
                match runs.last_mut() {
                    Some(last)
                        if last.font == run.font
                            && last.color == run.color
                            && last.underline == run.underline
                            && last.strikethrough == run.strikethrough =>
                    {
                        last.len += run.len
                    }
                    _ => runs.push(run),
                }
                text.push_str(&cell_text);
                x += 1;
            }
            if !text.trim_end().is_empty() {
                let shaped =
                    window.text_system().shape_line(text.clone().into(), font_size, &runs, Some(self.cell.width));
                frame.lines.push((y, shaped));
            }
            y += 1;
        }
        let _ = snapshot.clean();
        frame
    }

    fn grid_point(&self, position: Point<Pixels>) -> GridPoint {
        let x = ((position.x - self.origin.x) / self.cell.width).floor().clamp(0., f32::from(self.grid.0)) as u16;
        let y = ((position.y - self.origin.y) / self.cell.height).floor().clamp(0., f32::from(self.grid.1)) as u32;
        GridPoint::Viewport(Coordinate { x: x.min(self.grid.0.saturating_sub(1)), y: y.min(u32::from(self.grid.1.saturating_sub(1))) })
    }

    fn relative(&self, position: Point<Pixels>) -> (f32, f32) {
        let x = f32::from(position.x - self.origin.x + px(PAD));
        let y = f32::from(position.y - self.origin.y + px(PAD));
        (x, y)
    }

    fn tracking(&self, modifiers: &Modifiers) -> bool {
        self.terminal.is_mouse_tracking().unwrap_or(false) && !modifiers.shift
    }

    fn prepare_mouse(&mut self, position: Point<Pixels>, modifiers: &Modifiers, pressed: bool) {
        let (x, y) = self.relative(position);
        let (cw, ch) = (f32::from(self.cell.width) as u32, f32::from(self.cell.height) as u32);
        self.mouse_event.set_mods(mods(modifiers)).set_position(mouse::Position { x, y });
        let _ = self
            .mouse
            .set_options_from_terminal(&self.terminal)
            .set_size(mouse::EncoderSize {
                screen_width: u32::from(self.grid.0) * cw + PAD as u32 * 2,
                screen_height: u32::from(self.grid.1) * ch + PAD as u32 * 2,
                cell_width: cw,
                cell_height: ch,
                padding_top: PAD as u32,
                padding_bottom: PAD as u32,
                padding_left: PAD as u32,
                padding_right: PAD as u32,
            })
            .map(|m| m.set_any_button_pressed(pressed).set_track_last_cell(true));
    }

    fn encode_mouse(&mut self, action: mouse::Action, button: Option<mouse::Button>) {
        let mut out = Vec::new();
        self.mouse_event.set_action(action).set_button(button);
        if self.mouse.encode_to_vec(&self.mouse_event, &mut out).is_ok() {
            self.send(&out);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let button = match event.button {
            MouseButton::Left => mouse::Button::Left,
            MouseButton::Right => mouse::Button::Right,
            MouseButton::Middle => mouse::Button::Middle,
            _ => return,
        };
        if self.tracking(&event.modifiers) {
            self.prepare_mouse(event.position, &event.modifiers, true);
            self.encode_mouse(mouse::Action::Press, Some(button));
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let point = self.grid_point(event.position);
        let (x, y) = self.relative(event.position);
        let width = f64::from(f32::from(self.cell.width));
        let elapsed = self.selecting.started.elapsed();
        let Ok(grid_ref) = self.terminal.grid_ref(point) else { return };
        let selection = self
            .selecting
            .press
            .set_repeat_distance(width)
            .and_then(|p| p.set_time(elapsed))
            .and_then(|p| p.set_position(x.into(), y.into()))
            .and_then(|p| p.apply(&mut self.selecting.gesture, &self.terminal, grid_ref));
        if let Ok(selection) = selection {
            let _ = self.terminal.set_selection(selection);
        }
        self.selecting.held = true;
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.tracking(&event.modifiers) {
            let held = event.pressed_button.and_then(|b| match b {
                MouseButton::Left => Some(mouse::Button::Left),
                MouseButton::Right => Some(mouse::Button::Right),
                MouseButton::Middle => Some(mouse::Button::Middle),
                _ => None,
            });
            self.prepare_mouse(event.position, &event.modifiers, held.is_some());
            self.encode_mouse(mouse::Action::Motion, held);
            return;
        }
        if !self.selecting.held || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let point = self.grid_point(event.position);
        let (x, y) = self.relative(event.position);
        let geometry = Geometry {
            columns: self.grid.0.into(),
            cell_width: f32::from(self.cell.width) as u32,
            padding_left: PAD as u32,
            screen_height: (u32::from(self.grid.1) * f32::from(self.cell.height) as u32) + PAD as u32 * 2,
        };
        let rectangle = event.modifiers.alt;
        let Ok(grid_ref) = self.terminal.grid_ref(point) else { return };
        let selection = self
            .selecting
            .drag
            .set_rectangle(rectangle)
            .and_then(|d| d.set_position(x.into(), y.into()))
            .and_then(|d| d.apply(&mut self.selecting.gesture, &self.terminal, grid_ref, geometry));
        if let Ok(selection) = selection {
            let _ = self.terminal.set_selection(selection);
        }
        cx.notify();
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.button == MouseButton::Left && self.focus.is_focused(window) {
            window.request_virtual_keyboard();
        }
        if self.selecting.held {
            self.selecting.held = false;
            let grid_ref = self.terminal.grid_ref(self.grid_point(event.position)).ok();
            let _ = self.selecting.release.apply(&mut self.selecting.gesture, &self.terminal, grid_ref);
            cx.notify();
            return;
        }
        if self.tracking(&event.modifiers) {
            let button = match event.button {
                MouseButton::Left => mouse::Button::Left,
                MouseButton::Right => mouse::Button::Right,
                MouseButton::Middle => mouse::Button::Middle,
                _ => return,
            };
            self.prepare_mouse(event.position, &event.modifiers, false);
            self.encode_mouse(mouse::Action::Release, Some(button));
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let lines = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / f32::from(self.cell.height),
        };
        self.scrolled += lines;
        let lines = self.scrolled.trunc();
        if lines == 0. {
            return;
        }
        self.scrolled -= lines;
        if self.tracking(&event.modifiers) {
            self.prepare_mouse(event.position, &event.modifiers, false);
            let button = if lines > 0. { mouse::Button::Four } else { mouse::Button::Five };
            for _ in 0..(lines.abs() as usize).min(10) {
                self.encode_mouse(mouse::Action::Press, Some(button));
                self.encode_mouse(mouse::Action::Release, Some(button));
            }
            return;
        }
        let _ = self.terminal.scroll_viewport(ScrollViewport::Delta(-(lines as isize)));
        cx.notify();
    }

    pub fn selected_text(&self) -> Option<String> {
        let selection = self.terminal.selection().ok().flatten()?;
        let mut formatter = Formatter::new(&self.terminal).ok()?;
        formatter
            .set_format(Format::Plain)
            .and_then(|f| f.set_trim(true))
            .and_then(|f| f.set_selection(Some(selection)))
            .ok()?;
        let bytes = formatter.format_alloc(None).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned()).filter(|t| !t.is_empty())
    }

    fn paste_text(&mut self, text: &str) {
        let bracketed = self.terminal.mode(Mode::BRACKETED_PASTE).unwrap_or(false);
        let mut data = text.replace("\r\n", "\r").replace('\n', "\r").into_bytes();
        let mut out = vec![0u8; data.len() + 16];
        match libghostty_vt::paste::encode(&mut data, bracketed, &mut out) {
            Ok(written) => self.send(&out[..written]),
            Err(_) => self.send(text.as_bytes()),
        }
        let _ = self.terminal.scroll_viewport(ScrollViewport::Bottom);
    }

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text);
            return;
        }
        let read = cx.read_from_clipboard_async();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Some(item)) = read.await else { return };
            let Some(text) = item.text() else { return };
            let _ = this.update(cx, |this, _| this.paste_text(&text));
        })
        .detach();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        let name = keystroke.key.as_str();
        let clipboard = (m.platform && !m.control && !m.alt) || (m.control && m.shift && !m.platform);
        if clipboard && name == "c" {
            self.copy(cx);
            cx.stop_propagation();
            return;
        }
        if clipboard && name == "v" {
            // Browsers send what's pasted to `typing`, as long as they get the shortcut.
            if cfg!(target_family = "wasm") {
                return;
            }
            self.paste(window, cx);
            cx.stop_propagation();
            return;
        }
        if m.platform {
            return;
        }
        if self.press(name, m, keystroke.key_char.clone(), event.is_held, cx) {
            cx.stop_propagation();
        }
    }

    /// Sends a key press as the shell expects it, if it's a key terminals know.
    fn press(&mut self, name: &str, m: &Modifiers, typed: Option<String>, held: bool, cx: &mut Context<Self>) -> bool {
        let Some((key, unshifted)) = key_of(name) else { return false };
        let mut mods = mods(m);
        let typed = typed.filter(|_| !m.control);
        let mut consumed = key::Mods::empty();
        if typed.is_some() && m.shift {
            consumed |= key::Mods::SHIFT;
        }
        if typed.is_some() && m.alt && typed.as_deref() != Some(name) {
            consumed |= key::Mods::ALT;
            mods.remove(key::Mods::ALT);
        }
        self.key
            .set_action(if held { key::Action::Repeat } else { key::Action::Press })
            .set_key(key)
            .set_mods(mods)
            .set_consumed_mods(consumed)
            .set_unshifted_codepoint(unshifted)
            .set_utf8(typed.clone());
        let mut out = Vec::new();
        let _ = self.keys.set_options_from_terminal(&self.terminal).encode_to_vec(&self.key, &mut out);
        if out.is_empty()
            && let Some(text) = typed
        {
            out.extend_from_slice(text.as_bytes());
        }
        if !out.is_empty() {
            let _ = self.terminal.set_selection(None);
            let _ = self.terminal.scroll_viewport(ScrollViewport::Bottom);
            self.send(&out);
            cx.notify();
        }
        true
    }

    /// Presses a key phones don't have, along with any that are being held.
    pub fn tap(&mut self, name: &str, cx: &mut Context<Self>) {
        let held = self.let_go(cx);
        let typed = (name.chars().count() == 1).then(|| name.to_owned());
        self.press_holding(name, held, typed, cx);
    }

    fn press_holding(&mut self, name: &str, mut held: Modifiers, typed: Option<String>, cx: &mut Context<Self>) -> bool {
        if held.alt && typed.is_some() {
            held.alt = false;
            self.send(b"\x1b");
        }
        self.press(name, &held, typed, false, cx)
    }

    /// Holds a modifier until the next key, or lets it go again.
    pub fn hold(&mut self, change: impl FnOnce(&mut Modifiers), cx: &mut Context<Self>) {
        change(&mut self.holding);
        cx.emit(TermEvent::Holding);
    }

    fn let_go(&mut self, cx: &mut Context<Self>) -> Modifiers {
        let held = std::mem::take(&mut self.holding);
        if held.modified() {
            cx.emit(TermEvent::Holding);
        }
        held
    }

    pub fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Sends what a phone's keyboard typed.
    fn type_text(&mut self, deleted: usize, text: &str, cx: &mut Context<Self>) {
        if self.holding.modified() {
            let held = self.let_go(cx);
            let mut typed = text.chars();
            let (name, character) = match (deleted, typed.next(), typed.next()) {
                (0, Some('\n'), None) => ("enter", None),
                (0, Some(' '), None) => ("space", Some(text)),
                (0, Some(_), None) => (text, Some(text)),
                (1, None, None) => ("backspace", None),
                _ => ("", None),
            };
            if !name.is_empty() && self.press_holding(name, held, character.map(str::to_owned), cx) {
                return;
            }
        }
        let mut out = vec![0x7f; deleted];
        out.extend(text.replace('\n', "\r").bytes());
        let _ = self.terminal.set_selection(None);
        let _ = self.terminal.scroll_viewport(ScrollViewport::Bottom);
        self.send(&out);
        cx.notify();
    }
}

fn font(bold: bool, italic: bool) -> Font {
    Font {
        family: MONO.into(),
        weight: if bold { FontWeight::BOLD } else { FontWeight::NORMAL },
        style: if italic { FontStyle::Italic } else { FontStyle::Normal },
        ..gpui::font(MONO)
    }
}

fn mods(m: &Modifiers) -> key::Mods {
    let mut mods = key::Mods::empty();
    if m.shift {
        mods |= key::Mods::SHIFT;
    }
    if m.control {
        mods |= key::Mods::CTRL;
    }
    if m.alt {
        mods |= key::Mods::ALT;
    }
    if m.platform {
        mods |= key::Mods::SUPER;
    }
    mods
}

fn key_of(name: &str) -> Option<(Key, char)> {
    let single = |c: char| -> Option<Key> {
        Some(match c {
            'a' => Key::A, 'b' => Key::B, 'c' => Key::C, 'd' => Key::D, 'e' => Key::E, 'f' => Key::F,
            'g' => Key::G, 'h' => Key::H, 'i' => Key::I, 'j' => Key::J, 'k' => Key::K, 'l' => Key::L,
            'm' => Key::M, 'n' => Key::N, 'o' => Key::O, 'p' => Key::P, 'q' => Key::Q, 'r' => Key::R,
            's' => Key::S, 't' => Key::T, 'u' => Key::U, 'v' => Key::V, 'w' => Key::W, 'x' => Key::X,
            'y' => Key::Y, 'z' => Key::Z,
            '0' => Key::Digit0, '1' => Key::Digit1, '2' => Key::Digit2, '3' => Key::Digit3, '4' => Key::Digit4,
            '5' => Key::Digit5, '6' => Key::Digit6, '7' => Key::Digit7, '8' => Key::Digit8, '9' => Key::Digit9,
            '-' => Key::Minus, '=' => Key::Equal, '[' => Key::BracketLeft, ']' => Key::BracketRight,
            '\\' => Key::Backslash, ';' => Key::Semicolon, '\'' => Key::Quote, ',' => Key::Comma,
            '.' => Key::Period, '/' => Key::Slash, '`' => Key::Backquote,
            _ => return None,
        })
    };
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let lower = c.to_ascii_lowercase();
        return Some((single(lower).unwrap_or(Key::Unidentified), lower));
    }
    let key = match name {
        "space" => return Some((Key::Space, ' ')),
        "enter" => Key::Enter,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "escape" => Key::Escape,
        "up" => Key::ArrowUp,
        "down" => Key::ArrowDown,
        "left" => Key::ArrowLeft,
        "right" => Key::ArrowRight,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "f1" => Key::F1, "f2" => Key::F2, "f3" => Key::F3, "f4" => Key::F4, "f5" => Key::F5, "f6" => Key::F6,
        "f7" => Key::F7, "f8" => Key::F8, "f9" => Key::F9, "f10" => Key::F10, "f11" => Key::F11, "f12" => Key::F12,
        _ => return None,
    };
    Some((key, '\0'))
}

#[derive(Default)]
struct Frame {
    background: Hsla,
    cell: gpui::Size<Pixels>,
    origin: Point<Pixels>,
    quads: Vec<(usize, usize, usize, Hsla)>,
    lines: Vec<(usize, ShapedLine)>,
    cursor: Option<(usize, usize, Hsla)>,
    focused: bool,
}

impl Frame {
    fn at(&self, x: usize, y: usize) -> Point<Pixels> {
        point(self.origin.x + self.cell.width * x as f32, self.origin.y + self.cell.height * y as f32)
    }

    fn paint(self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        window.paint_quad(fill(bounds, self.background).corner_radii(px(14.)));
        for (x, y, width, color) in &self.quads {
            window.paint_quad(fill(
                Bounds::new(self.at(*x, *y), size(self.cell.width * *width as f32, self.cell.height)),
                *color,
            ));
        }
        if let Some((x, y, color)) = self.cursor {
            let at = self.at(x, y);
            if self.focused {
                window.paint_quad(fill(Bounds::new(at, self.cell), color));
            } else {
                window.paint_quad(gpui::outline(Bounds::new(at, self.cell), color, gpui::BorderStyle::Solid));
            }
        }
        for (y, line) in &self.lines {
            let _ = line.paint(self.at(0, *y), self.cell.height, TextAlign::Left, None, window, cx);
        }
    }
}

impl Render for TermView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let theme = cx.global::<Theme>();
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .rounded(px(14.))
            .bg(theme.sheet)
            .cursor_text()
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll))
            .child(
                canvas(
                    move |bounds, window, cx| entity.update(cx, |this, cx| this.frame(bounds, window, cx)),
                    |bounds, frame, window, cx| frame.paint(bounds, window, cx),
                )
                .size_full(),
            )
            .relative()
            .child(Typing::area(&self.typing, &self.focus))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{Entity, TestAppContext};

    use super::*;
    use crate::term::{Events, PtyLink};

    #[derive(Default)]
    struct Recorded {
        written: RefCell<Vec<u8>>,
        sizes: RefCell<Vec<(u16, u16)>>,
    }

    struct Recorder(Rc<Recorded>);

    impl PtyLink for Recorder {
        fn write(&self, data: &[u8]) {
            self.0.written.borrow_mut().extend_from_slice(data);
        }

        fn resize(&self, cols: u16, rows: u16) {
            self.0.sizes.borrow_mut().push((cols, rows));
        }

        fn close(&self) {}
    }

    fn open(cx: &mut TestAppContext) -> (Entity<TermView>, &mut gpui::VisualTestContext, Rc<Recorded>, Events) {
        cx.update(|cx| crate::theme::set(crate::Theme::new(crate::Accent::INNDIGO, true), cx));
        let (view, cx) = cx.add_window_view(|_, cx| TermView::new(cx));
        let recorded = Rc::new(Recorded::default());
        let (sender, receiver) = mpsc::unbounded();
        let link: Link = Rc::new(Recorder(recorded.clone()));
        view.update(cx, |view, cx| view.listen(link, receiver, cx));
        let focus = view.read_with(cx, |view, _| view.focus.clone());
        cx.update(|window, cx| window.focus(&focus, cx));
        cx.run_until_parked();
        (view, cx, recorded, sender)
    }

    #[gpui::test]
    fn keys_become_the_bytes_a_shell_expects(cx: &mut TestAppContext) {
        let (_view, cx, recorded, _sender) = open(cx);
        cx.simulate_keystrokes("l s space - a enter ctrl-c up tab escape backspace");
        assert_eq!(&*recorded.written.borrow(), b"ls -a\r\x03\x1b[A\t\x1b\x7f");
    }

    #[gpui::test]
    fn keys_held_on_a_phone_change_the_next_one(cx: &mut TestAppContext) {
        let (view, cx, recorded, _sender) = open(cx);
        view.update(cx, |view, cx| {
            view.type_text(0, "s", cx);
            view.hold(|held| held.control = true, cx);
            view.type_text(0, "c", cx);
            view.type_text(0, "c", cx);
            view.hold(|held| held.alt = true, cx);
            view.type_text(0, "b", cx);
            view.hold(|held| held.alt = true, cx);
            view.type_text(1, "", cx);
            view.hold(|held| held.control = true, cx);
            view.tap("left", cx);
            view.tap("escape", cx);
            view.tap("|", cx);
            assert!(!view.holding.modified());
        });
        assert_eq!(&*recorded.written.borrow(), b"s\x03c\x1bb\x1b\x7f\x1b[1;5D\x1b|");
    }

    #[gpui::test]
    fn slow_scrolling_adds_up(cx: &mut TestAppContext) {
        let (view, cx, _recorded, sender) = open(cx);
        sender.unbounded_send(PtyEvent::Output(b"line\r\n".repeat(200))).unwrap();
        cx.run_until_parked();
        view.update_in(cx, |view, window, cx| {
            let slow = ScrollEvent { delta: ScrollDelta::Lines(point(0., 0.25)), ..Default::default() };
            let moved = |view: &TermView| view.terminal.scrollbar().map(|s| s.offset).unwrap_or_default();
            let before = moved(view);
            (0..8).for_each(|_| view.scroll(&slow, window, cx));
            assert_eq!(before - moved(view), 2);
        });
    }

    #[gpui::test]
    fn application_cursor_mode_changes_arrow_keys(cx: &mut TestAppContext) {
        let (_view, cx, recorded, sender) = open(cx);
        sender.unbounded_send(PtyEvent::Output(b"\x1b[?1h".to_vec())).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes("up");
        assert_eq!(&*recorded.written.borrow(), b"\x1bOA");
    }

    #[gpui::test]
    fn answers_queries_and_names_the_process(cx: &mut TestAppContext) {
        let (view, cx, recorded, sender) = open(cx);
        sender.unbounded_send(PtyEvent::Output(b"\x1b]0;build logs\x07\x1b[6n".to_vec())).unwrap();
        sender.unbounded_send(PtyEvent::Process("bash".into())).unwrap();
        cx.run_until_parked();
        assert_eq!(&*recorded.written.borrow(), b"\x1b[1;1R");
        assert_eq!(view.read_with(cx, |v, _| v.process.clone()), Some("bash".into()));
        sender.unbounded_send(PtyEvent::Exit(2)).unwrap();
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |v, _| v.ended.clone()),
            Some("The shell exited with code 2.".into())
        );
    }

    #[gpui::test]
    fn pastes_are_bracketed_when_the_shell_asks(cx: &mut TestAppContext) {
        let (view, cx, recorded, sender) = open(cx);
        sender.unbounded_send(PtyEvent::Output(b"\x1b[?2004h".to_vec())).unwrap();
        cx.run_until_parked();
        view.update(cx, |view, _| view.paste_text("echo one\necho two"));
        assert_eq!(&*recorded.written.borrow(), b"\x1b[200~echo one\recho two\x1b[201~");
    }
}
