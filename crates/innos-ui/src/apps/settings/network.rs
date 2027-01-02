use api::{ApiError, NetworkStatus as State};
use gpui::{
    AnyElement, AppContext, Context, Entity, EventEmitter, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};

use super::kit::{GREEN, action, badge, card, dot, fitted, hero, item, line, named, nothing, quiet};
use crate::{
    color::Color,
    dialog,
    errors::error_text,
    parts::{pending, problem},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, icon_button, switch},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Wifi,
    Network,
}

/// The Wi-Fi row was picked in the list of connections.
pub struct OpenWifi;

impl EventEmitter<OpenWifi> for Network {}

pub struct Network {
    pub page: Page,
    state: Option<Result<State, ApiError>>,
    chosen: Option<String>,
    joining: Option<String>,
    password: Entity<TextInput>,
    problem: Option<SharedString>,
}

impl Network {
    pub fn new(page: Page, cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["network"], cx, |this, cx| this.refresh(cx));
        let password = cx.new(|cx| TextInput::new(cx).placeholder("Password").secret());
        cx.observe(&password, |_, _, cx| cx.notify()).detach();
        let this = cx.entity().downgrade();
        password.update(cx, |input, _| {
            input.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.join_chosen(cx));
            });
        });
        let mut this = Self {
            page,
            state: None,
            chosen: None,
            joining: None,
            password,
            problem: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let state = api.network().await;
            let scanning = state.as_ref().is_ok_and(|s| s.wifi.enabled);
            let _ = this.update(cx, |this, cx| {
                this.state = Some(state);
                cx.notify();
            });
            if !scanning {
                return;
            }
            let _ = api.scan_wifi().await;
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            let state = api.network().await;
            let _ = this.update(cx, |this, cx| {
                this.state = Some(state);
                cx.notify();
            });
        })
        .detach();
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static,
    ) {
        let api = cx.global::<Session>().api.clone();
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api.clone()).await;
            let state = api.network().await;
            let _ = this.update(cx, |this, cx| {
                this.joining = None;
                match result {
                    Ok(()) => {
                        this.chosen = None;
                        this.password.update(cx, |input, cx| input.clear(cx));
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                this.state = Some(state);
                cx.notify();
            });
        })
        .detach();
    }

    fn join(&mut self, ssid: String, password: Option<String>, cx: &mut Context<Self>) {
        if self.joining.is_some() {
            return;
        }
        self.joining = Some(ssid.clone());
        self.act(cx, async move |api| {
            api.join_wifi(&ssid, password.as_deref()).await?;
            Ok(())
        });
    }

    fn join_chosen(&mut self, cx: &mut Context<Self>) {
        let Some(ssid) = self.chosen.clone() else {
            return;
        };
        let password = self.password.read(cx).value().to_owned();
        if password.len() < 8 {
            return;
        }
        self.join(ssid, Some(password), cx);
    }

    fn pick(&mut self, ssid: String, secure: bool, known: bool, cx: &mut Context<Self>) {
        self.problem = None;
        if secure && !known {
            if self.chosen.as_deref() != Some(ssid.as_str()) {
                self.chosen = Some(ssid);
                self.password.update(cx, |input, cx| input.clear(cx));
            }
            cx.notify();
        } else {
            self.join(ssid, None, cx);
        }
    }

    fn networks(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if state.networks.is_empty() {
            return vec![line().child(pending("wifi-scanning", "Looking for networks…", theme)).into_any_element()];
        }
        let hover = theme.hover;
        let mut list = Vec::new();
        for (i, network) in state.networks.iter().enumerate() {
            let ssid = network.ssid.clone();
            let chosen = self.chosen.as_deref() == Some(ssid.as_str());
            let joining = self.joining.as_deref() == Some(ssid.as_str());
            let (pick_ssid, secure, known) = (ssid.clone(), network.secure, network.known);
            let status = if joining {
                Some("Connecting…")
            } else if network.connected {
                Some("Connected")
            } else {
                None
            };
            let forget = network.known.then(|| {
                let gone = ssid.clone();
                action(SharedString::from(format!("forget-{ssid}")), "Forget", theme).on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    let (this, ssid) = (cx.entity().downgrade(), gone.clone());
                    dialog::confirm(
                        format!("Forget {ssid}?"),
                        "You'll need its password to join again.",
                        "Forget",
                        move |_, cx| {
                            let ssid = ssid.clone();
                            let _ = this.update(cx, |this, cx| {
                                this.act(cx, async move |api| {
                                    api.forget_wifi(&ssid).await?;
                                    Ok(())
                                })
                            });
                        },
                        cx,
                    );
                }))
            });
            let last = i + 1 == state.networks.len() && (!chosen || joining);
            let row = fitted(line().id(SharedString::from(format!("wifi-{ssid}"))), false, last)
                .flex_nowrap()
                .when(!network.connected, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pick(pick_ssid.clone(), secure, known, cx)
                        }))
                })
                .child(bars(network.signal as f32, network.connected, theme))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().truncate().font_weight(FontWeight::MEDIUM).child(ssid.clone()))
                        .children(
                            network
                                .secure
                                .then(|| icon("lock").size(px(12.)).flex_none().text_color(theme.mist)),
                        ),
                )
                .children(status.map(|s| quiet(s, theme)))
                .children(forget);
            let password = (chosen && !joining).then(|| {
                let ready = self.password.read(cx).value().len() >= 8;
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .pb_3()
                    .child(div().flex_1().child(self.password.clone()))
                    .child(
                        button("join", "Join", Variant::Primary, Size::Default, theme)
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _, _, cx| this.join_chosen(cx))),
                    )
            });
            list.push(div().child(row).children(password).into_any_element());
        }
        list
    }

    fn wifi(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        if !state.wifi.present {
            return nothing("wifi-slash", "This computer doesn't have Wi-Fi", theme);
        }
        let on = state.wifi.enabled;
        let address = state.connection.as_ref().filter(|c| c.kind != "ethernet").and_then(|c| c.address.as_ref());
        let top = match state.networks.iter().find(|network| on && network.connected) {
            Some(network) => hero(badge("wifi", 64., theme), network.ssid.clone(), connected(address), theme),
            None => {
                let text = if on { "Not connected" } else { "Off" };
                hero(badge(if on { "wifi" } else { "wifi-slash" }, 64., theme), "Wi-Fi", text, theme)
            }
        };
        let toggle = switch("wifi-power", on, false, theme).on_click(cx.listener(move |this, _, _, cx| {
            this.act(cx, async move |api| {
                api.set_wifi(!on).await?;
                Ok(())
            });
        }));
        let scan = icon_button("wifi-scan", "arrows-rotate", theme)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));
        let control = div().flex().items_center().gap_2().children(on.then_some(scan)).child(toggle);
        let mut rows = vec![item("Wi-Fi", None, control, theme)];
        if on {
            rows.extend(self.networks(state, theme, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(top)
            .children(self.problem.clone().map(|p| problem(p, theme)))
            .child(card(rows, theme))
    }

    fn connections(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let top = match &state.connection {
            Some(connection) => hero(
                badge(if connection.kind == "ethernet" { "ethernet" } else { "wifi" }, 64., theme),
                connection.name.clone(),
                connected(connection.address.as_ref()),
                theme,
            ),
            None => hero(badge("globe", 64., theme), "Offline", "Not connected to the internet", theme),
        };
        let off = theme.foreground.alpha(0.25);
        let mut rows = Vec::new();
        if state.wifi.present {
            let joined = state.networks.iter().find(|network| state.wifi.enabled && network.connected);
            let (color, text) = match joined {
                Some(network) => (Color::hex(GREEN), network.ssid.clone()),
                None if state.wifi.enabled => (off, "Not connected".to_owned()),
                None => (off, "Off".to_owned()),
            };
            let hover = theme.hover;
            rows.push(
                fitted(line().id("open-wifi"), true, state.wired.is_empty())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenWifi)))
                    .child(icon("wifi").size_4().flex_none().text_color(theme.mist))
                    .child(named("Wi-Fi", Some(text.into()), theme))
                    .child(dot(color))
                    .child(icon("chevron-right").size(px(13.)).flex_none().text_color(theme.mist))
                    .into_any_element(),
            );
        }
        for device in &state.wired {
            let name = match state.wired.len() {
                1 => "Ethernet".to_owned(),
                _ => format!("Ethernet ({})", device.device),
            };
            let (color, text) = match (device.connected, &device.address) {
                (true, address) => (Color::hex(GREEN), connected(address.as_ref())),
                (false, _) => (off, "Unplugged".to_owned()),
            };
            rows.push(
                line()
                    .child(icon("ethernet").size_4().flex_none().text_color(theme.mist))
                    .child(named(name, Some(text.into()), theme))
                    .child(dot(color))
                    .when(state.wifi.present, |el| el.child(div().w(px(13.)).flex_none()))
                    .into_any_element(),
            );
        }
        div().flex().flex_col().gap_8().child(top).when(!rows.is_empty(), |el| el.child(card(rows, theme)))
    }
}

