use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    AnyElement, Bounds, Context, CursorStyle, DispatchPhase, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, img, prelude::FluentBuilder, px,
};
use innos_desktop_protocol::layout::{Rect, settle, snap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::kit::{ask, setting, slider};
use crate::{
    parts::{pending, pills, problem},
    select::Select,
    theme::Theme,
    widgets::{Size, Variant, button, icon, switch},
};

const SCALES: [(u32, &str); 6] = [
    (100, "100%"),
    (125, "125%"),
    (150, "150%"),
    (175, "175%"),
    (200, "200%"),
    (250, "250%"),
];
const REVERT_AFTER: u32 = 15;
const SDR_WHITES: (u32, u32) = (80, 480);
const WHITE_SLIDERS: [&str; 4] = ["sdr-white-0", "sdr-white-1", "sdr-white-2", "sdr-white-3"];
const CANVAS_HEIGHT: f32 = 300.;
const CANVAS_PAD: f32 = 40.;
const SNAP_REACH: f32 = 10.;
const CLICK_SLOP: f32 = 4.;
const HIGHLIGHT_AGAIN: Duration = Duration::from_secs(1);
const RECHECK_EVERY: u64 = 3;

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
struct Mode {
    width: u32,
    height: u32,
    refresh: u32,
}

impl Mode {
    fn key(self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.refresh)
    }

    fn label(self) -> String {
        let hz = (self.refresh as f64 / 1000.0).round();
        if hz > 0.0 {
            format!("{} × {}, {hz} Hz", self.width, self.height)
        } else {
            format!("{} × {}", self.width, self.height)
        }
    }
}

#[derive(Deserialize, Clone)]
struct Display {
    name: String,
    make: Option<String>,
    model: Option<String>,
    width: u32,
    height: u32,
    refresh: u32,
    scale: f64,
    #[serde(default)]
    modes: Vec<Mode>,
    #[serde(default)]
    builtin: bool,
    #[serde(default)]
    hdr: Option<bool>,
    #[serde(default)]
    sdr_white: u32,
    #[serde(default)]
    x: i32,
    #[serde(default)]
    y: i32,
    #[serde(default)]
    primary: bool,
}

impl Display {
    fn mode(&self) -> Mode {
        Mode {
            width: self.width,
            height: self.height,
            refresh: self.refresh,
        }
    }

    fn size(&self) -> (i32, i32) {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        ((self.width as f64 / scale).round() as i32, (self.height as f64 / scale).round() as i32)
    }

    fn rect(&self) -> Rect {
        Rect::new((self.x, self.y), self.size())
    }

