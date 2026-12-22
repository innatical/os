use std::rc::Rc;

use gpui::{
    App, AppContext, Context, Entity, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    DISPLAY,
    backdrop::{backdrop, wordmark},
    errors::{error_text, innatical_id_error},
    session::{Browser, Session},
    theme::Theme,
    widgets::{Size, TextInput, Variant, button, icon},
};

type SignedIn = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct SignIn {
    username: Entity<TextInput>,
    password: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    host: SharedString,
    on_signed_in: SignedIn,
    focused: bool,
    innatical_id: bool,
}

impl SignIn {
    pub fn new(
        host: SharedString,
        on_signed_in: impl Fn(String, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let username = cx.new(TextInput::new);
        let password = cx.new(|cx| TextInput::new(cx).secret());
        let this = cx.entity().downgrade();
        for input in [&username, &password] {
            let this = this.clone();
            input.update(cx, |input, _| {
                input.on_submit(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.submit(window, cx));
                })
            });
        }
        let (first, second) = (username.downgrade(), password.downgrade());
        username.update(cx, |input, _| {
            let second = second.clone();
            input.on_tab(move |_, window, cx| {
                if let Some(next) = second.upgrade() {
                    let focus = next.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                }
            })
        });
        password.update(cx, |input, _| {
            input.on_tab(move |_, window, cx| {
                if let Some(next) = first.upgrade() {
                    let focus = next.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                }
            })
        });
        if cx.has_global::<Browser>() {
            let api = cx.global::<Session>().api.clone();
            cx.spawn(async move |this, cx| {
                let available = api.innatical_id_available().await;
                let _ = this.update(cx, |this, cx| {
                    this.innatical_id = available;
                    cx.notify();
                });
            })
            .detach();
        }
        let problem = match crate::session::innatical_id_return(cx) {
            Some(Err(code)) => Some(innatical_id_error(&code).into()),
            _ => None,
        };
        Self {
            username,
            password,
            pending: false,
            problem,
            host,
            on_signed_in: Rc::new(on_signed_in),
            focused: false,
            innatical_id: false,
        }
    }

    fn ready(&self, cx: &App) -> bool {
        !self.pending
            && !self.username.read(cx).value().trim().is_empty()
            && !self.password.read(cx).value().is_empty()
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let username = self.username.read(cx).value().trim().to_owned();
        let password = self.password.read(cx).value().to_owned();
        let api = cx.global::<Session>().api.clone();
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.sign_in(&username, &password).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                match result {
                    Ok(token) => (this.on_signed_in.clone())(token, window, cx),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SignIn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if !self.focused {
            self.focused = true;
            let focus = self.username.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let ready = self.ready(cx);
        let label = |text: &'static str| {
            div()
                .text_size(px(14.))
                .line_height(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        let this = cx.entity().downgrade();
        let submit = button("sign-in", "Sign in", Variant::Primary, Size::Large, &theme)
            .w_full()
            .when(!ready, |el| el.opacity(0.5).cursor_default())
            .on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.submit(window, cx));
            });
        let innatical_id = self.innatical_id.then(|| {
            button("sign-in-innatical-id", "Sign in with innaticalID", Variant::Outline, Size::Large, &theme)
                .w_full()
                .on_click(|_, _, cx| {
                    if let Some(browser) = cx.try_global::<Browser>() {
                        (browser.go)("/_innos/sign-in");
                    }
                })
        });
        let problem = self.problem.clone().map(|text| {
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .px_4()
                .py_3()
                .rounded_2xl()
                .bg(theme.destructive.alpha(0.1))
                .text_color(theme.destructive)
                .text_size(px(14.))
                .child(
                    icon("triangle-exclamation")
                        .size(px(14.))
                        .mt(px(2.))
                        .flex_none()
                        .text_color(theme.destructive),
                )
                .child(div().min_w_0().child(text))
        });
        let card = div()
            .flex()
            .flex_col()
            .gap_6()
            .p_8()
            .rounded(px(32.))
            .border_1()
            .border_color(theme.line)
            .bg(theme.background)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_family(DISPLAY)
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .text_size(px(30.))
                            .line_height(px(36.))
                            .child("Sign in"),
                    )
                    .child(div().text_color(theme.mist).child(self.host.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(label("Username"))
                            .child(self.username.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(label("Password"))
                            .child(self.password.clone()),
                    )
                    .children(problem)
                    .child(div().flex().flex_col().gap_3().child(submit).children(innatical_id)),
            );
        div()
            .id("sign-in-screen")
            .size_full()
            .relative()
            .text_color(theme.foreground)
            .child(backdrop(window, cx))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .p_6()
                            .child(div().w_full().max_w(px(1152.)).mx_auto().child(wordmark(&theme))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .justify_center()
                            .px_6()
                            .pb(px(80.))
                            .child(div().w_full().max_w(px(464.)).child(card)),
                    ),
            )
    }
}
