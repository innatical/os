use std::time::Duration;

use api::{Api, ApiError, CloudAccount, CloudSignIn};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px,
};

use super::Settings;
use crate::{
    DISPLAY, dialog,
    errors::error_text,
    parts::{pending, problem, qr},
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button},
};

pub struct Account {
    view: Option<Result<CloudAccount, ApiError>>,
    pending: bool,
    problem: Option<SharedString>,
    poll: Option<Task<()>>,
}

fn message(error: &ApiError) -> String {
    match error.code.as_str() {
        "innatical_unreachable" => "Couldn't reach innatical. Check your internet connection.".into(),
        _ => error_text(error),
    }
}

impl Account {
    pub fn new(cx: &mut Context<Self>) -> Self {
        crate::sync::on(&["cloud"], cx, |this, cx| this.refresh(cx));
        let mut this = Self {
            view: None,
            pending: false,
            problem: None,
            poll: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let view = api.cloud_account().await;
            let _ = this.update(cx, |this, cx| {
                this.view = Some(view);
                this.watch(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn waiting(&self) -> bool {
        matches!(&self.view, Some(Ok(view)) if view.sign_in.as_ref().is_some_and(|s| s.status == "pending"))
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        if !self.waiting() || self.poll.is_some() {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                crate::poll::wait(Duration::from_secs(2), cx).await;
                let view = api.cloud_account().await;
                let Ok(more) = this.update(cx, |this, cx| {
                    match view {
                        Ok(view) => this.view = Some(Ok(view)),
                        Err(error) if error.signed_out() => this.view = Some(Err(error)),
                        Err(_) => {}
                    }
                    cx.notify();
                    this.waiting()
                }) else {
                    return;
                };
                if !more {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| this.poll = None);
        }));
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(Api) -> Result<CloudAccount, ApiError> + 'static,
    ) {
        if self.pending {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(view) => {
                        this.view = Some(Ok(view));
                        this.watch(cx);
                    }
                    Err(error) => this.problem = Some(message(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sign_in(&mut self, cx: &mut Context<Self>) {
        self.act(cx, async |api| api.cloud_sign_in().await);
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.act(cx, async |api| {
            api.cancel_cloud_sign_in().await?;
            api.cloud_account().await
        });
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.act(cx, async |api| {
            api.cloud_sign_out().await?;
            api.cloud_account().await
        });
    }

    fn outline(&self, id: &'static str, label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        button(id, label, Variant::Ghost, Size::Default, theme)
            .border_1()
            .border_color(theme.border)
            .when(self.pending, |el| el.opacity(0.5))
    }

    fn signing_in(&self, sign_in: &CloudSignIn, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let cancel = self
            .outline("cloud-cancel", "Cancel", theme)
            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)));
        let ended = match sign_in.status.as_str() {
            "pending" => None,
            "denied" => Some("The sign-in was declined."),
            "expired" => Some("The code expired before it was used."),
            _ => Some("Couldn't finish signing in."),
        };
        if let Some(ended) = ended {
            let again = button("cloud-again", "Try again", Variant::Primary, Size::Default, theme)
                .when(self.pending, |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx)));
            return div()
                .flex()
                .flex_col()
                .gap_4()
                .child(problem(ended, theme))
                .child(div().flex().gap_2().child(again).child(cancel))
                .into_any_element();
        }
        let target = sign_in
            .verification_uri_complete
            .as_deref()
            .unwrap_or(&sign_in.verification_uri);
        let label = |text: &'static str| div().text_size(px(14.)).text_color(theme.mist).child(text);
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_5()
                    .child(qr(target, 144., theme))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .min_w_0()
                            .child(
                                div()
                                    .child(label("Code"))
                                    .child(div().font_family(DISPLAY).text_size(px(30.)).child(sign_in.user_code.clone())),
                            )
                            .child(
                                div()
                                    .child(label("Go to"))
                                    .child(div().text_size(px(14.)).child(sign_in.verification_uri.clone())),
                            ),
                    ),
            )
            .child(label("Enter the code on that page, or scan the QR code with your phone."))
            .child(div().flex().child(cancel))
            .into_any_element()
    }
}

impl Render for Account {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let page = div()
            .flex()
            .flex_col()
            .gap_5()
            .children(self.problem.clone().map(|p| problem(p, &theme)));
        let view = match &self.view {
            None => return page.child(pending("cloud-loading", "Checking your account…", &theme)).into_any_element(),
            Some(Err(error)) => return page.child(problem(message(error), &theme)).into_any_element(),
            Some(Ok(view)) => view.clone(),
        };
        if let Some(account) = view.account {
            let this = cx.entity().downgrade();
            let out = self.outline("cloud-sign-out", "Sign out", &theme).on_click(move |_, _, cx| {
                let this = this.clone();
                dialog::confirm(
                    "Sign out of innaticalID?",
                    "This computer stops using your innaticalID until you sign in again.",
                    "Sign out",
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.sign_out(cx));
                    },
                    cx,
                );
            });
            let (title, detail) = if account.name.is_empty() || account.name == account.email {
                (account.email, "Signed in to innaticalID".to_owned())
            } else {
                (account.name, account.email)
            };
            return page
                .child(Settings::row(title, detail, out, &theme))
                .into_any_element();
        }
        if let Some(sign_in) = &view.sign_in {
            return page.child(self.signing_in(sign_in, &theme, cx)).into_any_element();
        }
        let start = button("cloud-sign-in", "Sign in", Variant::Primary, Size::Default, &theme)
            .when(self.pending, |el| el.opacity(0.5))
            .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx)));
        page.child(Settings::row(
            "innaticalID",
            "Sign in to connect this computer to your innaticalID.",
            start,
            &theme,
        ))
        .into_any_element()
    }
}
