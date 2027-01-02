use std::{rc::Rc, time::Duration};

use innos_desktop_protocol::Width;
use web_time::Instant;

use gpui::{
    AnyView, App, Bounds, BoxShadow, Context, Corners, CursorStyle, DispatchPhase, ElementId, EntityId,
    FontWeight, HitboxBehavior, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, linear_color_stop, linear_gradient,
    point, prelude::FluentBuilder, px, size,
};

use crate::{
    DISPLAY,
    apps::sidebar,
    color::Color,
    context_menu::ContextMenuExt,
    dock::{DockIcon, icon_element},
    menu::item,
    motion::Tween,
    screen::Screen,
    theme::Theme,
    widgets::{backdrop_blur, window_clip},
};

pub const GAP: f32 = 8.0;
pub const DOCK: f32 = 82.0;
pub const TOP: f32 = 36.0;
pub const MIN: (f32, f32) = (380.0, 300.0);
/// Screens narrower than this show one window at a time, filling the screen.
pub const COMPACT: f32 = 640.0;
pub const HEADER: f32 = 114.0;
pub const BAR: f32 = 56.0;
/// The fill of a hovered or chosen button in a window's bar.
pub fn lit(theme: &Theme) -> Color {
    theme.primary.mix_oklch(if theme.dark { 20.0 } else { 12.0 }, theme.panel)
}

/// How tall a window's buttons are, the same as the controls in its toolbar.
pub const CONTROL: f32 = 36.0;
/// Where a title starts when there's a back button before it.
const BESIDE_BACK: f32 = 12.0 + CONTROL + 10.0;
/// How far a large title's content scrolls while the title collapses into the bar. Only
/// windows narrower than [`sidebar::STACK`] have a large title.
pub const TRAVEL: f32 = HEADER + 6.0 - BAR;
pub const RADIUS: f32 = 26.0;
const EDGE: f32 = 12.0;
const CORNER: f32 = 120.0;
const GLIDE: Duration = Duration::from_millis(300);
const CLOSE: Duration = Duration::from_millis(200);
/// How long a window takes to grow out of the icon that opened it.
const GROW: Duration = Duration::from_millis(460);
/// How long the icon covering a growing window takes to fade, starting just before it's full size.
const REVEAL: Duration = Duration::from_millis(200);

/// Where the icon that's opening an app is drawn, so its window can grow out of it.
struct LaunchOrigin(Option<(Rect, Instant)>);

impl gpui::Global for LaunchOrigin {}

/// Says the next window to open is being opened from the icon drawn at `bounds`.
pub fn launch_from(bounds: Rect, cx: &mut App) {
    cx.set_global(LaunchOrigin(Some((bounds, Instant::now()))));
}

/// Takes where the icon an app is being opened from is, if one was recorded in the last few seconds.
pub fn take_launch_origin(cx: &mut App) -> Option<Rect> {
    let now = Instant::now();
    let origin = cx
        .try_global::<LaunchOrigin>()
        .and_then(|o| o.0)
        .filter(|(_, at)| now.saturating_duration_since(*at) < Duration::from_secs(3))
        .map(|(from, _)| from)
        .filter(|_| !cx.reduce_motion());
    cx.set_global(LaunchOrigin(None));
    origin
}

/// Fills its parent and records where it is drawn into `cell`, for [`launch_from`].
pub fn track_bounds(cell: Rc<std::cell::Cell<Option<Rect>>>) -> impl IntoElement {
    canvas(|_, _, _| {}, move |bounds, _, _, _| cell.set(Some(bounds))).absolute().inset_0()
}

struct Launch {
    from: Rect,
    start: Instant,
}