    fn title(&self) -> String {
        if self.builtin {
            return "Built-in display".into();
        }
        let named = [self.make.as_deref(), self.model.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if named.is_empty() {
            self.name.clone()
        } else {
            named
        }
    }
}

#[derive(Clone, Copy)]
struct Fit {
    scale: f32,
    x: f32,
    y: f32,
}

impl Fit {
    fn new(rects: &[Rect], width: f32) -> Self {
        let left = rects.iter().map(|r| r.x).min().unwrap_or(0);
        let top = rects.iter().map(|r| r.y).min().unwrap_or(0);
        let right = rects.iter().map(|r| r.x + r.w).max().unwrap_or(1);
        let bottom = rects.iter().map(|r| r.y + r.h).max().unwrap_or(1);
        let (w, h) = ((right - left).max(1) as f32, (bottom - top).max(1) as f32);
        let scale = ((width - CANVAS_PAD * 2.0) / w).min((CANVAS_HEIGHT - CANVAS_PAD * 2.0) / h).max(0.0);
        Self {
            scale,
            x: (width - w * scale) / 2.0 - left as f32 * scale,
            y: (CANVAS_HEIGHT - h * scale) / 2.0 - top as f32 * scale,
        }
    }
}

struct Drag {
    name: String,
    from: Point<Pixels>,
    start: (i32, i32),
    at: (i32, i32),
    moved: bool,
    fit: Fit,
}

struct Trial {
    name: String,
    back: Mode,
    left: u32,
}

pub struct Displays {
    state: Option<Result<Vec<Display>, String>>,
    open: Option<String>,
    trial: Option<Trial>,
    problem: Option<SharedString>,
    selected: Option<String>,
    drag: Option<Drag>,
    canvas: Rc<Cell<Bounds<Pixels>>>,
    highlighted: Option<(String, web_time::Instant)>,
}

impl Displays {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            for tick in 1u64.. {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if tick % RECHECK_EVERY == 0 && this.drag.is_none() && this.open.is_none() {
                        this.refresh(cx);
                    }
                    let Some(trial) = &mut this.trial else { return };
                    trial.left = trial.left.saturating_sub(1);
                    if trial.left == 0 {
                        this.revert(cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            state: None,
            open: None,
            trial: None,
            problem: None,
            selected: None,
            drag: None,
            canvas: Rc::default(),
            highlighted: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(
            json!({ "type": "displays" }),
            cx,
            |this: &mut Self, state, _| this.state = Some(state),
        );
    }

    fn set(&mut self, name: String, change: Value, cx: &mut Context<Self>) {
        let mut body = change;
        body["type"] = "set_display".into();
        body["name"] = name.into();
        self.problem = None;
        ask(
            body,
            cx,
            |this: &mut Self, result: Result<Value, String>, cx| {
                if let Err(error) = result {
                    this.problem = Some(error.into());
                    this.trial = None;
                }
                this.refresh(cx);
            },
        );
    }

    fn pick_mode(&mut self, name: String, mode: Mode, cx: &mut Context<Self>) {
        self.open = None;
        let Some(Ok(displays)) = &self.state else {
            return;
        };
        let Some(display) = displays.iter().find(|d| d.name == name) else {
            return;
        };
        if display.mode() == mode {
            return;
        }
        let back = self
            .trial
            .take()
            .filter(|t| t.name == name)
            .map(|t| t.back)
            .unwrap_or(display.mode());
        self.trial = Some(Trial {
            name: name.clone(),
            back,
            left: REVERT_AFTER,
        });
        self.set(name, json!({ "mode": mode }), cx);
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        if let Some(trial) = self.trial.take() {
            self.set(trial.name, json!({ "mode": trial.back }), cx);
        }
    }

    fn displays(&self) -> &[Display] {
        match &self.state {
            Some(Ok(displays)) => displays,
            _ => &[],
        }
    }

    fn highlight(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.highlighted.as_ref().is_some_and(|(n, at)| n == name && at.elapsed() < HIGHLIGHT_AGAIN) {
            return;
        }
        self.highlighted = Some((name.to_owned(), web_time::Instant::now()));
        let primary = cx.global::<Theme>().primary;
        crate::compositor::send(
            json!({ "type": "highlight_display", "name": name, "color": [primary.r, primary.g, primary.b, 1.0] }),
            cx,
        );
    }

    fn start_drag(&mut self, name: String, from: Point<Pixels>, fit: Fit, cx: &mut Context<Self>) {
        let Some(display) = self.displays().iter().find(|d| d.name == name) else { return };
        let start = (display.x, display.y);
        self.highlight(&name, cx);
        self.drag = Some(Drag { name, from, start, at: start, moved: false, fit });
        cx.notify();
    }

    fn drag_to(&mut self, to: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        let (dx, dy) = (f32::from(to.x - drag.from.x), f32::from(to.y - drag.from.y));
        let moved = drag.moved || dx.hypot(dy) > CLICK_SLOP;
        let scale = drag.fit.scale.max(f32::EPSILON);
        let wanted = (drag.start.0 + (dx / scale).round() as i32, drag.start.1 + (dy / scale).round() as i32);
        let others: Vec<Rect> = self.displays().iter().filter(|d| d.name != drag.name).map(Display::rect).collect();
        let Some(size) = self.displays().iter().find(|d| d.name == drag.name).map(Display::size) else { return };
        let at = snap(&others, size, wanted, (SNAP_REACH / scale).round() as i32);
        let name = drag.name.clone();
        if let Some(drag) = &mut self.drag {
            drag.moved = moved;
            drag.at = at;
        }
        self.highlight(&name, cx);
        cx.notify();
    }

    fn drop_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        self.selected = Some(drag.name.clone());
        if drag.moved {
            let primary = self.displays().iter().find(|d| d.primary).map(|d| d.name.clone());
            let placed: Vec<(String, (i32, i32), (i32, i32))> = self
                .displays()
                .iter()
                .map(|d| (d.name.clone(), if d.name == drag.name { drag.at } else { (d.x, d.y) }, d.size()))
                .collect();
            if let Some(primary) = primary {
                self.arrange(primary, placed, cx);
            }
        }
        cx.notify();
    }

