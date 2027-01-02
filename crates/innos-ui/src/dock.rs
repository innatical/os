use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use web_time::Instant;

use gpui::{
    canvas, div, img, prelude::FluentBuilder, px, relative, AnimationExt, AnyElement, App, AppContext,
    Bounds, Context, DragMoveEvent, ElementId, Entity, FocusHandle, FontWeight, Image, ImageFormat, ImageSource, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Pixels, Point, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Task, TextInputAction, WeakEntity, Window,
};

use innos_desktop_protocol::{Backdrop, Pin};

use crate::{
    app_icon::{self, Shipped},
    apps::files::{
        looks::{self, Look},
        Dragged,
    },
    color::Color,
    finder::{self, Hit, Target},
    glass::{Glass, Pane},
    icon::{Builtin, Icons, BLEED},
    icon_set,
    loose::Folder,
    menu::{item, Item},
    motion::{self, Change},
    screen::Screen,
    session::Session,
    theme::{IconPack, Theme},
    typing::Typing,
};

#[derive(Clone, Debug)]
pub enum DockIcon {
    Builtin(Builtin),
    Shipped(Shipped),
    Letter(SharedString),
    Image(Arc<Image>),
    App {
        name: SharedString,
        image: Option<SharedString>,
        glyph: bool,
        hue: Option<SharedString>,
    },
    /// An app we've drawn an icon for, shown as its symbol or its full tile to suit the icon pack.
    Drawn {
        tile: SharedString,
        glyph: SharedString,
    },
    /// An app's own icon, with the background the store has picked for it.
    Backed {
        image: SharedString,
        background: [SharedString; 2],
    },
    Folder(Folder),
    File(Look),
}

impl PartialEq for DockIcon {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Builtin(a), Self::Builtin(b)) => a == b,
            (Self::Shipped(a), Self::Shipped(b)) => a == b,
            (Self::Letter(a), Self::Letter(b)) => a == b,
            (Self::Image(a), Self::Image(b)) => Arc::ptr_eq(a, b),
            (
                Self::App {
                    name: a,
                    image: x,
                    glyph: g,
                    hue: h,
                },
                Self::App {
                    name: b,
                    image: y,
                    glyph: k,
                    hue: j,
                },
            ) => a == b && x == y && g == k && h == j,
            (Self::Drawn { tile: a, glyph: x }, Self::Drawn { tile: b, glyph: y }) => a == b && x == y,
            (Self::Backed { image: a, background: x }, Self::Backed { image: b, background: y }) => a == b && x == y,
            (Self::Folder(a), Self::Folder(b)) => a == b,
            (Self::File(a), Self::File(b)) => a == b,
            _ => false,
        }
    }
}

/// A button in the dock: a window, something kept in the dock, or both.
#[derive(Clone, Debug, PartialEq)]
pub struct DockWindow {
    /// The window's key, or for something kept in the dock with no window, what it opens.
    pub key: SharedString,
    pub name: SharedString,
    pub icon: DockIcon,
    pub minimized: bool,
    pub open: bool,
    /// What keeping it in the dock keeps, if it can be kept.
    pub pin: Option<Pin>,
    pub pinned: bool,
}

impl DockWindow {
    pub fn window(key: SharedString, name: SharedString, icon: DockIcon, minimized: bool) -> Self {
        Self { key, name, icon, minimized, open: true, pin: None, pinned: false }
    }
}

/// What's dragged onto the dock to keep it there.
#[derive(Clone)]
pub struct DockDrag {
    pub pin: Pin,
    pub icon: DockIcon,
    /// How far into what was grabbed the pointer is.
    pub grab: Point<Pixels>,
}

impl DockDrag {
    fn new(pin: Pin, icon: DockIcon) -> Self {
        Self { pin, icon, grab: Point::default() }
    }

    fn grabbed(&self, grab: Point<Pixels>, cx: &mut App) -> Entity<Self> {
        let drag = Self { grab, ..self.clone() };
        cx.new(|_| drag)
    }
}

impl Render for DockDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div().relative().child(lifted(&self.icon, self.grab, &theme, cx))
    }
}

/// An icon being dragged, centered on the pointer at `at`.
pub(crate) fn lifted(icon: &DockIcon, at: Point<Pixels>, theme: &Theme, cx: &mut App) -> gpui::Div {
    let half = px(ITEM_ICON / 2.0);
    div().absolute().left(at.x - half).top(at.y - half).opacity(0.85).child(icon_element(icon, ITEM_ICON, theme, cx))
}

const MOST_PINS: usize = 64;

/// Keeps `pin` before another, or after everything else. Answers where it went, if it can be there.
pub fn keep_pin(pins: &mut Vec<Pin>, pin: Pin, before: Option<&Pin>) -> Option<usize> {
    if before.is_some_and(|before| before.same(&pin)) {
        return None;
    }
    match pins.iter().position(|p| p.same(&pin)) {
        Some(at) => drop(pins.remove(at)),
        None if pins.len() >= MOST_PINS => return None,
        None => {}
    }
    let at = before.and_then(|before| pins.iter().position(|p| p.same(before))).unwrap_or(pins.len());
    pins.insert(at, pin);
    Some(at)
}

