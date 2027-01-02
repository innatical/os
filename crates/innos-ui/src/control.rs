use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    AnimationExt, App, AppContext, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder, px,
};
use innos_desktop_protocol::Backdrop;

use crate::{
    apps::settings::kit::{action, pill_slider},
    color::Color,
    dialog::{self, Dialogs},
    glass::{Glass, Pane},
    menu::{self, Item},
    motion::{self, Change},
    parts::{display, tabular},
    screen::{self, Screen},
    session::Session,
    theme::Theme,
    widgets::{icon, icon_button},
};

pub const WIDTH: f32 = 380.;
pub const LEFT: f32 = 28.;
/// Where a notice shows while the control center is closed, and the room it takes at most.
pub const ARRIVED_LEFT: f32 = 12.;
pub const ARRIVED_TOP: f32 = 44.;
pub const ARRIVED_HEIGHT: f32 = 170.;
/// How far from the left edge the blur behind is at full strength, and where it has faded out.
const BLUR_SOLID: f32 = 412.;
const BLUR_GONE: f32 = 520.;
const BLUR: f32 = 18.;
const SATURATE: f32 = 1.2;
const TINT_SOLID: f32 = 400.;
const TINT_GONE: f32 = 540.;
const TOP: f32 = 52.;
const BOTTOM: f32 = 24.;
/// Room beside the cards for their shadows.
const SIDE: f32 = 16.;
const GAP: f32 = 12.;
const TILE: f32 = 70.;
const SMALL_TILE: f32 = 36.;
const SMALL_GAP: f32 = 8.;
const SLIDER: f32 = 32.;
/// How far below the controls the blur on passing notifications clears up.
const UNDER_FADE: f32 = 32.;
/// How far above the end of the controls notifications are cut off, which the blur softens to a fade.
const UNDER_CUT: f32 = 20.;

fn mix(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// The space under notifications that end at `end`. There's none when they fit, so nothing scrolls,
/// and otherwise at least enough to scroll the controls all the way closed.
fn space_below(end: f32, height: f32, bottom: f32, travel: f32) -> f32 {
    if end <= height - 1. { 0. } else { bottom.max(height + travel - end) }
}

/// How the controls fold up as the notifications scroll: first the sliders go, then the rest shrinks.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Fold {
    rows: f32,
    sliders: f32,
    /// How much of the sliders is gone, and how far the rest has shrunk, from 0 to 1.
    hidden: f32,
    small: f32,
}

impl Fold {
    fn new(tiles: usize, sliders: usize, scrolled: f32) -> Self {
        let rows = tiles.div_ceil(2) as f32;
        let sliders = match sliders as f32 {
            0. => 0.,
            n => GAP + 4. + n * SLIDER + (n - 1.) * GAP + 34.,
        };
        let open = Self { rows, sliders, hidden: 0., small: 0. };
        let shrink = open.height() - Self { hidden: 1., small: 1., ..open }.height() - sliders;
        Self {
            hidden: if sliders > 0. { (scrolled / sliders).clamp(0., 1.) } else { 1. },
            small: ((scrolled - sliders) / shrink).clamp(0., 1.),
            ..open
        }
    }

    fn header(&self) -> f32 {
        mix(70., 44., self.small)
    }

    fn tiles_top(&self) -> f32 {
        self.header() + mix(24., 14., self.small)
    }

    fn tiles(&self) -> f32 {
        mix(self.rows * (TILE + GAP) - GAP, SMALL_TILE, self.small)
    }

    fn sliders(&self) -> f32 {
        self.sliders * (1. - self.hidden)
    }

    fn heading_top(&self) -> f32 {
        self.tiles_top() + self.tiles() + self.sliders() + mix(24., 14., self.small)
    }

    fn height(&self) -> f32 {
        self.heading_top() + 28. + mix(12., 8., self.small)
    }