    fn make_primary(&mut self, name: String, cx: &mut Context<Self>) {
        let placed = self.displays().iter().map(|d| (d.name.clone(), (d.x, d.y), d.size())).collect();
        self.arrange(name, placed, cx);
    }

    fn arrange(&mut self, primary: String, mut placed: Vec<(String, (i32, i32), (i32, i32))>, cx: &mut Context<Self>) {
        placed.sort_by_key(|(name, ..)| *name != primary);
        let sizes: Vec<(i32, i32)> = placed.iter().map(|p| p.2).collect();
        let wanted: Vec<(i32, i32)> = placed.iter().map(|p| p.1).collect();
        let settled = settle(&sizes, &wanted);
        if let Some(Ok(displays)) = &mut self.state {
            for ((name, ..), at) in placed.iter().zip(&settled) {
                if let Some(display) = displays.iter_mut().find(|d| d.name == *name) {
                    (display.x, display.y) = *at;
                    display.primary = *name == primary;
                }
            }
            displays.sort_by_key(|d| !d.primary);
        }
        let screens: Vec<Value> =
            placed.iter().zip(&settled).map(|((name, ..), (x, y))| json!({ "name": name, "x": x, "y": y })).collect();
        self.problem = None;
        ask(
            json!({ "type": "set_layout", "primary": primary, "screens": screens }),
            cx,
            |this: &mut Self, result: Result<Value, String>, cx| {
                if let Err(error) = result {
                    this.problem = Some(error.into());
                }
                this.refresh(cx);
            },
        );
    }

