pub mod files;
mod grid;

use std::{cell::Cell, collections::HashMap, rc::Rc, time::Duration};

use web_time::Instant;

use gpui::{
    AnimationExt, AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Point, Render,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, anchored, deferred, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder, px,
};

use files::Kept;
use innos_desktop_protocol::{Dropped, Pin};
use grid::{
    Chosen, Grid, Layout, Placed, SIZES, Size, above_dock, arrange, bottom, columns, first_free, nearest, on_top,
    put, reading_order, space_below, span, spots_for, to_spots,
};

use crate::{
    DISPLAY,
    chart::{dial, sparkline},
    color::Color,
    data,
    dock::{Dock, DockIcon, icon_element, keep_pin},
    format::{bytes, percent},
    jobs::spinner,
    launch::{self, Go, Launcher},
    measure::Width,
    context_menu::{self, ContextMenuExt},
    menu::{Item, item},
    motion::{self, Tween},
    palette::{self, Part},
    parts::{meter, tabular},
    screen::{Screen, scrolled},
    session::Session,
    theme::Theme,
    widgets::{Size as ButtonSize, Variant, backdrop_blur, button, icon},
    apps::native::{NativeWindow, WidgetSource},
};

const LABEL: f32 = 18.;
const BAND: f32 = 976.;
pub(crate) const ICON: f32 = 80.;
const WIDGETS: f32 = 300.;
/// Medium and large widgets narrower than this, as on a phone, show less.
const NARROW: f32 = 260.;
const KEEP: usize = 60;
const SLOP: f32 = 6.;
const GREETING: &str = "widget/greeting";

#[derive(Clone, PartialEq)]
enum Widget {
    Greeting,
    Storage,
    System,
    Native { app: api::NativeApp, name: String },
}

#[derive(Clone)]
struct Def {
    id: String,
    title: String,
    from: String,
    widget: Widget,
    sizes: Vec<Size>,
}

fn size_name(size: Size) -> &'static str {
    match size {
        Size::Small => "small",
        Size::Medium => "medium",
        Size::Large => "large",
    }
}

fn defs(cx: &App) -> Vec<Def> {
    let mut found = vec![
        Def { id: GREETING.into(), title: "Greeting".into(), from: "Built in".into(), widget: Widget::Greeting, sizes: vec![Size::Medium] },
        Def { id: "widget/storage".into(), title: "Storage".into(), from: "Stats".into(), widget: Widget::Storage, sizes: SIZES.to_vec() },
        Def { id: "widget/system".into(), title: "CPU and memory".into(), from: "Stats".into(), widget: Widget::System, sizes: SIZES.to_vec() },
    ];
    for app in data::query_ref::<data::Native>(cx).unwrap_or_default() {
        for widget in &app.widgets {
            let sizes: Vec<Size> = SIZES.into_iter().filter(|s| widget.sizes.iter().any(|w| w == size_name(*s))).collect();
            if sizes.is_empty() {
                continue;
            }
            found.push(Def {
                id: format!("widget/native/{}/{}", app.id, widget.name),
                title: widget.title.clone(),
                from: app.name.clone(),
                widget: Widget::Native { app: app.clone(), name: widget.name.clone() },
                sizes,
            });
        }
    }
    found
}

fn def(id: &str, cx: &App) -> Option<Def> {
    defs(cx).into_iter().find(|d| d.id == id)
}

fn kept(id: &str, cx: &App) -> bool {
    def(id, cx).is_some() || (id.starts_with("widget/native/") && data::query_ref::<data::Native>(cx).is_none())
}

fn def_icon(def: &Def, theme: &Theme, cx: &mut App) -> AnyElement {
    match &def.widget {
        Widget::Greeting => icon("sun").size(px(16.)).text_color(theme.primary).into_any_element(),
        Widget::Storage => icon("hard-drive").size(px(16.)).text_color(theme.primary).into_any_element(),
        Widget::System => icon("microchip").size(px(16.)).text_color(theme.primary).into_any_element(),
        Widget::Native { app, .. } => icon_element(&crate::dock::native_icon(app), 20., theme, cx),
    }
}

struct Drag {
    id: String,
    start: Point<Pixels>,
    now: Point<Pixels>,
    origin: Vec<Placed>,
    me: Placed,
    layout: Vec<Placed>,
    moved: bool,
    /// What the dock would keep, and how it looks there.
    pin: Option<(Pin, DockIcon)>,
    over_dock: bool,
    /// Let go of, and waiting to hear whether that was over the compositor's dock.
    dropping: bool,
    was_editing: bool,
}

/// What keeping a launcher in the dock keeps. The compositor's dock only knows its own apps.
fn pin_of(launcher: &Launcher, cx: &App) -> Option<Pin> {
    match &launcher.kind {
        launch::Kind::File(file) => return Some(file.pin()),
        launch::Kind::Builtin(_) | launch::Kind::Linux(_) => {}
        _ if crate::compositor::present(cx) => return None,
        _ => {}
    }
    Some(Pin::App { key: launcher.key.to_string() })
}

pub type OnGo = Rc<dyn Fn(Go, &mut Window, &mut App)>;

/// Has a window opened from a launcher grow out of its icon.
fn launching(go: &Go, key: &str, icons: &std::cell::RefCell<HashMap<String, gpui::Bounds<Pixels>>>, cx: &mut App) {
    if let (Go::Window(_) | Go::File(_), Some(bounds)) = (go, icons.borrow().get(key)) {
        crate::wm::launch_from(*bounds, cx);
    }
}

pub struct HomeScreen {
    on_go: OnGo,
    /// The dock in the same window, which apps and files can be dragged into.
    dock: Option<WeakEntity<Dock>>,
    width: Width,
    laid_out: (f32, i32),
    tuning: bool,
    editing: bool,
    adding: bool,
    /// When a click outside the widget list closed it, so the same click on its button doesn't open it again.
    dismissed: Option<Instant>,
    drag: Option<Drag>,
    history: (Vec<f64>, Vec<f64>),
    saved: Option<Layout>,
    natives: HashMap<(String, Size), Entity<NativeWindow>>,
    pending: Option<String>,
    press: Option<(Point<Pixels>, web_time::Instant)>,
    swallow_click: bool,
    nvidia: bool,
    unsealed: Option<SharedString>,
    update_didnt_start: Option<SharedString>,
    /// Where each tile is drawn, easing toward its place as the layout changes.
    tiles: HashMap<String, Tween<4>>,
    landing: Option<Tween<4>>,
    /// Where each launcher's icon is drawn, so the window it opens can grow out of it.
    icons: Rc<std::cell::RefCell<HashMap<String, gpui::Bounds<Pixels>>>>,
    greeting: Entity<crate::greeting::Greeting>,
    /// The grid as last drawn, and where, for placing files that are dropped on it.
    grid: Grid,
    area: Rc<Cell<Option<gpui::Bounds<Pixels>>>>,
    notices: Rc<Cell<f32>>,
    scroll: gpui::ScrollHandle,
    pictures: files::Pictures,
}