fn screen(zone: [f32; 4], small: bool, current: bool, theme: &Theme) -> impl IntoElement {
    let (w, h, radius, inner, border) = if small { (24., 17., 5., 2., 1.5) } else { (52., 34., 9., 4., 1.75) };
    let (iw, ih) = (w - border * 2., h - border * 2.);
    let [x, y, zw, zh] = zone;
    div()
        .relative()
        .flex_none()
        .w(px(w))
        .h(px(h))
        .rounded(px(radius))
        .border(px(border))
        .border_color(theme.foreground.alpha(0.35))
        .child(
            div()
                .absolute()
                .left(px(x * iw + 3.))
                .top(px(y * ih + 3.))
                .w(px(zw * iw - 6.))
                .h(px(zh * ih - 6.))
                .rounded(px(inner))
                .bg(if current { theme.primary } else { theme.foreground.alpha(0.55) }),
        )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Default,
    Free,
    Max,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub type Rect = Bounds<Pixels>;

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn rect_values(r: Rect) -> [f32; 4] {
    [f32::from(r.origin.x), f32::from(r.origin.y), f32::from(r.size.width), f32::from(r.size.height)]
}

/// Keeps a window within reach: below the top bar, with enough of it on screen to drag.
pub fn clamp(r: Rect, vw: f32, vh: f32) -> Rect {
    let w = f32::from(r.size.width).max(MIN.0).min(vw);
    let h = f32::from(r.size.height).max(MIN.1).min(vh - TOP);
    let x = f32::from(r.origin.x).max(96.0 - w).min(vw - 96.0);
    let y = f32::from(r.origin.y).min(vh - 64.0).max(TOP);
    rect(x, y, w, h)
}

pub fn frame_for(layout: Layout, free: Option<Rect>, width: Width, vw: f32, vh: f32) -> Rect {
    if vw < COMPACT {
        return rect(0.0, TOP, vw, vh - TOP);
    }
    if layout == Layout::Max {
        let w = (vw - GAP * 2.0).min(width.most(vw, GAP));
        return rect(((vw - w) / 2.0).round(), TOP, w, vh - TOP - GAP);
    }
    let half = (vw - GAP * 3.0) / 2.0;
    let tall = vh - TOP - DOCK;
    let short = (tall - GAP) / 2.0;
    let right = GAP * 2.0 + half;
    let lower = TOP + GAP + short;
    match (layout, free) {
        (Layout::Left, _) => rect(GAP, TOP, half, tall),
        (Layout::Right, _) => rect(right, TOP, half, tall),
        (Layout::TopLeft, _) => rect(GAP, TOP, half, short),
        (Layout::TopRight, _) => rect(right, TOP, half, short),
        (Layout::BottomLeft, _) => rect(GAP, lower, half, short),
        (Layout::BottomRight, _) => rect(right, lower, half, short),
        (Layout::Free, Some(free)) => {
            let [x, y, w, h] = rect_values(free);
            clamp(rect(x, y, w.min(width.most(vw, GAP)), h), vw, vh)
        }
        _ => {
            let w = (vw - 64.0).min(width.usual);
            let margin = (vh * 0.07).round();
            let y = margin.max(TOP);
            rect(((vw - w) / 2.0).round(), y, w, vh - y - margin.max(DOCK))
        }
    }
}

pub fn zone_at(x: f32, y: f32, vw: f32, vh: f32) -> Option<Layout> {
    let side = if x <= EDGE {
        Some(false)
    } else if x >= vw - EDGE {
        Some(true)
    } else {
        None
    };
    if let Some(right) = side {
        return Some(match (right, y <= CORNER, y >= vh - CORNER) {
            (false, true, _) => Layout::TopLeft,
            (true, true, _) => Layout::TopRight,
            (false, _, true) => Layout::BottomLeft,
            (true, _, true) => Layout::BottomRight,
            (false, ..) => Layout::Left,
            (true, ..) => Layout::Right,
        });
    }
    if y > 6.0 {
        return None;
    }
    Some(if x <= CORNER {
        Layout::TopLeft
    } else if x >= vw - CORNER {
        Layout::TopRight
    } else {
        Layout::Max
    })
}

pub struct Win {
    pub key: SharedString,
    pub title: SharedString,
    pub icon: DockIcon,
    pub layout: Layout,
    pub free: Option<Rect>,
    pub minimized: bool,
    pub fullscreen: bool,
    pub view: AnyView,
    pub chrome: Option<Chrome>,
    pub tools: Option<AnyView>,
    pub scroll: ScrollHandle,
    /// Where the window is drawn: x, y, width, height, opacity, and how far below its place it is.
    motion: Tween<6>,
    launch: Option<Launch>,
}

impl Win {
    fn width(&self) -> Width {
        Width::of(&self.key)
    }

    fn frame(&self, screen: &Screen) -> Rect {
        if self.fullscreen {
            rect(0.0, 0.0, screen.width, screen.height)
        } else {
            frame_on(screen, self.layout, self.free, self.width())
        }
    }
}

/// Where a window goes on a screen with insets. One filling a small screen reaches its edges, and keeps
/// its content out of the insets itself.
fn frame_on(screen: &Screen, layout: Layout, free: Option<Rect>, width: Width) -> Rect {
    if screen.compact() {
        let top = screen.top + TOP;
        return rect(0.0, top, screen.width, screen.height - top);
    }
    let safe = screen.safe();
    let free = free.map(|free| free - safe.origin);
    frame_for(layout, free, width, f32::from(safe.size.width), f32::from(safe.size.height)) + safe.origin
}

#[derive(Clone)]
pub struct Chrome {
    pub toolbar: AnyView,
    pub scrolls: Vec<ScrollHandle>,
    /// Whether the window has a sidebar, which a narrow window shows under a large title.
    pub stacks: bool,
}

pub struct Opened {
    pub title: SharedString,
    pub icon: DockIcon,
    pub view: AnyView,
    pub chrome: Option<Chrome>,
    /// Buttons beside the window controls, for windows without their own [`Chrome`].
    pub tools: Option<AnyView>,
}

struct Drag {
    key: SharedString,
    grab: Point<Pixels>,
    from: Rect,
    moved: bool,
    edge: Option<&'static str>,
}

const EDGES: [(&str, CursorStyle); 8] = [
    ("n", CursorStyle::ResizeUpDown),
    ("s", CursorStyle::ResizeUpDown),
    ("e", CursorStyle::ResizeLeftRight),
    ("w", CursorStyle::ResizeLeftRight),
    ("nw", CursorStyle::ResizeUpLeftDownRight),
    ("se", CursorStyle::ResizeUpLeftDownRight),
    ("ne", CursorStyle::ResizeUpRightDownLeft),
    ("sw", CursorStyle::ResizeUpRightDownLeft),
];

fn resized(edge: &str, from: Rect, dx: f32, dy: f32, most: f32, vw: f32, vh: f32) -> Rect {
    let (sx, sy, sw, sh) = (
        f32::from(from.origin.x),
        f32::from(from.origin.y),
        f32::from(from.size.width),
        f32::from(from.size.height),
    );
    let (mut x, mut y, mut w, mut h) = (sx, sy, sw, sh);
    if edge.contains('e') {
        w = (sw + dx).min(most).max(MIN.0).min(vw - sx);
    }
    if edge.contains('s') {
        h = (sh + dy).max(MIN.1).min(vh - sy);
    }
    if edge.contains('w') {
        w = (sw - dx).min(most).max(MIN.0).min(sx + sw);
        x = sx + sw - w;
    }
    if edge.contains('n') {
        h = (sh - dy).max(MIN.1).min(sy + sh - TOP);
        y = sy + sh - h;
    }
    rect(x, y, w, h)
}

pub type Opener = Rc<dyn Fn(&str, &mut Window, &mut App) -> Option<Opened>>;

pub struct Standalone {
    pub max: bool,
    pub square: bool,
    pub fullscreen: bool,
    pub child: bool,
    /// The Mac draws the frame and moves the window.
    pub mac: bool,
    /// What the compositor filled the frame with, when that's the app's color.
    pub tint: Option<[f32; 3]>,
    pub act: Rc<dyn Fn(serde_json::Value, &mut App)>,
}

impl Standalone {
    pub fn adopt(&mut self, state: &serde_json::Value) {
        self.max = state["max"].as_bool().unwrap_or(false);
        self.fullscreen = state["fullscreen"].as_bool().unwrap_or(false);
        self.square = state["square"].as_bool().unwrap_or(self.max);
        self.child = state["child"].as_bool().unwrap_or(false);
        self.tint = serde_json::from_value(state["tint"].clone()).ok();
    }
}

pub struct WindowManager {
    pub windows: Vec<Win>,
    pub focused: Option<SharedString>,
    drag: Option<Drag>,
    preview: Option<Layout>,
    /// The snap preview's x, y, width, height and opacity.
    preview_motion: Tween<5>,
    opener: Opener,
    pub standalone: Option<Standalone>,
    /// Closed windows, fading out.
    closing: Vec<Win>,
    gone: Vec<EntityId>,
    /// The screen when windows were last drawn.
    screen: Screen,
    /// How far down the screen a window was last pressed.
    pressed: f32,
    pub(crate) arrange: Option<SharedString>,
    dismissed: Option<web_time::Instant>,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Default => "default",
            Layout::Free => "free",
            Layout::Max => "max",
            Layout::Left => "left",
            Layout::Right => "right",
            Layout::TopLeft => "top-left",
            Layout::TopRight => "top-right",
            Layout::BottomLeft => "bottom-left",
            Layout::BottomRight => "bottom-right",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        use Layout::*;
        [Default, Max, Left, Right, TopLeft, TopRight, BottomLeft, BottomRight].into_iter().find(|l| l.name() == name)
    }

    fn zone(self) -> [f32; 4] {
        match self {
            Layout::Left => [0., 0., 0.5, 1.],
            Layout::Right => [0.5, 0., 0.5, 1.],
            Layout::TopLeft => [0., 0., 0.5, 0.5],
            Layout::TopRight => [0.5, 0., 0.5, 0.5],
            Layout::BottomLeft => [0., 0.5, 0.5, 0.5],
            Layout::BottomRight => [0.5, 0.5, 0.5, 0.5],
            _ => [0., 0., 1., 1.],
        }
    }
}