    fn arrangement(&self, displays: &[Display], selected: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let width = f32::from(self.canvas.get().size.width);
        let dragged = self.drag.as_ref().map(|d| d.name.as_str());
        let fit = self.drag.as_ref().map_or_else(|| Fit::new(&displays.iter().map(Display::rect).collect::<Vec<_>>(), width), |d| d.fit);
        let wallpaper = crate::wallpaper::thumbnail(cx);
        let tiles = displays.iter().enumerate().filter(|_| width > 0.0).map(|(index, display)| {
            let held = dragged == Some(display.name.as_str());
            let rect = match &self.drag {
                Some(drag) if held => Rect::new(drag.at, display.size()),
                _ => display.rect(),
            };
            let chosen = selected == display.name;
            let name = display.name.clone();
            let hovered_name = name.clone();
            let short = if display.builtin { "Built-in".to_owned() } else { display.model.clone().unwrap_or_else(|| display.title()) };
            let chip = div()
                .px_2()
                .py(px(2.))
                .max_w_full()
                .rounded_full()
                .bg(gpui::black().opacity(0.45))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(gpui::white())
                .truncate()
                .child(short);
            div()
                .id(("display-tile", index))
                .absolute()
                .left(px(fit.x + rect.x as f32 * fit.scale))
                .top(px(fit.y + rect.y as f32 * fit.scale))
                .w(px(rect.w as f32 * fit.scale))
                .h(px(rect.h as f32 * fit.scale))
                .rounded(px(8.))
                .overflow_hidden()
                .bg(theme.foreground.alpha(0.1))
                .border_2()
                .border_color(if chosen { theme.primary } else { theme.foreground.alpha(0.0) })
                .cursor(if held { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
                .when(held, |el| el.shadow_lg())
                .child(img(wallpaper.clone()).absolute().inset_0().size_full().object_fit(ObjectFit::Cover))
                .when(display.primary, |el| {
                    el.child(div().absolute().top_0().left_0().right_0().h(px(5.)).bg(gpui::black().opacity(0.3))).child(
                        div().absolute().bottom(px(5.)).left_0().right_0().flex().justify_center().child(
                            div().w(gpui::relative(0.3)).h(px(5.)).rounded_full().bg(gpui::white().opacity(0.55)),
                        ),
                    )
                })
                .child(div().absolute().inset_0().p_2().flex().items_center().justify_center().child(chip))
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered && this.drag.is_none() {
                        this.highlight(&hovered_name, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| this.start_drag(name.clone(), event.position, fit, cx)),
                )
        });
        let store = self.canvas.clone();
        let this = cx.entity().downgrade();
        let dragging = self.drag.is_some();
        let probe = canvas(
            move |bounds, window, _| {
                if store.get() != bounds {
                    store.set(bounds);
                    window.refresh();
                }
            },
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let (moved, released) = (this.clone(), this);
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = moved.update(cx, |this, cx| this.drag_to(event.position, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = released.update(cx, |this, cx| this.drop_drag(cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        div()
            .relative()
            .w_full()
            .h(px(CANVAS_HEIGHT))
            .overflow_hidden()
            .child(probe)
            .children(tiles)
            .into_any_element()
    }

    fn hdr(&self, index: usize, display: &Display, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let on = display.hdr?;
        let name = display.name.clone();
        let toggle_name = name.clone();
        let toggle = switch(gpui::ElementId::Name(format!("hdr-{name}").into()), on, false, theme).on_click(cx.listener(
            move |this, _, _, cx| this.set(toggle_name.clone(), json!({ "hdr": !on }), cx),
        ));
        let row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(15.)).child("HDR"))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme.mist)
                            .child("Games and videos made for HDR show brighter highlights and richer colour."),
                    ),
            )
            .child(toggle);
        let white = (on && index < WHITE_SLIDERS.len()).then(|| {
            let (low, high) = SDR_WHITES;
            let value = (display.sdr_white.clamp(low, high) - low) as f32 / (high - low) as f32;
            let this = cx.entity().downgrade();
            let track = slider(WHITE_SLIDERS[index], value, false, theme, window, cx, move |value, done, _, cx| {
                let white = low + ((high - low) as f32 * value).round() as u32;
                let name = name.clone();
                let _ = this.update(cx, |this, cx| {
                    if let Some(Ok(displays)) = &mut this.state
                        && let Some(display) = displays.iter_mut().find(|d| d.name == name)
                    {
                        display.sdr_white = white;
                        cx.notify();
                    }
                    if done {
                        this.set(name, json!({ "sdr_white": white }), cx);
                    }
                });
            });
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_size(px(14.)).text_color(theme.mist).child("Brightness of everything else"))
                .child(track)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .text_size(px(13.))
                        .text_color(theme.mist)
                        .child("Dimmer")
                        .child("Brighter"),
                )
        });
        Some(div().flex().flex_col().gap_4().child(row).children(white).into_any_element())
    }