/// What's kept in the dock, each with its window if it has one, then the other windows.
pub fn dock_buttons(
    pins: &[Pin],
    mut windows: Vec<DockWindow>,
    items: &[SearchItem],
    file_icon: impl Fn(&str, &str) -> Option<DockIcon>,
) -> Vec<DockWindow> {
    let mut buttons = Vec::new();
    for pin in pins {
        let kept = |key: String, name: SharedString, icon: DockIcon| DockWindow {
            open: false,
            pin: Some(pin.clone()),
            pinned: true,
            ..DockWindow::window(key.into(), name, icon, false)
        };
        match pin {
            Pin::App { key } => {
                if let Some(at) = windows.iter().position(|w| w.pin.as_ref().is_some_and(|p| p.same(pin))) {
                    buttons.push(DockWindow { pinned: true, ..windows.remove(at) });
                } else if let Some(item) = items.iter().find(|i| *i.key == **key) {
                    buttons.push(kept(key.clone(), item.name.clone(), item.icon.clone()));
                }
            }
            Pin::File { path, mime } => {
                let Some(icon) = file_icon(path, mime) else { continue };
                buttons.push(kept(format!("file:{path}"), file_name(path), icon));
            }
        }
    }
    buttons.extend(windows);
    buttons
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchItem {
    pub key: SharedString,
    pub name: SharedString,
    pub icon: DockIcon,
    /// Set for Linux apps from Flathub, which show their install progress and can be managed.
    pub linux: Option<crate::linux::LinuxApp>,
}

/// Something in the search panel.
struct Row {
    title: SharedString,
    detail: Option<SharedString>,
    icon: DockIcon,
    linux: Option<crate::linux::LinuxApp>,
    pin: Option<Pin>,
}

impl Row {
    fn app(item: SearchItem) -> Self {
        let pin = Some(Pin::App { key: item.key.to_string() });
        Self { title: item.name, detail: None, icon: item.icon, linux: item.linux, pin }
    }

    fn hit(hit: Hit) -> Self {
        let (linux, pin) = match hit.target {
            Target::App(item) => (item.linux, Some(Pin::App { key: item.key.to_string() })),
            Target::File { path, mime } => (None, Some(Pin::File { path, mime })),
            Target::Place { .. } => (None, None),
        };
        Self { title: hit.title, detail: hit.detail, icon: hit.icon, linux, pin }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockState {
    pub windows: Vec<DockWindow>,
    pub items: Vec<SearchItem>,
    pub front: Option<SharedString>,
    pub hidden: bool,
    pub live: bool,
    pub searching: bool,
    pub clipboard: bool,
    pub clips: Vec<crate::clipboard::ClipItem>,
    /// Whether the compositor keeps what's copied, so an empty history can say why.
    pub clip_history: bool,
    /// The shortcut that opens search, when it isn't ⌘K or Ctrl K.
    pub search_key: Option<SharedString>,
    /// Whether things can be kept in the dock.
    pub pinning: bool,
}

pub enum DockEvent {
    Activate { key: SharedString, front: bool },
    Search,
    CloseSearch,
    Open { key: SharedString },
    /// Opens an app at a place in it, like a page of Settings.
    OpenAt { key: SharedString, route: String },
    Install,
    CloseClipboard,
    UseClip { id: u64 },
    PinClip { id: u64, pinned: bool },
    RemoveClip { id: u64 },
    ClearClips,
    /// Keeps things in the dock where `before` is, or at the end.
    Pin { pins: Vec<Pin>, before: Option<Pin> },
    Unpin { pin: Pin },
    OpenFile { path: String },
    ShowInFiles { path: String },
    Close { key: SharedString },
    /// A dock button's menu opened or closed, which takes the keyboard while it's open so it
    /// closes when something else is clicked.
    Menu { open: bool },
}

type Handler = Rc<dyn Fn(DockEvent, &mut Window, &mut App)>;
type BoundsHandler = Rc<dyn Fn(Vec<Bounds<Pixels>>, &mut App)>;
type SpotsHandler = Rc<dyn Fn(Vec<(SharedString, Bounds<Pixels>)>, &mut App)>;

pub struct Dock {
    state: DockState,
    typing: Option<Entity<Typing>>,
    /// How many apps are in each row of the search panel.
    columns: usize,
    on: Handler,
    hidden: Change<bool>,
    front: Change<Option<usize>>,
    previous_front: Option<usize>,
    on_bounds: Option<BoundsHandler>,
    on_spots: Option<SpotsHandler>,
    /// The window buttons' bounds as last reported to `on_spots`.
    reported_spots: Rc<RefCell<Vec<(SharedString, Bounds<Pixels>)>>>,
    bounds: Rc<RefCell<[Option<Bounds<Pixels>>; 3]>>,
    /// The menu a right-click opened, where, and whether it was on a search result.
    menu: Option<(gpui::Point<Pixels>, Vec<Item>, bool)>,
    menu_at: gpui::Point<Pixels>,
    nav_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Whether things can be kept in it at this size.
    pinning: bool,
    /// Where each button was last drawn.
    slots: Vec<Rc<Cell<Option<Bounds<Pixels>>>>>,
    /// The button that what's being dragged over the dock would go before.
    aim: Option<usize>,
    focus: Option<FocusHandle>,
    query: String,
    /// What's found for what's typed.
    hits: Vec<Hit>,
    /// The files and what apps added, which come later than the rest.
    found: api::SearchAnswer,
    picks: Vec<api::Pick>,
    looking: Option<Task<()>>,
    /// Whether more may still come.
    waiting: bool,
    results: ScrollHandle,
    active: usize,
    stepped: bool,
    was_active: bool,
    opened: Change<bool>,
    search_closed: Option<Instant>,
    clip: crate::clipboard::ClipPanel,
    clip_opened: Change<bool>,
    glass: Glass,
    /// How far the dock has slid into view, from 0 to 1.
    shown: Rc<Cell<f32>>,
}

const BUTTON: f32 = 54.0;
const ITEM_ICON: f32 = 44.0;
const GRID_ICON: f32 = 64.0;
const PAD: f32 = 6.0;
const GAP: f32 = 8.0;
const HEIGHT: f32 = BUTTON + PAD * 2.0;
const LIFT: f32 = 8.0;
const SEARCH_WIDTH: f32 = 344.0;
const INSTALL_WIDTH: f32 = 188.0;
const BLUR: f32 = 40.0;
const HIT_ICON: f32 = 36.0;
/// How long typing pauses before files are looked for, and how long until asking again while they're still being read.
const PAUSE: Duration = Duration::from_millis(40);
const AGAIN: Duration = Duration::from_millis(700);
const COLUMNS: usize = 5;
const PANEL_WIDTH: f32 = 544.0;
const PANEL_HEIGHT: f32 = 480.0;

/// How tall a panel over the dock can be: less than `most` on a short screen, or above a keyboard.
fn panel_height(most: f32, screen: &Screen) -> f32 {
    let room = f32::from(screen.open().size.height);
    most.min(screen.height * 0.7).min(room - HEIGHT - LIFT * 2.0 - crate::wm::TOP).max(0.0)
}

/// How big each of `count` buttons is, shrinking so a full dock still fits a screen `width` wide.
fn button_size(width: f32, count: usize, install: bool) -> f32 {
    let taken = 32.0 + SEARCH_WIDTH + 64.0 + if install { INSTALL_WIDTH } else { 0.0 };
    ((width - taken) / count.max(1) as f32 - GAP).floor().clamp(36.0, BUTTON)
}

/// What a file or folder kept in the dock or on the home screen is called.
pub fn file_name(path: &str) -> SharedString {
    match path.trim_end_matches('/').rsplit('/').next() {
        Some("~") => "Home".into(),
        Some("") | None => "Computer".into(),
        Some(name) => name.to_owned().into(),
    }
}

/// How a file or folder kept in the dock or on the home screen looks.
pub fn file_icon(path: &str, mime: &str) -> DockIcon {
    let path = path.trim_end_matches('/');
    if mime == Pin::FOLDER {
        return DockIcon::Folder(Folder::at(path));
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    DockIcon::File(looks::look(name, "file", mime))
}

/// The icon of an app made for innaticalOS.
pub fn native_icon(app: &api::NativeApp) -> DockIcon {
    if let Some(shipped) = Shipped::with_id(&app.id).filter(|_| app.builtin) {
        return icon_set::app(&app.id).unwrap_or(DockIcon::Shipped(shipped));
    }
    DockIcon::App {
        name: app.name.clone().into(),
        image: app.icon.clone().map(Into::into),
        glyph: app.icon_style == "glyph",
        hue: app.hue.clone().map(Into::into),
    }
}

fn our_icon(image: impl Into<ImageSource>, size: f32) -> AnyElement {
    let bleed = BLEED * size / 64.0;
    div()
        .relative()
        .size(px(size))
        .flex_none()
        .child(img(image).absolute().top(px(-bleed)).left(px(-bleed)).size(px(size + bleed * 2.0)))
        .into_any_element()
}

pub fn icon_element(icon: &DockIcon, size: f32, theme: &Theme, cx: &mut App) -> AnyElement {
    match icon {
        DockIcon::App {
            name,
            image,
            glyph,
            hue,
        } => app_art(
            name,
            image.as_deref(),
            *glyph,
            hue.as_deref(),
            size,
            theme,
            cx,
        ),
        DockIcon::Builtin(app) => {
            if let Some(packed) = icon_set::app(app.key()) {
                return icon_element(&packed, size, theme, cx);
            }
            let image = cx.global_mut::<Icons>().builtin(*app, theme);
            our_icon(image, size)
        }
        DockIcon::Shipped(app) => our_icon(app_icon::shipped(*app, theme, cx), size),
        DockIcon::Image(image) => div()
            .flex()
            .size(px(size))
            .flex_none()
            .items_center()
            .justify_center()
            .child(img(image.clone()).size(px(size)))
            .into_any_element(),
        DockIcon::Letter(letter) => app_art(letter, None, false, None, size, theme, cx),
        DockIcon::Drawn { tile, glyph } => match theme.icons {
            IconPack::Paper => app_art("", Some(glyph), true, None, size, theme, cx),
            IconPack::Duo => full_icon(tile, size, None, theme, cx),
        },
        DockIcon::Backed { image, background: [top, bottom] } => {
            let svgs = cx.svg_renderer();
            let art = cx.global_mut::<Icons>().pictured(Some(image), Some([top, bottom]), 64., None, theme, &svgs);
            art_tile("", art, false, size, theme)
        }
        DockIcon::Folder(folder) => {
            let art = cx.global_mut::<Icons>().folder(*folder, size, theme);
            art_tile("", art, false, size, theme)
        }
        DockIcon::File(look) => {
            let art = cx.global_mut::<Icons>().page(*look, size, theme);
            art_tile("", art, false, size, theme)
        }
    }
}

impl Dock {
    pub fn new(state: DockState, on: impl Fn(DockEvent, &mut Window, &mut App) + 'static) -> Self {
        Self {
            state,
            columns: COLUMNS,
            on: Rc::new(on),
            hidden: Change::default(),
            front: Change::default(),
            previous_front: None,
            on_bounds: None,
            on_spots: None,
            reported_spots: Rc::default(),
            bounds: Rc::default(),
            nav_bounds: Rc::default(),
            pinning: false,
            slots: Vec::new(),
            aim: None,
            focus: None,
            typing: None,
            query: String::new(),
            hits: Vec::new(),
            found: Default::default(),
            picks: Vec::new(),
            looking: None,
            waiting: false,
            results: ScrollHandle::new(),
            active: 0,
            stepped: false,
            was_active: false,
            opened: Change::default(),
            search_closed: None,
            menu: None,
            menu_at: Default::default(),
            clip: Default::default(),
            clip_opened: Change::default(),
            glass: Glass::default(),
            shown: Rc::default(),
        }
    }

    /// Leaves blurring what's behind to whoever puts this window on screen.
    pub fn on_blur(&mut self, report: impl Fn(Vec<Backdrop>, &mut App) + 'static) {
        self.glass.report(report);
    }

    pub fn on_bounds(&mut self, report: impl Fn(Vec<Bounds<Pixels>>, &mut App) + 'static) {
        self.on_bounds = Some(Rc::new(report));
    }

    /// Reports where each window's button is whenever that changes, so windows can minimize into it.
    pub fn on_spots(
        &mut self,
        report: impl Fn(Vec<(SharedString, Bounds<Pixels>)>, &mut App) + 'static,
    ) {
        self.on_spots = Some(Rc::new(report));
    }

    pub fn state(&self) -> &DockState {
        &self.state
    }

    pub fn set_state(&mut self, state: DockState, cx: &mut Context<Self>) {
        if state != self.state {
            if !state.searching && self.state.searching {
                self.query.clear();
                self.typed(cx);
            }
            if state.searching && !self.state.searching {
                self.get_picks(cx);
            }
            if !state.clipboard {
                self.clip.reset();
            }
            let count = self.clip.found(&state.clips).len();
            self.clip.active = self.clip.active.min(count.saturating_sub(1));
            let items = state.items != self.state.items;
            self.state = state;
            if items {
                self.find(cx);
            }
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn result_at(&self, n: usize) -> Option<Point<Pixels>> {
        self.results.bounds_for_item(n).map(|bounds| bounds.center())
    }

    #[cfg(test)]
    pub fn button_at(&self, n: usize) -> Option<Point<Pixels>> {
        self.slots.get(n)?.get().map(|bounds| bounds.center())
    }

    /// Shows where something dragged to `at` would be kept. Answers whether that's over the dock.
    pub fn aim(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<Self>) -> bool {
        let over = at.filter(|at| self.pinning && self.nav_bounds.get().is_some_and(|b| b.contains(at)));
        let aim = over.map(|at| {
            let pinned = self.state.windows.iter().filter(|w| w.pinned).count();
            let past = |slot: &Rc<Cell<Option<Bounds<Pixels>>>>| slot.get().is_some_and(|b| at.x < b.center().x);
            self.slots.iter().take(pinned).position(past).unwrap_or(pinned)
        });
        if aim != self.aim {
            self.aim = aim;
            cx.notify();
        }
        aim.is_some()
    }

    /// What goes after something let go of over the dock, or none when it goes last.
    pub fn take_aim(&mut self, cx: &mut Context<Self>) -> Option<Pin> {
        let aim = self.aim.take()?;
        cx.notify();
        self.state.windows.get(aim).filter(|w| w.pinned)?.pin.clone()
    }

    /// Whether every app is shown, since nothing's been typed.
    fn grid(&self) -> bool {
        self.query.trim().is_empty()
    }

    fn count(&self) -> usize {
        if self.grid() { self.state.items.len() } else { self.hits.len() }
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.active = 0;
        self.stepped = false;
        self.results.set_offset(Default::default());
        finder::keep_fitting(&mut self.found, &self.query);
        self.find(cx);
        self.look_further(cx);
        cx.notify();
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let was = self.hits.get(self.active).filter(|_| self.stepped).map(|hit| hit.key.clone());
        self.hits = finder::find(&self.state.items, &self.found, &self.picks, &self.query, cx);
        if let Some(at) = was.and_then(|was| self.hits.iter().position(|hit| hit.key == was)) {
            self.active = at;
        }
        self.active = self.active.min(self.count().saturating_sub(1));
    }

    fn look_further(&mut self, cx: &mut Context<Self>) {
        self.looking = None;
        self.waiting = false;
        let query = self.query.trim().to_owned();
        let Some(api) = cx.try_global::<Session>().map(|session| session.api.clone()).filter(|_| !query.is_empty()) else {
            return;
        };
        self.waiting = true;
        self.looking = Some(cx.spawn(async move |this, cx| {
            crate::poll::wait(PAUSE, cx).await;
            loop {
                let found = api.search(&query).await;
                let more = found.as_ref().is_ok_and(|found| !found.ready);
                let updated = this.update(cx, |dock, cx| {
                    dock.waiting = more;
                    dock.found = found.unwrap_or_default();
                    dock.find(cx);
                    cx.notify();
                });
                if updated.is_err() || !more {
                    return;
                }
                crate::poll::wait(AGAIN, cx).await;
            }
        }));
    }

    /// Gets what's been chosen before, which also has the person's files and apps checked for changes.
    fn get_picks(&mut self, cx: &mut Context<Self>) {
        let Some(api) = cx.try_global::<Session>().map(|session| session.api.clone()) else { return };
        cx.spawn(async move |this, cx| {
            if let Ok(opened) = api.open_search().await {
                let _ = this.update(cx, |dock, cx| {
                    dock.picks = opened.picks;
                    dock.find(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens what's at `n`, remembering that it was chosen for what's typed.
    fn choose(&mut self, n: usize, cx: &mut Context<Self>) -> Option<DockEvent> {
        if self.grid() {
            return self.state.items.get(n).map(|item| DockEvent::Open { key: item.key.clone() });
        }
        let hit = self.hits.get(n)?;
        let pick = api::Pick { query: self.query.trim().to_lowercase(), key: hit.key.to_string() };
        if let Some(api) = cx.try_global::<Session>().map(|session| session.api.clone()) {
            cx.spawn(async move |_, _| {
                let _ = api.pick(&pick).await;
            })
            .detach();
        }
        Some(match &hit.target {
            Target::App(item) => DockEvent::Open { key: item.key.clone() },
            Target::Place { key, route } => DockEvent::OpenAt { key: key.clone(), route: route.clone() },
            Target::File { path, mime } if mime == Pin::FOLDER => {
                DockEvent::OpenAt { key: Builtin::Files.key().into(), route: format!("folder:{path}") }
            }
            Target::File { path, .. } => DockEvent::OpenFile { path: path.clone() },
        })
    }

    /// Scrolls to what's chosen, which has a heading above it for each group so far.
    fn reveal(&self) {
        if self.grid() {
            return self.results.scroll_to_item(self.active);
        }
        let headings = (0..=self.active).filter(|&n| self.heads(n)).count();
        self.results.scroll_to_item(if self.active == 0 { 0 } else { self.active + headings });
    }

    fn heads(&self, n: usize) -> bool {
        let group = |n: usize| self.hits.get(n).map(|hit| &hit.group);
        group(n).is_some() && (n == 0 || group(n) != group(n - 1))
    }

    fn dock_menu(&self) -> bool {
        self.menu.as_ref().is_some_and(|(.., search)| !search)
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        self.bounds.borrow_mut()[2] = None;
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> Option<DockEvent> {
        if self.dock_menu() && !self.state.searching && !self.state.clipboard {
            if event.keystroke.key == "escape" {
                self.close_menu(cx);
                return Some(DockEvent::Menu { open: false });
            }
            return None;
        }
        if self.state.clipboard {
            let event = self.clip.key(event, &self.state.clips);
            cx.notify();
            return event;
        }
        if !self.state.searching {
            return None;
        }
        let keystroke = &event.keystroke;
        let grid = self.grid();
        let count = self.count();
        let step: isize = match keystroke.key.as_str() {
            "escape" => return Some(DockEvent::CloseSearch),
            "enter" if grid && !self.stepped => return None,
            "enter" => return self.choose(self.active, cx),
            "backspace" => {
                if self.query.pop().is_some() {
                    self.typed(cx);
                }
                return None;
            }
            "down" => {
                if grid {
                    self.columns as isize
                } else {
                    1
                }
            }
            "up" => {
                if grid {
                    -(self.columns as isize)
                } else {
                    -1
                }
            }
            "right" => {
                if grid {
                    1
                } else {
                    0
                }
            }
            "left" => {
                if grid {
                    -1
                } else {
                    0
                }
            }
            _ => 0,
        };
        if step != 0 {
            if count > 0 {
                let step = if grid && !self.stepped { 0 } else { step };
                self.active = (self.active as isize + step).clamp(0, count as isize - 1) as usize;
                self.stepped = true;
                self.reveal();
                cx.notify();
            }
            return None;
        }
        let modified =
            keystroke.modifiers.control || keystroke.modifiers.platform || keystroke.modifiers.alt;
        if let (false, Some(text)) = (modified, keystroke.key_char.as_ref()) {
            if text.chars().all(|c| !c.is_control()) {
                self.type_text(0, text, cx);
                cx.stop_propagation();
            }
        }
        None
    }

    fn type_text(&mut self, deleted: usize, text: &str, cx: &mut Context<Self>) {
        for _ in 0..deleted {
            self.query.pop();
        }
        self.query.push_str(text);
        self.typed(cx);
    }

    fn report_bounds(&self) -> impl Fn(usize, Option<Bounds<Pixels>>, &mut App) + 'static {
        let slots = self.bounds.clone();
        let report = self.on_bounds.clone();
        move |slot, bounds, cx| {
            slots.borrow_mut()[slot] = bounds;
            if let Some(report) = &report {
                let all: Vec<_> = slots.borrow().iter().flatten().copied().collect();
                report(all, cx);
            }
        }
    }

    fn search(&self, width: f32, theme: &Theme) -> impl IntoElement {
        let on = self.on.clone();
        let searching = self.state.searching;
        let typed = !self.query.is_empty();
        let key = self
            .state
            .search_key
            .clone()
            .unwrap_or_else(|| crate::shortcut("K").into());
        let text = if typed {
            SharedString::from(self.query.clone())
        } else {
            "Search files or apps".into()
        };
        div().child(
            div()
                .id("search")
                .flex()
                .w(px(width))
                .h(px(BUTTON))
                .items_center()
                .gap_3()
                .pl_5()
                .pr_4()
                .rounded_full()
                .text_size(px(17.))
                .line_height(px(24.))
                .text_color(theme.mist)
                .cursor_text()
                .relative()
                .children(
                    self.typing.as_ref().zip(self.focus.as_ref()).filter(|_| searching).map(|(t, f)| Typing::area(t, f)),
                )
                .on_click(move |_, window, cx| {
                    if !searching {
                        on(DockEvent::Search, window, cx);
                        // A phone only opens its keyboard during the tap, before the search has been drawn.
                        window.request_virtual_keyboard();
                    }
                })
                .child(
                    icon_set::icon("magnifying-glass")
                        .size(px(18.))
                        .flex_none()
                        .text_color(theme.mist),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .overflow_hidden()
                        .when(typed, |el| el.text_color(theme.foreground))
                        .when(searching && !typed, |el| {
                            el.child(div().mr(px(1.)).w(px(1.)).h(px(22.)).bg(theme.foreground))
                        })
                        .child(div().whitespace_nowrap().child(text))
                        .when(searching && typed, |el| {
                            el.child(div().ml(px(1.)).w(px(1.)).h(px(22.)).bg(theme.foreground))
                        }),
                )
                .when(width >= SEARCH_WIDTH && self.columns == COLUMNS, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px(px(8.))
                            .py(px(3.))
                            .rounded_md()
                            .bg(theme.foreground.alpha(0.05))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .when(searching, |el| el.opacity(0.))
                            .child(key),
                    )
                }),
        )
    }

    fn panel(
        &self,
        dock: WeakEntity<Self>,
        theme: &Theme,
        window: &Window,
        cx: &mut App,
    ) -> AnyElement {
        let screen = Screen::of(window);
        let width = PANEL_WIDTH.min(screen.across() - 32.0);
        let height = panel_height(PANEL_HEIGHT, &screen);
        let grid = self.grid();
        let found: Vec<Row> = if grid {
            self.state.items.iter().cloned().map(Row::app).collect()
        } else {
            self.hits.iter().cloned().map(Row::hit).collect()
        };
        let mut list = div()
            .id("results")
            .flex()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.results)
            .px_3()
            .pb_3();
        list = if grid {
            list.flex_wrap().gap_1()
        } else {
            list.flex_col().pt_3()
        };
        let cell = ((width - 2.0 - 24.0 - 4.0 * (self.columns as f32 - 1.0)) / self.columns as f32).floor();
        let size = if grid { GRID_ICON.min(cell - 8.0) } else { HIT_ICON };
        for (n, item) in found.iter().enumerate() {
            if !grid && self.heads(n) {
                list = list.child(
                    div()
                        .flex_none()
                        .px_3()
                        .pt_2()
                        .pb_1()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.mist)
                        .child(self.hits[n].group.name()),
                );
            }
            let on = self.on.clone();
            let this = n;
            let bounds = Rc::new(Cell::new(None));
            let icon = div()
                .relative()
                .flex_none()
                .child(icon_element(&item.icon, size, theme, cx))
                .children(
                    item.linux
                        .as_ref()
                        .and_then(|app| crate::linux::overlay(app, size)),
                )
                .child(crate::wm::track_bounds(bounds.clone()));
            let menu = self.row_menu(item, &dock);
            let drag = item.pin.clone().filter(|_| self.pinning).map(|pin| DockDrag::new(pin, item.icon.clone()));
            let row = div()
                .id(ElementId::NamedInteger("result".into(), n as u64))
                .flex()
                .flex_none()
                .rounded_2xl()
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(n == self.active && (!grid || self.stepped), |el| el.bg(theme.raised))
                .on_hover({
                    let dock = dock.clone();
                    move |hovered, _, cx| {
                        if *hovered && !grid {
                            let _ = dock.update(cx, |dock, cx| {
                                dock.active = this;
                                dock.stepped = true;
                                cx.notify();
                            });
                        }
                    }
                })
                .on_mouse_down(gpui::MouseButton::Right, {
                    let dock = dock.clone();
                    move |event, _, cx| {
                        let items = menu.clone();
                        if items.is_empty() {
                            return;
                        }
                        cx.stop_propagation();
                        let _ = dock.update(cx, |dock, cx| {
                            dock.menu_at = event.position;
                            dock.menu = Some((event.position, items, true));
                            cx.notify();
                        });
                    }
                })
                .when_some(drag, |el, drag| el.on_drag(drag, |drag, grab, _, cx| drag.grabbed(grab, cx)))
                .on_click({
                    let dock = dock.clone();
                    move |_, window, cx| {
                        if let Some(bounds) = bounds.get() {
                            crate::wm::launch_from(bounds, cx);
                        }
                        if let Ok(Some(event)) = dock.update(cx, |dock, cx| dock.choose(this, cx)) {
                            on(event, window, cx);
                        }
                    }
                });
            let row = if grid {
                row.w(px(cell))
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .py_3()
                    .text_size(px(14.))
                    .child(icon)
                    .child(div().max_w_full().truncate().child(item.title.clone()))
            } else {
                row.items_center()
                    .gap_4()
                    .px_3()
                    .h(px(52.))
                    .child(icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().line_height(px(20.)).child(item.title.clone()))
                            .children(item.detail.clone().map(|detail| {
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .line_height(px(17.))
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(theme.mist)
                                    .child(detail)
                            })),
                    )
            };
            list = list.child(row);
        }
        if found.is_empty() {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_color(theme.mist)
                    .child(if self.waiting { "Searching…" } else { "Nothing matches." }),
            );
        }
        let content = div()
            .flex()
            .flex_col()
            .min_h_0()
            .when(grid, |el| {
                el.child(
                    div()
                        .px_6()
                        .pt_5()
                        .pb_2()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.mist)
                        .child("Apps"),
                )
            })
            .child(list);
        let open = self.state.searching;
        self.sheet(
            "search",
            width,
            height,
            open,
            &self.opened,
            || DockEvent::CloseSearch,
            content.into_any_element(),
            theme,
        )
    }

    fn clip_panel(
        &self,
        dock: WeakEntity<Self>,
        theme: &Theme,
        window: &Window,
        cx: &mut App,
    ) -> AnyElement {
        let screen = Screen::of(window);
        let width = crate::clipboard::WIDTH.min(screen.across() - 32.0);
        let height = panel_height(crate::clipboard::HEIGHT, &screen);
        let content = crate::clipboard::body(
            crate::clipboard::Body {
                panel: &self.clip,
                clips: &self.state.clips,
                history: self.state.clip_history,
                on: self.on.clone(),
                hover: Rc::new(move |n, cx| {
                    let _ = dock.update(cx, |dock, cx| {
                        if dock.clip.active != n {
                            dock.clip.active = n;
                            cx.notify();
                        }
                    });
                }),
            },
            theme,
            cx,
        );
        let open = self.state.clipboard;
        self.sheet(
            "clipboard",
            width,
            height,
            open,
            &self.clip_opened,
            || DockEvent::CloseClipboard,
            content,
            theme,
        )
    }

    /// A card floating above the dock, which closes when something outside it is clicked.
    fn sheet(
        &self,
        name: &'static str,
        width: f32,
        height: f32,
        open: bool,
        opened: &Change<bool>,
        close: fn() -> DockEvent,
        content: AnyElement,
        theme: &Theme,
    ) -> AnyElement {
        let report = self.report_bounds();
        let shown = Rc::new(Cell::new(1.));
        let strength = {
            let (shown, row) = (shown.clone(), self.shown.clone());
            move || shown.get() * row.get()
        };
        let card = div()
            .relative()
            .w_full()
            .max_h(px(height))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(28.))
            .text_color(theme.foreground)
            .occlude()
            .child(self.glass.pane(Pane::new(BLUR, 28.), strength))
            .child(div().absolute().inset_0().rounded(px(28.)).bg(theme.frost))
            .child(content)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, _, cx| report(1, Some(bounds), cx),
                )
                .absolute()
                .inset_0(),
            );
        let panel = div()
            .absolute()
            .left(relative(0.5))
            .ml(px(-width / 2.0))
            .w(px(width))
            .child(crate::icon::tile_shadow(28., theme))
            .child(card)
            .child(crate::icon::tile_outline(28., theme));
        let nav_bounds = self.nav_bounds.clone();
        let on = self.on.clone();
        let panel = panel.on_mouse_down_out(move |event, window, cx| {
            if !nav_bounds
                .get()
                .is_some_and(|b| b.contains(&event.position))
            {
                on(close(), window, cx);
            }
        });
        let place = move |el: gpui::Div, t: f32| {
            shown.set(t);
            el.bottom(px(HEIGHT + 6.0 - 8.0 * (1.0 - t))).opacity(t)
        };
        if !open {
            place(panel, 1.)
                .with_animation(
                    ElementId::NamedInteger(
                        format!("{name}-close").into(),
                        opened.generation as u64,
                    ),
                    motion::spring_quick(),
                    move |el, t| place(el, 1.0 - t),
                )
                .into_any_element()
        } else if opened.moved() {
            place(panel, 0.)
                .with_animation(
                    ElementId::NamedInteger(
                        format!("{name}-open").into(),
                        opened.generation as u64,
                    ),
                    motion::spring_quick(),
                    move |el, t| place(el, t),
                )
                .into_any_element()
        } else {
            place(panel, 1.).into_any_element()
        }
    }

    fn pinned(&self, pin: &Pin) -> bool {
        self.state.windows.iter().any(|w| w.pinned && w.pin.as_ref().is_some_and(|p| p.same(pin)))
    }

    fn act(&self, label: &'static str, event: impl Fn() -> DockEvent + 'static) -> Item {
        let on = self.on.clone();
        item(label, move |window, cx| on(event(), window, cx))
    }

    fn pin_item(&self, pin: &Pin) -> Option<Item> {
        if !self.pinning {
            return None;
        }
        let pin = pin.clone();
        Some(if self.pinned(&pin) {
            self.act("Unpin from dock", move || DockEvent::Unpin { pin: pin.clone() })
        } else {
            self.act("Pin to dock", move || DockEvent::Pin { pins: vec![pin.clone()], before: None })
        })
    }

    fn file_menu(&self, path: &str) -> Vec<Item> {
        let (open, show) = (path.to_owned(), path.to_owned());
        vec![
            self.act("Open", move || DockEvent::OpenFile { path: open.clone() }),
            self.act("Show in Files", move || DockEvent::ShowInFiles { path: show.clone() }),
        ]
    }

    fn row_menu(&self, row: &Row, dock: &WeakEntity<Self>) -> Vec<Item> {
        let pin_item = row.pin.as_ref().and_then(|pin| self.pin_item(pin));
        if let Some(Pin::File { path, .. }) = &row.pin {
            let mut items = self.file_menu(path);
            if let Some(pin_item) = pin_item {
                items.extend([Item::Separator, pin_item]);
            }
            return items;
        }
        let dock = dock.clone();
        let uninstall = move |app: crate::linux::LinuxApp, _: &mut Window, cx: &mut App| {
            let _ = dock.update(cx, |dock, cx| {
                let label = format!("Uninstall {}", app.name);
                let gone = item(label, move |_, cx| {
                    crate::linux::act(&app, crate::linux::Act::Uninstall, cx)
                });
                dock.menu = Some((dock.menu_at, vec![gone.destructive(), item("Cancel", |_, _| {})], true));
                cx.notify();
            });
        };
        let mut items = row.linux.as_ref().map(|app| crate::linux::menu(app, uninstall)).unwrap_or_default();
        if let Some(pin_item) = pin_item {
            items.insert(items.len().min(1), pin_item);
        }
        items
    }

    fn button_menu(&self, win: &DockWindow) -> Vec<Item> {
        let mut items = match &win.pin {
            Some(Pin::File { path, .. }) => self.file_menu(path),
            _ => Vec::new(),
        };
        if let Some(pin_item) = win.pin.as_ref().and_then(|pin| self.pin_item(pin)) {
            if !items.is_empty() {
                items.push(Item::Separator);
            }
            items.push(pin_item);
        }
        if win.open {
            if !items.is_empty() {
                items.push(Item::Separator);
            }
            let key = win.key.clone();
            items.push(self.act("Close", move || DockEvent::Close { key: key.clone() }));
        }
        items
    }

    fn window_button(
        &self,
        index: usize,
        win: &DockWindow,
        size: f32,
        bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
        dock: WeakEntity<Self>,
        theme: &Theme,
        cx: &mut App,
    ) -> impl IntoElement {
        let active = win.open && self.state.front.as_ref() == Some(&win.key);
        let icon = icon_element(&win.icon, size, theme, cx);
        let on = self.on.clone();
        let key = win.key.clone();
        let (from, to) = if active { (4., 12.) } else { (12., 4.) };
        let changed = self.front.moved() && (active || self.previous_front == Some(index));
        let indicator = div()
            .absolute()
            .bottom(px(-8.))
            .h_1()
            .rounded_full()
            .bg(theme.foreground)
            .when(win.minimized, |el| el.opacity(0.4));
        let indicator = if !win.open {
            None
        } else if changed {
            Some(
                indicator
                    .w(px(from))
                    .with_animation(
                        ElementId::NamedInteger(win.key.clone(), self.front.generation as u64),
                        motion::ease(),
                        move |el, t| el.w(px(from + (to - from) * t)),
                    )
                    .into_any_element(),
            )
        } else {
            Some(indicator.w(px(to)).into_any_element())
        };
        let open = win.open;
        let pin = win.pin.clone();
        let menu = self.button_menu(win);
        let drag = win.pin.clone().filter(|_| self.pinning).map(|pin| DockDrag::new(pin, win.icon.clone()));
        div()
            .id(ElementId::Name(win.key.clone()))
            .relative()
            .flex()
            .size(px(size))
            .flex_none()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .on_click({
                let bounds = bounds.clone();
                let on = on.clone();
                move |_, window, cx| {
                    if let Some(bounds) = bounds.get().filter(|_| !active) {
                        crate::wm::launch_from(bounds, cx);
                    }
                    let event = match (&pin, open) {
                        (_, true) => DockEvent::Activate { key: key.clone(), front: active },
                        (Some(Pin::File { path, .. }), false) => DockEvent::OpenFile { path: path.clone() },
                        (Some(Pin::App { key }), false) => DockEvent::Open { key: key.clone().into() },
                        (None, false) => return,
                    };
                    on(event, window, cx)
                }
            })
            .on_mouse_down(gpui::MouseButton::Right, {
                let on = on.clone();
                move |event, window, cx| {
                    if menu.is_empty() {
                        return;
                    }
                    cx.stop_propagation();
                    let items = menu.clone();
                    let _ = dock.update(cx, |dock, cx| {
                        dock.menu = Some((event.position, items, false));
                        cx.notify();
                    });
                    on(DockEvent::Menu { open: true }, window, cx);
                }
            })
            .when_some(drag, |el, drag| el.on_drag(drag, |drag, grab, _, cx| drag.grabbed(grab, cx)))
            .child(icon)
            .child(crate::wm::track_bounds(bounds))
            .children(indicator)
    }

    fn install(&self, theme: &Theme) -> impl IntoElement {
        let on = self.on.clone();
        let primary = theme.primary;
        div()
            .id("install")
            .flex()
            .flex_none()
            .h(px(BUTTON))
            .items_center()
            .px_5()
            .rounded_full()
            .bg(primary)
            .hover(move |s| s.bg(primary.alpha(0.85)))
            .text_size(px(16.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(Color::WHITE)
            .cursor_pointer()
            .on_click(move |_, window, cx| on(DockEvent::Install, window, cx))
            .child("Install innaticalOS")
    }
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let focus = self.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        if self.typing.is_none() {
            let this = cx.entity().downgrade();
            self.typing = Some(Typing::new(
                TextInputAction::Go,
                move |deleted, text, _, cx| {
                    let _ = this.update(cx, |dock, cx| dock.type_text(deleted, text, cx));
                },
                cx,
            ));
        }
        let searching = self.state.searching;
        if self.opened.track(searching) == Some(true) && !searching {
            self.search_closed = Some(Instant::now());
        }
        let closing = !searching
            && !cx.reduce_motion()
            && self
                .search_closed
                .is_some_and(|at| at.elapsed() < Duration::from_millis(200));
        if closing {
            window.request_animation_frame();
        }
        let clipboard = self.state.clipboard;
        self.clip_opened.track(clipboard);
        let dock_menu = self.dock_menu();
        if (searching || clipboard || dock_menu) && !focus.is_focused(window) {
            window.focus(&focus, cx);
        }
        let active = window.is_window_active();
        if dock_menu && !searching && !clipboard && self.was_active && !active {
            self.close_menu(cx);
            let on = self.on.clone();
            window.defer(cx, move |window, cx| on(DockEvent::Menu { open: false }, window, cx));
        }
        if (searching || clipboard) && self.was_active && !active {
            let on = self.on.clone();
            let close = if clipboard {
                DockEvent::CloseClipboard
            } else {
                DockEvent::CloseSearch
            };
            window.defer(cx, move |window, cx| on(close, window, cx));
        }
        self.was_active = active;
        if !searching && !clipboard {
            self.bounds.borrow_mut()[1] = None;
            if self.menu.as_ref().is_none_or(|(.., search)| *search) {
                self.bounds.borrow_mut()[2] = None;
                self.menu = None;
            }
        }

        self.glass.begin();
        let screen = Screen::of(window);
        self.pinning = self.state.pinning && !screen.compact();
        self.columns = if screen.across() < 440. { 4 } else { COLUMNS };
        let compact = self.state.front.is_some() && screen.compact();
        let hidden = (self.state.hidden || compact) && !searching && !clipboard;
        self.hidden.track(hidden);
        let front = self
            .state
            .front
            .as_ref()
            .and_then(|key| self.state.windows.iter().position(|w| &w.key == key));
        self.previous_front = self.front.track(front).flatten();

        let weak = cx.entity().downgrade();
        let dock = weak.clone();
        let panel = if clipboard {
            Some(self.clip_panel(weak, &theme, window, cx))
        } else {
            (searching || closing).then(|| self.panel(weak, &theme, window, cx))
        };
        let across = screen.across();
        let size = button_size(across, self.state.windows.len(), self.state.live);
        let search = SEARCH_WIDTH.min(across - 32.0 - PAD * 2.0);
        let shown = self.shown.clone();
        let mut nav = div()
            .flex()
            .items_center()
            .gap(px(GAP))
            .p(px(PAD))
            .relative()
            .occlude()
            .children(panel)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(self.glass.pane(Pane::new(BLUR, BUTTON / 2.), move || shown.get()))
                    .child(crate::icon::tile_shadow(BUTTON / 2., &theme))
                    .child(div().rounded_full().bg(theme.frost).child(self.search(search, &theme)))
                    .child(crate::icon::tile_outline(BUTTON / 2., &theme)),
            )
            .when(self.state.live, |el| el.child(self.install(&theme)))
            .when(self.pinning, |el| {
                let (dock, on) = (dock.clone(), self.on.clone());
                let keep = Rc::new(move |pins: Vec<Pin>, window: &mut Window, cx: &mut App| {
                    let Ok(before) = dock.update(cx, |dock, cx| {
                        dock.aim(Some(window.mouse_position()), cx);
                        dock.take_aim(cx)
                    }) else {
                        return;
                    };
                    if !pins.is_empty() {
                        on(DockEvent::Pin { pins, before }, window, cx);
                    }
                });
                let keep_files = keep.clone();
                el.on_drag_move(cx.listener(|dock, event: &DragMoveEvent<DockDrag>, _, cx| {
                    dock.aim(Some(event.event.position), cx);
                }))
                .on_drag_move(cx.listener(|dock, event: &DragMoveEvent<Dragged>, _, cx| {
                    let keeps = !event.drag(cx).keep.is_empty();
                    dock.aim(keeps.then_some(event.event.position), cx);
                }))
                .on_drop(move |drag: &DockDrag, window, cx| keep(vec![drag.pin.clone()], window, cx))
                .on_drop(move |dragged: &Dragged, window, cx| {
                    keep_files(dragged.keep.iter().map(|file| file.pin()).collect(), window, cx)
                })
            });
        let windows: Vec<_> = self.state.windows.clone();
        let mut spots = Vec::new();
        let mut slots = Vec::new();
        let marker = || {
            div().absolute().top(px(2.)).bottom(px(2.)).w(px(3.)).rounded_full().bg(theme.primary)
        };
        let last = windows.iter().filter(|w| w.pinned).count().checked_sub(1);
        for (index, win) in windows.iter().enumerate() {
            if index > 0 && windows[index - 1].pinned && !win.pinned {
                nav = nav.child(div().mx_1().h_8().w(px(1.)).flex_none().bg(theme.foreground.alpha(0.2)));
            }
            let bounds = Rc::new(Cell::new(None));
            if win.open {
                spots.push((win.key.clone(), bounds.clone()));
            }
            slots.push(bounds.clone());
            let beside = px(-(GAP + 3.) / 2.);
            let mark = match self.aim {
                Some(aim) if aim == index => Some(marker().left(beside)),
                Some(aim) if last == Some(index) && aim == index + 1 => Some(marker().right(beside)),
                _ => None,
            };
            let button = self.window_button(index, win, size, bounds, dock.clone(), &theme, cx);
            nav = nav.child(div().relative().flex_none().child(button).children(mark));
        }
        self.slots = slots;
        if self.aim.is_some() && windows.is_empty() {
            nav = nav.child(marker().top(px(PAD + 2.)).bottom(px(PAD + 2.)).right(px(0.)));
        }
        if let Some(report) = self.on_spots.clone() {
            let reported = self.reported_spots.clone();
            // Painted after the buttons, so their bounds are known.
            nav = nav.child(
                canvas(
                    |_, _, _| {},
                    move |_, _, _, cx| {
                        let now: Vec<_> = spots
                            .iter()
                            .filter_map(|(key, b)| b.get().map(|b| (key.clone(), b)))
                            .collect();
                        if *reported.borrow() != now {
                            *reported.borrow_mut() = now.clone();
                            report(now, cx);
                        }
                    },
                )
                .absolute()
                .size_0(),
            );
        }
        let nav_bounds = self.nav_bounds.clone();
        nav = nav.child(
            canvas(
                |_, _, _| {},
                move |bounds, _, _, _| nav_bounds.set(Some(bounds)),
            )
            .absolute()
            .inset_0(),
        );
        if self.on_bounds.is_some() {
            let report = self.report_bounds();
            nav = nav.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, _, cx| report(0, (!hidden).then_some(bounds), cx),
                )
                .absolute()
                .inset_0(),
            );
        }

        let slide = HEIGHT + 32.0;
        let shown = self.shown.clone();
        let place = move |el: gpui::Div, t: f32| {
            shown.set(1.0 - t);
            el.bottom(px(LIFT - slide * t)).opacity(1.0 - t)
        };
        let row = div()
            .absolute()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(nav);
        let row = if self.hidden.moved() {
            let (from, to) = if hidden { (0., 1.) } else { (1., 0.) };
            place(row, from)
                .with_animation(
                    ("dock-slide", self.hidden.generation),
                    motion::spring(),
                    move |el, t| place(el, from + (to - from) * t),
                )
                .into_any_element()
        } else {
            place(row, if hidden { 1. } else { 0. }).into_any_element()
        };

        let this = cx.entity().downgrade();
        let on = self.on.clone();
        div()
            .size_full()
            .relative()
            .font_family(crate::FONT)
            .when(searching || clipboard || dock_menu, |el| el.track_focus(&focus))
            .on_key_down(move |event, window, cx| {
                if let Some(Some(event)) = this.update(cx, |dock, cx| dock.key(event, cx)).ok() {
                    on(event, window, cx);
                }
            })
            .child(row)
            .children(self.glass.end())
            .children(self.menu.clone().map(|(at, items, search)| {
                let report = self.report_bounds();
                let report = Rc::new(report);
                let (weak, closed) = (cx.entity().downgrade(), report.clone());
                let on = self.on.clone();
                crate::menu::menu_reporting(
                    at,
                    items,
                    &theme,
                    move |window, cx| {
                        closed(2, None, cx);
                        let _ = weak.update(cx, |dock, cx| {
                            dock.menu = None;
                            cx.notify();
                        });
                        if !search {
                            on(DockEvent::Menu { open: false }, window, cx);
                        }
                    },
                    Some(Rc::new(move |bounds, cx| report(2, Some(bounds), cx))),
                )
            }))
    }
}

#[derive(Default)]
struct Decoded(std::collections::HashMap<u64, Option<Arc<Image>>>);

impl gpui::Global for Decoded {}

pub fn decode_image(url: &str, cx: &mut App) -> Option<Arc<Image>> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    cx.default_global::<Decoded>()
        .0
        .entry(hasher.finish())
        .or_insert_with(|| image_from_data_url(url))
        .clone()
}

