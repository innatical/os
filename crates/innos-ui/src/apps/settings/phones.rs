use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Window, div, px,
};
use innos_desktop_protocol::{Phone, Phones as Paired};
use serde_json::{Value, json};

use super::kit::{TEXT, action, ask, card, fitted, line, nothing, quiet};
use crate::{
    dialog,
    parts::{pending, problem, qr, section},
    theme::Theme,
    widgets::icon,
};

pub struct Phones {
    paired: Option<Paired>,
    problem: Option<SharedString>,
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
            if this.pairing() {
                crate::compositor::send(json!({ "type": "pair_phone", "on": false }), cx);
            }
        })
        .detach();
        let mut this = Self { paired: None, problem: None };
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

    fn pair(&mut self, on: bool, cx: &mut Context<Self>) {
        self.tell(json!({ "type": "pair_phone", "on": on }), cx);
    }

    /// Stops showing the code when the page is left.
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        if self.pairing() {
            self.pair(false, cx);
        }
    }

    fn row(&self, phone: &Phone, first: bool, last: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (id, name) = (phone.id.clone(), phone.name.clone());
        let tint = if phone.connected { theme.primary } else { theme.foreground };
        let forget = action(SharedString::from(format!("phone-forget-{id}")), "Forget", theme).on_click(cx.listener(
            move |_, _, _, cx| {
                let (this, id) = (cx.entity().downgrade(), id.clone());
                dialog::confirm(
                    format!("Forget {name}?"),
                    "You'll have to pair it again to use it.",
                    "Forget",
                    move |_, cx| {
                        let forget = json!({ "type": "forget_phone", "id": id });
                        let _ = this.update(cx, |this, cx| this.tell(forget, cx));
                    },
                    cx,
                );
            },
        ));
        fitted(line(), first, last)
            .child(icon("mobile").size_4().flex_none().text_color(tint))
            .child(div().flex_1().min_w(px(TEXT)).truncate().font_weight(FontWeight::MEDIUM).child(phone.name.clone()))
            .children(phone.connected.then(|| quiet("Connected", theme)))
            .child(forget)
            .into_any_element()
    }

    fn code(&self, code: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let cancel = action("phone-cancel", "Cancel", theme).on_click(cx.listener(|this, _, _, cx| this.pair(false, cx)));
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
        let page = page.children(paired.code.as_deref().map(|code| self.code(code, &theme, cx)));
        let pair = paired.code.is_none().then(|| {
            action("phone-pair", "Pair a phone", &theme)
                .on_click(cx.listener(|this, _, _, cx| this.pair(true, cx)))
                .into_any_element()
        });
        let most = paired.phones.len();
        let list = match most {
            0 if paired.code.is_some() => return page.into_any_element(),
            0 => nothing("mobile", "No phones paired", &theme),
            _ => {
                let rows = paired.phones.iter().enumerate();
                card(rows.map(|(i, p)| self.row(p, i == 0, i + 1 == most, &theme, cx)).collect(), &theme)
            }
        };
        page.child(section("My phones", pair, list)).into_any_element()
    }
}
