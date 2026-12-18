use std::time::Duration;

use api::{Alert, Alerts as List, ApiError};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use crate::{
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
}

impl Alerts {
    pub fn new(cx: &mut Context<Self>) -> Self {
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
        action: impl AsyncFnOnce(api::Api) -> Result<Option<String>, ApiError> + 'static,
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
                    Ok(saved) => {
                        this.tested = tested;
                        if let Some(saved) = saved {
                            this.webhook.update(cx, |input, cx| input.set_value(&saved, cx));
                            this.saved = Some(saved);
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
            } else {
                api.set_alert_webhook(&url).await?;
            }
            Ok(Some(url))
        });
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let url = self.webhook.read(cx).value().trim().to_owned();
        self.run(cx, true, async move |api| {
            api.test_alert_webhook((!url.is_empty()).then_some(url.as_str()))
                .await?;
            Ok(None)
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
                    .child("When something needs attention, innatical OS posts it to this address as JSON. Slack and Discord webhooks accept it as is."),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.webhook.clone()))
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
