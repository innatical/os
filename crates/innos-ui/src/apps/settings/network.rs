use api::{ApiError, NetworkStatus as State};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use super::kit::{notice, setting};
use crate::{
    errors::error_text,
    parts::{pending, problem, section},
    session::Session,
    theme::Theme,
    widgets::{Size, TextInput, Variant, button, icon, icon_button, switch},
};

pub struct Network {
    state: Option<Result<State, ApiError>>,
    chosen: Option<String>,
    joining: Option<String>,
    password: Entity<TextInput>,
    problem: Option<SharedString>,
}

impl Network {
    pub fn new(cx: &mut Context<Self>) -> Self {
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

    fn networks(&self, state: &State, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if state.networks.is_empty() {
            return pending("wifi-scanning", "Looking for networks…", theme);
        }
        let hover = theme.foreground.alpha(0.05);
        let mut list = div().flex().flex_col().gap_1().max_w(px(560.));
        for network in &state.networks {
            let ssid = network.ssid.clone();
            let chosen = self.chosen.as_deref() == Some(ssid.as_str());
            let joining = self.joining.as_deref() == Some(ssid.as_str());
            let strength = 0.35 + 0.65 * (network.signal.min(100) as f32 / 100.0);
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
                button(
                    SharedString::from(format!("forget-{ssid}")),
                    "Forget",
                    Variant::Ghost,
                    Size::Small,
                    theme,
                )
                .text_color(theme.mist)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    let ssid = gone.clone();
                    this.act(cx, async move |api| {
                        api.forget_wifi(&ssid).await?;
                        Ok(())
                    });
                }))
            });
            let row = div()
                .id(SharedString::from(format!("wifi-{ssid}")))
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(px(12.))
                .when(network.connected, |el| el.bg(theme.primary.alpha(0.12)))
                .when(!network.connected, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.pick(pick_ssid.clone(), secure, known, cx)
                        }))
                })
                .child(
                    icon("wifi")
                        .size_4()
                        .flex_none()
                        .text_color(theme.foreground)
                        .opacity(strength),
                )
                .child(div().flex_1().min_w_0().truncate().child(ssid.clone()))
                .children(
                    network
                        .secure
                        .then(|| icon("lock").size(px(12.)).text_color(theme.mist)),
                )
                .children(status.map(|s| div().text_size(px(14.)).text_color(theme.mist).child(s)))
                .children(forget);
            list = list.child(row);
            if chosen && !joining {
                let ready = self.password.read(cx).value().len() >= 8;
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .pb_2()
                        .child(div().flex_1().child(self.password.clone()))
                        .child(
                            button("join", "Join", Variant::Primary, Size::Default, theme)
                                .when(!ready, |el| el.opacity(0.5))
                                .on_click(cx.listener(|this, _, _, cx| this.join_chosen(cx))),
                        ),
                );
            }
        }
        list.into_any_element()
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
            return notice(
                "wifi-slash",
                "Network settings aren't available on this computer.",
                &theme,
            )
            .into_any_element();
        }
        let connection = match &state.connection {
            Some(connection) => div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(48.))
                        .rounded(px(14.))
                        .bg(theme.primary.alpha(0.15))
                        .child(
                            icon(if connection.kind == "ethernet" {
                                "ethernet"
                            } else {
                                "wifi"
                            })
                            .size(px(20.))
                            .text_color(theme.primary),
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(connection.name.clone()),
                        )
                        .child(div().text_size(px(14.)).text_color(theme.mist).child(
                            match &connection.address {
                                Some(address) => format!("Connected, {address}"),
                                None => "Connected".to_owned(),
                            },
                        )),
                )
                .into_any_element(),
            None => {
                notice("wifi-slash", "Not connected to the internet.", &theme).into_any_element()
            }
        };
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .child(connection)
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        if state.wifi.present {
            let on = state.wifi.enabled;
            let toggle = switch("wifi-power", on, false, &theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.act(cx, async move |api| {
                        api.set_wifi(!on).await?;
                        Ok(())
                    });
                },
            ));
            let scan = icon_button("wifi-scan", "arrows-rotate", &theme)
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));
            let mut wifi = div().flex().flex_col().gap_4().child(
                div()
                    .max_w(px(560.))
                    .child(setting("Wi-Fi", None, toggle, &theme)),
            );
            if on {
                wifi = wifi.child(self.networks(&state, &theme, cx));
            }
            page = page.child(section("Wi-Fi", on.then(|| scan.into_any_element()), wifi));
        }
        if !state.wired.is_empty() {
            let mut wired = div().flex().flex_col().gap_3().max_w(px(560.));
            for device in &state.wired {
                let detail = match (device.connected, &device.address) {
                    (true, Some(address)) => format!("Connected, {address}"),
                    (true, None) => "Connected".to_owned(),
                    (false, _) => "Cable unplugged".to_owned(),
                };
                wired = wired.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(icon("ethernet").size_4().text_color(if device.connected {
                            theme.primary
                        } else {
                            theme.mist
                        }))
                        .child(div().flex_1().child(device.device.clone()))
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .child(detail),
                        ),
                );
            }
            page = page.child(section("Ethernet", None, wired));
        }
        page.into_any_element()
    }
}