/// Reads a `data:image/…` URL, without keeping it around like [`decode_image`] does.
pub fn image_from_data_url(url: &str) -> Option<Arc<Image>> {
    use base64::Engine;
    let (head, body) = url.strip_prefix("data:")?.split_once(',')?;
    let format = match head.split(';').next()? {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/svg+xml" => ImageFormat::Svg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        _ => return None,
    };
    let bytes = if head.ends_with(";base64") {
        base64::engine::general_purpose::STANDARD
            .decode(body)
            .ok()?
    } else {
        body.as_bytes().to_vec()
    };
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

pub fn app_art(
    name: &str,
    image: Option<&str>,
    glyph: bool,
    hue: Option<&str>,
    size: f32,
    theme: &Theme,
    cx: &mut App,
) -> AnyElement {
    let image = image.filter(|i| i.starts_with("data:image/"));
    let svgs = cx.svg_renderer();
    let art = cx.global_mut::<Icons>().app(image, glyph, hue, size, theme, &svgs);
    art_tile(name, art, image.is_none(), size, theme)
}

pub fn full_icon(art: &str, size: f32, power: Option<f32>, theme: &Theme, cx: &mut App) -> AnyElement {
    let art = cx.global_mut::<Icons>().full(art, size, power, theme);
    art_tile("", art, false, size, theme)
}

/// How an app looks in the store: always in its own colors, whatever the icon pack.
pub fn store_icon(app: &api::LinuxApp, size: f32, power: Option<f32>, theme: &Theme, cx: &mut App) -> AnyElement {
    if let Some(art) = &app.art {
        return full_icon(&art.tile, size, power, theme, cx);
    }
    let image = app.icon.as_deref().filter(|i| i.starts_with("data:image/"));
    let background = app.background.as_ref().map(|[top, bottom]| [top.as_str(), bottom.as_str()]);
    let (svgs, vivid) = (cx.svg_renderer(), theme.with_icons(IconPack::Duo));
    let art = cx.global_mut::<Icons>().pictured(image, background, size, power, &vivid, &svgs);
    art_tile(&app.name, art, image.is_none(), size, theme)
}

fn art_tile(name: &str, art: Arc<Image>, lettered: bool, size: f32, theme: &Theme) -> AnyElement {
    let bleed = BLEED * size / 64.0;
    let ink = if theme.dark {
        theme.accent.soft
    } else {
        Color::hex(0x020a1b)
    };
    let letter: SharedString = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default()
        .into();
    div()
        .relative()
        .flex()
        .size(px(size))
        .flex_none()
        .items_center()
        .justify_center()
        .child(
            img(art)
                .absolute()
                .top(px(-bleed))
                .left(px(-bleed))
                .size(px(size + bleed * 2.0)),
        )
        .when(lettered, |el| {
            el.child(
                div()
                    .relative()
                    .font_family(crate::DISPLAY)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(size * 0.44))
                    .text_color(ink)
                    .child(letter),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(key: &str) -> Pin {
        Pin::App { key: key.to_owned() }
    }

    #[test]
    fn keeps_things_before_what_they_were_dropped_on() {
        let mut pins = vec![app("a"), app("b"), app("c")];
        assert_eq!(keep_pin(&mut pins, app("a"), Some(&app("c"))), Some(1));
        assert_eq!(pins, [app("b"), app("a"), app("c")]);
        assert_eq!(keep_pin(&mut pins, app("b"), None), Some(2));
        assert_eq!(pins, [app("a"), app("c"), app("b")]);
        assert_eq!(keep_pin(&mut pins, app("d"), Some(&app("a"))), Some(0));
        assert_eq!(keep_pin(&mut pins, app("c"), Some(&app("c"))), None);
        assert_eq!(pins, [app("d"), app("a"), app("c"), app("b")]);
    }

    #[test]
    fn a_kept_app_and_its_window_share_a_button() {
        let window = |key: &'static str| DockWindow {
            pin: Some(app(key)),
            ..DockWindow::window(key.into(), key.into(), DockIcon::Letter(key.into()), false)
        };
        let item = SearchItem { key: "files".into(), name: "Files".into(), icon: DockIcon::Letter("F".into()), linux: None };
        let pins = [app("files"), app("settings"), app("gone")];
        let buttons = dock_buttons(&pins, vec![window("stats"), window("settings")], &[item], |_, _| None);
        let found: Vec<_> = buttons.iter().map(|b| (b.key.as_ref(), b.pinned, b.open)).collect();
        assert_eq!(found, [("files", true, false), ("settings", true, true), ("stats", false, true)]);
    }
}