impl HomeScreen {
    pub fn new(
        on_go: impl Fn(Go, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        launch::watch(cx);
        let this = cx.entity().downgrade();
        cx.set_global(files::Current(this));
        data::watch::<data::HomeLayout, _>(cx);
        let system = data::watch::<data::System, _>(cx);
        cx.observe(&system, |this: &mut Self, system, cx| {
            if let Some(found) = system.read(cx).data.clone() {
                this.history.0.push(found.cpu_percent as f64);
                this.history
                    .1
                    .push(percent(found.memory.used, found.memory.total));
                for list in [&mut this.history.0, &mut this.history.1] {
                    if list.len() > KEEP {
                        list.remove(0);
                    }
                }
            }
        })
        .detach();
        Self {
            on_go: Rc::new(on_go),
            dock: None,
            width: Width::default(),
            laid_out: (0., 0),
            tuning: false,
            editing: false,
            adding: false,
            dismissed: None,
            drag: None,
            history: (Vec::new(), Vec::new()),
            saved: None,
            natives: HashMap::new(),
            pending: None,
            press: None,
            swallow_click: false,
            nvidia: false,
            unsealed: None,
            update_didnt_start: None,
            tiles: HashMap::new(),
            landing: None,
            icons: Rc::default(),
            greeting: cx.new(crate::greeting::Greeting::new),
            grid: Grid::new(6, 6),
            area: Rc::default(),
            notices: Rc::default(),
            scroll: gpui::ScrollHandle::new(),
            pictures: files::Pictures::new(cx),
        }
    }

    /// Everything that opens from the home screen: apps, then the files kept on it.
    fn launchers(&mut self, cx: &mut App) -> Vec<Launcher> {
        let mut all = launch::launchers(cx);
        for file in self.layout(cx).files {
            all.push(Launcher {
                key: file.id().into(),
                name: crate::dock::file_name(&file.path),
                icon: crate::dock::file_icon(&file.path, &file.mime),
                dim: false,
                badge: 0,
                job: None,
                kind: launch::Kind::File(file),
            });
        }
        all
    }

    #[cfg(test)]
    pub fn icon_at(&self, key: &str) -> Option<Point<Pixels>> {
        self.icons.borrow().get(key).map(|bounds| bounds.center())
    }

    pub fn set_dock(&mut self, dock: WeakEntity<Dock>) {
        self.dock = Some(dock);
    }

    /// What's being dragged over the dock, and where the pointer is.
    pub fn lifted(&self) -> Option<(DockIcon, Point<Pixels>)> {
        let drag = self.drag.as_ref().filter(|d| d.over_dock)?;
        Some((drag.pin.as_ref()?.1.clone(), drag.now))
    }

    pub fn pin(&mut self, pins: Vec<Pin>, before: Option<Pin>, cx: &mut Context<Self>) {
        self.change(
            |layout| {
                for pin in pins {
                    keep_pin(&mut layout.dock, pin, before.as_ref());
                }
            },
            cx,
        );
    }

    pub fn unpin(&mut self, pin: &Pin, cx: &mut Context<Self>) {
        self.change(|layout| layout.dock.retain(|p| !p.same(pin)), cx);
    }

    fn dock_item(&self, launcher: &Launcher, window: &Window, cx: &mut Context<Self>) -> Option<Item> {
        let pin = pin_of(launcher, cx)?;
        if crate::compositor::present(cx) {
            return Some(item("Pin to dock", move |_, cx| {
                crate::compositor::send(serde_json::json!({ "type": "add_pin", "pin": pin }), cx)
            }));
        }
        if Screen::of(window).compact() {
            return None;
        }
        let pinned = self.layout(cx).dock.iter().any(|p| p.same(&pin));
        let this = cx.entity().downgrade();
        Some(item(if pinned { "Unpin from dock" } else { "Pin to dock" }, move |_, cx| {
            let _ = this.update(cx, |this, cx| {
                if pinned { this.unpin(&pin, cx) } else { this.pin(vec![pin.clone()], None, cx) }
            });
        }))
    }

    pub fn set_nvidia(&mut self, nvidia: bool, cx: &mut Context<Self>) {
        self.nvidia = nvidia;
        cx.notify();
    }

    pub fn set_update_didnt_start(&mut self, version: Option<SharedString>, cx: &mut Context<Self>) {
        self.update_didnt_start = version;
        cx.notify();
    }

    pub fn set_unsealed(&mut self, unsealed: Option<SharedString>, cx: &mut Context<Self>) {
        self.unsealed = unsealed;
        cx.notify();
    }

    pub fn editing(&self) -> bool {
        self.editing
    }

    pub fn set_editing(&mut self, editing: bool, cx: &mut Context<Self>) {
        self.editing = editing;
        self.adding = false;
        cx.notify();
    }

    pub fn adding(&self) -> bool {
        self.adding
    }

    pub fn set_adding(&mut self, adding: bool, cx: &mut Context<Self>) {
        self.adding = adding;
        cx.notify();
    }

    /// What the context menu offers for a tile, or for the home screen itself.
    fn menu_items(&mut self, target: Option<String>, window: &Window, cx: &mut Context<Self>) -> Vec<Item> {
        let this = cx.entity().downgrade();
        let grid = self.grid(window);
        let launchers = self.launchers(cx);
        let settled = self.settled(&launchers, grid, cx);
        let sizes: HashMap<String, Size> = self.chosen(cx).into_iter().map(|c| (c.id, c.size)).collect();
        let by_key: HashMap<String, Launcher> =
            launchers.iter().map(|l| (l.key.to_string(), l.clone())).collect();
        let items = match target.as_deref() {
                Some(id) if def(id, cx).is_some() => {
                    let size = sizes.get(id).copied().unwrap_or(Size::Medium);
                    self.widget_menu(id, size, settled.clone(), grid, cx)
                }
                Some(id) => {
                    let mut items = Vec::new();
                    if let Some(launch::Kind::Linux(app)) = by_key.get(id).map(|l| &l.kind) {
                        items.extend(crate::linux::menu(app, crate::linux::ask_uninstall));
                        items.extend(by_key.get(id).and_then(|l| self.dock_item(l, window, cx)));
                        items.push(Item::Separator);
                    } else if let Some(launcher) = by_key.get(id).cloned() {
                        let (on_go, opened, icons) = (self.on_go.clone(), launcher.clone(), self.icons.clone());
                        items.push(item("Open", move |window, cx| {
                            let go = launch::target(&opened, cx);
                            launching(&go, &opened.key, &icons, cx);
                            on_go(go, window, cx);
                        }));
                        if let launch::Kind::Native(app) = &launcher.kind {
                            for action in app_actions(app) {
                                let on_go = self.on_go.clone();
                                let key = format!("app/{}#{}", app.id, action.1);
                                items.push(item(action.0, move |window, cx| {
                                    on_go(Go::Window(key.clone().into()), window, cx)
                                }));
                            }
                        }
                        if let launch::Kind::File(file) = &launcher.kind {
                            let (on_go, path) = (self.on_go.clone(), file.path.clone());
                            items.push(item("Show in Files", move |window, cx| {
                                on_go(Go::Files(format!("reveal:{path}")), window, cx)
                            }));
                        }
                        items.extend(self.dock_item(&launcher, window, cx));
                        items.push(Item::Separator);
                    }
                    if !self.editing {
                        let this = this.clone();
                        items.push(item("Edit home screen", move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.set_editing(true, cx));
                        }));
                    }
                    if let Some(launch::Kind::File(file)) = by_key.get(id).map(|l| &l.kind) {
                        let path = file.path.clone();
                        items.push(
                            item("Remove from home screen", move |_, cx| {
                                let _ = this.update(cx, |this, cx| this.unkeep(std::slice::from_ref(&path), cx));
                            })
                            .destructive(),
                        );
                    }
                    items
                }
                None => {
                    let this = this.clone();
                    vec![item("Edit home screen", move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.set_editing(true, cx));
                    })]
                }
            };
        items
    }


    fn layout(&self, cx: &App) -> Layout {
        self.saved.clone().unwrap_or_else(|| {
            data::query_ref::<data::HomeLayout>(cx)
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default()
        })
    }

    fn chosen(&self, cx: &App) -> Vec<Chosen> {
        let layout = self.layout(cx);
        let mut widgets = layout.widgets.unwrap_or_default();
        let off = crate::greeting::turned_off(&cx.global::<crate::prefs::Prefs>().look.greeting);
        if !layout.greeted && !off && !widgets.iter().any(|c| c.id == GREETING) {
            widgets.insert(0, Chosen { id: GREETING.into(), size: Size::Medium });
        }
        let mut seen = Vec::new();
        widgets
            .into_iter()
            .filter(|c| {
                kept(&c.id, cx) && !seen.contains(&c.id) && {
                    seen.push(c.id.clone());
                    true
                }
            })
            .collect()
    }

    fn settled(&self, launchers: &[Launcher], grid: Grid, cx: &App) -> Vec<Placed> {
        let layout = self.layout(cx);
        let mut boxes: Vec<(String, i32, i32)> = self
            .chosen(cx)
            .into_iter()
            .map(|c| {
                let (w, h) = self.extent(&c.id, c.size, grid);
                (c.id, w, h)
            })
            .collect();
        boxes.extend(launchers.iter().map(|l| (l.key.to_string(), 1, 1)));
        let (mut spots, exact) = spots_for(&layout, grid);
        let greeting = boxes.iter().any(|b| b.0 == GREETING);
        if !layout.greeted && greeting && !spots.is_empty() && !spots.contains_key(GREETING) {
            spots = on_top(&spots, GREETING, 1);
        }
        if exact {
            arrange(&boxes, &spots, grid)
        } else {
            arrange(&reading_order(&boxes, &spots), &Default::default(), grid)
        }
    }

    fn commit(
        &mut self,
        placed: Vec<Placed>,
        widgets: Option<Vec<Chosen>>,
        grid: Grid,
        cx: &mut Context<Self>,
    ) {
        let mut layout = self.layout(cx);
        layout.widgets = Some(widgets.unwrap_or_else(|| self.chosen(cx)));
        layout.greeted = true;
        layout.spots.insert(grid.band.to_string(), to_spots(&placed, grid));
        self.save(layout, cx);
    }

    fn change(&mut self, change: impl FnOnce(&mut Layout), cx: &mut Context<Self>) {
        if data::query_ref::<data::HomeLayout>(cx).is_none() {
            return;
        }
        let before = self.layout(cx);
        let mut after = before.clone();
        change(&mut after);
        if after != before {
            self.save(after, cx);
        }
    }

    fn unkeep(&mut self, paths: &[String], cx: &mut Context<Self>) {
        self.change(
            |layout| {
                for path in paths {
                    let id = Kept { path: path.clone(), mime: String::new() }.id();
                    layout.files.retain(|f| f.path != *path);
                    for spots in layout.spots.values_mut() {
                        spots.remove(&id);
                    }
                }
            },
            cx,
        );
    }

    /// Puts files near `at` or in the first open space, moving the ones already here only when there's an `at`.
    fn keep(&mut self, files: Vec<Kept>, at: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        if files.is_empty() || data::query_ref::<data::HomeLayout>(cx).is_none() {
            return;
        }
        let grid = self.grid;
        let launchers = self.launchers(cx);
        let mut placed = self.settled(&launchers, grid, cx);
        let (_, pitch_x, pitch_y) = self.pitch(grid);
        let cell = at.zip(self.area.get()).map(|(at, area)| {
            let across = f32::from(at.x - area.origin.x) / pitch_x;
            let down = f32::from(at.y - area.origin.y) / pitch_y;
            (across.floor() as i32, down.floor().max(0.) as i32)
        });
        let mut layout = self.layout(cx);
        for file in files {
            let id = file.id();
            match layout.files.iter().position(|f| f.path == file.path) {
                Some(_) if cell.is_none() => continue,
                Some(_) => placed.retain(|p| p.id != id),
                None => layout.files.push(file),
            }
            let spot = match cell {
                Some((x, y)) => nearest(&placed, &Placed { id, w: 1, h: 1, x, y }, grid),
                None => first_free(&placed, &id, 1, 1, grid),
            };
            placed.push(spot);
        }
        self.saved = Some(layout);
        self.commit(placed, None, grid, cx);
    }

    fn save(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.saved = Some(layout.clone());
        let value = serde_json::to_value(&layout).unwrap_or_default();
        data::set::<data::HomeLayout>(value.clone(), cx);
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = api.set_home(value).await;
            let _ = this.update(cx, |this, cx| {
                this.saved = None;
                if result.is_err() {
                    data::refresh::<data::HomeLayout>(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn gap(&self) -> f32 {
        if self.width.get() < BAND { 12. } else { 20. }
    }

    fn col(&self, band: i32) -> f32 {
        let width = self.width.get().min(BAND);
        let widest = if band < 6 { 112. } else { BAND };
        ((width - self.gap() * (band - 1) as f32) / band as f32).clamp(1., widest)
    }

    fn icon_size(&self, band: i32) -> f32 {
        (self.col(band) - LABEL).floor().clamp(48., ICON)
    }

    fn grid(&self, window: &Window) -> Grid {
        let band = columns(Screen::of(window).across());
        let gap = self.gap();
        let fit = ((self.width.get() + gap) / (self.col(band) + gap)).floor() as i32;
        Grid::new(band, fit)
    }

    fn pitch(&self, grid: Grid) -> (f32, f32, f32) {
        let col = self.col(grid.band);
        (col, col + self.gap(), self.row(grid) + self.gap())
    }

    fn row(&self, grid: Grid) -> f32 {
        self.col(grid.band).max(self.icon_size(grid.band) + LABEL)
    }

    fn short(&self, grid: Grid) -> bool {
        self.row(grid) < 120.
    }

    fn extent(&self, id: &str, size: Size, grid: Grid) -> (i32, i32) {
        if id == GREETING {
            (grid.cols, 1)
        } else if size == Size::Medium && self.short(grid) {
            span(Some(Size::Large), grid)
        } else {
            span(Some(size), grid)
        }
    }

    fn shown(&self, size: Size, allowed: &[Size], grid: Grid) -> Size {
        if size == Size::Medium && self.short(grid) && allowed.contains(&Size::Large) { Size::Large } else { size }
    }

    fn rect(&self, p: &Placed, grid: Grid) -> (f32, f32, f32, f32) {
        let (col, pitch_x, pitch_y) = self.pitch(grid);
        (
            p.x as f32 * pitch_x,
            p.y as f32 * pitch_y,
            col + (p.w - 1) as f32 * pitch_x,
            self.row(grid) + (p.h - 1) as f32 * pitch_y,
        )
    }

    fn start_drag(
        &mut self,
        id: String,
        event: &MouseDownEvent,
        settled: Vec<Placed>,
        cx: &mut Context<Self>,
    ) {
        if self.drag.as_ref().is_some_and(|d| d.dropping) {
            return;
        }
        let Some(me) = settled.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let launcher = self.launchers(cx).into_iter().find(|l| *l.key == *id);
        let pin = launcher.and_then(|l| Some((pin_of(&l, cx)?, l.icon)));
        self.drag = Some(Drag {
            pin,
            over_dock: false,
            dropping: false,
            was_editing: self.editing,
            id,
            start: event.position,
            now: event.position,
            layout: settled.clone(),
            origin: settled,
            me,
            moved: false,
        });
        cx.notify();
    }

    fn drag_to(&mut self, position: Point<Pixels>, grid: Grid, cx: &mut Context<Self>) {
        let (_, pitch_x, pitch_y) = self.pitch(grid);
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let (dx, dy) = (
            f32::from(position.x - drag.start.x),
            f32::from(position.y - drag.start.y),
        );
        if !drag.moved && dx.hypot(dy) < SLOP {
            return;
        }
        drag.moved = true;
        drag.now = position;
        let dock = self.dock.as_ref().filter(|_| drag.pin.is_some());
        drag.over_dock = dock.is_some_and(|dock| dock.update(cx, |dock, cx| dock.aim(Some(position), cx)).unwrap_or(false));
        if drag.over_dock {
            drag.layout = drag.origin.clone();
            cx.notify();
            return;
        }
        let rest: Vec<Placed> = drag
            .origin
            .iter()
            .filter(|p| p.id != drag.id)
            .cloned()
            .collect();
        let x = (drag.me.x as f32 + dx / pitch_x).round() as i32;
        let y = ((drag.me.y as f32 + dy / pitch_y).round() as i32).clamp(0, bottom(&rest));
        drag.layout = put(
            &drag.origin,
            Placed {
                x,
                y,
                ..drag.me.clone()
            },
            grid,
        );
        cx.notify();
    }

    fn hold(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.swallow_click = false;
        if self.editing {
            return;
        }
        self.press = Some((at, web_time::Instant::now()));
        cx.notify();
    }

    fn check_hold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, since)) = self.press else { return };
        if since.elapsed() >= std::time::Duration::from_millis(500) {
            self.press = None;
            self.swallow_click = true;
            self.set_editing(true, cx);
        } else {
            let entity = cx.entity();
            window.on_next_frame(move |_, cx| entity.update(cx, |_, cx| cx.notify()));
            window.request_animation_frame();
        }
    }

    fn moved_to(&mut self, at: Point<Pixels>, grid: Grid, cx: &mut Context<Self>) {
        if let Some((start, _)) = &self.press {
            let (dx, dy) = (f32::from(at.x - start.x), f32::from(at.y - start.y));
            if dx.hypot(dy) >= SLOP {
                self.press = None;
            }
        }
        if self.drag.as_ref().is_some_and(|d| !d.dropping) {
            self.drag_to(at, grid, cx);
            if !self.editing && self.drag.as_ref().is_some_and(|d| d.moved) {
                self.set_editing(true, cx);
            }
        }
    }

    fn take_click(&mut self) -> bool {
        !std::mem::take(&mut self.swallow_click)
    }

    fn drop(&mut self, grid: Grid, window: &Window, cx: &mut Context<Self>) {
        self.press = None;
        let Some(drag) = self.drag.take_if(|d| !d.dropping) else { return };
        if drag.moved {
            self.swallow_click = true;
            let low = drag.now.y > window.viewport_size().height - px(crate::wm::DOCK);
            match (&drag.pin, self.dock.clone()) {
                (Some((pin, _)), Some(dock)) if drag.over_dock => {
                    let before = dock.update(cx, |dock, cx| dock.take_aim(cx)).ok().flatten();
                    self.pin(vec![pin.clone()], before, cx);
                    self.put_back(&drag, cx);
                }
                (Some((pin, _)), _) if low && crate::compositor::present(cx) => {
                    let pin = pin.clone();
                    self.drop_on_dock(drag, pin, grid, cx);
                }
                _ => self.commit(drag.layout, None, grid, cx),
            }
        }
        cx.notify();
    }

    fn put_back(&mut self, drag: &Drag, cx: &mut Context<Self>) {
        self.tiles.remove(&drag.id);
        self.set_editing(drag.was_editing, cx);
    }

    /// Has the compositor keep what was let go of if that was over its dock, and otherwise moves it there.
    fn drop_on_dock(&mut self, drag: Drag, pin: Pin, grid: Grid, cx: &mut Context<Self>) {
        let (paths, apps) = match pin {
            Pin::File { path, .. } => (vec![path], Vec::new()),
            Pin::App { key } => (Vec::new(), vec![key]),
        };
        let request = serde_json::json!({ "type": "drop_on_dock", "paths": paths, "apps": apps });
        let dropped = crate::compositor::request(request, cx);
        self.drag = Some(Drag { dropping: true, ..drag });
        cx.spawn(async move |this, cx| {
            let on = dropped.await.ok().and_then(|on| serde_json::from_value(on).ok());
            let _ = this.update(cx, |this, cx| {
                let Some(drag) = this.drag.take_if(|d| d.dropping) else { return };
                if on == Some(Dropped::Dock) {
                    this.put_back(&drag, cx);
                } else {
                    this.commit(drag.layout, None, grid, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn resize(
        &mut self,
        id: &str,
        size: Size,
        settled: Vec<Placed>,
        grid: Grid,
        cx: &mut Context<Self>,
    ) {
        let Some(me) = settled.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let (w, h) = self.extent(id, size, grid);
        let placed = put(&settled, Placed { w, h, ..me }, grid);
        let widgets = self
            .chosen(cx)
            .into_iter()
            .map(|c| if c.id == id { Chosen { size, ..c } } else { c })
            .collect();
        self.commit(placed, Some(widgets), grid, cx);
    }

    fn remove(&mut self, id: &str, settled: Vec<Placed>, grid: Grid, cx: &mut Context<Self>) {
        let placed = settled.into_iter().filter(|p| p.id != id).collect();
        let widgets = self.chosen(cx).into_iter().filter(|c| c.id != id).collect();
        self.commit(placed, Some(widgets), grid, cx);
    }

    pub fn add(&mut self, widget: &str, window: &Window, cx: &mut Context<Self>) {
        let grid = self.grid(window);
        let launchers = self.launchers(cx);
        let settled = self.settled(&launchers, grid, cx);
        let sizes = def(widget, cx).map(|d| d.sizes).unwrap_or_default();
        let size = if sizes.contains(&Size::Medium) { Size::Medium } else { sizes.first().copied().unwrap_or(Size::Medium) };
        let (w, h) = self.extent(widget, size, grid);
        let mut placed = settled;
        if w >= grid.cols {
            for p in &mut placed {
                p.y += h;
            }
            placed.push(Placed { id: widget.into(), w, h, x: 0, y: 0 });
        } else {
            let at = first_free(&placed, widget, w, h, grid);
            placed.push(at);
        }
        let mut widgets = self.chosen(cx);
        widgets.push(Chosen {
            id: widget.into(),
            size,
        });
        self.commit(placed, Some(widgets), grid, cx);
    }

    fn available(&self, cx: &App) -> Vec<Def> {
        let chosen = self.chosen(cx);
        defs(cx).into_iter().filter(|d| !chosen.iter().any(|c| c.id == d.id)).collect()
    }

    fn native(&mut self, id: &str, app: &api::NativeApp, name: &str, size: Size, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = self
            .natives
            .entry((id.to_owned(), size))
            .or_insert_with(|| {
                let (app, name, this) = (app.clone(), name.to_owned(), cx.entity().downgrade());
                let open_id = app.id.clone();
                cx.new(|cx| {
                    NativeWindow::widget(
                        app,
                        WidgetSource {
                            name,
                            size: size_name(size),
                            open: Rc::new(move |route, cx| {
                                let key = format!("app/{open_id}#{route}");
                                let _ = this.update(cx, |this, cx| {
                                    this.pending = Some(key);
                                    cx.notify();
                                });
                            }),
                        },
                        cx,
                    )
                })
            })
            .clone();
        let open_key = format!("app/{}", app.id);
        let on_go = self.on_go.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .size_full()
            .cursor_default()
            .when(size != Size::Small, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("{id}-open")))
                        .flex()
                        .items_center()
                        .gap_2()
                        .w_full()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.mist)
                        .cursor_pointer()
                        .child(icon_element(&crate::dock::native_icon(app), 20., theme, cx))
                        .child(def(id, cx).map(|d| d.title).unwrap_or_default())
                        .on_click(move |_, window, cx| on_go(Go::Window(open_key.clone().into()), window, cx)),
                )
            })
            .child(div().flex_1().min_h_0().overflow_hidden().child(entity))
            .into_any_element()
    }

    fn launcher(&self, launcher: &Launcher, size: f32, short: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (icons, key) = (self.icons.clone(), launcher.key.to_string());
        let picture = match &launcher.kind {
            launch::Kind::File(file) => self.picture(file, size, theme, cx),
            _ => None,
        };
        let mut tile = div()
            .relative()
            .child(picture.unwrap_or_else(|| icon_element(&launcher.icon, size, theme, cx)))
            .child(
                gpui::canvas(|_, _, _| {}, move |bounds, _, _, _| {
                    icons.borrow_mut().insert(key.clone(), bounds);
                })
                .absolute()
                .inset_0(),
            )
            .when(launcher.dim && launcher.job.is_none(), |el| el.opacity(0.5));
        if launcher.job.is_some() {
            tile = tile.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(size * 0.3))
                    .bg(Color::BLACK.alpha(0.55))
                    .child(spinner(
                        SharedString::from(format!("job-{}", launcher.key)),
                        size * 0.4,
                        Color::WHITE,
                    )),
            );
        }
        if let launch::Kind::Linux(app) = &launcher.kind {
            tile = tile.children(crate::linux::overlay(app, size));
        }
        if launcher.badge > 0 {
            tile = tile.child(
                div()
                    .absolute()
                    .top(px(-3.))
                    .right(px(-3.))
                    .flex()
                    .h(px(22.))
                    .min_w(px(22.))
                    .px(px(6.))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(theme.primary)
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.), px(2.), Color::BLACK.alpha(0.4).into()).blur_radius(px(6.)),
                    ])
                    .font_family(DISPLAY)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .text_size(px(14.))
                    .text_color(Color::WHITE)
                    .child(launcher.badge.to_string()),
            );
        }
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(if short { 3. } else { 8. }))
            .min_w_0()
            .child(tile)
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .px(px(if size < ICON { 2. } else { 8. }))
                    .map(|el| if short { el.text_size(px(13.)).line_height(px(15.)) } else { el.text_size(px(14.)) })
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::light_behind(Part::Names, cx).map_or(theme.chip_foreground, palette::ink))
                    .child(launcher.name.clone()),
            )
            .into_any_element()
    }

    fn label(glyph: &'static str, text: &'static str, theme: &Theme) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.mist)
            .child(icon(glyph).size(px(14.)).text_color(theme.primary))
            .child(text)
            .into_any_element()
    }

    fn storage(&self, size: Size, narrow: bool, short: bool, theme: &Theme, cx: &App) -> AnyElement {
        let Some(disk) = data::query_ref::<data::System>(cx).and_then(|s| s.disk) else {
            return div().into_any_element();
        };
        let used = percent(disk.used, disk.total);
        if size == Size::Small {
            return div()
                .flex()
                .size_full()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(if short { 2. } else { 6. }))
                .child(dial("disk-dial", used, if short { 40. } else { 56. }, if short { 11. } else { 14. }, theme))
                .child(
                    div()
                        .text_size(px(12.))
                        .when(short, |el| el.line_height(px(15.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.mist)
                        .child("Storage"),
                )
                .into_any_element();
        }
        let large = size == Size::Large;
        let figure = match (large, narrow) {
            (true, false) => 48.,
            (true, true) => 36.,
            (false, false) => 30.,
            (false, true) => 24.,
        };
        div()
            .flex()
            .size_full()
            .flex_col()
            .gap(px(if narrow { 6. } else { 12. }))
            .when(short, |el| el.line_height(px(18.)))
            .child(Self::label("hard-drive", "Storage", theme))
            .child(
                div()
                    .flex()
                    .map(|el| if narrow { el.flex_col() } else { el.flex_wrap().items_baseline() })
                    .when(narrow, |el| el.text_size(px(13.)).line_height(px(16.)))
                    .gap_x(px(8.))
                    .child(
                        div()
                            .font_family(DISPLAY)
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_size(px(figure))
                            .when(narrow, |el| el.line_height(px(figure * 1.15)))
                            .font_features(tabular())
                            .child(bytes(disk.used as f64)),
                    )
                    .child(
                        div()
                            .text_color(theme.mist)
                            .child(format!("of {}", bytes(disk.total as f64))),
                    ),
            )
            .child(
                div()
                    .mt_auto()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(meter("disk-meter", used, if large { 12. } else { 8. }, theme))
                    .when(large, |el| {
                        el.child(
                            div()
                                .flex()
                                .justify_between()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .font_features(tabular())
                                .when(!narrow, |el| el.child(format!("{}% used", used.round())))
                                .child(format!(
                                    "{} free",
                                    bytes(disk.total.saturating_sub(disk.used) as f64)
                                )),
                        )
                    }),
            )
            .into_any_element()
    }

    fn system(&self, size: Size, narrow: bool, short: bool, theme: &Theme, cx: &App) -> AnyElement {
        let Some(found) = data::query_ref::<data::System>(cx) else {
            return div().into_any_element();
        };
        let cpu = found.cpu_percent as f64;
        let memory = percent(found.memory.used, found.memory.total);
        let memory_detail = format!(
            "{} / {}",
            bytes(found.memory.used as f64),
            bytes(found.memory.total as f64)
        );
        let cores = format!("{} cores", found.cpu_cores);
        match size {
            Size::Small if short => div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap_1()
                .children([("CPU", "microchip", cpu), ("Memory", "memory", memory)].map(|(name, glyph, value)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(dial(name, value, 28., 9., theme))
                        .child(icon(glyph).flex_none().size(px(16.)).text_color(theme.mist))
                }))
                .into_any_element(),
            Size::Small => div()
                .flex()
                .size_full()
                .flex_col()
                .justify_center()
                .gap_2()
                .children([("CPU", cpu), ("Memory", memory)].map(|(name, value)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(dial(name, value, 44., 11., theme))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.mist)
                                .child(name),
                        )
                }))
                .into_any_element(),
            Size::Medium => div()
                .flex()
                .size_full()
                .items_center()
                .justify_around()
                .children([("CPU", cpu), ("Memory", memory)].map(|(name, value)| {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .child(dial(name, value, 72., 18., theme))
                        .child(
                            div()
                                .text_size(px(14.))
                                .line_height(px(17.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.mist)
                                .child(name),
                        )
                }))
                .into_any_element(),
            Size::Large if narrow => div()
                .flex()
                .flex_col()
                .size_full()
                .gap_2()
                .line_height(px(18.))
                .child(Self::label("microchip", "System", theme))
                .children([("CPU", cpu, self.history.0.clone()), ("Memory", memory, self.history.1.clone())].map(
                    |(name, value, samples)| {
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.mist)
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .font_family(DISPLAY)
                                            .font_weight(FontWeight::EXTRA_BOLD)
                                            .text_size(px(20.))
                                            .line_height(px(22.))
                                            .font_features(tabular())
                                            .child(format!("{}%", value.round())),
                                    ),
                            )
                            .child(div().flex_1().min_h_0().child(sparkline(samples, theme)))
                    },
                ))
                .into_any_element(),
            Size::Large => {
                let rows = [
                    ("CPU", cpu, cores, self.history.0.clone()),
                    ("Memory", memory, memory_detail, self.history.1.clone()),
                ];
                div()
                    .flex()
                    .size_full()
                    .flex_col()
                    .gap_4()
                    .child(Self::label("microchip", "System", theme))
                    .children(rows.map(|(name, value, detail, samples)| {
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .items_center()
                            .gap_5()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .w(px(120.))
                                    .flex_none()
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.mist)
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .font_family(DISPLAY)
                                            .font_weight(FontWeight::EXTRA_BOLD)
                                            .text_size(px(30.))
                                            .font_features(tabular())
                                            .child(format!("{}%", value.round())),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(12.))
                                            .text_color(theme.mist)
                                            .child(detail),
                                    ),
                            )
                            .child(div().flex_1().h_full().child(sparkline(samples, theme)))
                    }))
                    .into_any_element()
            }
        }
    }

    fn options(&self, id: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = id.to_owned();
        let menu_id = id.clone();
        div()
            .id(SharedString::from(format!("options-{id}")))
            .absolute()
            .top(px(-8.))
            .left(px(-8.))
            .flex()
            .size_8()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(theme.foreground.alpha(0.15))
            .bg(theme.panel)
            .shadow_md()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                let items = this.menu_items(Some(menu_id.clone()), window, cx);
                context_menu::show(event.position(), items, cx);
            }))
            .child(icon("ellipsis").size(px(14.)).text_color(theme.foreground))
            .into_any_element()
    }

    fn tuner(&self, across: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let width = 380.;
        div()
            .absolute()
            .top_full()
            .left(px((across - width) / 2.))
            .child(
                deferred(
                    anchored().snap_to_window_with_margin(px(8.)).child(
                        div()
                            .id("greeting-editor")
                            .occlude()
                            .mt_2()
                            .w(px(width))
                            .p_5()
                            .rounded(px(24.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.panel)
                            .shadow_lg()
                            .text_color(theme.foreground)
                            .text_size(px(14.))
                            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                                this.tuning = false;
                                cx.notify();
                            }))
                            .child(crate::greeting::editor(theme, cx)),
                    ),
                )
                .with_priority(1),
            )
            .into_any_element()
    }

    fn widget_menu(
        &self,
        id: &str,
        size: Size,
        settled: Vec<Placed>,
        grid: Grid,
        cx: &mut Context<Self>,
    ) -> Vec<Item> {
        let this = cx.entity().downgrade();
        let mut items = Vec::new();
        if id == GREETING {
            let this = this.clone();
            items.push(item("Edit greeting", move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.tuning = true;
                    cx.notify();
                });
            }));
        }
        let allowed = def(id, cx).map(|d| d.sizes).unwrap_or_else(|| SIZES.to_vec());
        let size = self.shown(size, &allowed, grid);
        let mut allowed: Vec<Size> = allowed.iter().copied().filter(|o| self.shown(*o, &allowed, grid) == *o).collect();
        if allowed.len() < 2 {
            allowed.clear();
        }
        for (option, name) in SIZES.into_iter().zip(["Small", "Medium", "Large"]).filter(|(o, _)| allowed.contains(o)) {
            let current = option == size;
            let (this, id, settled) = (this.clone(), id.to_owned(), settled.clone());
            items.push(
                item(name, move |_, cx| {
                    if current {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.resize(&id, option, settled.clone(), grid, cx)
                    });
                })
                .checked(current),
            );
        }
        items.push(Item::Separator);
        if !self.editing {
            let this = this.clone();
            items.push(item("Edit home screen", move |_, cx| {
                let _ = this.update(cx, |this, cx| this.set_editing(true, cx));
            }));
        }
        let (id, settled) = (id.to_owned(), settled);
        items.push(
            item("Remove widget", move |_, cx| {
                let _ = this.update(cx, |this, cx| this.remove(&id, settled.clone(), grid, cx));
            })
            .destructive(),
        );
        items
    }
}

