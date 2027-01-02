use api::{ApiError, Bluetooth as State, BluetoothDevice};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{TEXT, action as outlined, card, fitted, item, line, nothing, quiet};
use crate::{
    dialog,
    errors::error_text,
    parts::{pending, problem, section},
    session::Session,
    theme::Theme,
    widgets::{icon, icon_button, switch},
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

    fn list(&self, devices: &[&BluetoothDevice], theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let most = devices.len();
        let rows = devices.iter().enumerate().map(|(i, d)| self.row(d, i == 0, i + 1 == most, theme, cx)).collect();
        card(rows, theme)
    }

    fn row(&self, device: &BluetoothDevice, first: bool, last: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let address = device.address.clone();
        let busy = self.busy.as_deref() == Some(address.as_str());
        let status = match (busy, device.paired, device.connected) {
            (true, false, _) => Some("Pairing…"),
            (true, true, _) => Some("Working…"),
            (false, _, true) => Some("Connected"),
            _ => None,
        };
        let hover = theme.hover;
        let mut actions = div()
            .flex()
            .items_center()
            .gap_2()
            .children(status.map(|s| quiet(s, theme).mr_2()));
        if device.paired && !busy {
            let (label, action) = if device.connected { ("Disconnect", "disconnect") } else { ("Connect", "connect") };
            let (toggle, forget, name) = (address.clone(), address.clone(), device.name.clone());
            actions = actions
                .child(
                    outlined(SharedString::from(format!("bt-{action}-{address}")), label, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.device(action, toggle.clone(), cx))),
                )
                .child(
                    outlined(SharedString::from(format!("bt-forget-{address}")), "Forget", theme)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let (this, address) = (cx.entity().downgrade(), forget.clone());
                            dialog::confirm(
                                format!("Forget {name}?"),
                                "You'll have to pair it again to use it.",
                                "Forget",
                                move |_, cx| {
                                    let _ = this.update(cx, |this, cx| this.device("forget", address.clone(), cx));
                                },
                                cx,
                            );
                        })),
                );
        }
        let pair = address.clone();
        fitted(line().id(SharedString::from(format!("bt-{address}"))), first, last)
            .when(!device.paired && !busy, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.device("pair", pair.clone(), cx)))
            })
            .child(icon(glyph(&device.kind)).size_4().flex_none().text_color(if device.connected { theme.primary } else { theme.foreground }))
            .child(div().flex_1().min_w(px(TEXT)).truncate().font_weight(FontWeight::MEDIUM).child(device.name.clone()))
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
            return nothing("bluetooth", "This computer doesn't have Bluetooth", &theme).into_any_element();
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
            .child(card(vec![item("Bluetooth", None, toggle, &theme)], &theme));
        if !on {
            return page.into_any_element();
        }
        let (mine, nearby): (Vec<_>, Vec<_>) = state.devices.iter().partition(|d| d.paired);
        if !mine.is_empty() {
            page = page.child(section("My devices", None, self.list(&mine, &theme, cx)));
        }
        let list = match (nearby.is_empty(), self.scanning) {
            (false, _) => self.list(&nearby, &theme, cx),
            (true, true) => {
                let row = line().child(pending("bt-scanning", "Looking for devices…", &theme));
                card(vec![row.into_any_element()], &theme)
            }
            (true, false) => nothing("bluetooth", "Nothing found. Is the device in pairing mode?", &theme),
        };
        let rescan = (!self.scanning).then(|| {
            icon_button("bt-scan", "arrows-rotate", &theme)
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                .into_any_element()
        });
        page.child(section("Nearby devices", rescan, list)).into_any_element()
    }
}