    /// Where a tile goes: two columns when open, one row of circles when small. The row takes the
    /// left column first, so no tiles cross on the way.
    fn tile(&self, index: usize, count: usize, wide: f32) -> Spot {
        let (column, row) = (index % 2, index / 2);
        let place = if column == 0 { row } else { count.div_ceil(2) + row };
        let full = (wide - GAP) / 2.;
        let shrink = (self.small * 2.).min(1.);
        Spot {
            x: mix(column as f32 * (full + GAP), place as f32 * (SMALL_TILE + SMALL_GAP), self.small),
            y: mix(row as f32 * (TILE + GAP), 0., self.small),
            w: mix(full, SMALL_TILE, shrink),
            h: mix(TILE, SMALL_TILE, shrink),
            full,
            shrink,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Spot {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    full: f32,
    shrink: f32,
}

struct Toggle {
    id: &'static str,
    glyph: &'static str,
    title: &'static str,
    detail: SharedString,
    on: bool,
    event: ControlEvent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub id: SharedString,
    /// The server it came from, for dismissing it there.
    pub source: SharedString,
    pub title: SharedString,
    pub text: SharedString,
    /// Shown as a problem rather than a heads-up.
    pub urgent: bool,
    /// Still happening, rather than over or a one-off.
    pub active: bool,
    /// When it happened, in seconds.
    pub at: i64,
    /// Where it happened, when that's worth saying.
    pub place: Option<SharedString>,
    /// What a phone did, when it's about one.
    pub phone: Option<PhoneNews>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PhoneNews {
    /// The phone with this ID was added.
    Added(SharedString),
    /// The phone with this ID wants to read what's copied.
    Asks(SharedString),
    /// A phone read what was copied.
    Read,
    /// The phone with this key was removed, and is still signed in to the person's innaticalID.
    Removed { key: SharedString, name: SharedString },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlState {
    pub open: bool,
    /// Whether Wi-Fi is on, and the network it's on.
    pub wifi: Option<(bool, Option<SharedString>)>,
    /// Whether Bluetooth is on, and the device it's connected to.
    pub bluetooth: Option<(bool, Option<SharedString>)>,
    /// Whether Tailscale is connected, and this computer's name on it.
    pub tailscale: Option<(bool, Option<SharedString>)>,
    pub dark: bool,
    /// The volume from 0 to 1, and whether it's muted.
    pub sound: Option<(f32, bool)>,
    /// The screen's brightness from 0 to 1, when it can be changed.
    pub brightness: Option<f32>,
    /// Whether the microphone is on, when there is one.
    pub microphone: Option<bool>,
    /// The battery's charge, and whether it's charging.
    pub battery: Option<(u8, bool)>,
    pub can_lock: bool,
    /// Whether this session can sleep, restart, shut down and sign out.
    pub power: bool,
    pub notices: Vec<Notice>,
    /// The notice that just came in, which shows for a moment while the control center is closed.
    pub arrived: Option<Notice>,
}

#[derive(Clone, Debug)]
pub enum ControlEvent {
    Close,
    Wifi(bool),
    Bluetooth(bool),
    Tailscale(bool),
    Dark(bool),
    Volume(f32),
    Mute(bool),
    Brightness(f32),
    Microphone(bool),
    Settings,
    Lock,
    Dismiss { source: SharedString, id: SharedString },
    ClearAll,
    /// Removes the phone with this ID.
    RemovePhone(SharedString),
    /// Decides whether the phone with this ID can read what's copied.
    AllowPhone { id: SharedString, reads: bool },
    /// Ends the sign-in of the phone with this key.
    SignOutPhone { key: SharedString, name: SharedString },
}

type On = Rc<dyn Fn(ControlEvent, &mut Window, &mut App)>;

pub struct ControlCenter {
    state: ControlState,
    on: On,
    opened: Change<bool>,
    focus: Option<FocusHandle>,
    sent: f32,
    sent_brightness: f32,
    ticking: Option<gpui::Task<()>>,
    glass: Glass,
    menu: bool,
    windows: Option<bool>,
    dialogs: Option<Entity<Dialogs>>,
    scroll: ScrollHandle,
    /// The space under the last notification.
    below: Rc<Cell<f32>>,
}

impl ControlCenter {
    pub fn new(state: ControlState, on: impl Fn(ControlEvent, &mut Window, &mut App) + 'static) -> Self {
        Self {
            state,
            on: Rc::new(on),
            opened: Change::default(),
            focus: None,
            sent: -1.,
            sent_brightness: -1.,
            ticking: None,
            glass: Glass::default(),
            menu: false,
            windows: None,
            dialogs: None,
            scroll: ScrollHandle::new(),
            below: Rc::default(),
        }
    }

    /// Leaves blurring what's behind to whoever puts this window on screen.
    pub fn on_blur(&mut self, report: impl Fn(Vec<Backdrop>, &mut App) + 'static) {
        self.glass.report(report);
    }

    pub fn set_state(&mut self, state: ControlState, cx: &mut Context<Self>) {
        if state != self.state {
            if state.open && !self.state.open {
                self.scroll.set_offset(point(px(0.), px(0.)));
            }
            if !state.open {
                self.menu = false;
                if self.dialog_open(cx) {
                    dialog::close(cx);
                }
            }
            self.state = state;
            cx.notify();
        }
    }

    pub fn state(&self) -> &ControlState {
        &self.state
    }

    fn emit(&self, event: ControlEvent, window: &mut Window, cx: &mut App) {
        (self.on.clone())(event, window, cx);
    }

    fn dialog_open(&self, cx: &App) -> bool {
        self.dialogs.as_ref().is_some_and(|d| d.read(cx).is_open())
    }

    fn dialogs(&mut self, cx: &mut Context<Self>) -> Entity<Dialogs> {
        self.dialogs
            .get_or_insert_with(|| {
                let dialogs = cx.new(|_| Dialogs::default());
                dialog::register(&dialogs, cx);
                cx.observe(&dialogs, |_, _, cx| cx.notify()).detach();
                dialogs
            })
            .clone()
    }

    fn set_volume(&mut self, volume: f32, done: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sound) = self.state.sound.as_mut() {
            *sound = (volume, false);
        }
        if done || (volume - self.sent).abs() >= 0.02 {
            self.sent = volume;
            self.emit(ControlEvent::Volume(volume), window, cx);
        }
        cx.notify();
    }

    fn set_brightness(&mut self, level: f32, done: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.state.brightness = self.state.brightness.map(|_| level);
        if done || (level - self.sent_brightness).abs() >= 0.02 {
            self.sent_brightness = level;
            self.emit(ControlEvent::Brightness(level), window, cx);
        }
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" {
            return;
        }
        if self.menu {
            self.menu = false;
            cx.notify();
        } else if self.dialog_open(cx) {
            dialog::close(cx);
        } else {
            self.emit(ControlEvent::Close, window, cx);
        }
    }

    fn find_windows(&mut self, cx: &mut Context<Self>) {
        let Some(api) = cx.try_global::<Session>().map(|s| s.api.clone()).filter(|_| self.windows.is_none()) else {
            return;
        };
        self.windows = Some(false);
        cx.spawn(async move |this, cx| {
            let found = api.has_windows().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.windows = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    fn power_items(&self, cx: &mut Context<Self>) -> Vec<Item> {
        let confirmed = |title: &'static str, action: &'static str, act: fn(&api::Api) -> PowerCall| {
            move |_: &mut Window, cx: &mut App| {
                dialog::confirm(title, "Open apps will close.", action, move |_, cx| run(act, cx), cx)
            }
        };
        let this = cx.entity().downgrade();
        let can_lock = self.state.can_lock;
        let mut items = vec![
            menu::item("Sleep", move |window, cx| {
                if can_lock {
                    let _ = this.update(cx, |c, cx| c.emit(ControlEvent::Lock, window, cx));
                }
                run(|api| power(api, "sleep"), cx)
            }),
            menu::item("Restart…", confirmed("Restart this computer?", "Restart", |api| power(api, "restart"))),
        ];
        if self.windows == Some(true) {
            items.push(menu::item("Restart into Windows…", confirmed("Restart into Windows?", "Restart", |api| power(api, "windows"))));
        }
        items.extend([
            menu::item("Shut down…", confirmed("Shut down this computer?", "Shut down", |api| power(api, "shut_down"))),
            Item::Separator,
            menu::item("Sign out…", confirmed("Sign out?", "Sign out", sign_out)),
        ]);
        items
    }
}

type PowerCall = futures::future::LocalBoxFuture<'static, ()>;

fn power(api: &api::Api, action: &'static str) -> PowerCall {
    let api = api.clone();
    Box::pin(async move {
        let _ = api.power_action(action).await;
    })
}

fn sign_out(api: &api::Api) -> PowerCall {
    let api = api.clone();
    Box::pin(async move {
        let _ = api.end_desktop().await;
    })
}

fn run(act: fn(&api::Api) -> PowerCall, cx: &mut App) {
    let Some(api) = cx.try_global::<Session>().map(|s| s.api.clone()) else {
        return;
    };
    cx.foreground_executor().spawn(act(&api)).detach();
}

fn dismisses(cx: &App) -> bool {
    !crate::launch::limited(cx) || crate::launch::may("operate", cx)
}

fn card(theme: &Theme) -> gpui::Div {
    let fill = if theme.dark { theme.panel.alpha(0.94) } else { Color::WHITE.alpha(0.92) };
    div()
        .rounded(px(24.))
        .p_4()
        .bg(fill)
        .border_1()
        .border_color(theme.outline)
        .shadow_md()
}

/// The same circle a toggle folds into.
fn round_button(id: &'static str, glyph: &str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let raised = theme.raised;
    card(theme)
        .id(id)
        .size(px(SMALL_TILE))
        .flex_none()
        .p_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |el| el.bg(raised))
        .child(icon(glyph).size(px(14.)).text_color(theme.foreground))
}

fn badge(glyph: &str, on: bool, theme: &Theme) -> gpui::Div {
    let (fill, ink) = if on {
        (theme.primary, Color::WHITE)
    } else {
        (theme.foreground.alpha(if theme.dark { 0.1 } else { 0.07 }), theme.mist)
    };
    div()
        .size(px(32.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(fill)
        .child(icon(glyph).size(px(14.)).text_color(ink))
}

impl ControlCenter {
    fn tile(&self, toggle: Toggle, spot: Spot, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Toggle { id, glyph, title, detail, on, event } = toggle;
        let (glyph_fill, glyph_ink, detail_ink) = if on {
            (Color::WHITE.alpha(0.22 * (1. - spot.shrink)), Color::WHITE, Color::WHITE.alpha(0.8))
        } else {
            let fill = if theme.dark { 0.1 } else { 0.07 };
            (theme.foreground.alpha(fill * (1. - spot.shrink)), theme.mist, theme.mist)
        };
        let tile = card(theme)
            .id(id)
            .absolute()
            .left(px(spot.x))
            .top(px(spot.y))
            .w(px(spot.w))
            .h(px(spot.h))
            .p_0()
            .pl(px(mix(12., 1., spot.shrink)))
            .rounded(px(mix(20., SMALL_TILE / 2., spot.shrink)))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.emit(event.clone(), window, cx)))
            .child(
                div()
                    .size(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(glyph_fill)
                    .child(icon(glyph).size(px(14.)).text_color(glyph_ink)),
            )
            .when(spot.shrink < 1., |el| {
                el.child(
                    div()
                        .flex_none()
                        .w(px(spot.full - 70.))
                        .opacity((1. - spot.shrink * 2.).max(0.))
                        .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title))
                        .child(div().text_size(px(13.)).text_color(detail_ink).truncate().child(detail)),
                )
            });
        if on {
            tile.bg(theme.primary).border_color(theme.primary).text_color(Color::WHITE).into_any_element()
        } else {
            tile.hover(|el| el.bg(theme.raised)).into_any_element()
        }
    }

    fn toggles(&self) -> Vec<Toggle> {
        let on_off = |on: bool| -> SharedString { if on { "On".into() } else { "Off".into() } };
        let mut tiles = Vec::new();
        if let Some((on, name)) = self.state.wifi.clone() {
            let detail = match (on, name) {
                (true, Some(name)) => name,
                (true, None) => "Not connected".into(),
                (false, _) => "Off".into(),
            };
            let glyph = if on { "wifi" } else { "wifi-slash" };
            tiles.push(Toggle { id: "cc-wifi", glyph, title: "Wi-Fi", detail, on, event: ControlEvent::Wifi(!on) });
        }
        if let Some((on, device)) = self.state.bluetooth.clone() {
            let detail = match (on, device) {
                (true, Some(device)) => device,
                (true, None) => "On".into(),
                (false, _) => "Off".into(),
            };
            tiles.push(Toggle { id: "cc-bluetooth", glyph: "bluetooth", title: "Bluetooth", detail, on, event: ControlEvent::Bluetooth(!on) });
        }
        if let Some(on) = self.state.microphone {
            let glyph = if on { "microphone" } else { "microphone-slash" };
            let detail: SharedString = if on { "On".into() } else { "Muted".into() };
            tiles.push(Toggle { id: "cc-microphone", glyph, title: "Microphone", detail, on, event: ControlEvent::Microphone(!on) });
        }
        if let Some((on, name)) = self.state.tailscale.clone() {
            let detail = match (on, name) {
                (true, Some(name)) => name,
                (true, None) => "Connected".into(),
                (false, _) => "Off".into(),
            };
            tiles.push(Toggle { id: "cc-tailscale", glyph: "globe", title: "Tailscale", detail, on, event: ControlEvent::Tailscale(!on) });
        }
        let dark = self.state.dark;
        tiles.push(Toggle { id: "cc-dark", glyph: "moon", title: "Dark mode", detail: on_off(dark), on: dark, event: ControlEvent::Dark(!dark) });
        tiles
    }

    fn sliders(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let row = |badge: gpui::AnyElement, slider: gpui::AnyElement| {
            div().flex().items_center().gap_3().child(badge).child(div().flex_1().child(slider))
        };
        let mut rows = Vec::new();
        if let Some(level) = self.state.brightness {
            let this = cx.entity().downgrade();
            let slider = pill_slider("cc-brightness", level, None, theme, window, cx, move |level, done, window, cx| {
                let _ = this.update(cx, |c, cx| c.set_brightness(level, done, window, cx));
            });
            rows.push(row(badge("sun", true, theme).into_any_element(), slider));
        }
        if let Some((volume, muted)) = self.state.sound {
            let shown = if muted { 0. } else { volume };
            let glyph = match shown {
                v if v <= 0. => "volume-xmark",
                v if v < 0.5 => "volume-low",
                _ => "volume-high",
            };
            let this = cx.entity().downgrade();
            let slider = pill_slider("cc-volume", shown, None, theme, window, cx, move |volume, done, window, cx| {
                let _ = this.update(cx, |c, cx| c.set_volume(volume, done, window, cx));
            });
            let mute = div()
                .id("cc-mute")
                .flex_none()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| this.emit(ControlEvent::Mute(!muted), window, cx)))
                .child(badge(glyph, shown > 0., theme));
            rows.push(row(mute.into_any_element(), slider));
        }
        (!rows.is_empty()).then(|| card(theme).flex().flex_col().gap_3().children(rows))
    }

    fn notice(&self, notice: &Notice, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tint = match (notice.urgent, notice.active) {
            (true, true) => theme.destructive,
            (false, true) => theme.primary,
            _ if notice.phone.is_some() => theme.primary,
            _ => theme.mist,
        };
        let glyph = match notice.active {
            _ if notice.phone.is_some() => "mobile",
            true => "triangle-exclamation",
            false => "circle-check",
        };
        let choices: Vec<(&'static str, ControlEvent)> = match notice.phone.clone() {
            Some(PhoneNews::Added(id)) => vec![("Remove", ControlEvent::RemovePhone(id))],
            Some(PhoneNews::Asks(id)) => vec![
                ("Allow", ControlEvent::AllowPhone { id: id.clone(), reads: true }),
                ("Don't allow", ControlEvent::AllowPhone { id, reads: false }),
            ],
            Some(PhoneNews::Removed { key, name }) => vec![("Sign it out", ControlEvent::SignOutPhone { key, name })],
            Some(PhoneNews::Read) | None => Vec::new(),
        };
        let choices = (!choices.is_empty()).then(|| {
            let buttons = choices.into_iter().map(|(label, event)| {
                action(SharedString::from(format!("cc-{label}-{}", notice.id)), label, theme)
                    .on_click(cx.listener(move |this, _, window, cx| this.emit(event.clone(), window, cx)))
            });
            div().flex().gap_2().mt_2().children(buttons)
        });
        let mut footer = vec![crate::format::when(notice.at * 1000)];
        footer.extend(notice.place.as_ref().map(|place| place.to_string()));
        let event = ControlEvent::Dismiss { source: notice.source.clone(), id: notice.id.clone() };
        card(theme)
            .p_3()
            .rounded(px(20.))
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .size(px(32.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(tint.alpha(0.15))
                    .child(icon(glyph).size(px(14.)).text_color(tint)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(notice.title.clone()))
                    .when(!notice.text.is_empty(), |el| {
                        el.child(div().text_size(px(13.)).text_color(theme.mist).child(notice.text.clone()))
                    })
                    .child(div().mt_1().text_size(px(12.)).text_color(theme.mist).child(footer.join(" · ")))
                    .children(choices),
            )
            .children(dismisses(cx).then(|| {
                icon_button(SharedString::from(format!("cc-dismiss-{}", notice.id)), "xmark", theme)
                    .flex_none()
                    .on_click(cx.listener(move |this, _, window, cx| this.emit(event.clone(), window, cx)))
            }))
            .into_any_element()
    }

    fn arrived(&self, notice: &Notice, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let screen = Screen::of(window);
        let card = div()
            .id("cc-arrived")
            .absolute()
            .top(px(screen.top + ARRIVED_TOP))
            .left(px(screen.left + ARRIVED_LEFT))
            .w(px(WIDTH.min(screen.across() - ARRIVED_LEFT * 2.)))
            .occlude()
            .text_color(theme.foreground)
            .font_family(crate::FONT)
            .text_size(px(14.))
            .child(self.notice(notice, theme, cx));
        let slide = |el: gpui::Stateful<gpui::Div>, t: f32| el.opacity(t).mt(px(-16. * (1. - t)));
        card.with_animation(SharedString::from(format!("cc-arrived-{}", notice.id)), motion::spring(), move |el, t| slide(el, t))
            .into_any_element()
    }

    fn heading(&self, small: f32, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let notices = &self.state.notices;
        let clear = (!notices.is_empty() && dismisses(cx)).then(|| {
            div()
                .id("cc-clear")
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.mist)
                .cursor_pointer()
                .hover(|el| el.text_color(theme.foreground))
                .on_click(cx.listener(|this, _, window, cx| this.emit(ControlEvent::ClearAll, window, cx)))
                .child("Clear all")
        });
        div()
            .h(px(28.))
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_size(px(mix(18., 16., small))).font_weight(FontWeight::SEMIBOLD).child("Notifications"))
            .children(clear)
    }

    /// The notifications, over the whole height of the screen. `top` is where they start, and `edge`
    /// where the controls end now.
    fn list(&self, top: f32, edge: f32, bottom: f32, travel: f32, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let notices = &self.state.notices;
        let first = self.scroll.bounds_for_item(0).map(|b| b.top());
        let scrolled = screen::scrolled(&self.scroll);
        let cards: Vec<gpui::AnyElement> = if notices.is_empty() {
            vec![
                card(theme)
                    .flex_none()
                    .py_6()
                    .flex()
                    .justify_center()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("No notifications")
                    .into_any_element(),
            ]
        } else {
            let cut = |index: usize| {
                let (Some(first), Some(card)) = (first, self.scroll.bounds_for_item(index)) else { return 0. };
                let start = top + f32::from(card.top() - first) - scrolled;
                (edge - UNDER_CUT - start).clamp(0., card.size.height.into())
            };
            notices
                .iter()
                .enumerate()
                .map(|(index, notice)| {
                    let cut = cut(index);
                    let card = self.notice(notice, theme, cx);
                    div()
                        .flex_none()
                        .pt(px(cut))
                        .child(
                            div()
                                .mx(px(-SIDE))
                                .mb(px(-SIDE))
                                .px(px(SIDE))
                                .pb(px(SIDE))
                                .when(cut > 0., |el| el.overflow_hidden())
                                .child(div().mt(px(-cut)).child(card)),
                        )
                        .into_any_element()
                })
                .collect()
        };
        let (scroll, below, owner) = (self.scroll.clone(), self.below.clone(), cx.entity_id());
        let fit = canvas(
            move |_, _, cx| {
                let first = scroll.bounds_for_item(0);
                let last = scroll.bounds_for_item(scroll.children_count().saturating_sub(1));
                let (Some(first), Some(last)) = (first, last) else { return };
                let end = top + f32::from(last.bottom() - first.top());
                let now = space_below(end, scroll.bounds().size.height.into(), bottom, travel);
                let resized = (now - below.get()).abs() > 0.5;
                // Scrolling is limited to what fits only after the controls were laid out.
                let moved = (screen::scrolled(&scroll) - scrolled).abs() > 0.5;
                below.set(now);
                if resized || moved {
                    cx.defer(move |cx| cx.notify(owner));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_0();
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("cc-notices")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(SIDE))
                    .pt(px(top))
                    .pb(px(self.below.get()))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(cards),
            )
            .child(fit)
    }

    fn header(&self, small: f32, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let now = jiff::Zoned::now();
        let battery = self.state.battery.map(|(percent, charging)| {
            let glyph = match percent {
                _ if charging => "battery-bolt",
                90.. => "battery-full",
                60.. => "battery-three-quarters",
                35.. => "battery-half",
                10.. => "battery-quarter",
                _ => "battery-empty",
            };
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .font_features(tabular())
                .child(icon(glyph).size(px(14.)).text_color(theme.mist))
                .child(format!("{percent}%"))
        });
        let menu_open = self.menu;
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .min_w_0()
                    .child(display((mix(40., 22., small) * 2.).round() / 2., mix(46., 26., small)).font_features(tabular()).child(now.strftime(crate::format::time()).to_string()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_size(px((mix(15., 13., small) * 2.).round() / 2.))
                            .line_height(px(mix(24., 18., small)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.mist)
                            .child(now.strftime("%A, %B %-d").to_string())
                            .children(battery),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .mt_1()
                    .child(round_button("cc-settings", "gear", theme).on_click(cx.listener(|this, _, window, cx| this.emit(ControlEvent::Settings, window, cx))))
                    .when(self.state.can_lock, |el| {
                        el.child(round_button("cc-lock", "lock", theme).on_click(cx.listener(|this, _, window, cx| this.emit(ControlEvent::Lock, window, cx))))
                    })
                    .when(self.state.power, |el| {
                        el.child(
                            round_button("cc-power", "power-off", theme)
                                .when(menu_open, |el| el.bg(theme.raised))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.menu = !this.menu;
                                    this.find_windows(cx);
                                    cx.notify();
                                })),
                        )
                    }),
            )
    }
}

impl Render for ControlCenter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let open = self.state.open;
        self.opened.track(open);
        self.glass.begin();
        if !open {
            self.ticking = None;
            let arrived = self.state.arrived.clone().map(|notice| self.arrived(&notice, &theme, window, cx));
            return div().size_full().relative().children(self.glass.end()).children(arrived).into_any_element();
        }
        if self.ticking.is_none() {
            self.ticking = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(10)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        let dialogs = self.state.power.then(|| self.dialogs(cx));
        let focus = self.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        if self.opened.moved() {
            window.focus(&focus, cx);
        }
        let screen = Screen::of(window);
        let width = screen.width;
        let margin = if screen.across() < WIDTH + LEFT * 2. { 20. } else { LEFT };
        let (left, top) = (screen.left + margin, screen.top + TOP);
        let wide = WIDTH.min(screen.across() - margin * 2.);
        // A screen with no room for the fade is covered all the way across.
        let fades = width >= BLUR_GONE;
        let tint = theme.background.alpha(if theme.dark { 0.30 } else { 0.26 });
        let reach = TINT_GONE.min(width);
        let veil = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(reach))
            .bg(linear_gradient(
                270.,
                linear_color_stop(if fades { tint.alpha(0.) } else { tint }, 0.),
                linear_color_stop(tint, ((reach - TINT_SOLID) / reach).max(0.)),
            ));
        let fade_right = if fades { BLUR_GONE - BLUR_SOLID } else { 0. };
        let pane = Pane { saturate: SATURATE, fade_right, ..Pane::new(BLUR, 0.) };
        let backdrop = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(BLUR_GONE.min(width)))
            .child(self.glass.pane(pane, || 1.));
        let toggles = self.toggles();
        let count = toggles.len();
        let sliders = usize::from(self.state.brightness.is_some()) + usize::from(self.state.sound.is_some());
        let scrolled = screen::scrolled(&self.scroll);
        let fold = Fold::new(count, sliders, scrolled);
        let full = Fold::new(count, sliders, 0.).height();
        let travel = full - Fold::new(count, sliders, f32::MAX).height();
        let edge = top + fold.height();
        let under = ((scrolled - travel) / 24.).clamp(0., 1.);
        let tiles: Vec<_> = toggles
            .into_iter()
            .enumerate()
            .map(|(index, toggle)| self.tile(toggle, fold.tile(index, count, wide), &theme, cx))
            .collect();
        let sliders = (fold.hidden < 1.).then(|| self.sliders(&theme, window, cx)).flatten().map(|sliders| {
            div()
                .absolute()
                .top(px(fold.tiles_top() + fold.tiles()))
                .left(px(-SIDE))
                .right(px(-SIDE))
                .h(px(fold.sliders()))
                .px(px(SIDE))
                .pt(px(GAP + 4.))
                .when(fold.hidden > 0., |el| el.overflow_hidden())
                .opacity((1. - fold.hidden * 1.5).max(0.))
                .child(sliders)
        });
        let controls = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(edge))
            .block_mouse_except_scroll()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if event.position.y < px(top) {
                        this.emit(ControlEvent::Close, window, cx);
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(top))
                    .left(px(SIDE))
                    .w(px(wide))
                    .child(self.header(fold.small, &theme, cx))
                    .child(div().absolute().top(px(fold.tiles_top())).left_0().right_0().children(tiles))
                    .children(sliders)
                    .child(div().absolute().top(px(fold.heading_top())).left_0().right_0().child(self.heading(fold.small, &theme, cx))),
            );
        let column = div()
            .id("control-center")
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(left - SIDE))
            .w(px(wide + SIDE * 2.))
            .text_color(theme.foreground)
            .font_family(crate::FONT)
            .text_size(px(14.))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(self.list(top + full, edge, screen.bottom.max(BOTTOM), travel, &theme, cx))
            .when(under > 0., |el| {
                let blur = canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let (radius, fade) = (px(18. * under), px(UNDER_FADE));
                        window.paint_backdrop_blur_faded(bounds, Default::default(), radius, fade, px(-SIDE));
                    },
                );
                el.child(blur.absolute().top_0().left(px(SIDE - left)).right_0().h(px(edge + UNDER_FADE - 8.)))
            })
            .child(controls);
        let slide = |el: gpui::Stateful<gpui::Div>, t: f32| el.opacity(t).ml(px(-24. * (1. - t)));
        let column = if self.opened.moved() {
            slide(column, 0.)
                .with_animation(("control-in", self.opened.generation), motion::spring(), move |el, t| slide(el, t))
                .into_any_element()
        } else {
            column.into_any_element()
        };
        let menu = self.menu.then(|| {
            let this = cx.entity().downgrade();
            let close = move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |c, cx| {
                    c.menu = false;
                    cx.notify();
                });
            };
            let at = point(px(left + wide - 224.), px(top + 48.));
            div()
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(menu::menu(at, self.power_items(cx), &theme, close))
        });
        let asking = self.dialog_open(cx).then(|| {
            div()
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(dialogs.clone())
        });
        div()
            .id("control-backdrop")
            .size_full()
            .relative()
            .when_some(dialogs, |el, dialogs| el.capture_any_mouse_down(move |_, _, cx| dialog::register(&dialogs, cx)))
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.emit(ControlEvent::Close, window, cx)))
            .child(backdrop)
            .children(self.glass.end())
            .child(veil)
            .child(column)
            .children(menu)
            .children(asking)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_controls_fold_as_far_as_the_list_scrolls() {
        for (tiles, sliders) in [(1, 0), (2, 1), (5, 2)] {
            let full = Fold::new(tiles, sliders, 0.).height();
            let least = Fold::new(tiles, sliders, f32::MAX).height();
            for scrolled in 0..600 {
                let scrolled = scrolled as f32;
                let now = Fold::new(tiles, sliders, scrolled).height();
                assert!((now - (full - scrolled).max(least)).abs() < 0.1);
            }
        }
    }

    #[test]
    fn only_notifications_past_the_screen_scroll() {
        let scrolls = |end: f32| (end + space_below(end, 800., 24., 100.) - 800.).max(0.);
        assert_eq!(scrolls(500.), 0.);
        assert_eq!(scrolls(790.), 0.);
        assert_eq!(scrolls(810.), 100.);
        assert_eq!(scrolls(1000.), 224.);
    }

    #[test]
    fn tiles_never_overlap_while_folding() {
        for scrolled in 0..600 {
            let fold = Fold::new(5, 2, scrolled as f32);
            let spots: Vec<Spot> = (0..5).map(|i| fold.tile(i, 5, WIDTH)).collect();
            for (i, a) in spots.iter().enumerate() {
                assert!(a.y + a.h <= fold.tiles() + 0.1);
                for b in &spots[i + 1..] {
                    let apart = if a.shrink < 1. {
                        a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y
                    } else {
                        (a.x - b.x).hypot(a.y - b.y) >= SMALL_TILE
                    };
                    assert!(apart, "{a:?} {b:?} at {scrolled}");
                }
            }
        }
    }
}
