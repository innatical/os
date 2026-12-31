use std::time::Duration;

use api::{Alert, Alerts as List, ApiError};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, FontWeight, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    errors::error_text,
    format::when,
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
    copied: bool,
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
            copied: false,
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
                            this.copied = false;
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
        let test = button("alerts-test", "Send a test", Variant::Ghost, Size::Default, theme)
            .border_1()
            .border_color(theme.border)
            .disabled(self.pending || typed.is_empty())
            .on_click(cx.listener(|this, _, _, cx| this.test(cx)));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(px(560.))
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("When something needs attention, innaticalOS posts it to this address. Slack and Discord webhooks work, and anything else gets JSON."),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w(px(240.)).child(self.webhook.clone()))
                    .child(test)
                    .child(save),
            )
            .when(self.tested, |el| {
                el.child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme.primary)
                        .child("The test went through."),
                )
            })
            .child(self.signing(theme, cx))
            .into_any_element()
    }

    fn signing(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if let Some(secret) = self.secret.clone() {
            let copy = secret.clone();
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .rounded_2xl()
                .border_1()
                .border_color(theme.primary.alpha(0.4))
                .bg(theme.primary.alpha(0.05))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Copy this signing secret now. It won't be shown again."),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .px_3()
                                .py_2()
                                .rounded_xl()
                                .bg(theme.background.alpha(0.6))
                                .font_family(MONO)
                                .text_size(px(14.))
                                .child(secret),
                        )
                        .child(
                            button("alerts-copy-secret", "", Variant::Outline, Size::Default, theme)
                                .child(icon("copy").size(px(14.)).text_color(theme.foreground))
                                .child(if self.copied { "Copied" } else { "Copy" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                    this.copied = true;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child("Each request carries an X-Innos-Signature header, an HMAC-SHA256 of the X-Innos-Timestamp header, a dot and the body, so the receiver can check it came from this server."),
                )
                .into_any_element();
        }
        if !self.signed || self.saved.as_deref().is_none_or(str::is_empty) {
            return div().into_any_element();
        }
        let rotate = button("alerts-rotate", "Rotate secret", Variant::Ghost, Size::Default, theme)
            .border_1()
            .border_color(theme.border)
            .disabled(self.pending)
            .on_click(cx.listener(|this, _, _, cx| this.rotate(cx)));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(240.))
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("Requests are signed with a secret that was shown once. Rotate it to get a new one; the old one stops working right away."),
            )
            .child(rotate)
            .into_any_element()
    }

    fn row(&self, alert: &Alert, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let active = alert.active() && !alert.event();
        let color = match alert.severity.as_str() {
            "bad" if active => theme.destructive,
            _ => theme.mist,
        };
        let mut detail = vec![when(alert.raised_at * 1000)];
        if !alert.server_name.is_empty() {
            detail.push(alert.server_name.clone());
        }
        if let Some(resolved) = alert.resolved_at.filter(|_| !alert.event()) {
            detail.push(format!("fixed {}", when(resolved * 1000).to_lowercase()));
        }
        let dismiss = alert.clone();
        div()
            .flex()
            .items_start()
            .gap_3()
            .when(!active, |el| el.opacity(0.7))
            .child(
                icon(if active { "triangle-exclamation" } else { "circle-exclamation" })
                    .size(px(14.))
                    .mt(px(3.))
                    .flex_none()
                    .text_color(color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(alert.title.clone()))
                    .when(!alert.text.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .child(alert.text.clone()),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(theme.mist)
                            .child(detail.join(" · ")),
                    ),
            )
            .when(alert.dismissed_at.is_none(), |el| {
                el.child(
                    button(
                        SharedString::from(format!("alert-{}", alert.id)),
                        "Dismiss",
                        Variant::Ghost,
                        Size::Default,
                        theme,
                    )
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
        let mut body = div().flex().flex_col().gap_4();
        if !list.unreachable.is_empty() {
            body = body.child(
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(format!("Couldn't reach {}, so its alerts aren't shown.", list.unreachable.join(", "))),
            );
        }
        let shown: Vec<&Alert> = list
            .alerts
            .iter()
            .filter(|a| a.dismissed_at.is_none())
            .take(50)
            .collect();
        if shown.is_empty() {
            body = body.child(
                div()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child("Nothing needs attention."),
            );
        }
        for alert in shown {
            body = body.child(self.row(alert, theme, cx));
        }
        body.into_any_element()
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
            .child(section("Webhook", None, self.webhook(&theme, cx)))
            .child(section("Recent", None, self.list(&theme, cx)))
    }
}
