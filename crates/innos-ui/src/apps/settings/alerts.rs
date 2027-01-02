use std::time::Duration;

use api::{Alert, Alerts as List, ApiError};
use gpui::{
    AnyElement, AppContext, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{AMBER, action, card, item, line, moment, named, nothing, once, quiet};
use crate::{
    color::Color,
    dialog,
    errors::error_text,
    parts::{pending, problem, section},
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

pub struct Alerts {
    list: Option<Result<List, ApiError>>,
    saved: Option<String>,
    problem: Option<SharedString>,
    tested: bool,
    pending: bool,
    webhook: Entity<TextInput>,
    signed: bool,
    secret: Option<String>,
}

#[derive(Default)]
struct Done {
    saved: Option<String>,
    secret: Option<String>,
    removed: bool,
}

impl Alerts {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["alerts"], cx, |this, cx| this.refresh(cx));
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(15)).await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            list: None,
            saved: None,
            problem: None,
            tested: false,
            pending: false,
            webhook: cx.new(|cx| TextInput::new(cx).placeholder("https://…")),
            signed: false,
            secret: None,
        };
        this.refresh(cx);
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let found = api.alert_webhook().await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(found) = found {
                    let url = found.url.unwrap_or_default();
                    this.webhook.update(cx, |input, cx| input.set_value(&url, cx));
                    this.saved = Some(url);
                    this.signed = found.signed;
                    cx.notify();
                }
            });
        })
        .detach();
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let list = api.alerts().await;
            let _ = this.update(cx, |this, cx| {
                this.list = Some(list);
                cx.notify();
            });
        })
        .detach();
    }

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        tested: bool,
        action: impl AsyncFnOnce(api::Api) -> Result<Done, ApiError> + 'static,
    ) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.problem = None;
        self.tested = false;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let result = action(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(done) => {
                        this.tested = tested;
                        if let Some(saved) = done.saved {
                            this.webhook.update(cx, |input, cx| input.set_value(&saved, cx));
                            this.saved = Some(saved);
                        }
                        if done.removed {
                            this.signed = false;
                            this.secret = None;
                        }
                        if let Some(secret) = done.secret {
                            this.signed = true;
                            this.secret = Some(secret);
                        }
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let url = self.webhook.read(cx).value().trim().to_owned();
        self.run(cx, false, async move |api| {
            if url.is_empty() {
                api.remove_alert_webhook().await?;
                return Ok(Done {
                    saved: Some(url),
                    removed: true,
                    ..Done::default()
                });
            }
            let made = api.set_alert_webhook(&url).await?;
            Ok(Done {
                saved: Some(url),
                secret: made.secret,
                ..Done::default()
            })
        });
    }

    fn rotate(&mut self, cx: &mut Context<Self>) {
        self.run(cx, false, async move |api| {
            let made = api.rotate_alert_webhook_secret().await?;
            Ok(Done {
                secret: made.secret,
                ..Done::default()
            })
        });
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let url = self.webhook.read(cx).value().trim().to_owned();
        self.run(cx, true, async move |api| {
            api.test_alert_webhook((!url.is_empty()).then_some(url.as_str()))
                .await?;
            Ok(Done::default())
        });
    }

    fn dismiss(&mut self, alert: &Alert, cx: &mut Context<Self>) {
        let (server, id) = (alert.server_id.clone(), alert.id.clone());
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let _ = api.dismiss_alert(&server, &id).await;
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        })
        .detach();
    }

    fn webhook(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let typed = self.webhook.read(cx).value().trim().to_owned();
        let changed = self.saved.as_deref().is_some_and(|saved| saved != typed);
        let save = button("alerts-save", "Save", Variant::Primary, Size::Default, theme)
            .disabled(self.pending || !changed)
            .on_click(cx.listener(|this, _, _, cx| this.save(cx)));
        let test = button(
            "alerts-test",
            if self.tested { "Sent" } else { "Send a test" },
            Variant::Outline,
            Size::Default,
            theme,
        )
        .disabled(self.pending || typed.is_empty())
        .on_click(cx.listener(|this, _, _, cx| this.test(cx)));
        let mut rows = vec![
            line()
                .gap_x_2()
                .child(div().flex_1().min_w(px(240.)).child(self.webhook.clone()))
                .child(test)
                .when(changed, |el| el.child(save))
                .into_any_element(),
        ];
        if self.signed && self.saved.as_deref().is_some_and(|saved| !saved.is_empty()) {
            let rotate = action("alerts-rotate", "New secret", theme)
                .disabled(self.pending)
                .on_click(cx.listener(|_, _, _, cx| {
                    let this = cx.entity().downgrade();
                    dialog::confirm(
                        "Make a new signing secret?",
                        "The current one stops working right away.",
                        "New secret",
                        move |_, cx| {
                            let _ = this.update(cx, |this, cx| this.rotate(cx));
                        },
                        cx,
                    );
                }));
            rows.push(item("Signing secret", None, rotate, theme));
        }
        let secret = self.secret.clone().map(|secret| {
            once("alerts-copy-secret", "Copy this signing secret now. It won't be shown again.", secret, theme, cx)
        });
        div().flex().flex_col().gap_3().children(secret).child(card(rows, theme)).into_any_element()
    }

    fn row(&self, alert: &Alert, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let active = alert.active() && !alert.event();
        let color = match alert.severity.as_str() {
            "bad" if active => theme.destructive,
            _ if active => Color::hex(AMBER),
            _ => theme.mist,
        };
        let mut detail = Vec::new();
        if !alert.server_name.is_empty() {
            detail.push(alert.server_name.clone());
        }
        detail.push(match alert.resolved_at.filter(|_| !alert.event()) {
            Some(resolved) => format!("fixed {}", moment(resolved * 1000)),
            None => moment(alert.raised_at * 1000),
        });
        let text = Some(alert.text.clone()).filter(|text| active && !text.is_empty());
        let dismiss = alert.clone();
        let glyph = match (active, alert.event()) {
            (true, _) => "triangle-exclamation",
            (false, true) => "circle-exclamation",
            (false, false) => "circle-check",
        };
        line()
            .gap_x_3()
            .child(icon(glyph).size_4().flex_none().text_color(color))
            .child(
                named(alert.title.clone(), text.map(SharedString::from), theme)
                    .child(quiet(detail.join(", "), theme)),
            )
            .when(alert.dismissed_at.is_none(), |el| {
                el.child(
                    action(SharedString::from(format!("alert-{}", alert.id)), "Dismiss", theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.dismiss(&dismiss, cx))),
                )
            })
            .into_any_element()
    }

    fn list(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let list = match &self.list {
            None => return pending("alerts-loading", "Loading alerts…", theme),
            Some(Err(error)) => return problem(error_text(error), theme).into_any_element(),
            Some(Ok(list)) => list.clone(),
        };
        let mut body = div().flex().flex_col().gap_3();
        if !list.unreachable.is_empty() {
            body = body.child(problem(
                format!("Couldn't reach {}, so its alerts aren't shown.", list.unreachable.join(", ")),
                theme,
            ));
        }
        let shown: Vec<&Alert> = list
            .alerts
            .iter()
            .filter(|a| a.dismissed_at.is_none())
            .take(50)
            .collect();
        if shown.is_empty() {
            return body.child(nothing("circle-check", "Nothing needs attention", theme)).into_any_element();
        }
        let rows = shown.into_iter().map(|alert| self.row(alert, theme, cx)).collect();
        body.child(card(rows, theme)).into_any_element()
    }
}

impl Render for Alerts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(self.list(&theme, cx))
            .child(section("Send alerts to a webhook", None, self.webhook(&theme, cx)))
    }
}