impl Render for Network {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let state = match &self.state {
            None => return pending("network-loading", "Checking your connection…", &theme),
            Some(Err(error)) => return problem(error_text(error), &theme).into_any_element(),
            Some(Ok(state)) => state.clone(),
        };
        if !state.managed {
            return nothing("wifi-slash", "Network settings aren't available on this computer", &theme).into_any_element();
        }
        let page = match self.page {
            Page::Wifi => self.wifi(&state, &theme, cx),
            Page::Network => self.connections(&state, &theme, cx),
        };
        page.into_any_element()
    }
}

fn connected(address: Option<&String>) -> String {
    match address {
        Some(address) => format!("Connected, {address}"),
        None => "Connected".to_owned(),
    }
}

/// How strong a network's signal is, out of four bars.
fn bars(signal: f32, connected: bool, theme: &Theme) -> impl IntoElement {
    let lit = (signal / 25.).ceil().clamp(1., 4.) as usize;
    let on = if connected { theme.primary } else { theme.foreground };
    div().flex().flex_none().items_end().gap(px(2.)).children((0..4).map(|n| {
        div()
            .w(px(3.))
            .h(px(5. + n as f32 * 3.5))
            .rounded(px(1.5))
            .bg(if n < lit { on } else { theme.foreground.alpha(0.2) })
    }))
}
