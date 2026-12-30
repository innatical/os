use api::{ApiError, Bluetooth as State, BluetoothDevice};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{TEXT, notice, setting};
use crate::{
    errors::error_text,
    parts::{pending, problem, section},
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button, icon, icon_button, switch},
};

pub struct Bluetooth {
    state: Option<Result<State, ApiError>>,
    busy: Option<String>,
    scanning: bool,
    problem: Option<SharedString>,
}

pub fn glyph(kind: &str) -> &'static str {
    match kind {
        "audio-headset" | "audio-headphones" => "headphones",
        "audio-card" => "speaker",
        "input-keyboard" => "keyboard",
        "input-mouse" | "input-tablet" => "computer-mouse",
        "input-gaming" => "gamepad",
        "phone" => "mobile",
        "computer" => "display",
        _ if kind.starts_with("audio") => "speaker",
        _ => "bluetooth",
    }
}

impl Bluetooth {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["bluetooth"], cx, |this, cx| this.refresh(cx));
        let mut this = Self { state: None, busy: None, scanning: false, problem: None };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let state = api.bluetooth().await;
            let powered = state.as_ref().is_ok_and(|s| s.powered);
            let _ = this.update(cx, |this, cx| {
                this.state = Some(state);
                this.scanning = powered;
                cx.notify();
            });
            if !powered {
                return;
            }
            let _ = api.scan_bluetooth().await;
            let state = api.bluetooth().await;
            let _ = this.update(cx, |this, cx| {
                this.state = Some(state);
                this.scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn act(&mut self, busy: Option<String>, cx: &mut Context<Self>, work: impl AsyncFnOnce(api::Api) -> Result<(), ApiError> + 'static) {
        if self.busy.is_some() {
            return;
        }
        self.busy = busy;
        self.problem = None;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = work(api.clone()).await;
            let state = api.bluetooth().await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                if let Err(error) = result {
                    this.problem = Some(error_text(&error).into());
                }
                this.state = Some(state);
                cx.notify();
            });
        })
        .detach();
    }

    fn device(&mut self, action: &'static str, address: String, cx: &mut Context<Self>) {
        self.act(Some(address.clone()), cx, async move |api| api.bluetooth_device(action, &address).await);
    }

    fn row(&self, device: &BluetoothDevice, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let address = device.address.clone();
        let busy = self.busy.as_deref() == Some(address.as_str());
        let status = match (busy, device.paired, device.connected) {
            (true, false, _) => Some("Pairing…"),
            (true, true, _) => Some("Working…"),
            (false, _, true) => Some("Connected"),
            (false, true, false) => Some("Not connected"),
            _ => None,
        };
        let hover = theme.hover;
        let mut actions = div()
            .flex()
            .items_center()
            .gap_1()
            .children(status.map(|s| div().mr_2().text_size(px(14.)).text_color(theme.mist).child(s)));
        if device.paired && !busy {
            let (label, action) = if device.connected { ("Disconnect", "disconnect") } else { ("Connect", "connect") };
            let (toggle, forget) = (address.clone(), address.clone());
            actions = actions
                .child(
                    button(SharedString::from(format!("bt-{action}-{address}")), label, Variant::Ghost, Size::Small, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.device(action, toggle.clone(), cx))),
                )
                .child(
                    button(SharedString::from(format!("bt-forget-{address}")), "Forget", Variant::Ghost, Size::Small, theme)
                        .text_color(theme.mist)
                        .on_click(cx.listener(move |this, _, _, cx| this.device("forget", forget.clone(), cx))),
                );
        }
        let pair = address.clone();
        div()
            .id(SharedString::from(format!("bt-{address}")))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_1()
            .px_3()
            .py_2()
            .rounded(px(12.))
            .when(device.connected, |el| el.bg(theme.primary.alpha(0.12)))
            .when(!device.paired && !busy, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.device("pair", pair.clone(), cx)))
            })
            .child(icon(glyph(&device.kind)).size_4().flex_none().text_color(if device.connected { theme.primary } else { theme.foreground }))
            .child(div().flex_1().min_w(px(TEXT)).truncate().child(device.name.clone()))
            .child(actions)
            .into_any_element()
    }
}

impl Render for Bluetooth {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let state = match &self.state {
            None => return pending("bluetooth-loading", "Checking Bluetooth…", &theme),
            Some(Err(error)) => return problem(error_text(error), &theme).into_any_element(),
            Some(Ok(state)) => state.clone(),
        };
        if !state.available {
            return notice("bluetooth", "This computer doesn't have Bluetooth.", &theme).into_any_element();
        }
        let on = state.powered;
        let toggle = switch("bluetooth-power", on, self.busy.is_some(), &theme).on_click(cx.listener(move |this, _, _, cx| {
            this.act(Some(String::new()), cx, async move |api| api.set_bluetooth(!on).await);
            if !on {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                    let _ = this.update(cx, |this, cx| this.refresh(cx));
                })
                .detach();
            }
        }));
        let mut page = div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(div().max_w(px(560.)).child(setting("Bluetooth", None, toggle, &theme)));
        if !on {
            return page.into_any_element();
        }
        let (mine, nearby): (Vec<_>, Vec<_>) = state.devices.iter().partition(|d| d.paired);
        if !mine.is_empty() {
            let mut list = div().flex().flex_col().gap_1().max_w(px(560.));
            for device in mine {
                list = list.child(self.row(device, &theme, cx));
            }
            page = page.child(section("My devices", None, list));
        }
        let mut list = div().flex().flex_col().gap_1().max_w(px(560.));
        if nearby.is_empty() {
            list = list.child(if self.scanning {
                pending("bt-scanning", "Looking for devices…", &theme)
            } else {
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("No devices nearby. Put the device in pairing mode, then look again.")
                    .into_any_element()
            });
        }
        for device in nearby {
            list = list.child(self.row(device, &theme, cx));
        }
        let rescan = (!self.scanning).then(|| {
            icon_button("bt-scan", "arrows-rotate", &theme)
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                .into_any_element()
        });
        page.child(section("Nearby devices", rescan, list)).into_any_element()
    }
}
