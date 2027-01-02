//! Stands in for the desktop's compositor: every app, the dock, the top bar and the control center is a
//! window of its own, and this places them, passes them input and answers what they ask for.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, Context, Entity, Keystroke, Pixels, PlatformInput, Point, Render, RenderImage,
    SharedString, Window, point, px, size,
};
use innos_desktop_protocol::{
    Area, Backdrop, Dropped, Event, Layout, Look, Outgoing, Permission, Pick, Picked, Pin, Question, Request, Saved, Width, WindowState,
    service::Power,
};
use innos_desktop_ui::layers::Layers;
use serde_json::{Value, json};
use ui::{
    Desktop,
    place_windows::{self as place, COMPACT, DOCK, MIN, TOP},
    session::{Session, View},
};

use crate::{
    fake::Fake,
    installer::Installer,
    machine::{Answer, Machine},
    scene::{Scene, Screen, app_of, default_accent},
    surface::{Backing, Surface, hidden},
    unlock::Unlock,
};

pub type Rect = Bounds<Pixels>;
type Listener = (Option<u32>, Box<dyn Fn(Value)>);

pub const APPEAR: Duration = Duration::from_millis(300);
pub const GROW: Duration = Duration::from_millis(420);
pub const COLLAPSE: Duration = Duration::from_millis(320);
pub const CLOSE: Duration = Duration::from_millis(180);
pub const REVEAL: Duration = Duration::from_millis(150);
pub const GLIDE: Duration = Duration::from_millis(300);
const READY_WAIT: Duration = Duration::from_secs(2);
const GRIP: f32 = 40.;
const SLOP: f32 = 4.;
const BAR: f32 = 40.;
const ASK: (f32, f32) = (460., 300.);
const QUESTION: &str = "permission/1";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    Home,
    Layer(u32),
    Window(u32),
}

enum Reply {
    Ui(oneshot::Sender<Answer>),
    Layers(u64),
}

struct Ask {
    view: Option<u32>,
    request: Request,
    reply: Reply,
}

/// Someone waiting for files to be chosen in a picker window.
struct Waiting {
    asker: Option<u32>,
    reply: Reply,
    window: u32,
}

/// Requests wait here until the next tick, since they're made while windows are being updated.
#[derive(Default)]
struct Inbox {
    seq: u64,
    asks: VecDeque<Ask>,
    listeners: Vec<Listener>,
}

pub struct Layer {
    pub name: &'static str,
    pub id: u32,
    pub surface: Surface,
    input: Vec<Rect>,
    pub backdrops: Vec<Backdrop>,
}

pub struct Native {
    pub id: u32,
    key: String,
    /// What it was opened as, with where it started, like `manual#backups`.
    name: String,
    route: Option<String>,
    layout: Layout,
    float: Layout,
    free: Option<Rect>,
    back: Option<Layout>,
    pub minimized: bool,
    pub fullscreen: bool,
    max: bool,
    pub square: bool,
    pub rect: Rect,
    pub glide: Option<(Rect, Instant)>,
    pub from: Option<Rect>,
    pub appeared: Instant,
    pub shown_at: Option<Instant>,
    pub collapsing: Option<Instant>,
    opened: Instant,
    ready: bool,
    pub surface: Surface,
}

/// A closed window, fading out.
pub struct Gone {
    pub picture: Option<Arc<RenderImage>>,
    pub rect: Rect,
    pub square: bool,
    pub at: Instant,
}

enum Grab {
    Move { id: u32, from: Rect, start: Point<Pixels>, size: gpui::Size<Pixels>, grip: (f32, f32), loose: bool, moved: bool },
    Resize { id: u32, edges: String, from: Rect, start: Point<Pixels> },
}

impl Grab {
    fn id(&self) -> u32 {
        match self {
            Grab::Move { id, .. } | Grab::Resize { id, .. } => *id,
        }
    }
}

pub struct Stage {
    pub size: (f32, f32),
    pub screen: Screen,
    /// Whether animations are skipped.
    pub still: bool,
    /// Whether it's drawn without real windows, which can't be see-through then.
    headless: bool,
    server: bool,
    fake: Arc<Fake>,
    api: api::Api,
    inbox: Rc<RefCell<Inbox>>,
    /// Counts restarts, so a window that opens after one is dropped.
    turn: u64,
    next: u32,
    pub home: Surface,
    desktop: Option<Entity<Desktop>>,
    panels: Option<Layers>,
    pub layers: Vec<Layer>,
    wanted: Vec<String>,
    pub windows: Vec<Native>,
    pub closing: Vec<Gone>,
    pub spots: HashMap<u32, Rect>,
    picks: HashMap<u64, Waiting>,
    /// Who waits for the person's password, to pair a phone.
    confirm: Option<Waiting>,
    allow: Option<Waiting>,
    machine: Machine,
    installer: Installer,
    look: Option<Look>,
    pub locked: bool,
    reveal: bool,
    dirty: bool,
    pointer: Point<Pixels>,
    pressed: Point<Pixels>,
    held: Option<Target>,
    over: Option<Target>,
    keys: Target,
    grab: Option<Grab>,
    pub preview: Option<Rect>,
    animated: bool,
    stale: Vec<Arc<RenderImage>>,
    pub problem: Option<SharedString>,
}

pub fn values(r: Rect) -> [f32; 4] {
    [r.origin.x.into(), r.origin.y.into(), r.size.width.into(), r.size.height.into()]
}