    fn card(&self, index: usize, display: &Display, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let name = display.name.clone();
        let mut modes = display.modes.clone();
        if !modes.contains(&display.mode()) {
            modes.insert(0, display.mode());
        }
        let mut select = Select::new(
            SharedString::from(format!("mode-{name}")),
            modes
                .iter()
                .map(|m| (SharedString::from(m.key()), SharedString::from(m.label())))
                .collect(),
            display.mode().key(),
        );
        select.open = self.open.as_deref() == Some(name.as_str());
        select.width = 280.;
        let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
        let (toggle_name, pick_name) = (name.clone(), name.clone());
        let select = select.render(
            theme,
            move |open, _, cx| {
                let name = toggle_name.clone();
                let _ = toggle.update(cx, |this, cx| {
                    this.open = open.then_some(name);
                    cx.notify();
                });
            },
            move |key, _, cx| {
                let Some(mode) = modes.iter().copied().find(|m| m.key() == key.as_ref()) else {
                    return;
                };
                let name = pick_name.clone();
                let _ = pick.update(cx, |this, cx| this.pick_mode(name, mode, cx));
            },
        );
        let scale = (display.scale * 100.0).round() as u32;
        let this = cx.entity().downgrade();
        let scale_name = name.clone();
        let scales = pills(
            "scale",
            SCALES
                .iter()
                .map(|(s, _)| *s)
                .min_by_key(|s| s.abs_diff(scale))
                .unwrap_or(100),
            &SCALES,
            theme,
            move |pick, _, cx| {
                let name = scale_name.clone();
                let _ = this.update(cx, |this, cx| {
                    this.set(name, json!({ "scale": pick as f64 / 100.0 }), cx)
                });
            },
        );
        let trial = self.trial.as_ref().filter(|t| t.name == name).map(|t| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_2xl()
                .bg(theme.primary.alpha(0.12))
                .child(format!(
                    "Keep this resolution? Going back in {} seconds.",
                    t.left
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("revert", "Go back", Variant::Ghost, Size::Small, theme)
                                .on_click(cx.listener(|this, _, _, cx| this.revert(cx))),
                        )
                        .child(
                            button("keep", "Keep", Variant::Primary, Size::Small, theme).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.trial = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
        });
        let label =
            |text: &'static str| div().text_size(px(14.)).text_color(theme.mist).child(text);
        let several = self.displays().len() > 1;
        let primary = display.primary;
        let main_name = name.clone();
        let main = several.then(|| {
            setting(
                "Main display",
                Some("The top bar and dock show here, and new windows open here."),
                switch(gpui::ElementId::Name(format!("main-{name}").into()), primary, primary, theme).when(!primary, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.make_primary(main_name.clone(), cx)))
                }),
                theme,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_5()
            .p_5()
            .rounded_2xl()
            .bg(theme.foreground.alpha(0.035))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        icon(if display.builtin { "laptop" } else { "display" })
                            .size_5()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(display.title()),
                    )
                    .when(!display.builtin, |el| {
                        el.child(div().text_color(theme.mist).child(display.name.clone()))
                    }),
            )
            .children(trial)
            .children(main)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Resolution"))
                    .child(select),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(label("Size of text and apps"))
                    .child(scales),
            )
            .children(self.hdr(index, display, theme, window, cx))
            .into_any_element()
    }
}

impl Render for Displays {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let displays = match &self.state {
            None => return pending("displays-loading", "Looking for displays…", &theme),
            Some(Err(error)) => return problem(error.clone(), &theme).into_any_element(),
            Some(Ok(displays)) => displays.clone(),
        };
        let chosen = self
            .selected
            .as_ref()
            .and_then(|name| displays.iter().position(|d| d.name == *name))
            .or_else(|| displays.iter().position(|d| d.primary))
            .unwrap_or(0);
        let arrangement = (displays.len() > 1).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .rounded_2xl()
                .bg(theme.foreground.alpha(0.035))
                .child(self.arrangement(&displays, &displays[chosen].name, &theme, cx))
                .child(
                    div()
                        .px_1()
                        .text_size(px(13.))
                        .text_color(theme.mist)
                        .child("Drag displays to match how they sit on your desk. Point at one to light up its edges."),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap_5()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .children(arrangement)
            .children(displays.get(chosen).map(|d| self.card(chosen, d, &theme, window, cx)))
            .into_any_element()
    }
}