impl Render for HomeScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if let Some(key) = self.pending.take() {
            let on_go = self.on_go.clone();
            window.defer(cx, move |window, cx| on_go(Go::Window(key.into()), window, cx));
        }
        self.check_hold(window, cx);
        let grid = self.grid(window);
        self.grid = grid;
        self.follow_pictures(cx);
        let launchers = self.launchers(cx);
        let ready=data::query::<data::HomeLayout>(cx).read(cx).data.is_some()
            || data::query::<data::HomeLayout>(cx).read(cx).error.is_some();
        let settled = self.settled(&launchers, grid, cx);
        let placed = if !ready {
            Vec::new()
        } else {
            self.drag
                .as_ref()
                .map(|d| d.layout.clone())
                .unwrap_or_else(|| settled.clone())
        };
        let sizes: HashMap<String, Size> = self
            .chosen(cx)
            .into_iter()
            .map(|c| (c.id, c.size))
            .collect();
        let by_key: HashMap<String, Launcher> = launchers
            .iter()
            .map(|l| (l.key.to_string(), l.clone()))
            .collect();
        let rows = bottom(&placed) + if self.editing { 1 } else { 0 };
        let editing = self.editing;
        let (col, pitch_x, pitch_y) = self.pitch(grid);
        let height = (rows as f32 * pitch_y - self.gap()).max(0.);
        let mut area = div()
            .id("home-grid")
            .relative()
            .mx_auto()
            .w(px((grid.cols as f32 * pitch_x - self.gap()).max(col)))
            .h(px(height))
            .child(crate::wm::track_bounds(self.area.clone()));
        if editing {
            for i in 0..rows * grid.cols {
                let (left, top, w, h) = self.rect(
                    &Placed {
                        id: String::new(),
                        w: 1,
                        h: 1,
                        x: i % grid.cols,
                        y: i / grid.cols,
                    },
                    grid,
                );
                area = area.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(w))
                        .h(px(h))
                        .rounded_3xl()
                        .border_1()
                        .border_dashed()
                        .border_color(theme.foreground.alpha(0.1)),
                );
            }
        }
        let now = Instant::now();
        let reduce_motion = cx.reduce_motion();
        let ease = Duration::from_millis(200);
        let resized = std::mem::replace(&mut self.laid_out, (self.width.get(), grid.cols)) != (self.width.get(), grid.cols);
        let mut moving = false;
        let mut shown = HashMap::new();
        for p in &placed {
            let (mut left, mut top, w, h) = self.rect(p, grid);
            let dragging = self.drag.as_ref().is_some_and(|d| d.moved && d.id == p.id);
            if let Some(drag) = self.drag.as_ref().filter(|_| dragging) {
                let (fl, ft, _, _) = self.rect(&drag.me, grid);
                left = fl + f32::from(drag.now.x - drag.start.x);
                top = ft + f32::from(drag.now.y - drag.start.y);
            }
            let target = [left, top, w, h];
            let tween = self.tiles.entry(p.id.clone()).or_insert_with(|| Tween::new(target));
            if dragging || reduce_motion || resized {
                tween.jump(target);
            } else {
                tween.retarget(target, now, ease);
            }
            moving |= tween.moving(now);
            shown.insert(p.id.clone(), tween.value(now));
        }
        self.tiles.retain(|id, _| shown.contains_key(id));
        let landing_rect = self
            .drag
            .as_ref()
            .filter(|d| d.moved && !d.over_dock)
            .and_then(|drag| placed.iter().find(|p| p.id == drag.id))
            .map(|landing| {
                let (left, top, w, h) = self.rect(landing, grid);
                [left, top, w, h]
            });
        match landing_rect {
            Some(target) => {
                let tween = self.landing.get_or_insert_with(|| Tween::new(target));
                if reduce_motion || resized {
                    tween.jump(target);
                } else {
                    tween.retarget(target, now, ease);
                }
                moving |= tween.moving(now);
            }
            None => self.landing = None,
        }
        if moving {
            window.request_animation_frame();
        }
        if let Some(tween) = self.landing.as_ref() {
            {
                let [left, top, w, h] = tween.value(now);
                area = area.child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(28.))
                        .border_2()
                        .border_dashed()
                        .border_color(theme.primary.alpha(0.6))
                        .bg(theme.primary.alpha(0.1)),
                );
            }
        }
        let noticed = self.unsealed.is_some() || self.update_didnt_start.is_some() || self.nvidia;
        let notices = if noticed { self.notices.get() + 40. } else { 0. };
        let screen = Screen::of(window);
        let start = screen.top + crate::wm::TOP + 20.;
        let clear = screen.height - screen.bottom - crate::wm::DOCK - start - notices + scrolled(&self.scroll);
        for p in &placed {
            let [left, top, w, h] = shown[&p.id];
            let dragging = self.drag.as_ref().is_some_and(|d| d.moved && d.id == p.id);
            let visible = if dragging { 1. } else { above_dock(top + h, h, clear) };
            let lifted = dragging && self.drag.as_ref().is_some_and(|d| d.over_dock);
            if visible <= 0. || lifted {
                continue;
            }
            let id = p.id.clone();
            let mut piece = div()
                .id(SharedString::from(format!("piece-{id}")))
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(w))
                .h(px(h));
            if let Some(launcher) = by_key.get(&p.id) {
                let target = launcher.clone();
                let on_go = self.on_go.clone();
                piece = piece
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.launcher(launcher, self.icon_size(grid.band), self.short(grid), &theme, cx));
                if !editing {
                    let icons = self.icons.clone();
                    piece = piece.cursor_pointer().on_click(cx.listener(move |this, _, window, cx| {
                        if !this.take_click() {
                            return;
                        }
                        let go = launch::target(&target, cx);
                        launching(&go, &target.key, &icons, cx);
                        on_go(go, window, cx);
                    }));
                } else if matches!(launcher.kind, launch::Kind::File(_)) {
                    piece = piece.child(self.options(&id, &theme, cx));
                }
            } else if p.id == GREETING {
                piece = piece
                    .flex()
                    .items_center()
                    .child(self.greeting.clone())
                    .when(editing, |el| {
                        el.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(28.))
                                .border_1()
                                .border_dashed()
                                .border_color(theme.foreground.alpha(0.25)),
                        )
                        .child(self.options(&id, &theme, cx))
                    })
                    .when(self.tuning, |el| el.child(self.tuner(w, &theme, cx)));
            } else if let (Some(found), Some(size)) =
                (def(&p.id, cx), sizes.get(&p.id).copied())
            {
                let size = self.shown(size, &found.sizes, grid);
                let native = matches!(found.widget, Widget::Native { .. });
                let body = match &found.widget {
                    Widget::Storage => self.storage(size, w < NARROW, self.short(grid), &theme, cx),
                    Widget::System => self.system(size, w < NARROW, self.short(grid), &theme, cx),
                    Widget::Native { app, name } => self.native(&p.id, app, name, size, &theme, cx),
                    Widget::Greeting => div().into_any_element(),
                };
                let hover = theme.foreground.alpha(0.2);
                let on_go = self.on_go.clone();
                let admin = launch::admin(cx);
                let radius = if size == Size::Small { 24. } else { 28. };
                let group = SharedString::from(format!("widget-{id}"));
                piece = piece
                    .group(group.clone())
                    .child(crate::icon::tile_shadow(radius, &theme))
                    .child(
                        div()
                            .size_full()
                            .map(|el| if self.short(grid) { el.p_3() } else { el.p_4() })
                            .overflow_hidden()
                            .rounded(px(radius))
                            .bg(theme.card_surface)
                            .child(body),
                    )
                    .child(
                        crate::icon::tile_outline(radius, &theme)
                            .when(!editing, |el| el.group_hover(group, move |s| s.border_color(hover))),
                    );
                if !editing && admin && !native {
                    piece = piece.cursor_pointer().on_click(cx.listener(move |this, _, window, cx| {
                        if this.take_click() {
                            on_go(Go::Window("system".into()), window, cx)
                        }
                    }));
                }
                if editing {
                    piece = piece.child(self.options(&id, &theme, cx));
                }
            }
            {
                let (settled, id) = (settled.clone(), id.clone());
                piece = piece.when(editing, |el| el.cursor_grab()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.start_drag(id.clone(), event, settled.clone(), cx)
                    }),
                );
            }
            if !editing {
                let id = id.clone();
                piece = piece.context_menu(context_menu::items(cx, move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.menu_items(Some(id.clone()), window, cx)
                }));
            }
            if dragging {
                piece = piece.opacity(0.9).shadow_2xl();
            } else if visible < 1. {
                piece = piece.opacity(visible);
            }
            area = area.child(piece);
        }
        let buttons_below = editing && screen.compact();
        let covered = screen.bottom + crate::wm::DOCK + if buttons_below { 48. } else { 0. };
        let space = space_below(start + notices + height, screen.height, covered, pitch_y);
        let under = (scrolled(&self.scroll) / 24.).min(1.);
        let wall = palette::top_color(cx).unwrap_or(theme.wall);
        let behind_bar = (under > 0.).then(|| {
            let tall = screen.top + crate::wm::TOP + 12.;
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(tall))
                .child(backdrop_blur(16. * under, tall / 2., Default::default()))
                .child(div().absolute().inset_0().bg(linear_gradient(
                    180.,
                    linear_color_stop(wall.alpha(0.55 * under), 0.),
                    linear_color_stop(wall.alpha(0.), 1.),
                )))
        });
        let scroller = div()
            .id("home-screen")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.hold(event.position, cx)),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                this.moved_to(event.position, grid, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| this.drop(grid, window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| this.drop(grid, window, cx)),
            )
            .context_menu(context_menu::items(cx, |this, _, window, cx| this.menu_items(None, window, cx)))
            .on_drop(cx.listener(|this, dragged: &crate::apps::files::Dragged, window, cx| {
                this.keep(dragged.keep.clone(), Some(window.mouse_position()), cx)
            }))
            .child(
                div()
                    .w_full()
                    .pl(px(24. + screen.left))
                    .pr(px(24. + screen.right))
                    .pt(px(start))
                    .pb(px(space))
                    .flex()
                    .flex_col()
                    .gap_10()
                    .when(noticed, |el| {
                        el.child(
                            div()
                                .relative()
                                .child(measure_height(self.notices.clone(), cx.entity_id()))
                                .mx_auto()
                                .w_full()
                                .max_w(px(BAND))
                                .flex()
                                .flex_col()
                                .gap_10()
                                .children(self.unsealed.clone().map(|why| disk_not_sealed(why, &theme)))
                                .children(self.update_didnt_start.clone().map(|version| update_didnt_start(version, &theme)))
                                .when(self.nvidia, |el| el.child(nvidia_setup(&theme))),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .child(self.width.probe(cx.entity_id()))
                            .child(area),
                    ),
            );
        // The dock covers the home screen, so what's dragged over it is followed from the whole window.
        let follow = self.drag.is_some().then(|| {
            let this = cx.entity().downgrade();
            gpui::canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Capture {
                            let _ = this.update(cx, |this, cx| this.moved_to(event.position, grid, cx));
                        }
                    });
                },
            )
            .absolute()
            .size_0()
        });
        div().size_full().relative().child(scroller).children(behind_bar).children(follow)
    }
}