pub fn rect([x, y, w, h]: [f32; 4]) -> Rect {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn rect_of(area: Area) -> Rect {
    rect([area.x as f32, area.y as f32, area.w as f32, area.h as f32])
}

fn area_of(r: Rect) -> Area {
    let [x, y, w, h] = values(r).map(|v| v.round() as i32);
    Area { x, y, w, h }
}

fn place_of(layout: Layout) -> place::Layout {
    let name = serde_json::to_value(layout).unwrap_or_default();
    name.as_str().and_then(place::Layout::named).unwrap_or(place::Layout::Free)
}

fn layout_of(layout: place::Layout) -> Layout {
    serde_json::from_value(layout.name().into()).unwrap_or(Layout::Default)
}

fn free_snap(others: impl Iterator<Item = Layout>) -> Layout {
    let snapped: Vec<Layout> = others.filter(|l| *l == Layout::Max || !l.quarters().is_empty()).collect();
    if snapped.is_empty() || snapped.contains(&Layout::Max) {
        return Layout::Default;
    }
    let taken: Vec<Layout> = snapped.iter().flat_map(|l| l.quarters().iter().copied()).collect();
    use Layout::*;
    [Left, Right, TopLeft, TopRight, BottomLeft, BottomRight]
        .into_iter()
        .find(|l| l.quarters().iter().all(|q| !taken.contains(q)))
        .unwrap_or(Default)
}

fn resized(from: Rect, edges: &str, by: Point<Pixels>, most: f32) -> Rect {
    let ([mut x, mut y, mut w, mut h], dx, dy) = (values(from), f32::from(by.x), f32::from(by.y));
    let (right, bottom) = (x + w, y + h);
    if edges.contains("left") {
        w = (w - dx).min(most).max(MIN.0);
        x = right - w;
    }
    if edges.contains("right") {
        w = (w + dx).min(most).max(MIN.0);
    }
    if edges.contains("top") {
        h = (h - dy).min(bottom - TOP).max(MIN.1);
        y = bottom - h;
    }
    if edges.contains("bottom") {
        h = (h + dy).max(MIN.1);
    }
    rect([x, y, w, h].map(f32::round))
}

fn at(input: &PlatformInput) -> Option<Point<Pixels>> {
    match input {
        PlatformInput::MouseDown(event) => Some(event.position),
        PlatformInput::MouseUp(event) => Some(event.position),
        PlatformInput::MouseMove(event) => Some(event.position),
        PlatformInput::Scroll(event) => Some(event.position),
        _ => None,
    }
}

/// The same mouse event as a window at `origin` sees it.
fn seen_from(mut input: PlatformInput, origin: Point<Pixels>) -> PlatformInput {
    match &mut input {
        PlatformInput::MouseDown(event) => event.position -= origin,
        PlatformInput::MouseUp(event) => event.position -= origin,
        PlatformInput::MouseMove(event) => event.position -= origin,
        PlatformInput::Scroll(event) => event.position -= origin,
        _ => {}
    }
    input
}

fn dialog(key: &str) -> bool {
    key.starts_with("picker/") || key.starts_with("permission/")
}

impl Native {
    /// Where it is, as the command line writes it.
    fn place(&self) -> String {
        match (self.layout, self.free) {
            (Layout::Free, Some(free)) => format!("{}x{}", f32::from(free.size.width).round(), f32::from(free.size.height).round()),
            (layout, _) => place_of(layout).name().to_owned(),
        }
    }

    fn size(&self) -> (f32, f32) {
        (self.rect.size.width.into(), self.rect.size.height.into())
    }
}

impl Stage {
    pub fn new(scene: &Scene, fake: Arc<Fake>, headless: bool, cx: &mut Context<Self>) -> Self {
        let mut machine = Machine::new(scene.sizes[0]);
        if scene.new_phone {
            machine.add_phone();
        }
        if scene.phone_asks {
            machine.ask_to_read();
        }
        if let Some(permissions) = fake.permissions() {
            machine.set_permissions(permissions);
        }
        let mut stage = Self {
            size: scene.sizes[0],
            screen: scene.screen,
            still: cx.reduce_motion(),
            headless,
            server: scene.server,
            api: api::Api::new("http://demo.innos", fake.clone()),
            fake,
            inbox: Rc::default(),
            turn: 0,
            next: 1,
            home: Surface::new(scene.sizes[0]),
            desktop: None,
            panels: None,
            layers: Vec::new(),
            wanted: Vec::new(),
            windows: Vec::new(),
            closing: Vec::new(),
            spots: HashMap::new(),
            picks: HashMap::new(),
            confirm: None,
            allow: None,
            machine,
            installer: Installer::default(),
            look: None,
            locked: false,
            reveal: false,
            dirty: false,
            pointer: Point::default(),
            pressed: Point::default(),
            held: None,
            over: None,
            keys: Target::Home,
            grab: None,
            preview: None,
            animated: false,
            stale: Vec::new(),
            problem: None,
        };
        stage.start(cx);
        stage
    }

    /// Starts over as this scene, with no apps open.
    pub fn restart(&mut self, scene: &Scene, cx: &mut Context<Self>) {
        self.turn += 1;
        self.fake.show(scene);
        (self.server, self.screen) = (scene.server, scene.screen);
        for mut window in std::mem::take(&mut self.windows) {
            window.surface.close(cx);
            self.stale.extend(window.surface.picture);
        }
        for mut layer in std::mem::take(&mut self.layers) {
            layer.surface.close(cx);
            self.stale.extend(layer.surface.picture);
        }
        self.stale.extend(std::mem::take(&mut self.closing).into_iter().filter_map(|gone| gone.picture));
        self.home.close(cx);
        (self.desktop, self.panels, self.inbox, self.look) = (None, None, Rc::default(), None);
        (self.held, self.over, self.grab, self.preview) = (None, None, None, None);
        (self.keys, self.locked, self.reveal) = (Target::Home, false, false);
        self.wanted.clear();
        self.spots.clear();
        self.picks.clear();
        (self.confirm, self.allow) = (None, None);
        ui::forget_data(cx);
        self.start(cx);
    }

    /// Shows another screen. Locking keeps the apps that are open.
    pub fn show(&mut self, scene: &Scene, cx: &mut Context<Self>) {
        let session = |screen| matches!(screen, Screen::Home | Screen::Lock);
        if self.server == scene.server && session(self.screen) && session(scene.screen) && !self.wanted.is_empty() {
            self.lock(scene.screen == Screen::Lock, cx);
        } else {
            self.restart(scene, cx);
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.locked = self.screen == Screen::Lock;
        let compositor = (!self.server).then(|| {
            let inbox = self.inbox.clone();
            let ask: ui::session::CompositorRequest = Rc::new(move |view, body| {
                let (reply, answer) = oneshot::channel();
                match serde_json::from_value::<Request>(body) {
                    Ok(request) => inbox.borrow_mut().asks.push_back(Ask { view, request, reply: Reply::Ui(reply) }),
                    Err(error) => drop(reply.send(Err(error.to_string()))),
                }
                Box::pin(async move { answer.await.unwrap_or_else(|_| Err("the demo started over".into())) })
            });
            ask
        });
        ui::prefs::set_default_accent(default_accent(self.server), cx);
        ui::set_apple(self.server && cfg!(target_os = "macos"));
        let keys = self.machine.keys();
        ui::set_keys(keys.primary == innos_desktop_protocol::Primary::Super, keys.apple_keyboard);
        cx.set_global(Session {
            api: self.api.clone(),
            host: if self.server { self.fake.host() } else { "localhost".to_owned() }.into(),
            reauth: None,
            pick_file: compositor.clone().map(|compositor| {
                let api = self.api.clone();
                let pick: ui::session::PickFile =
                    Rc::new(move |accept, many| Box::pin(ui::picker::pick_bytes(api.clone(), compositor.clone(), accept, many)));
                pick
            }),
            reload: None,
            compositor_on: compositor.as_ref().map(|_| {
                let inbox = self.inbox.clone();
                let on: ui::session::CompositorListen = Rc::new(move |view, listener| inbox.borrow_mut().listeners.push((view, listener)));
                on
            }),
            compositor,
            drops: None,
            view: View::Desktop,
        });

        let full = self.size;
        self.home.resize(full, cx);
        let this = cx.entity().downgrade();
        let turn = self.turn;
        if matches!(self.screen, Screen::Unlock | Screen::UnlockKey) {
            let (password, fake) = (self.screen == Screen::Unlock, self.fake.clone());
            return self.open_window(Target::Home, full, cx, move |window, cx| cx.new(|cx| Unlock::new(password, fake, window, cx)));
        }
        if self.screen == Screen::Installer {
            self.installer = Installer::default();
            let view = |window: &mut Window, cx: &mut App| cx.new(|cx| Desktop::with_view(View::Install, None, |_| {}, window, cx));
            return self.open_window(Target::Home, full, cx, view);
        }
        self.open_window(Target::Home, full, cx, move |window, cx| {
            let desktop = cx.new(|cx| Desktop::with_view(View::Desktop, None, |_| {}, window, cx));
            let made = desktop.clone();
            cx.defer(move |cx| {
                let _ = this.update(cx, |stage, _| {
                    if stage.turn == turn {
                        stage.desktop = Some(made);
                    }
                });
            });
            desktop
        });
        if self.server {
            return;
        }

        let inbox = self.inbox.clone();
        let send = Rc::new(move |view, request| {
            let mut inbox = inbox.borrow_mut();
            inbox.seq += 1;
            let seq = inbox.seq;
            inbox.asks.push_back(Ask { view, request, reply: Reply::Layers(seq) });
            seq
        });
        let panels = Layers::new(send, cx.global::<ui::Theme>().dark, true, cx);
        panels.follow_installs(cx);
        let (bar, dock, control) = (panels.bar.clone(), panels.dock.clone(), panels.control.clone());
        self.panels = Some(panels);
        for (name, size) in [("dock", full), ("bar", (full.0, BAR)), ("control", full)] {
            let id = self.next();
            self.layers.push(Layer { name, id, surface: Surface::new(size), input: Vec::new(), backdrops: Vec::new() });
            let (bar, dock, control) = (bar.clone(), dock.clone(), control.clone());
            match name {
                "dock" => self.open_window(Target::Layer(id), size, cx, move |_, _| dock),
                "control" => self.open_window(Target::Layer(id), size, cx, move |_, _| control),
                _ => self.open_window(Target::Layer(id), size, cx, move |_, _| bar),
            }
            self.tell_layers(Outgoing::Event { event: Event::Layer { name: name.into(), id } }, cx);
        }
    }

    fn next(&mut self) -> u32 {
        let id = self.next;
        self.next += 1;
        id
    }

    fn open_window<V: Render>(
        &mut self,
        target: Target,
        size: (f32, f32),
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) {
        let opening = cx.open_window(hidden(size), |window, cx| {
            let view = build(window, cx);
            cx.new(|_| Backing(view.into()))
        });
        let turn = self.turn;
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let _ = this.update(cx, |stage, cx| match opened {
                Ok(window) => stage.opened(target, turn, window.into(), cx),
                Err(error) => stage.problem = Some(format!("{error:#}").into()),
            });
        })
        .detach();
    }

    fn opened(&mut self, target: Target, turn: u64, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let full = self.size;
        let wanted = match target {
            _ if self.turn != turn => None,
            Target::Home => Some((full, &mut self.home)),
            Target::Layer(id) => self.layers.iter_mut().find(|l| l.id == id).map(|l| (l.surface.size, &mut l.surface)),
            Target::Window(id) => self.windows.iter_mut().find(|n| n.id == id).map(|n| (n.size(), &mut n.surface)),
        };
        let Some((wanted, surface)) = wanted else {
            let _ = cx.update_window(window, |_, window, _| window.remove_window());
            return;
        };
        surface.window = Some(window);
        surface.touch();
        let _ = cx.update_window(window, |_, window, _| window.resize(size(px(wanted.0), px(wanted.1))));
    }

    /// Answers what was asked since the last time, then draws what's due. Says whether the screen changed.
    pub fn tick(&mut self, all: bool, cx: &mut Context<Self>) -> bool {
        self.answer(cx);
        if let Some(screen) = self.fake.take_session() {
            let scene = Scene { server: self.server, screen, ..Default::default() };
            self.restart(&scene, cx);
        }
        self.screen = match self.screen {
            Screen::Home | Screen::Lock if self.locked => Screen::Lock,
            Screen::Lock => Screen::Home,
            Screen::RecoveryKey if !self.wanted.is_empty() => Screen::Home,
            _ if self.server => self.fake.screen(),
            screen => screen,
        };

        let mut changed = false;
        let mut idle = true;
        let headless = self.headless;
        let mut surfaces: Vec<(&mut Surface, bool)> = vec![(&mut self.home, false)];
        surfaces.extend(self.layers.iter_mut().map(|l| (&mut l.surface, headless)));
        surfaces.extend(self.windows.iter_mut().map(|n| (&mut n.surface, headless)));
        for (surface, solid) in surfaces {
            let turn = idle && surface.idle();
            idle &= !turn;
            match surface.draw(all || turn, solid, cx) {
                Ok(Some(old)) => {
                    changed = true;
                    self.stale.extend(old);
                }
                Ok(None) => {}
                Err(error) => self.problem = Some(format!("{error:#}").into()),
            }
        }
        changed |= self.follow_backdrops();
        for window in &mut self.windows {
            let ready = window.surface.picture.is_some() && (window.ready || window.opened.elapsed() > READY_WAIT);
            if ready && window.shown_at.is_none() {
                window.shown_at = Some(Instant::now());
                changed = true;
            }
        }
        let still = self.still;
        let stale = &mut self.stale;
        self.closing.retain_mut(|gone| {
            let keep = !still && gone.at.elapsed() < CLOSE;
            if !keep {
                stale.extend(gone.picture.take());
            }
            keep
        });
        let animated = !self.still && (!self.closing.is_empty() || self.windows.iter().any(Self::animating));
        let changed = changed || animated || self.animated;
        self.animated = animated;
        changed
    }

    fn set_backdrops(&mut self, layer: Option<u32>, backdrops: Vec<Backdrop>) {
        if let Some(layer) = self.layers.iter_mut().find(|l| Some(l.id) == layer) {
            layer.backdrops = backdrops;
        }
    }

    /// Takes what the layers just drawn want blurred, so it's shown along with them.
    fn follow_backdrops(&mut self) -> bool {
        let asks = std::mem::take(&mut self.inbox.borrow_mut().asks);
        let (blurs, others): (VecDeque<_>, _) =
            asks.into_iter().partition(|ask| matches!(ask.request, Request::Backdrops { .. }));
        self.inbox.borrow_mut().asks = others;
        let any = !blurs.is_empty();
        for ask in blurs {
            if let Request::Backdrops { backdrops } = ask.request {
                self.set_backdrops(ask.view, backdrops);
            }
        }
        any
    }

    fn animating(window: &Native) -> bool {
        let during = |at: Option<Instant>, time| at.is_some_and(|at| at.elapsed() < time);
        during(Some(window.appeared), GROW)
            || during(window.shown_at, REVEAL)
            || during(window.collapsing, COLLAPSE)
            || during(window.glide.map(|(_, at)| at), GLIDE)
    }

    /// Pictures that aren't shown anymore, for the window that showed them to forget.
    pub fn stale(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.stale)
    }

    fn answer(&mut self, cx: &mut Context<Self>) {
        loop {
            let ask = self.inbox.borrow_mut().asks.pop_front();
            if let Some(Ask { view, request, reply }) = ask {
                match request {
                    Request::PickFiles(pick) => self.pick(pick, view, reply, cx),
                    Request::PairPhone { on: true } => {
                        let about = Question::Password { reason: "Show a code that pairs a phone?".into(), own: true };
                        let window = self.question("Settings", about, cx);
                        self.confirm = Some(Waiting { asker: view, reply, window });
                    }
                    Request::AllowService { app, more } => {
                        let about = Question::Service { app, powers: vec![Power::Background, Power::Network], more };
                        let window = self.question("Acme VPN", about, cx);
                        self.allow = Some(Waiting { asker: view, reply, window });
                    }
                    _ => {
                        let answer = self.handle(view, request, cx);
                        self.reply(view, reply, answer, cx);
                    }
                }
                self.animated = true;
            } else if std::mem::take(&mut self.dirty) {
                let event = self.snapshot();
                self.tell_everyone(event, cx);
            } else {
                break;
            }
        }
    }

    fn reply(&mut self, view: Option<u32>, reply: Reply, answer: Answer, cx: &mut Context<Self>) {
        match reply {
            Reply::Ui(reply) => {
                let target = view.map_or(Target::Home, Target::Window);
                if let Some(surface) = self.surface(target) {
                    surface.touch();
                }
                let _ = reply.send(answer);
            }
            Reply::Layers(seq) => {
                let message = match answer {
                    Ok(ok) => Outgoing::Ok { seq, ok },
                    Err(error) => Outgoing::Error { seq, error },
                };
                self.tell_layers(message, cx);
            }
        }
    }

    fn tell_layers(&mut self, message: Outgoing, cx: &mut Context<Self>) {
        if let Some(panels) = &self.panels {
            panels.receive(message, cx);
        }
        for layer in &mut self.layers {
            layer.surface.touch();
        }
    }

    fn tell(&mut self, view: Option<u32>, event: &Event) {
        if let Some(surface) = self.surface(view.map_or(Target::Home, Target::Window)) {
            surface.touch();
        }
        let Ok(event) = serde_json::to_value(event) else { return };
        for (wanted, listener) in &self.inbox.borrow().listeners {
            if *wanted == view {
                listener(event.clone());
            }
        }
    }

    fn tell_everyone(&mut self, event: Event, cx: &mut Context<Self>) {
        self.tell(None, &event);
        self.tell_layers(Outgoing::Event { event }, cx);
    }

    fn handle(&mut self, from: Option<u32>, request: Request, cx: &mut Context<Self>) -> Answer {
        if let Some((answer, event)) = self.machine.answer(&request) {
            if let Some(Event::Keys(keys)) = event {
                ui::set_keys(keys.primary == innos_desktop_protocol::Primary::Super, keys.apple_keyboard);
            }
            if let Some(event) = event {
                self.tell_everyone(event, cx);
            }
            if matches!(request, Request::SetDisplay { .. }) && self.size != self.machine.size() {
                self.fit(self.machine.size(), cx);
            }
            return answer;
        }
        let target = |id: Option<u32>| {
            let id = id.or(from).ok_or("no window")?;
            self.windows.iter().any(|n| n.id == id).then_some(id).ok_or("no such window")
        };
        match request {
            Request::Ping => return Ok(json!("pong")),
            Request::Windows => return serde_json::to_value(self.snapshot()).map_err(|e| e.to_string()),
            Request::System => {
                let greeter = matches!(self.screen, Screen::SignIn | Screen::Setup);
                return Ok(json!({
                    "live_token": (!greeter).then_some("demo"), "live": false, "welcome": greeter, "greeter": greeter,
                    "home": "http://demo.innos/", "look": self.look, "keyboard": "us", "can_lock": true, "locked": self.locked,
                }));
            }
            Request::Apps => return Ok(self.fake.linux_apps()),
            Request::Open { key, .. } if key.starts_with("app/") => return Err("it's only an icon".into()),
            Request::Open { key, route, state, from, .. } => {
                let view = View::Window { key: key.clone(), route: route.clone().unwrap_or_else(|| "/".into()) };
                return Ok(json!(self.open(key.clone(), key, view, route, state, from.map(rect_of), cx)));
            }
            Request::OpenLayer { name } => {
                let id = self.layers.iter().find(|l| l.name == name).map(|l| l.id).ok_or("no such layer")?;
                if !self.wanted.contains(&name) {
                    self.wanted.push(name);
                }
                return Ok(json!(id));
            }
            Request::Ready => {
                if let Some(window) = self.windows.iter_mut().find(|n| Some(n.id) == from) {
                    window.ready = true;
                }
            }
            Request::DockSpots { spots } => self.spots = spots.into_iter().map(|s| (s.id, rect_of(s.area))).collect(),
            Request::Focus { id: Some(id), from: icon } => {
                let id = target(Some(id))?;
                self.raise_from(id, icon.map(rect_of), cx);
            }
            Request::Focus { id: None, .. } => self.focus(Target::Home, cx),
            Request::Close { id } => {
                let id = target(id)?;
                self.close(id, cx);
            }
            Request::Minimize { id } => {
                let id = target(id)?;
                self.minimize(id, cx);
            }
            Request::Maximize { id } => {
                let id = target(id)?;
                self.toggle_max(id, cx);
            }
            Request::Fullscreen { id } => {
                let id = target(id)?;
                let on = self.window(id).is_some_and(|n| !n.fullscreen);
                self.set_fullscreen(id, on, cx);
            }
            Request::Restore { id } => {
                let id = target(id)?;
                self.change(id, cx, |n| {
                    (n.layout, n.back, n.fullscreen) = (n.float, None, false);
                });
            }
            Request::Snap { id, layout } => {
                let id = target(id)?;
                self.snap(id, layout, cx);
            }
            Request::Move => {
                let id = target(None)?;
                self.start_move(id);
            }
            Request::Resize { edges } => {
                let id = target(None)?;
                self.start_resize(id, edges);
            }
            Request::Route { route } => {
                let id = target(None)?;
                if let Some(window) = self.windows.iter_mut().find(|n| n.id == id) {
                    window.route = Some(route);
                }
                self.dirty = true;
            }
            Request::Input { rects } => {
                if let Some(layer) = self.layers.iter_mut().find(|l| Some(l.id) == from) {
                    layer.input = rects.into_iter().map(rect_of).collect();
                }
            }
            Request::Backdrops { backdrops } => self.set_backdrops(from, backdrops),
            Request::Keyboard { take: true } => {
                if let Some(id) = from.filter(|id| self.layers.iter().any(|l| l.id == *id)) {
                    self.focus(Target::Layer(id), cx);
                }
            }
            Request::Keyboard { take: false } => self.focus_top(cx),
            Request::Lock => self.lock(true, cx),
            Request::Unlock { password } => {
                if password.is_empty() {
                    return Err("wrong_password".into());
                }
                self.lock(false, cx);
            }
            Request::Fit { height, .. } => {
                let (height, most) = (height as f32, self.size.1 - TOP - DOCK);
                if let Some(window) = self.windows.iter().find(|n| n.key == QUESTION).map(|n| n.id) {
                    self.change(window, cx, |n| {
                        if let Some(free) = &mut n.free {
                            free.size.height = px(height);
                            free.origin.y = px((TOP + (most - height) / 2.).round());
                        }
                    });
                }
            }
            Request::Permit { .. } => {
                if let Some(window) = self.windows.iter().find(|n| n.key == QUESTION).map(|n| n.id) {
                    self.close(window, cx);
                }
            }
            Request::Confirmed { password: Some(password), .. } if password == "wrong" => return Err("wrong_password".into()),
            Request::Confirmed { password, .. } => {
                let window = self.windows.iter().find(|n| n.key == QUESTION).map(|n| n.id);
                if password.is_some()
                    && let Some(waiting) = self.confirm.take()
                {
                    let answer = self.handle(None, Request::PairPhone { on: true }, cx);
                    self.reply(waiting.asker, waiting.reply, answer, cx);
                }
                if password.is_some()
                    && let Some(waiting) = self.allow.take()
                {
                    self.reply(waiting.asker, waiting.reply, Ok(json!(true)), cx);
                }
                if let Some(window) = window {
                    self.close(window, cx);
                }
            }
            Request::Picked { id, paths, filter } => {
                if let Some(waiting) = self.picks.remove(&id) {
                    let answer = paths.map_or(Value::Null, |paths| json!(Picked { paths, filter }));
                    self.reply(waiting.asker, waiting.reply, Ok(answer), cx);
                    self.close(waiting.window, cx);
                }
            }
            Request::DropOnDock { paths, apps } => {
                let dock = self.layers.iter().find(|l| l.name == "dock" && self.layer_shown(l));
                if !dock.is_some_and(|dock| dock.input.iter().any(|r| r.contains(&self.pointer))) {
                    let home = !self.locked && self.under(self.pointer) == Target::Home;
                    return Ok(json!(if home {
                        Dropped::Home { x: self.pointer.x.into(), y: self.pointer.y.into() }
                    } else {
                        Dropped::Elsewhere
                    }));
                }
                let files = paths.into_iter().map(|path| Pin::File { path, mime: String::new() });
                for pin in files.chain(apps.into_iter().map(|key| Pin::App { key })) {
                    self.machine.pin(pin, None);
                }
                let pins = self.machine.pins();
                self.tell_everyone(Event::Pins { pins }, cx);
                return Ok(json!(Dropped::Dock));
            }
            Request::Chrome { look, .. } => {
                if let Some(look) = look
                    && self.look.as_ref() != Some(&look)
                {
                    self.look = Some(look.clone());
                    self.tell_layers(Outgoing::Event { event: Event::Look(look) }, cx);
                }
            }
            Request::Appearance { dark } => self.tell(None, &Event::Appearance { dark }),
            Request::Installer { request } => return Ok(self.installer.answer(&request)),
            _ => {}
        }
        Ok(Value::Null)
    }

    fn window(&self, id: u32) -> Option<&Native> {
        self.windows.iter().find(|n| n.id == id)
    }

    fn surface(&mut self, target: Target) -> Option<&mut Surface> {
        match target {
            Target::Home => Some(&mut self.home),
            Target::Layer(id) => self.layers.iter_mut().find(|l| l.id == id).map(|l| &mut l.surface),
            Target::Window(id) => self.windows.iter_mut().find(|n| n.id == id).map(|n| &mut n.surface),
        }
    }

    fn snapshot(&self) -> Event {
        let windows = self
            .windows
            .iter()
            .map(|n| WindowState {
                id: n.id,
                key: n.key.clone(),
                title: None,
                app_id: None,
                decorated: false,
                view: true,
                app: None,
                route: n.route.clone(),
                layout: n.layout,
                float: n.float,
                rect: n.free.map(area_of),
                back: n.back,
                minimized: n.minimized,
                frame: Some(area_of(n.rect)),
                fullscreen: n.fullscreen,
            })
            .collect();
        Event::Windows { windows, focused: self.focused_window() }
    }

    fn focused_window(&self) -> Option<u32> {
        self.windows.iter().rev().find(|n| !n.minimized).map(|n| n.id)
    }

    fn compact(&self) -> bool {
        self.size.0 < COMPACT
    }

    fn frame(&self, key: &str, layout: Layout, free: Option<Rect>) -> Rect {
        if let Some(free) = free.filter(|_| key == QUESTION) {
            return free;
        }
        rect(values(place::frame_for(place_of(layout), free, Width::of(key), self.size.0, self.size.1)).map(f32::floor))
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        key: String,
        name: String,
        view: View,
        route: Option<String>,
        saved: Option<Saved>,
        from: Option<Rect>,
        cx: &mut Context<Self>,
    ) -> u32 {
        if let Some((id, current)) = self.windows.iter().find(|n| n.key == key).map(|n| (n.id, n.route.clone())) {
            self.raise_from(id, from, cx);
            if let Some(route) = route.filter(|route| Some(route) != current.as_ref()) {
                self.tell(Some(id), &Event::Route { route });
            }
            return id;
        }
        let id = self.next();
        let now = Instant::now();
        let layout = match saved {
            Some(saved) => saved.layout,
            None => free_snap(self.windows.iter().filter(|n| !n.minimized).map(|n| n.layout)),
        };
        let free = saved.and_then(|s| s.rect).map(rect_of);
        let frame = self.frame(&key, layout, free);
        let minimized = saved.is_some_and(|s| s.minimized);
        let window = Native {
            id,
            key,
            name,
            route,
            layout,
            float: saved.map(|s| s.float).filter(|l| l.loose()).unwrap_or(Layout::Default),
            free,
            back: saved.and_then(|s| s.back),
            minimized,
            fullscreen: false,
            max: false,
            square: false,
            rect: frame,
            glide: None,
            from,
            appeared: now,
            shown_at: None,
            collapsing: None,
            opened: now,
            ready: false,
            surface: Surface::new((frame.size.width.into(), frame.size.height.into())),
        };
        let size = window.size();
        self.windows.push(window);
        self.open_window(Target::Window(id), size, cx, move |window, cx| {
            cx.new(|cx| Desktop::with_view(view, Some(id), |_| {}, window, cx))
        });
        self.place(id, cx);
        if !minimized {
            self.focus(Target::Window(id), cx);
        }
        self.dirty = true;
        id
    }

    /// Opens the file picker over the window that asked for it.
    fn pick(&mut self, mut pick: Pick, parent: Option<u32>, reply: Reply, cx: &mut Context<Self>) {
        let id = self.next() as u64;
        pick.id = id;
        let route = serde_json::to_string(&pick).unwrap_or_default();
        let (w, h) = ((self.size.0 - 64.).min(920.), (self.size.1 - TOP - DOCK - 32.).min(600.));
        let over = parent.and_then(|id| self.window(id)).map(|n| n.rect.center());
        let center = over.unwrap_or(point(px(self.size.0 / 2.), px(TOP + (self.size.1 - TOP - DOCK) / 2.)));
        let x = (f32::from(center.x) - w / 2.).clamp(0., (self.size.0 - w).max(0.));
        let y = (f32::from(center.y) - h / 2.).clamp(TOP, (self.size.1 - DOCK - h).max(TOP));
        let saved = Saved {
            layout: Layout::Free,
            float: Layout::Free,
            rect: Some(area_of(rect([x, y, w, h]))),
            back: None,
            minimized: false,
        };
        let view = View::Window { key: "picker".into(), route };
        let key = format!("picker/{id}");
        let window = self.open(key.clone(), key, view, None, Some(saved), None, cx);
        self.picks.insert(id, Waiting { asker: parent, reply, window });
    }

    /// Opens the question of an app that wants to use a folder.
    pub fn ask(&mut self, cx: &mut Context<Self>) {
        self.question("Acme.AppImage", Question::Folder("Documents".into()), cx);
    }

    /// Opens the question of an app that wants the person to give their password.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        self.question("Acme", Question::Password { reason: "Show the recovery codes?".into(), own: false }, cx);
    }

    fn question(&mut self, app: &str, about: Question, cx: &mut Context<Self>) -> u32 {
        let (w, h) = ASK;
        let asked = Permission { id: 1, app: app.into(), publisher: None, about };
        let route = serde_json::to_string(&asked).unwrap_or_default();
        let (x, y) = ((self.size.0 - w) / 2., TOP + (self.size.1 - TOP - DOCK - h) / 2.);
        let saved = Saved {
            layout: Layout::Free,
            float: Layout::Free,
            rect: Some(area_of(rect([x.round(), y.round(), w, h]))),
            back: None,
            minimized: false,
        };
        let (key, view) = (QUESTION.to_owned(), View::Window { key: "permission".into(), route });
        self.open(key.clone(), key, view, None, Some(saved), None, cx)
    }

    /// Works out where a window goes, and tells it how it's framed.
    fn place(&mut self, id: u32, cx: &mut Context<Self>) {
        if self.grab.as_ref().is_some_and(|g| g.id() == id) {
            return;
        }
        let Some(window) = self.window(id) else { return };
        let to = match window.fullscreen {
            true => rect([0., 0., self.size.0, self.size.1]),
            false => self.frame(&window.key, window.layout, window.free),
        };
        let compact = self.compact();
        let was = self.displayed(window);
        let Some(window) = self.windows.iter_mut().find(|n| n.id == id) else { return };
        let (max, square) = (window.layout == Layout::Max || compact, compact || window.fullscreen);
        let told = (max, square) != (window.max, window.square);
        (window.max, window.square) = (max, square);
        let fullscreen = window.fullscreen;
        if window.rect != to && !window.minimized {
            window.glide = Some((was, Instant::now()));
        }
        window.rect = to;
        let size = window.size();
        window.surface.resize(size, cx);
        if told {
            self.tell(Some(id), &Event::State { max, square, fullscreen });
        }
        self.dirty = true;
    }

    /// Where a window is drawn, which lags behind where it goes while it glides there.
    pub fn displayed(&self, window: &Native) -> Rect {
        let Some((from, at)) = window.glide else { return window.rect };
        let t = 1. - (1. - self.progress(at, GLIDE)).powi(3);
        let (from, to) = (values(from), values(window.rect));
        rect(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * t))
    }

    pub fn progress(&self, at: Instant, over: Duration) -> f32 {
        if self.still { 1. } else { (at.elapsed().as_secs_f32() / over.as_secs_f32()).min(1.) }
    }

    fn change(&mut self, id: u32, cx: &mut Context<Self>, f: impl FnOnce(&mut Native)) {
        if let Some(window) = self.windows.iter_mut().find(|n| n.id == id) {
            f(window);
            self.place(id, cx);
        }
    }

    fn raise(&mut self, id: u32, cx: &mut Context<Self>) {
        self.raise_from(id, None, cx);
    }

    fn raise_from(&mut self, id: u32, from: Option<Rect>, cx: &mut Context<Self>) {
        let Some(index) = self.windows.iter().position(|n| n.id == id) else { return };
        let mut window = self.windows.remove(index);
        window.collapsing = None;
        if window.minimized {
            let now = Instant::now();
            window.appeared = now;
            window.shown_at = window.shown_at.map(|_| now);
            window.from = from;
            window.minimized = false;
        }
        self.windows.push(window);
        self.focus(Target::Window(id), cx);
        self.dirty = true;
    }

    fn minimize(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(index) = self.windows.iter().position(|n| n.id == id) else { return };
        let mut window = self.windows.remove(index);
        if !window.minimized {
            window.collapsing = Some(Instant::now());
        }
        window.minimized = true;
        self.windows.insert(0, window);
        self.focus_top(cx);
        self.dirty = true;
    }

    fn toggle_max(&mut self, id: u32, cx: &mut Context<Self>) {
        self.change(id, cx, |n| {
            n.fullscreen = false;
            if n.layout == Layout::Max {
                n.layout = n.back.take().unwrap_or(n.float);
            } else {
                n.back = Some(n.layout);
                n.layout = Layout::Max;
            }
        });
    }

    fn snap(&mut self, id: u32, layout: Layout, cx: &mut Context<Self>) {
        self.change(id, cx, |n| {
            n.back = (layout == Layout::Max).then_some(n.float);
            (n.layout, n.fullscreen) = (layout, false);
        });
    }

    fn set_fullscreen(&mut self, id: u32, on: bool, cx: &mut Context<Self>) {
        let Some(was) = self.window(id).filter(|n| !on || !Width::of(&n.key).capped).map(|n| (n.max, n.square)) else { return };
        self.change(id, cx, |n| n.fullscreen = on);
        if let Some(n) = self.window(id).filter(|n| (n.max, n.square) == was) {
            let state = Event::State { max: n.max, square: n.square, fullscreen: n.fullscreen };
            self.tell(Some(id), &state);
        }
        if on {
            self.raise(id, cx);
        }
        self.reveal = false;
    }

    fn place_free(&mut self, id: u32, to: Rect, cx: &mut Context<Self>) {
        self.change(id, cx, |n| {
            (n.layout, n.float, n.free, n.back, n.fullscreen) = (Layout::Free, Layout::Free, Some(to), None, false);
        });
    }

    fn close(&mut self, id: u32, cx: &mut Context<Self>) {
        let Some(index) = self.windows.iter().position(|n| n.id == id) else { return };
        let mut window = self.windows.remove(index);
        window.surface.close(cx);
        self.inbox.borrow_mut().listeners.retain(|(view, _)| *view != Some(id));
        self.spots.remove(&id);
        let picture = window.surface.picture.take();
        if window.minimized {
            self.stale.extend(picture);
        } else {
            self.closing.push(Gone { picture, rect: window.rect, square: window.square, at: Instant::now() });
        }
        if let Some(pick) = self.picks.iter().find(|(_, waiting)| waiting.window == id).map(|(pick, _)| *pick)
            && let Some(waiting) = self.picks.remove(&pick)
        {
            self.reply(waiting.asker, waiting.reply, Ok(Value::Null), cx);
        }
        let confirm = self.confirm.take_if(|waiting| waiting.window == id);
        for waiting in confirm.into_iter().chain(self.allow.take_if(|waiting| waiting.window == id)) {
            self.reply(waiting.asker, waiting.reply, Ok(json!(false)), cx);
        }
        if self.grab.as_ref().is_some_and(|g| g.id() == id) {
            (self.grab, self.preview) = (None, None);
        }
        let gone = Some(Target::Window(id));
        self.held = self.held.filter(|t| Some(*t) != gone);
        self.over = self.over.filter(|t| Some(*t) != gone);
        if Some(self.keys) == gone {
            self.focus_top(cx);
        }
        self.dirty = true;
    }

    fn lock(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.locked == on {
            return;
        }
        self.grab_release(cx);
        self.locked = on;
        self.tell_everyone(Event::Locked { locked: on }, cx);
        match on {
            true => self.focus(Target::Home, cx),
            false => self.focus_top(cx),
        }
        self.animated = true;
    }

    fn focus(&mut self, target: Target, cx: &mut Context<Self>) {
        let left = self.keys;
        self.keys = target;
        let dock = self.layers.iter().find(|l| l.name == "dock").map(|l| Target::Layer(l.id));
        // The real dock closes its search and menus when another window becomes active, which these windows never do.
        if left != target
            && Some(left) == dock
            && let (Some(surface), Ok(escape)) = (self.surface(left), Keystroke::parse("escape"))
        {
            surface.press(escape, cx);
        }
        self.dirty = true;
    }

    fn focus_top(&mut self, cx: &mut Context<Self>) {
        self.focus(self.focused_window().map_or(Target::Home, Target::Window), cx);
    }

    fn start_move(&mut self, id: u32) {
        let (compact, start) = (self.compact(), self.pressed);
        let Some(window) = self.window(id).filter(|n| !compact && !n.fullscreen) else { return };
        if self.held != Some(Target::Window(id)) {
            return;
        }
        let from = window.rect;
        let loose = window.layout.loose();
        let size = if loose { from.size } else { self.frame(&window.key, window.float, window.free).size };
        let grip = ((start.x - from.origin.x) / from.size.width, f32::from(start.y - from.origin.y).min(GRIP));
        self.grab = Some(Grab::Move { id, from, start, size, grip, loose, moved: false });
    }

    fn start_resize(&mut self, id: u32, edges: String) {
        let Some(window) = self.window(id).filter(|n| !n.max && !n.fullscreen) else { return };
        if self.held == Some(Target::Window(id)) {
            self.grab = Some(Grab::Resize { id, edges, from: window.rect, start: self.pressed });
        }
    }

    fn grab_motion(&mut self, cx: &mut Context<Self>) {
        let to = self.pointer;
        let (vw, vh) = self.size;
        if let Some(Grab::Move { start, moved: moved @ false, .. }) = &mut self.grab {
            let by = to - *start;
            if f32::from(by.x).hypot(f32::from(by.y)) < SLOP {
                return;
            }
            *moved = true;
        }
        let Some(key) = self.grab.as_ref().and_then(|g| self.window(g.id())).map(|n| n.key.clone()) else { return };
        let (id, frame) = match &self.grab {
            None => return,
            Some(Grab::Move { id, from, start, size, grip, loose, .. }) => {
                let origin = match loose {
                    true => from.origin + (to - *start),
                    false => point(to.x - size.width * grip.0, to.y - px(grip.1)),
                };
                (*id, Bounds::new(origin, *size))
            }
            Some(Grab::Resize { id, edges, from, start }) => (*id, resized(*from, edges, to - *start, Width::of(&key).most(vw, place::GAP))),
        };
        if let Some(Grab::Move { .. }) = &self.grab {
            self.preview = place::zone_at(to.x.into(), to.y.into(), vw, vh).map(|zone| self.frame(&key, layout_of(zone), None));
        }
        let frame = rect(values(place::clamp(frame, vw, vh)).map(f32::round));
        let Some(window) = self.windows.iter_mut().find(|n| n.id == id) else { return };
        window.rect = frame;
        window.glide = None;
        let size = window.size();
        window.surface.resize(size, cx);
        if std::mem::take(&mut window.max) | std::mem::take(&mut window.square) {
            self.tell(Some(id), &Event::State { max: false, square: false, fullscreen: false });
        }
        self.animated = true;
    }

    fn grab_release(&mut self, cx: &mut Context<Self>) {
        self.preview = None;
        let Some(grab) = self.grab.take() else { return };
        let (id, to) = (grab.id(), self.pointer);
        let zone = match grab {
            Grab::Move { moved: false, .. } => return,
            Grab::Move { .. } => place::zone_at(to.x.into(), to.y.into(), self.size.0, self.size.1),
            Grab::Resize { .. } => None,
        };
        match (zone, self.window(id).map(|n| n.rect)) {
            (Some(zone), _) => self.snap(id, layout_of(zone), cx),
            (None, Some(frame)) => self.place_free(id, frame, cx),
            _ => {}
        }
    }

    /// Whether a full screen window is in front, over the dock and top bar.
    fn covered(&self) -> bool {
        !self.locked && self.windows.iter().rev().find(|n| !n.minimized).is_some_and(|n| n.fullscreen)
    }

    pub fn layer_shown(&self, layer: &Layer) -> bool {
        !self.locked
            && self.wanted.iter().any(|name| name == layer.name)
            && (!self.covered()
                || self.keys == Target::Layer(layer.id)
                || (self.reveal && matches!(layer.name, "bar" | "control")))
    }

    fn update_reveal(&mut self) {
        let near = |l: &Layer| matches!(l.name, "bar" | "control") && l.input.iter().any(|r| r.contains(&self.pointer));
        let y = f32::from(self.pointer.y);
        let reveal = self.covered() && (y < 1. || (self.reveal && (y < TOP + 8. || self.layers.iter().any(near))));
        self.animated |= reveal != self.reveal;
        self.reveal = reveal;
    }

    fn under(&self, at: Point<Pixels>) -> Target {
        if self.locked {
            return Target::Home;
        }
        let layer = self.layers.iter().rev().find(|l| self.layer_shown(l) && l.input.iter().any(|r| r.contains(&at)));
        if let Some(layer) = layer {
            return Target::Layer(layer.id);
        }
        let window = self.windows.iter().rev().find(|n| !n.minimized && n.rect.contains(&at));
        window.map_or(Target::Home, |n| Target::Window(n.id))
    }

    /// Passes a mouse event at a point on the screen to whatever is there.
    pub fn mouse(&mut self, input: PlatformInput, cx: &mut Context<Self>) {
        let Some(at) = at(&input) else { return };
        self.pointer = at;
        self.animated = true;
        if let PlatformInput::MouseMove(_) = &input {
            self.update_reveal();
            if self.grab.is_some() {
                return self.grab_motion(cx);
            }
        }
        let target = self.held.unwrap_or_else(|| self.under(at));
        if self.over != Some(target) {
            if let Some(surface) = self.over.and_then(|over| self.surface(over)) {
                surface.leave(cx);
            }
            self.over = Some(target);
        }
        match &input {
            PlatformInput::MouseDown(_) => {
                self.pressed = at;
                self.held = Some(target);
                match target {
                    Target::Window(id) if self.focused_window() != Some(id) => self.raise(id, cx),
                    target => self.focus(target, cx),
                }
            }
            PlatformInput::MouseUp(_) => {
                self.held = None;
                self.grab_release(cx);
            }
            _ => {}
        }
        let origin = match target {
            Target::Window(id) => self.window(id).map(|n| n.rect.origin).unwrap_or_default(),
            _ => Point::default(),
        };
        if let Some(surface) = self.surface(target) {
            surface.send(seen_from(input, origin), cx);
        }
    }

    /// The pointer left the screen.
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        if self.held.is_none()
            && let Some(surface) = self.over.take().and_then(|over| self.surface(over))
        {
            surface.leave(cx);
        }
    }

    /// Passes a key to whichever window has them, unless it's one of the desktop's own shortcuts.
    pub fn press(&mut self, key: Keystroke, cx: &mut Context<Self>) {
        if !self.server && self.shortcut(&key, cx) {
            return;
        }
        let keys = self.keys;
        if let Some(surface) = self.surface(keys) {
            surface.press(key, cx);
        }
    }

    pub fn send_keys(&mut self, input: PlatformInput, cx: &mut Context<Self>) {
        let keys = self.keys;
        if let Some(surface) = self.surface(keys) {
            surface.send(input, cx);
        }
    }

    fn shortcut(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let held = (key.modifiers.platform, key.modifiers.control, key.modifiers.alt);
        let name = key.key.as_str();
        if matches!((held, name), ((true, false, false), "l")) && !self.wanted.is_empty() {
            self.lock(true, cx);
            return true;
        }
        if self.locked || self.wanted.is_empty() {
            return false;
        }
        let search = match (held, name) {
            ((true, false, false), "space") => Some("search"),
            ((false, true, true), "v") => Some("clipboard"),
            _ => None,
        };
        if let Some(name) = search {
            if let Some(id) = self.layers.iter().find(|l| l.name == "dock").map(|l| l.id) {
                self.focus(Target::Layer(id), cx);
                self.tell_layers(Outgoing::ViewEvent { event: Event::Shortcut { name: name.into() }, view: id }, cx);
            }
            return true;
        }
        let front = self.focused_window().and_then(|id| Some((id, self.window(id)?.layout, self.window(id)?.fullscreen)));
        let action = matches!((held, name), ((true, true, false), "f") | ((false, true, true), "left" | "right" | "up" | "down"));
        let (Some((id, layout, fullscreen)), true) = (front, action) else { return action };
        match name {
            "f" => self.set_fullscreen(id, !fullscreen, cx),
            "left" | "right" => self.snap(id, layout.side(name == "right"), cx),
            "up" => match layout.up() {
                Some(next) => self.snap(id, next, cx),
                None => self.toggle_max(id, cx),
            },
            _ => match layout.down() {
                Some(next) => self.snap(id, next, cx),
                None if layout.loose() => self.minimize(id, cx),
                None => self.change(id, cx, |n| (n.layout, n.back) = (n.float, None)),
            },
        }
        true
    }

    /// Swaps the screen for one of another size.
    pub fn resize(&mut self, to: (f32, f32), cx: &mut Context<Self>) {
        self.machine.resize(to);
        self.fit(to, cx);
    }

    fn fit(&mut self, to: (f32, f32), cx: &mut Context<Self>) {
        self.size = to;
        self.home.resize(to, cx);
        for layer in &mut self.layers {
            layer.surface.resize(if layer.name == "bar" { (to.0, BAR) } else { to }, cx);
        }
        for id in self.windows.iter().map(|n| n.id).collect::<Vec<_>>() {
            self.place(id, cx);
        }
        self.animated = true;
    }

    /// Shows only these apps, each at a layout's name or a size like `560x700`, with the last in front.
    /// False until the home screen is up.
    pub fn arrange(&mut self, apps: &[(String, String)], cx: &mut Context<Self>) -> bool {
        self.home.touch();
        if self.server {
            let (Some(window), Some(desktop)) = (self.home.window, self.desktop.clone()) else { return false };
            let arrange = |_, window: &mut Window, cx: &mut App| desktop.update(cx, |d, cx| d.arrange(apps, window, cx));
            return cx.update_window(window, arrange).unwrap_or(false);
        }
        if self.wanted.is_empty() || self.locked {
            return false;
        }
        let extra: Vec<u32> = self
            .windows
            .iter()
            .filter(|n| !n.minimized && !dialog(&n.key) && !apps.iter().any(|(name, _)| app_of(name) == n.key))
            .map(|n| n.id)
            .collect();
        for id in extra {
            self.close(id, cx);
        }
        for (name, at) in apps {
            let key = app_of(name);
            let id = match self.windows.iter().find(|n| n.key == key).map(|n| n.id) {
                Some(id) => id,
                None => {
                    let route = name.split_once('#').filter(|_| key == "files").map(|(_, route)| route.to_owned());
                    let opens = if route.is_some() { key } else { name.as_str() };
                    let view = View::Window { key: opens.to_owned(), route: route.clone().unwrap_or_else(|| "/".into()) };
                    self.open(key.to_owned(), name.clone(), view, route, None, None, cx)
                }
            };
            self.raise(id, cx);
            if self.window(id).is_some_and(|n| n.place() == *at) {
                continue;
            }
            if let Some(layout) = place::Layout::named(at) {
                self.change(id, cx, |n| {
                    (n.layout, n.float, n.back, n.fullscreen) = (layout_of(layout), Layout::Default, None, false);
                });
            } else if let Some((w, h)) = at.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))) {
                let origin = (((self.size.0 - w) / 2.).max(0.), ((self.size.1 - DOCK - h) / 2.).max(TOP));
                self.place_free(id, rect([origin.0.round(), origin.1.round(), w, h]), cx);
            }
        }
        true
    }

    /// The open apps and where they are, as [`Self::arrange`] takes them.
    pub fn arranged(&self, cx: &App) -> Vec<(String, String)> {
        if self.server {
            return self.desktop.as_ref().map(|d| d.read(cx).arranged(cx)).unwrap_or_default();
        }
        let shown = self.windows.iter().filter(|n| !n.minimized && !dialog(&n.key));
        shown.map(|n| (n.name.clone(), n.place())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_interfaces() {
        use Layout::*;
        for layout in [Max, Left, Right, TopLeft, TopRight, BottomLeft, BottomRight, Default] {
            assert_eq!(layout_of(place_of(layout)), layout);
        }
        assert_eq!(place_of(Free), place::Layout::Free);
    }

    #[test]
    fn a_new_window_takes_the_free_side() {
        assert_eq!(free_snap([Layout::Left].into_iter()), Layout::Right);
        assert_eq!(free_snap([Layout::Default].into_iter()), Layout::Default);
        assert_eq!(free_snap([Layout::Left, Layout::TopRight].into_iter()), Layout::BottomRight);
    }

    #[test]
    fn resizing_keeps_the_other_edge() {
        let from = rect([100., 100., 500., 400.]);
        assert_eq!(resized(from, "top-left", point(px(50.), px(20.)), f32::INFINITY), rect([150., 120., 450., 380.]));
        assert_eq!(resized(from, "left", point(px(400.), px(0.)), f32::INFINITY), rect([220., 100., 380., 400.]));
        assert_eq!(resized(from, "top", point(px(0.), px(-300.)), f32::INFINITY), rect([100., TOP, 500., 500. - TOP]));
    }

    #[test]
    fn windows_stay_below_the_top_bar() {
        assert_eq!(place::clamp(rect([100., -50., 500., 400.]), 1280., 800.), rect([100., TOP, 500., 400.]));
        assert_eq!(place::clamp(rect([100., 0., 500., 900.]), 1280., 800.), rect([100., TOP, 500., 800. - TOP]));
    }
}
