use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use innos_desktop_protocol::{Phone, Phones as Paired};
use serde_json::{Value, json};

use super::kit::{TEXT, action, ask, card, fitted, item, line, moment, named, nothing, quiet};
use crate::{
    dialog,
    parts::{pending, problem, qr, section},
    theme::Theme,
    widgets::{Disable, icon, switch},
};

pub struct Phones {
    paired: Option<Paired>,
    problem: Option<SharedString>,
    /// Whether the desktop is asking for the person's password.
    confirming: bool,
    /// The key and name of a phone that was forgotten and is still signed in to the person's innaticalID.
    signed_in: Option<(String, String)>,
    signing_out: bool,
}

impl Phones {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::compositor::listen(cx, |this, event, cx| {
            if event["type"] == "phones"
                && let Ok(paired) = serde_json::from_value(event.clone())
            {
                this.paired = Some(paired);
                cx.notify();
            }
        });
        cx.on_release(|this, cx| {
            if this.pairing() || this.confirming {
                crate::compositor::send(json!({ "type": "pair_phone", "on": false }), cx);
            }
        })
        .detach();
        let mut this = Self {
            paired: None,
            problem: None,
            confirming: false,
            signed_in: None,
            signing_out: false,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        ask(json!({ "type": "phones" }), cx, |this, paired: Result<Paired, String>, _| match paired {
            Ok(paired) => this.paired = Some(paired),
            Err(error) => this.problem = Some(error.into()),
        });
    }

    fn pairing(&self) -> bool {
        self.paired.as_ref().is_some_and(|p| p.code.is_some())
    }

    fn tell(&mut self, request: Value, cx: &mut Context<Self>) {
        self.problem = None;
        ask(request, cx, |this, done: Result<Value, String>, _| {
            this.problem = done.err().map(Into::into);
        });
    }

    /// The desktop asks for the person's password before there's a code.
    fn pair(&mut self, cx: &mut Context<Self>) {
        if self.confirming {
            return;
        }
        (self.confirming, self.problem) = (true, None);
        ask(json!({ "type": "pair_phone", "on": true }), cx, |this, done: Result<bool, String>, _| {
            this.confirming = false;
            if done.is_err() {
                this.problem = Some("A code couldn't be shown. Try again.".into());
            }
        });
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.tell(json!({ "type": "pair_phone", "on": false }), cx);
    }

    /// Stops showing the code when the page is left.
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        self.signed_in = None;
        if self.pairing() || self.confirming {
            self.stop(cx);
        }
    }

    fn forget(&mut self, phone: Phone, cx: &mut Context<Self>) {
        self.problem = None;
        ask(json!({ "type": "forget_phone", "id": phone.id }), cx, move |this, done: Result<Value, String>, _| match done {
            Ok(_) => this.signed_in = (phone.account && !phone.key.is_empty()).then_some((phone.key, phone.name)),
            Err(error) => this.problem = Some(error.into()),
        });
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        let Some((key, _)) = self.signed_in.clone().filter(|_| !self.signing_out) else {
            return;
        };
        (self.signing_out, self.problem) = (true, None);
        ask(json!({ "type": "sign_out_phone", "key": key }), cx, |this, done: Result<Value, String>, _| {
            this.signing_out = false;
            match done {
                Ok(_) => this.signed_in = None,
                Err(_) => {
                    this.problem = Some("The phone couldn't be signed out. Check your internet connection, then try again.".into())
                }
            }
        });
        cx.notify();
    }

    fn row(&self, phone: &Phone, first: bool, last: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = phone.id.clone();
        let tint = if phone.connected { theme.primary } else { theme.foreground };
        let forget = {
            let phone = phone.clone();
            action(SharedString::from(format!("phone-forget-{id}")), "Forget", theme).on_click(cx.listener(move |_, _, _, cx| {
                let (this, phone) = (cx.entity().downgrade(), phone.clone());
                dialog::confirm(
                    format!("Forget {}?", phone.name),
                    "You'll have to pair it again to use it.",
                    "Forget",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.forget(phone.clone(), cx));
                    },
                    cx,
                );
            }))
        };
        let reads = phone.reads == Some(true);
        let clipboard = switch(SharedString::from(format!("phone-reads-{id}")), reads, false, theme).on_click(cx.listener(
            move |this, _, _, cx| this.tell(json!({ "type": "allow_phone", "id": id, "reads": !reads }), cx),
        ));
        let detail = match phone.read_at {
            _ if phone.asking => Some("Wants to read what you copy".into()),
            Some(at) => Some(format!("Read what you copied {}", moment(at * 1000)).into()),
            None => phone.connected.then(|| "Connected".into()),
        };
        fitted(line(), first, last)
            .child(icon("mobile").size_4().flex_none().text_color(tint))
            .child(named(phone.name.clone(), detail, theme))
            .child(div().flex().items_center().gap_2().child(quiet("Clipboard", theme)).child(clipboard))
            .child(forget)
            .into_any_element()
    }

    fn code(&self, code: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let cancel = action("phone-cancel", "Cancel", theme).on_click(cx.listener(|this, _, _, cx| this.stop(cx)));
        let shown = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_6()
            .p_6()
            .child(qr(code, 220., theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_4()
                    .flex_1()
                    .min_w(px(TEXT))
                    .child(div().font_weight(FontWeight::MEDIUM).child("Scan this with the innatical app"))
                    .child(div().text_size(px(14.)).text_color(theme.mist).child("The phone has to be on the same network."))
                    .child(cancel),
            );
        section("Pair a phone", None, card(vec![shown.into_any_element()], theme)).into_any_element()
    }

    fn still_signed_in(&self, name: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let sign_out = action("phone-sign-out", "Sign it out", theme)
            .disabled(self.signing_out)
            .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx)));
        let keep = action("phone-stay", "Keep", theme).on_click(cx.listener(|this, _, _, cx| {
            this.signed_in = None;
            cx.notify();
        }));
        let choices = div().flex().gap_2().child(sign_out).child(keep);
        let text = format!("{name} is still signed in to your innaticalID");
        card(vec![item(text, None, choices, theme)], theme).into_any_element()
    }
}

impl Render for Phones {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let page = div().flex().flex_col().gap_8().children(self.problem.clone().map(|p| problem(p, &theme)));
        let Some(paired) = self.paired.clone() else {
            return match self.problem {
                Some(_) => page.into_any_element(),
                None => pending("phones-loading", "Checking phones…", &theme),
            };
        };
        let top = paired.code.as_deref().map(|code| self.code(code, &theme, cx));
        let busy = top.is_some();
        let offer = self.signed_in.clone().map(|(_, name)| self.still_signed_in(&name, &theme, cx));
        let page = page.children(top).children(offer);
        let pair = (!busy).then(|| {
            action("phone-pair", "Pair a phone", &theme)
                .disabled(self.confirming)
                .on_click(cx.listener(|this, _, _, cx| this.pair(cx)))
                .into_any_element()
        });
        let most = paired.phones.len();
        let list = match most {
            0 if busy => return page.into_any_element(),
            0 => nothing("mobile", "No phones paired", &theme),
            _ => {
                let rows = paired.phones.iter().enumerate();
                card(rows.map(|(i, p)| self.row(p, i == 0, i + 1 == most, &theme, cx)).collect(), &theme)
            }
        };
        page.child(section("My phones", pair, list)).into_any_element()
    }
}