fn measure_height(cell: Rc<Cell<f32>>, owner: gpui::EntityId) -> impl IntoElement {
    gpui::canvas(
        move |bounds, _, cx| {
            let height = f32::from(bounds.size.height);
            if (height - cell.get()).abs() > 1. {
                cell.set(height);
                cx.defer(move |cx| cx.notify(owner));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

fn app_actions(app: &api::NativeApp) -> Vec<(String, String)> {
    app.actions
        .iter()
        .map(|a| (a.title.clone(), a.route.clone()))
        .collect()
}

/// The widgets that can be added, next to the button: above it when `above`.
fn widget_popover(home: &Entity<HomeScreen>, above: bool, theme: &Theme, window: &Window, cx: &mut App) -> AnyElement {
    let available = home.read(cx).available(cx);
    let mut list = div()
        .id("widget-list")
        .flex()
        .flex_col()
        .max_h(px((f32::from(window.viewport_size().height) - 240.).clamp(120., 420.)))
        .p_2()
        .overflow_y_scroll();
    if available.is_empty() {
        list = list.child(
            div()
                .flex_none()
                .px_3()
                .py_2()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child("Every widget is already on your home screen."),
        );
    }
    let raised = theme.raised;
    for found in available {
        let home = home.clone();
        let id = found.id.clone();
        let glyph = def_icon(&found, theme, cx);
        list = list.child(
            div()
                .id(SharedString::from(found.id.clone()))
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(px(14.))
                .hover(move |s| s.bg(raised))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    home.update(cx, |home, cx| {
                        home.set_adding(false, cx);
                        home.add(&id, window, cx);
                    });
                })
                .child(div().flex().flex_none().size(px(24.)).items_center().justify_center().child(glyph))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(div().truncate().text_size(px(15.)).font_weight(FontWeight::MEDIUM).child(found.title.clone()))
                        .child(div().truncate().text_size(px(13.)).text_color(theme.mist).child(found.from.clone())),
                ),
        );
    }
    let shadow = gpui::BoxShadow::new(px(0.), px(20.), Color::BLACK.alpha(0.35).into()).blur_radius(px(40.));
    let home = home.clone();
    div()
        .id("widget-popover")
        .occlude()
        .absolute()
        .left(gpui::relative(0.5))
        .ml(px(-WIDGETS / 2.))
        .w(px(WIDGETS))
        .overflow_hidden()
        .rounded(px(22.))
        .bg(theme.panel)
        .border_1()
        .border_color(theme.outline)
        .shadow(vec![shadow.spread_radius(px(-10.))])
        .on_mouse_down_out(move |_, _, cx| {
            home.update(cx, |home, cx| {
                home.dismissed = Some(Instant::now());
                home.set_adding(false, cx);
            })
        })
        .child(list)
        .with_animation("widget-popover-in", motion::spring_quick(), move |el, t| {
            let gap = px(40. - 4. * (1. - t));
            if above { el.bottom(gap) } else { el.top(gap) }.opacity(t)
        })
        .into_any_element()
}

pub fn editing_buttons(home: &Entity<HomeScreen>, below: bool, theme: &Theme, window: &Window, cx: &mut App) -> AnyElement {
    let (add, done) = (home.clone(), home.clone());
    let popover = home.read(cx).adding.then(|| widget_popover(home, below, theme, window, cx));
    div()
        .relative()
        .occlude()
        .flex()
        .items_center()
        .gap_2()
        .child(
            button(
                "add-widget",
                "Add widget",
                Variant::Outline,
                ButtonSize::Small,
                theme,
            )
            .bg(theme.panel)
            .on_click(move |_, _, cx| {
                add.update(cx, |home, cx| {
                    let closed = home.dismissed.take().is_some_and(|at| at.elapsed() < Duration::from_millis(400));
                    home.set_adding(!home.adding && !closed, cx);
                })
            }),
        )
        .child(
            button(
                "done-editing",
                "Done",
                Variant::Primary,
                ButtonSize::Small,
                theme,
            )
            .on_click(move |_, _, cx| done.update(cx, |home, cx| home.set_editing(false, cx))),
        )
        .children(popover)
        .into_any_element()
}

fn disk_not_sealed(why: SharedString, theme: &Theme) -> impl IntoElement {
    div().flex().justify_center().child(
        div()
            .w(px(640.))
            .max_w(gpui::relative(1.))
            .flex()
            .flex_col()
            .gap_2()
            .p_6()
            .rounded(px(28.))
            .bg(theme.surface)
            .text_size(px(14.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Your disk isn't sealed to this computer"))
            .child(div().text_color(theme.mist).child(
                "innaticalOS couldn't confirm this start was safe, so it didn't seal your disk to this computer's security chip. Until a start passes that check, the disk may ask for its recovery key when the computer starts. Your files stay encrypted either way.",
            ))
            .child(div().text_color(theme.mist).child(format!("Reason: {why}"))),
    )
}

fn update_didnt_start(version: SharedString, theme: &Theme) -> impl IntoElement {
    div().flex().justify_center().child(
        div()
            .w(px(640.))
            .max_w(gpui::relative(1.))
            .flex()
            .flex_col()
            .gap_2()
            .p_6()
            .rounded(px(28.))
            .bg(theme.surface)
            .text_size(px(14.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("The last update didn't start"))
            .child(div().text_color(theme.mist).child(format!(
                "innaticalOS tried to start version {version} three times and couldn't, so it went back to the version that was working. Your files, apps and settings are as you left them. The next update will replace it.",
            ))),
    )
}

fn nvidia_setup(theme: &Theme) -> impl IntoElement {
    let step = |n: usize, text: &'static str| {
        div().flex().gap_2().child(div().flex_none().child(format!("{n}."))).child(div().flex_1().min_w_0().child(text))
    };
    div().flex().justify_center().child(
        div()
            .w(px(640.))
            .max_w(gpui::relative(1.))
            .flex()
            .flex_col()
            .gap_2()
            .p_6()
            .rounded(px(28.))
            .bg(theme.surface)
            .text_size(px(14.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Finish setting up NVIDIA graphics"))
            .child(div().text_color(theme.mist).child(
                "Secure Boot is on, so your PC has to trust innatical's NVIDIA driver once. Until then you're on the open driver.",
            ))
            .child(step(1, "Restart your PC."))
            .child(step(2, "On the blue \"Perform MOK management\" screen, choose Enroll MOK, then Continue, then Yes."))
            .child(step(3, "Type the password inn in lowercase, then choose Reboot. Nothing shows while you type.")),
    )
}
