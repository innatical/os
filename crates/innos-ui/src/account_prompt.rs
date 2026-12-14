use api::{AccountView, ApiError};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    dialog,
    errors::error_text,
    input::TextInput,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Size, Variant, button, icon},
};

pub fn check(cx: &mut App) {
    let api = cx.global::<Session>().api.clone();
    cx.spawn(async move |cx| {
        let (Ok(status), Ok(view)) = futures::join!(api.status(), api.account()) else {
            return;
        };
        if view.user.is_some() || status.user.is_none() {
            return;
        }
        let local = status.mode == "local";
        cx.update(|cx| {
            let prompt = cx.new(|cx| AccountPrompt::new(view, local, cx));
            dialog::show(prompt, cx);
        });
    })
    .detach();
}

pub struct AccountPrompt {
    view: AccountView,
    local: bool,
    picked: Option<String>,
    name: Entity<TextInput>,
    password: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
}

impl AccountPrompt {
    fn new(view: AccountView, local: bool, cx: &mut Context<Self>) -> Self {
        let suggested = view.suggested.clone();
        let name = cx.new(|cx| {
            let mut input = TextInput::new(cx).placeholder("Account name");
            input.set_value(suggested, cx);
            input
        });
        let placeholder = if view.has_password {
            "Your sign-in password"
        } else {
            "Choose a sign-in password"
        };
        let password = cx.new(|cx| TextInput::new(cx).placeholder(placeholder).secret());
        for input in [&name, &password] {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
            let this = cx.entity().downgrade();
            input.update(cx, |input, _| {
                input.on_submit(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.submit(cx));
                })
            });
        }
        Self {
            picked: view.accounts.first().map(|a| a.name.clone()),
            view,
            local,
            name,
            password,
            pending: false,
            problem: None,
        }
    }

    fn creating(&self) -> bool {
        self.local || self.picked.is_none()
    }

    fn ready(&self, cx: &App) -> bool {
        let name = self.name.read(cx).value().trim();
        let password = self.password.read(cx).value();
        let least = if self.view.has_password { 1 } else { 12 };
        (!self.creating() || self.local || !name.is_empty())
            && (!self.local || password.chars().count() >= least)
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.pending || !self.ready(cx) {
            return;
        }
        let create = self.creating();
        let name = match &self.picked {
            Some(name) if !create => name.clone(),
            _ => self.name.read(cx).value().trim().to_ascii_lowercase(),
        };
        let password = self
            .local
            .then(|| self.password.read(cx).value().to_owned());
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result: Result<_, ApiError> =
                api.set_account(&name, create, password.as_deref()).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(_) => dialog::close(cx),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn row(
        &self,
        glyph: &'static str,
        title: String,
        detail: Option<String>,
        pick: Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = SharedString::from(format!("account-{}", pick.as_deref().unwrap_or("\0new")));
        let on = self.picked == pick;
        let hover = theme.foreground.alpha(0.2);
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .rounded_2xl()
            .border_1()
            .border_color(if on {
                theme.primary
            } else {
                theme.foreground.alpha(0.1)
            })
            .when(!on, |el| el.hover(move |s| s.border_color(hover)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.picked = pick.clone();
                cx.notify();
            }))
            .child(icon(glyph).size(px(16.)).flex_none().text_color(theme.mist))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .children(detail.map(|d| {
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(d)
                    })),
            )
            .into_any_element()
    }
}

impl Render for AccountPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut body = div().flex().flex_col().gap_2();
        let (title, about) = if self.local {
            (
                "Finish setting up your account".to_owned(),
                format!(
                    "This makes your {} account on the server, where your files live.",
                    self.view.suggested
                ),
            )
        } else if self.view.accounts.is_empty() {
            (
                "Name your account".to_owned(),
                "Your files live in this account on the server.".to_owned(),
            )
        } else {
            (
                "Which account is yours?".to_owned(),
                "Your files live in this account on the server.".to_owned(),
            )
        };
        if self.local {
            let about = if self.view.has_password {
                "Your account on the server gets the same password."
            } else {
                "At least 12 characters. You'll sign in with it, and your account on the server gets it too."
            };
            body = body
                .child(self.password.clone())
                .child(div().text_size(px(14.)).text_color(theme.mist).child(about));
        } else {
            for account in self.view.accounts.clone() {
                let detail = (!account.full_name.is_empty() && account.full_name != account.name)
                    .then(|| account.full_name.clone());
                body = body.child(self.row(
                    "user",
                    account.name.clone(),
                    detail,
                    Some(account.name),
                    &theme,
                    cx,
                ));
            }
            if self.view.accounts.is_empty() {
                body = body.child(self.name.clone());
            } else {
                body = body.child(self.row("plus", "New account".into(), None, None, &theme, cx));
                if self.creating() {
                    body = body.child(div().pt_2().child(self.name.clone()));
                }
            }
        }
        let ready = self.ready(cx) && !self.pending;
        dialog::card(528., &theme)
            .child(dialog::header(title, about, &theme))
            .child(body)
            .children(self.problem.clone().map(|p| problem(p, &theme)))
            .child(dialog::footer([
                button(
                    "account-later",
                    "Not now",
                    Variant::Outline,
                    Size::Default,
                    &theme,
                )
                .on_click(|_, _, cx| dialog::close(cx))
                .into_any_element(),
                button(
                    "account-continue",
                    "Continue",
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .when(!ready, |el| el.opacity(0.5))
                .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
                .into_any_element(),
            ]))
    }
}