impl WindowManager {
    pub fn new(opener: Opener) -> Self {
        Self {
            windows: Vec::new(),
            focused: None,
            drag: None,
            preview: None,
            preview_motion: Tween::new([0.0; 5]),
            opener,
            standalone: None,
            closing: Vec::new(),
            gone: Vec::new(),
            screen: Screen::default(),
            pressed: 0.0,
            arrange: None,
            dismissed: None,
        }
    }

    pub fn snap(&mut self, key: &str, layout: Layout, cx: &mut Context<Self>) {
        self.arrange = None;
        if !self.act(serde_json::json!({ "type": "snap", "layout": layout.name() }), cx) {
            if let Some(win) = self.windows.iter_mut().find(|w| w.key == key) {
                win.layout = layout;
                win.minimized = false;
                win.fullscreen = false;
            }
        }
        cx.notify();
    }

    pub fn arrange_all(&mut self, apps: &[(String, String)], window: &mut Window, cx: &mut Context<Self>) {
        let extra: Vec<_> = self.windows.iter().map(|w| w.key.clone()).filter(|k| !apps.iter().any(|(a, _)| *k == *a)).collect();
        for key in extra {
            self.close(&key, cx);
        }
        let viewport = window.viewport_size();
        let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
        for (key, place) in apps {
            let key = key.as_str();
            if self.windows.iter().any(|w| w.key == key) {
                self.focus(key, cx);
            } else {
                self.open(key, window, cx);
            }
            let Some(win) = self.windows.iter_mut().find(|w| w.key == key) else { continue };
            win.fullscreen = false;
            if let Some(layout) = Layout::named(place) {
                win.layout = layout;
            } else if let Some((w, h)) = place.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))) {
                win.layout = Layout::Free;
                win.free = Some(rect(((vw - w) / 2.0).max(0.0), ((vh - DOCK - h) / 2.0).max(TOP), w, h));
            }
        }
        cx.notify();
    }

    pub fn arranged(&self) -> Vec<(String, String)> {
        let place = |win: &Win| match (win.layout, win.free) {
            (Layout::Free, Some(free)) => format!("{}x{}", f32::from(free.size.width).round(), f32::from(free.size.height).round()),
            (layout, _) => layout.name().to_owned(),
        };
        self.windows.iter().filter(|w| !w.minimized).map(|w| (w.key.to_string(), place(w))).collect()
    }

    pub fn toggle_fullscreen(&mut self, key: &str, cx: &mut Context<Self>) {
        self.arrange = None;
        if Width::of(key).capped {
            self.toggle_max(key, cx);
            return;
        }
        if self.act(serde_json::json!({ "type": "fullscreen" }), cx) {
            cx.notify();
            return;
        }
        if let Some(win) = self.windows.iter_mut().find(|w| w.key == key) {
            win.fullscreen = !win.fullscreen;
        }
        self.focus(key, cx);
    }

    pub fn covered(&self) -> bool {
        self.standalone.is_none() && self.windows.iter().rev().find(|w| !w.minimized).is_some_and(|w| w.fullscreen)
    }

    /// Whether any window is on the screen.
    pub fn showing(&self) -> bool {
        self.windows.iter().any(|w| !w.minimized)
    }

    pub fn restore(&mut self, key: &str, cx: &mut Context<Self>) {
        self.arrange = None;
        if !self.act(serde_json::json!({ "type": "restore" }), cx) {
            if let Some(win) = self.windows.iter_mut().find(|w| w.key == key) {
                win.layout = if win.free.is_some() { Layout::Free } else { Layout::Default };
                win.fullscreen = false;
            }
        }
        cx.notify();
    }

    fn arrange_menu(&self, win: &Win, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        const ARRANGE: [(Layout, &str); 6] = [
            (Layout::Left, "left"),
            (Layout::TopLeft, "top-left"),
            (Layout::TopRight, "top-right"),
            (Layout::Right, "right"),
            (Layout::BottomLeft, "bottom-left"),
            (Layout::BottomRight, "bottom-right"),
        ];
        let fg = theme.foreground;
        let soft = theme.hover;
        let fullscreen = self.standalone.as_ref().map_or(win.fullscreen, |s| s.fullscreen);
        let current = match &self.standalone {
            _ if fullscreen => None,
            Some(standalone) if standalone.max => Some(Layout::Max),
            Some(_) => None,
            None => Some(win.layout),
        };
        let normal = matches!(current, Some(Layout::Default | Layout::Free));
        let capped = win.width().capped;
        let mut grid = div().grid().grid_cols(3).gap_1();
        for (layout, id) in ARRANGE {
            let key = win.key.clone();
            grid = grid.child(
                div()
                    .id(id)
                    .flex()
                    .justify_center()
                    .p_2()
                    .rounded(px(16.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(soft))
                    .child(screen(layout.zone(), false, current == Some(layout), theme))
                    .on_click(cx.listener(move |wm, _, _, cx| wm.snap(&key, layout, cx))),
            );
        }
        let wide = |id: &'static str, zone: [f32; 4], label: &'static str, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .px(px(10.))
                .py_2()
                .rounded(px(14.))
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |s| s.bg(soft))
                .when(on, |el| el.text_color(theme.primary))
                .child(screen(zone, true, on, theme))
                .child(label)
        };
        let (fill_key, normal_key, full_key) = (win.key.clone(), win.key.clone(), win.key.clone());
        div()
            .id("arrange")
            .occlude()
            .absolute()
            .top(px(CONTROL + 6.))
            .right_0()
            .flex()
            .flex_col()
            .p(px(10.))
            .rounded(px(26.))
            .bg(theme.panel)
            .border_1()
            .border_color(fg.alpha(0.1))
            .text_color(fg)
            .shadow(vec![BoxShadow::new(px(0.), px(20.), Color::BLACK.alpha(0.35).into()).blur_radius(px(40.)).spread_radius(px(-10.))])
            .on_mouse_down_out(cx.listener(|wm, _, _, cx| {
                wm.arrange = None;
                wm.dismissed = Some(web_time::Instant::now());
                cx.notify();
            }))
            .child(div().px(px(10.)).pt(px(6.)).pb_2().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child("Arrange"))
            .child(grid)
            .child(div().mx(px(6.)).my_2().h(px(1.)).bg(theme.line))
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap_1()
                    .child(
                        wide("fill", if capped { [0.25, 0., 0.5, 1.] } else { Layout::Max.zone() }, if capped { "Full height" } else { "Fill screen" }, current == Some(Layout::Max))
                            .on_click(cx.listener(move |wm, _, _, cx| wm.snap(&fill_key, Layout::Max, cx))),
                    )
                    .child(
                        wide("normal", [0.2, 0.2, 0.6, 0.6], "Normal size", normal)
                            .on_click(cx.listener(move |wm, _, _, cx| wm.restore(&normal_key, cx))),
                    )
                    .when(!capped, |el| {
                        el.child(
                            wide("fullscreen", [0.0, 0.0, 1.0, 1.0], if fullscreen { "Exit full screen" } else { "Full screen" }, fullscreen)
                                .on_click(cx.listener(move |wm, _, _, cx| wm.toggle_fullscreen(&full_key, cx))),
                        )
                    }),
            )
    }

    fn act(&self, body: serde_json::Value, cx: &mut App) -> bool {
        match &self.standalone {
            Some(standalone) => {
                (standalone.act.clone())(body, cx);
                true
            }
            None => false,
        }
    }

    pub fn open(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let origin = take_launch_origin(cx).filter(|_| self.standalone.is_none());
        if self.windows.iter().any(|w| w.key == key) {
            self.bring_back(key, origin, cx);
            return;
        }
        let Some(Opened {
            title,
            icon,
            view,
            chrome,
            tools,
        }) = (self.opener)(key, window, cx)
        else {
            return;
        };
        let layout = self.free_snap();
        let frame = frame_on(&Screen::of(window), layout, None, Width::of(key));
        let [x, y, w, h] = rect_values(frame);
        self.closing.retain(|w| w.key != key);
        let motion = match origin {
            Some(from) => {
                let [fx, fy, fw, fh] = rect_values(from);
                Tween::from([fx, fy, fw, fh, 1.0, 0.0], [x, y, w, h, 1.0, 0.0], now, GROW)
            }
            None => Tween::from([x, y, w, h, 0.0, 12.0], [x, y, w, h, 1.0, 0.0], now, GLIDE),
        };
        self.windows.push(Win {
            key: key.to_owned().into(),
            title,
            icon,
            layout,
            free: None,
            minimized: false,
            fullscreen: false,
            view,
            chrome,
            tools,
            scroll: ScrollHandle::new(),
            motion,
            launch: origin.map(|from| Launch { from, start: now }),
        });
        self.focused = Some(key.to_owned().into());
        cx.notify();
    }

    fn free_snap(&self) -> Layout {
        Layout::Default
    }

    /// Brings a window forward. A minimized one grows back out of `origin`, the icon it was
    /// brought back from, as it did when it first opened.
    pub fn bring_back(&mut self, key: &str, origin: Option<Rect>, cx: &mut Context<Self>) {
        if let (Some(from), Some(win)) = (origin, self.windows.iter_mut().find(|w| w.key == key && w.minimized)) {
            let [x, y, w, h] = rect_values(win.frame(&self.screen));
            let [fx, fy, fw, fh] = rect_values(from);
            let now = Instant::now();
            win.motion = Tween::from([fx, fy, fw, fh, 1.0, 0.0], [x, y, w, h, 1.0, 0.0], now, GROW);
            win.launch = Some(Launch { from, start: now });
        }
        self.focus(key, cx);
    }

    pub fn focus(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.windows.iter().position(|w| w.key == key) {
            let mut win = self.windows.remove(index);
            win.minimized = false;
            self.windows.push(win);
            self.focused = Some(key.to_owned().into());
            cx.notify();
        }
    }

    pub fn minimize(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.act(serde_json::json!({ "type": "minimize" }), cx) {
            return;
        }
        if let Some(win) = self.windows.iter_mut().find(|w| w.key == key) {
            win.minimized = true;
        }
        self.focused = self
            .windows
            .iter()
            .rev()
            .find(|w| !w.minimized)
            .map(|w| w.key.clone());
        cx.notify();
    }

    pub fn close(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.act(serde_json::json!({ "type": "close" }), cx) {
            return;
        }
        if let Some(index) = self.windows.iter().position(|w| w.key == key) {
            let mut win = self.windows.remove(index);
            let [x, y, w, h, opacity, lift] = win.motion.value(Instant::now());
            win.motion = Tween::from([x, y, w, h, opacity, lift], [x, y, w, h, 0.0, 8.0], Instant::now(), CLOSE);
            self.closing.push(win);
        }
        self.focused = self
            .windows
            .iter()
            .rev()
            .find(|w| !w.minimized)
            .map(|w| w.key.clone());
        cx.notify();
    }

    pub fn toggle_max(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(max) = self.standalone.as_ref().map(|s| s.max) {
            self.act(serde_json::json!({ "type": if max { "restore" } else { "maximize" } }), cx);
            return;
        }
        if let Some(win) = self.windows.iter_mut().find(|w| w.key == key) {
            win.fullscreen = false;
            win.layout = if win.layout == Layout::Max {
                if win.free.is_some() {
                    Layout::Free
                } else {
                    Layout::Default
                }
            } else {
                Layout::Max
            };
            cx.notify();
        }
    }

    pub fn window_at(&self, x: f32, y: f32) -> Option<&Win> {
        let at = point(px(x), px(y));
        self.windows.iter().rev().filter(|w| !w.minimized).find(|w| match self.standalone {
            Some(_) => true,
            None => w.frame(&self.screen).contains(&at),
        })
    }

    pub fn front(&self) -> Option<&Win> {
        self.focused
            .as_ref()
            .and_then(|key| self.windows.iter().find(|w| &w.key == key))
    }

    fn start_drag(
        &mut self,
        key: SharedString,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(win) = self.windows.iter().find(|w| w.key == key) else {
            return;
        };
        if self.standalone.as_ref().is_some_and(|s| s.mac) {
            if event.click_count == 2 {
                window.titlebar_double_click();
            } else {
                window.start_window_move();
            }
            return;
        }
        if event.click_count == 2 {
            if !win.key.starts_with("picker#") && !win.key.starts_with("permission#") && !self.standalone.as_ref().is_some_and(|s| s.child) {
                self.toggle_max(&key, cx);
            }
            return;
        }
        if self.act(serde_json::json!({ "type": "move" }), cx) {
            return;
        }
        let from = win.frame(&Screen::of(window));
        self.drag = Some(Drag {
            key,
            grab: event.position,
            from,
            moved: false,
            edge: None,
        });
        cx.notify();
    }

    fn start_resize(
        &mut self,
        key: SharedString,
        edge: &'static str,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(win) = self.windows.iter().find(|w| w.key == key) else {
            return;
        };
        let named = match edge {
            "n" => "top",
            "s" => "bottom",
            "e" => "right",
            "w" => "left",
            "nw" => "top-left",
            "ne" => "top-right",
            "sw" => "bottom-left",
            _ => "bottom-right",
        };
        if self.act(serde_json::json!({ "type": "resize", "edges": named }), cx) {
            return;
        }
        let from = win.frame(&Screen::of(window));
        self.drag = Some(Drag {
            key: key.clone(),
            grab: event.position,
            from,
            moved: false,
            edge: Some(edge),
        });
        self.focus(&key, cx);
        cx.notify();
    }

    fn drag_to(&mut self, event: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag(cx);
            return;
        }
        let delta = event.position - drag.grab;
        if !drag.moved && f32::from(delta.x).abs() + f32::from(delta.y).abs() < 4.0 {
            return;
        }
        drag.moved = true;
        let screen = Screen::of(window);
        let safe = screen.safe();
        let (vw, vh) = (f32::from(safe.right()), f32::from(safe.bottom()));
        if let Some(edge) = drag.edge {
            let next = resized(
                edge,
                drag.from,
                f32::from(delta.x),
                f32::from(delta.y),
                Width::of(&drag.key).most(vw, GAP),
                vw,
                vh,
            );
            let key = drag.key.clone();
            if let Some(win) = self.windows.iter_mut().find(|w| w.key == key) {
                win.layout = Layout::Free;
                win.free = Some(next);
                win.fullscreen = false;
            }
            cx.notify();
            return;
        }
        let key = drag.key.clone();
        let from = drag.from;
        let Some(win) = self.windows.iter_mut().find(|w| w.key == key) else {
            return;
        };
        let mut free = from;
        if win.fullscreen || (win.layout != Layout::Free && win.layout != Layout::Default) {
            let floating = if win.free.is_some() { Layout::Free } else { Layout::Default };
            let restored = frame_on(&screen, floating, win.free, win.width()).size;
            let ratio = f32::from(drag.grab.x - from.origin.x) / f32::from(from.size.width);
            free = Bounds::new(
                point(drag.grab.x - restored.width * ratio, drag.grab.y - px(20.)),
                restored,
            );
            drag.from = free;
        }
        win.layout = Layout::Free;
        win.fullscreen = false;
        win.free = Some(Bounds::new(free.origin + delta, free.size));
        self.preview = zone_at(
            f32::from(event.position.x - safe.origin.x),
            f32::from(event.position.y - safe.origin.y),
            f32::from(safe.size.width),
            f32::from(safe.size.height),
        );
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            if drag.edge.is_some() {
                self.preview = None;
                cx.notify();
                return;
            }
            if let (Some(zone), Some(win)) = (
                self.preview.take(),
                self.windows.iter_mut().find(|w| w.key == drag.key),
            ) {
                win.layout = zone;
            }
            cx.notify();
        }
    }

    /// Scrolls the field that was tapped out from under the keyboard it opened.
    fn uncover_pressed(&mut self, screen: &Screen) {
        let under = self.pressed + 40.0 - f32::from(screen.open().bottom());
        let Some(win) = self.windows.iter().find(|w| self.focused.as_ref() == Some(&w.key)).filter(|_| under > 0.0) else {
            return;
        };
        let at = win.scroll.offset();
        win.scroll.set_offset(point(at.x, at.y - px(under)));
        self.pressed -= under;
    }

    /// Moves every window toward where it belongs, returning whether any is still moving.
    fn animate(&mut self, screen: Screen, reduce_motion: bool) -> bool {
        let before = std::mem::replace(&mut self.screen, screen);
        if screen.keyboard > before.keyboard {
            self.uncover_pressed(&screen);
        }
        let now = Instant::now();
        let dragged = self.drag.as_ref().filter(|d| d.moved).map(|d| d.key.clone());
        let standalone = self.standalone.is_some();
        let mut moving = false;
        for win in &mut self.windows {
            let frame = if standalone {
                rect(0.0, 0.0, screen.width, screen.height)
            } else {
                win.frame(&screen)
            };
            let [x, y, w, h] = rect_values(frame);
            let target = if win.minimized {
                // Slides most of the way toward the dock, keeping its size so its content doesn't reflow.
                let (cx, cy) = (x + w / 2.0, y + h / 2.0);
                let dx = (screen.width / 2.0 - cx) * 0.8;
                let dy = screen.height - DOCK / 2.0 - cy;
                [x + dx, y + dy * 0.8, w, h, 0.0, 0.0]
            } else {
                [x, y, w, h, 1.0, 0.0]
            };
            if standalone || reduce_motion || dragged.as_ref() == Some(&win.key) {
                win.motion.jump(target);
            } else {
                win.motion.retarget(target, now, GLIDE);
            }
            moving |= win.motion.moving(now);
        }
        let gone = &mut self.gone;
        self.closing.retain(|win| {
            let keep = win.motion.moving(now) && !reduce_motion;
            if !keep {
                gone.push(win.view.entity_id());
            }
            keep
        });
        moving |= !self.closing.is_empty();
        for win in &mut self.windows {
            if win.launch.as_ref().is_some_and(|l| now.saturating_duration_since(l.start) >= GROW + REVEAL) {
                win.launch = None;
            }
            moving |= win.launch.is_some();
        }

        let shown = self.preview.zip(self.drag.as_ref().filter(|d| d.moved).map(|d| Width::of(&d.key)));
        match shown {
            Some((zone, width)) => {
                let [x, y, w, h] = rect_values(frame_on(&screen, zone, None, width));
                if self.preview_motion.target()[4] == 0.0 && !self.preview_motion.moving(now) {
                    self.preview_motion = Tween::from([x, y, w, h, 0.0], [x, y, w, h, 1.0], now, Duration::from_millis(200));
                } else {
                    self.preview_motion.retarget([x, y, w, h, 1.0], now, Duration::from_millis(200));
                }
            }
            None => {
                let [x, y, w, h, _] = self.preview_motion.value(now);
                self.preview_motion.retarget([x, y, w, h, 0.0], now, Duration::from_millis(150));
            }
        }
        if reduce_motion {
            let target = self.preview_motion.target();
            self.preview_motion.jump(target);
        }
        moving | self.preview_motion.moving(now)
    }

    fn panel(
        &self,
        win: &Win,
        focused: bool,
        theme: &Theme,
        screen: &Screen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let system = theme;
        let tinted = self.standalone.as_ref().and_then(|s| s.tint).map(|tint| theme.over(tint));
        let theme = tinted.as_ref().unwrap_or(theme);
        let now = Instant::now();
        let [x, y, w, h, opacity, lift] = win.motion.value(now);
        let frame = rect(x, y + lift, w, h);
        let hidden = win.minimized && !win.motion.moving(now);
        let (max, square, fullscreen) = match &self.standalone {
            Some(standalone) => (standalone.max, standalone.square, standalone.fullscreen),
            None => {
                let compact = screen.compact();
                (compact || win.layout == Layout::Max, compact || win.fullscreen, win.fullscreen)
            }
        };
        let owner = win.view.entity_id();
        let open = screen.open();
        let [to_x, to_y, to_w, to_h, ..] = win.motion.target();
        let inset_left = (f32::from(open.left()) - to_x).max(0.0);
        let inset_right = (to_x + to_w - f32::from(open.right())).max(0.0);
        let inset_bottom = (to_y + to_h - f32::from(open.bottom())).max(0.0);
        let inner = to_w - inset_left - inset_right;
        let page = sidebar::layout(owner, inner, &win.scroll, cx);
        // While growing out of its icon, the window's corners shrink from the icon's to its own,
        // and the icon covers it until it's nearly full size.
        let launch = win.launch.as_ref().map(|launch| {
            let from = rect_values(launch.from);
            let [_, _, to_w, ..] = win.motion.target();
            let grown = ((w - from[2]) / (to_w - from[2]).max(1.0)).clamp(0.0, 1.0);
            let elapsed = now.saturating_duration_since(launch.start);
            let reveal_at = GROW.saturating_sub(Duration::from_millis(120));
            let cover = 1.0 - (elapsed.saturating_sub(reveal_at).as_secs_f32() / REVEAL.as_secs_f32()).min(1.0);
            let radius = from[2] * 0.23 + (RADIUS - from[2] * 0.23) * grown;
            (radius, cover, from[2], from[3])
        });
        let radius = launch.map_or(RADIUS, |(radius, ..)| radius);
        let cover = launch.map(|(_, cover, iw, ih)| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.panel)
                .opacity(cover)
                .child(div().w(px(iw)).h(px(ih)).flex().items_center().justify_center().child(icon_element(
                    &win.icon,
                    iw.min(ih),
                    theme,
                    cx,
                )))
        });
        let key = win.key.clone();
        let this = cx.entity().downgrade();
        let fg = theme.foreground;
        let control = |id: &'static str, glyph: &'static str, open: bool| {
            let (lit, ink) = if id == "close" { (theme.destructive, Color::WHITE) } else { (if tinted.is_some() { fg.alpha(0.12) } else { lit(theme) }, fg) };
            div()
                .id(id)
                .group(id)
                .flex()
                .size(px(CONTROL - 6.))
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(lit))
                .when(open, |el| el.bg(lit))
                .child(
                    crate::widgets::icon(glyph)
                        .size(px(13.5))
                        .text_color(if open { fg } else { fg.alpha(0.75) })
                        .group_hover(id, move |s| s.text_color(ink)),
                )
        };
        let edge = fg.alpha(0.1);
        let quiet = theme.panel.alpha(0.5);
        let chrome = win.chrome.as_ref().filter(|c| !(c.stacks && sidebar::listing(owner, cx)));
        let collapsed = chrome.is_some();
        let large = !collapsed && sidebar::stacked(owner, cx);
        let top = if large { HEADER + 6.0 } else { BAR };
        let offset = if collapsed {
            0.0
        } else {
            (-f32::from(win.scroll.offset().y)).clamp(0.0, f32::from(win.scroll.max_offset().y))
        };
        let p = if large { (offset / TRAVEL).clamp(0.0, 1.0) } else { 1.0 };
        let lerp = |large: f32, small: f32| large + (small - large) * p;
        let asks = win.key.starts_with("permission#");
        let dialog = asks || win.key.starts_with("picker#");
        let child = self.standalone.as_ref().is_some_and(|s| s.child);
        let small = self.standalone.is_none() && screen.compact();
        let end = if dialog {
            20.0
        } else if child {
            60.0
        } else if small {
            90.0
        } else {
            128.0
        };
        let covered = if large {
            let start = if page.is_some() { BESIDE_BACK } else { 12.0 };
            sidebar::fit_search(owner, inner - start - end, end, (p * 1.6).min(1.0), window, cx)
        } else {
            0.0
        };
        let buttons = || {
            div()
                .absolute()
                .top(px((BAR - CONTROL) / 2.0))
                .flex()
                .p(px(3.))
                .rounded_full()
                .child(div().absolute().inset_0().child(backdrop_blur(12.0, 0.0, Corners::all(px(CONTROL / 2.0)))))
                .child(div().absolute().inset_0().rounded_full().bg(quiet).border_1().border_color(edge))
        };
        let controls = buttons()
            .right(px(12.0 + inset_right))
            .when(!child && !asks, |el| {
                el.child(control("minimize", "minimize", false).on_click({
                    let (this, key) = (this.clone(), key.clone());
                    move |_, _, cx| {
                        let _ = this.update(cx, |wm, cx| wm.minimize(&key, cx));
                    }
                }))
                .when(!small, |el| {
                    let open = self.arrange.as_ref() == Some(&win.key);
                    el.child(control("layout", "expand", open).on_click({
                        let (this, key) = (this.clone(), key.clone());
                        move |event, _, cx| {
                            let _ = this.update(cx, |wm, cx| {
                                if event.click_count() >= 2 {
                                    wm.toggle_fullscreen(&key, cx);
                                } else if wm.dismissed.take().is_none_or(|at| at.elapsed() > Duration::from_millis(400)) {
                                    wm.arrange = if wm.arrange.as_ref() == Some(&key) { None } else { Some(key.clone()) };
                                    cx.notify();
                                }
                            });
                        }
                    }))
                })
            })
            .child(control("close", "xmark", false).on_click({
                let (this, key) = (this.clone(), key.clone());
                move |_, _, cx| {
                    let _ = this.update(cx, |wm, cx| wm.close(&key, cx));
                }
            }))
            .when(self.arrange.as_ref() == Some(&win.key), |el| el.child(self.arrange_menu(win, system, cx)));
        let lead = if collapsed || sidebar::beside(owner, cx) { sidebar::TITLE } else { 20.0 };
        let header = div()
            .id("header")
            .absolute()
            .top_0()
            .left(px(inset_left))
            .right(px(inset_right))
            .pl(px(lead))
            .child({
                let (this, key) = (this.clone(), key.clone());
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::BlockMouseExceptScroll),
                    move |_, hitbox, window, _| {
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && window.front_hitbox() == Some(hitbox.id)
                            {
                                let _ = this.update(cx, |wm, cx| wm.start_drag(key.clone(), event, window, cx));
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
            })
            .when(!dialog && !child, |el| el.context_menu({
                let (this, key) = (this.clone(), key.clone());
                move |_, _, _| {
                    let act = |f: fn(&mut WindowManager, &str, &mut Context<WindowManager>)| {
                        let (this, key) = (this.clone(), key.clone());
                        move |_: &mut Window, cx: &mut App| {
                            let _ = this.update(cx, |wm, cx| f(wm, &key, cx));
                        }
                    };
                    let mut items = vec![
                        item("Minimize", act(|wm, key, cx| wm.minimize(key, cx))),
                        item(if max { "Restore" } else { "Maximize" }, act(|wm, key, cx| wm.toggle_max(key, cx))),
                    ];
                    if !Width::of(&key).capped {
                        items.push(item(if fullscreen { "Exit Full Screen" } else { "Full Screen" }, act(|wm, key, cx| wm.toggle_fullscreen(key, cx))));
                    }
                    items.push(item("Close", act(|wm, key, cx| wm.close(key, cx))));
                    items
                }
            }));
        let title = div()
            .font_family(DISPLAY)
            .font_weight(FontWeight::EXTRA_BOLD)
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .opacity(1.0 - covered)
            .child(page.clone().unwrap_or_else(|| win.title.clone()));
        let back = page.is_some().then(|| {
            let this = this.clone();
            buttons().left(px(12.0 + inset_left)).child(control("back", "chevron-left", false).on_click(move |_, _, cx| {
                sidebar::back(owner, cx);
                let _ = this.update(cx, |_, cx| cx.notify());
            }))
        });
        let bar = match chrome {
            Some(chrome) => Some(&chrome.toolbar),
            None => win.tools.as_ref().filter(|_| p >= 1.0),
        };
        let paged = large || collapsed && page.is_some();
        let line = sidebar::line(owner, cx).filter(|_| !collapsed);
        let header = match bar {
            Some(bar) => header
                .h(px(BAR))
                .pl(px(if page.is_some() { BESIDE_BACK } else { lead + (12.0 - lead) * covered }))
                .pr(px(end))
                .flex()
                .items_center()
                .gap(px(if line.is_some() { sidebar::APART - sidebar::GAP } else if small { 8.0 } else { 16.0 } * (1.0 - covered)))
                .child(
                    title
                        .map(|el| match line {
                            Some(line) => el.flex_none().w(px(line - lead)),
                            None if paged => el.flex_1(),
                            None => el.flex_initial(),
                        })
                        .min_w_0()
                        .text_size(px(24.))
                        .line_height(px(28.)),
                )
                .child(
                    div()
                        .flex()
                        .map(|el| if paged { el.flex_none() } else { el.flex_1().min_w_0() })
                        .items_center()
                        .child(bar.clone()),
                ),
            None => header.h(px(lerp(HEADER, BAR))).child(
                title
                    .absolute()
                    .left(px(if page.is_some() { lerp(20.0, BESIDE_BACK) } else { lead }))
                    .right(px(lerp(20.0, end)))
                    .top(px(lerp(58.0, (BAR - 28.0) / 2.0)))
                    .text_size(px(lerp(44.0, 24.0)))
                    .line_height(px(lerp(48.4, 28.0)))
                    .pb(px(lerp(12.0, 4.0))),
            )
            .children(win.tools.clone().map(|tools| {
                div().absolute().top_0().right(px(end)).h(px(BAR)).flex().items_center().child(tools)
            })),
        };
        // A sidebar scrolls on its own, so windows without a toolbar always blur what passes under the bar.
        let scrolled = !collapsed
            || chrome
                .is_some_and(|c| {
                    c.scrolls
                        .iter()
                        .any(|s| f32::from(s.max_offset().y) > 0.0 && f32::from(s.offset().y) < 0.0)
                });
        let veil_height = if collapsed { BAR } else { (top - offset).max(BAR) };
        let under_status = self.standalone.is_none() && screen.compact() && !win.fullscreen;
        let corner = px(if square { 0.0 } else { RADIUS - 1.0 });
        let (solid, from) = match line {
            _ if under_status => (1., 0.),
            Some(_) => (0.85, 0.5),
            None => (0.55, 0.),
        };
        let veil = |left: gpui::Pixels, right: gpui::Pixels, more: f32| {
            let height = veil_height + more;
            let from = if more > 0.0 { 0.75 } else { from };
            let corners = Corners { top_left: left, top_right: right, bottom_right: px(0.), bottom_left: px(0.) };
            div()
                .absolute()
                .top_0()
                .h(px(height))
                .child(backdrop_blur(16.0, height, corners))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_tl(left)
                        .rounded_tr(right)
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(theme.panel.alpha(solid), from),
                            linear_color_stop(theme.panel.alpha(0.), 1.),
                        )),
                )
        };
        let veils = match line.map(|line| px(inset_left + line)) {
            _ if !scrolled => Vec::new(),
            None => vec![veil(corner, corner, 0.0).left_0().right_0()],
            Some(line) => vec![
                veil(corner, px(0.), sidebar::search_room(owner, cx)).left_0().w(line),
                veil(px(0.), corner, 0.0).left(line + px(1.)).right_0(),
                div().absolute().top_0().bottom_0().left(line).w(px(1.)).bg(fg.alpha(0.08)),
            ],
        };
        // Scrolling content passes under the bottom inset; the rest stops above it.
        let (short, tail) = if collapsed { (inset_bottom, 0.0) } else { (0.0, inset_bottom) };
        let content = div().id("content").absolute().left(px(inset_left)).px_5().flex().flex_col();
        let content = match &win.launch {
            Some(_) => content.w(px(inner)).h(px(to_h - short)),
            None => content.right(px(inset_right)).bottom(px(short)),
        };
        let content = if collapsed {
            content
                .top_0()
                .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
                .child(win.view.clone())
        } else {
            content
                .top_0()
                .track_scroll(&win.scroll)
                .overflow_y_scroll()
                .child(div().h(px(top)).flex_none())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_grow(1.)
                        .flex_shrink_0()
                        .child(win.view.clone()),
                )
                .child(div().h(px(12.0 + tail)).flex_none())
        };
        let shadow = Color::BLACK.alpha(0.4);
        let framed_by_compositor = self.standalone.is_some();
        div()
            .id(ElementId::Name(win.key.clone()))
            .when(!win.minimized, |el| el.occlude())
            .absolute()
            .left(frame.origin.x)
            .top(frame.origin.y)
            .w(frame.size.width)
            .h(frame.size.height)
            .opacity(opacity)
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(theme.foreground)
            // In the compositor, it draws a window's background, outline and shadow.
            .when(!framed_by_compositor, |el| el.bg(theme.panel))
            .when(!square, |el| el.rounded(px(radius)).circular_corners())
            .when(!square && !framed_by_compositor, |el| {
                el.border_1().border_color(theme.foreground.alpha(0.1)).shadow(vec![
                    BoxShadow::new(px(0.), px(25.), shadow.into())
                        .blur_radius(px(50.))
                        .spread_radius(px(-12.)),
                ])
            })
            .when(hidden, |el| el.invisible())
            .capture_any_mouse_down({
                let (this, key) = (this.clone(), key.clone());
                move |event, _, cx| {
                    let _ = this.update(cx, |wm, cx| {
                        wm.pressed = f32::from(event.position.y);
                        if !focused {
                            wm.focus(&key, cx);
                        }
                    });
                }
            })
            .when(!square, |el| el.child(window_clip(radius - 1.0, false)))
            .when(!collapsed, |el| el.child(crate::sticky::scroll_area(win.key.clone(), win.scroll.clone())))
            .child(content)
            .children(veils)
            .child(header)
            .children(back)
            .when(!dialog, |el| el.child(controls))
            .children(cover)
            .when(!square, |el| el.child(window_clip(radius - 1.0, true)))
            .when(!max && !square && !win.minimized, |el| {
                el.children(EDGES.map(|(edge, cursor)| {
                    let (this, key) = (this.clone(), key.clone());
                    let handle = div().id(edge).absolute().cursor(cursor).on_mouse_down(
                        MouseButton::Left,
                        move |event, window, cx| {
                            cx.stop_propagation();
                            let _ = this.update(cx, |wm, cx| {
                                wm.start_resize(key.clone(), edge, event, window, cx)
                            });
                        },
                    );
                    match edge {
                        "n" => handle.top_0().left_8().right_8().h_2(),
                        "s" => handle.bottom_0().left_8().right_8().h_2(),
                        "e" => handle.right_0().top_8().bottom_8().w_2(),
                        "w" => handle.left_0().top_8().bottom_8().w_2(),
                        "nw" => handle.top_0().left_0().size_6(),
                        "se" => handle.bottom_0().right_0().size_6(),
                        "ne" => handle.top_0().right_0().size_6(),
                        _ => handle.bottom_0().left_0().size_6(),
                    }
                }))
            })
    }
}

