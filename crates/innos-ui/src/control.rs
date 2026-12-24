use std::{rc::Rc, time::Duration};

use gpui::{
    AnimationExt, App, AppContext, Bounds, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder, px,
};

use crate::{
    apps::settings::kit::pill_slider,
    color::Color,
    dialog::{self, Dialogs},
    menu::{self, Item},
    motion::{self, Change},
    parts::{display, tabular},
    session::Session,
    theme::Theme,
    widgets::{icon, icon_button},
};

pub const WIDTH: f32 = 380.;
pub const LEFT: f32 = 28.;
/// How far from the left edge the blur behind is at full strength, and where it has faded out.
pub const BLUR_SOLID: f32 = 412.;
pub const BLUR_GONE: f32 = 520.;
pub const BLUR: f32 = 18.;
pub const SATURATE: f32 = 1.2;
const TINT_SOLID: f32 = 400.;
const TINT_GONE: f32 = 540.;
const TOP: f32 = 52.;
const BOTTOM: f32 = 24.;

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
    on_blur: Option<Rc<dyn Fn(Option<Bounds<Pixels>>, &mut App)>>,
    blurring: Option<Bounds<Pixels>>,
    menu: bool,
    windows: Option<bool>,
    dialogs: Option<Entity<Dialogs>>,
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
            on_blur: None,
            blurring: None,
            menu: false,
            windows: None,
            dialogs: None,
        }
    }

    /// Says where what's behind should be blurred, in this window's pixels, whenever that changes.
    pub fn on_blur(&mut self, report: impl Fn(Option<Bounds<Pixels>>, &mut App) + 'static) {
        self.on_blur = Some(Rc::new(report));
    }

    fn blur(&mut self, wanted: Option<Bounds<Pixels>>, cx: &mut App) {
        if wanted != self.blurring {
            self.blurring = wanted;
            if let Some(report) = self.on_blur.clone() {
                report(wanted, cx);
            }
        }
    }

    pub fn set_state(&mut self, state: ControlState, cx: &mut Context<Self>) {
        if state != self.state {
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
    #[allow(clippy::too_many_arguments)]
    fn tile(
        &self,
        id: &'static str,
        glyph: &str,
        title: &'static str,
        detail: SharedString,
        on: bool,
        event: ControlEvent,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let (glyph_fill, glyph_ink, detail_ink) = if on {
            (Color::WHITE.alpha(0.22), Color::WHITE, Color::WHITE.alpha(0.8))
        } else {
            (theme.foreground.alpha(if theme.dark { 0.1 } else { 0.07 }), theme.mist, theme.mist)
        };
        let tile = card(theme)
            .id(id)
            .p_3()
            .rounded(px(20.))
            .flex()
            .items_center()
            .gap_3()
            .min_w_0()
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title))
                    .child(div().text_size(px(13.)).text_color(detail_ink).truncate().child(detail)),
            );
        if on {
            tile.bg(theme.primary).border_color(theme.primary).text_color(Color::WHITE).into_any_element()
        } else {
            tile.hover(|el| el.bg(theme.raised)).into_any_element()
        }
    }

    fn toggles(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let on_off = |on: bool| -> SharedString { if on { "On".into() } else { "Off".into() } };
        let mut tiles = Vec::new();
        if let Some((on, name)) = self.state.wifi.clone() {
            let detail = match (on, name) {
                (true, Some(name)) => name,
                (true, None) => "Not connected".into(),
                (false, _) => "Off".into(),
            };
            let glyph = if on { "wifi" } else { "wifi-slash" };
            tiles.push(self.tile("cc-wifi", glyph, "Wi-Fi", detail, on, ControlEvent::Wifi(!on), theme, cx));
        }
        if let Some((on, device)) = self.state.bluetooth.clone() {
            let detail = match (on, device) {
                (true, Some(device)) => device,
                (true, None) => "On".into(),
                (false, _) => "Off".into(),
            };
            tiles.push(self.tile("cc-bluetooth", "bluetooth", "Bluetooth", detail, on, ControlEvent::Bluetooth(!on), theme, cx));
        }
        if let Some(on) = self.state.microphone {
            let glyph = if on { "microphone" } else { "microphone-slash" };
            let detail: SharedString = if on { "On".into() } else { "Muted".into() };
            tiles.push(self.tile("cc-microphone", glyph, "Microphone", detail, on, ControlEvent::Microphone(!on), theme, cx));
        }
        if let Some((on, name)) = self.state.tailscale.clone() {
            let detail = match (on, name) {
                (true, Some(name)) => name,
                (true, None) => "Connected".into(),
                (false, _) => "Off".into(),
            };
            tiles.push(self.tile("cc-tailscale", "globe", "Tailscale", detail, on, ControlEvent::Tailscale(!on), theme, cx));
        }
        let dark = self.state.dark;
        tiles.push(self.tile("cc-dark", "moon", "Dark mode", on_off(dark), dark, ControlEvent::Dark(!dark), theme, cx));
        div().grid().grid_cols(2).gap_3().children(tiles)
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
            _ => theme.mist,
        };
        let glyph = if notice.active { "triangle-exclamation" } else { "circle-check" };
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
                    .child(div().mt_1().text_size(px(12.)).text_color(theme.mist).child(footer.join(" · "))),
            )
            .children(dismisses(cx).then(|| {
                icon_button(SharedString::from(format!("cc-dismiss-{}", notice.id)), "xmark", theme)
                    .flex_none()
                    .on_click(cx.listener(move |this, _, window, cx| this.emit(event.clone(), window, cx)))
            }))
            .into_any_element()
    }

    fn notifications(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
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
        let list: Vec<gpui::AnyElement> = if notices.is_empty() {
            vec![
                card(theme)
                    .py_6()
                    .flex()
                    .justify_center()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("No notifications")
                    .into_any_element(),
            ]
        } else {
            notices.iter().map(|notice| self.notice(notice, theme, cx)).collect()
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child("Notifications"))
                    .children(clear),
            )
            .child(
                div()
                    .id("cc-notices")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(list),
            )
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(display(40., 46.).font_features(tabular()).child(now.strftime(crate::format::time()).to_string()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .text_size(px(15.))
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
                    .gap_1()
                    .mt_1()
                    .child(icon_button("cc-settings", "gear", theme).on_click(cx.listener(|this, _, window, cx| this.emit(ControlEvent::Settings, window, cx))))
                    .when(self.state.can_lock, |el| {
                        el.child(icon_button("cc-lock", "lock", theme).on_click(cx.listener(|this, _, window, cx| this.emit(ControlEvent::Lock, window, cx))))
                    })
                    .when(self.state.power, |el| {
                        el.child(
                            icon_button("cc-power", "power-off", theme)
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
        if !open {
            self.ticking = None;
            self.blur(None, cx);
            return div().size_full().into_any_element();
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
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let reach = BLUR_GONE.min(width);
        self.blur(Some(Bounds::new(point(px(0.), px(0.)), gpui::size(px(reach), viewport.height))), cx);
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
                linear_color_stop(tint.alpha(0.), 0.),
                linear_color_stop(tint, (reach - TINT_SOLID) / reach),
            ));
        let backdrop = self.on_blur.is_none().then(|| {
            let fade = BLUR_GONE - BLUR_SOLID;
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(BLUR_GONE.min(width)))
                .child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            window.paint_backdrop_blur_faded(bounds, gpui::Corners::default(), px(BLUR), px(0.), px(-fade))
                        },
                    )
                    .size_full(),
                )
        });
        let column = div()
            .id("control-center")
            .absolute()
            .top(px(TOP))
            .bottom(px(BOTTOM))
            .left(px(LEFT))
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .gap_4()
            .text_color(theme.foreground)
            .font_family(crate::FONT)
            .text_size(px(14.))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().mb_2().child(self.header(&theme, cx)))
            .child(self.toggles(&theme, cx))
            .children(self.sliders(&theme, window, cx))
            .child(div().mt_2().flex_1().min_h_0().flex().flex_col().child(self.notifications(&theme, cx)));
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
            let at = point(px(LEFT + WIDTH - 224.), px(TOP + 48.));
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
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.emit(ControlEvent::Close, window, cx)))
            .children(backdrop)
            .child(veil)
            .child(column)
            .children(menu)
            .children(asking)
            .into_any_element()
    }
}