impl Render for WindowManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let screen = Screen::of(window);
        if self.animate(screen, cx.reduce_motion()) {
            window.request_animation_frame();
        }
        for owner in self.gone.drain(..) {
            sidebar::forget(owner, cx);
        }
        let focused = self.focused.clone();
        let panels: Vec<_> = self
            .windows
            .iter()
            .chain(self.closing.iter())
            .map(|win| {
                self.panel(
                    win,
                    focused.as_ref() == Some(&win.key),
                    &theme,
                    &screen,
                    window,
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let [px_, py_, pw, ph, preview_opacity] = self.preview_motion.value(Instant::now());
        let preview = (preview_opacity > 0.01).then(|| {
                div()
                    .absolute()
                    .left(px(px_))
                    .top(px(py_))
                    .w(px(pw))
                    .h(px(ph))
                    .opacity(preview_opacity)
                    .rounded(px(RADIUS))
                    .bg(theme.primary.alpha(0.12))
                    .border_1()
                    .border_color(theme.primary.alpha(0.4))
            });
        let this = cx.entity().downgrade();
        let tracking = self.drag.is_some();
        let watch = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !tracking {
                    return;
                }
                let (moved, released) = (this.clone(), this.clone());
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = moved.update(cx, |wm, cx| wm.drag_to(event, window, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        let _ = released.update(cx, |wm, cx| wm.end_drag(cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();
        div()
            .id("windows")
            .size_full()
            .relative()
            .child(watch)
            .children(preview)
            .children(panels)
    }
}
