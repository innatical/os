use std::time::Duration;

use gpui::{
    AppContext, Context, Corners, Entity, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    DISPLAY,
    color::Color,
    parts::tabular,
    compositor,
    theme::Theme,
    widgets::{TextInput, backdrop_blur, icon},
};

pub struct LockScreen {
    password: Entity<TextInput>,
    pending: bool,
    problem: Option<SharedString>,
    focus_password: bool,
}

impl LockScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let password = cx.new(|cx| TextInput::new(cx).secret().placeholder("Password"));
        let this = cx.entity().downgrade();
        password.update(cx, |input, _| {
            let submit = this.clone();
            input.on_submit(move |window, cx| {
                let _ = submit.update(cx, |this, cx| this.submit(window, cx));
            });
            let cancel = this.clone();
            input.on_cancel(move |_, cx| {
                let _ = cancel.update(cx, |this, cx| {
                    this.problem = None;
                    this.password.update(cx, |input, cx| input.clear(cx));
                    cx.notify();
                });
            });
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(10)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        crate::apps::passwords::lock_keyring(cx);
        Self { password, pending: false, problem: None, focus_password: true }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.password.read(cx).value().to_owned();
        if self.pending || password.is_empty() {
            return;
        }
        self.pending = true;
        self.problem = None;
        cx.notify();
        let unlock = compositor::request(serde_json::json!({ "type": "unlock", "password": password }), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = unlock.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                this.password.update(cx, |input, cx| input.clear(cx));
                if let Err(code) = result {
                    this.problem = Some(
                        match code.as_str() {
                            "wrong_password" => "That password isn't right.",
                            "rate_limited" => "Too many tries. Wait a few minutes, then try again.",
                            _ => "Your password couldn't be checked. Try again.",
                        }
                        .into(),
                    );
                    this.focus_password = true;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for LockScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.focus_password) {
            let focus = self.password.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let now = jiff::Zoned::now();
        let ready = !self.pending && !self.password.read(cx).value().is_empty();
        let this = cx.entity().downgrade();
        let go = div()
            .id("unlock")
            .size(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(theme.accent.color)
            .when(ready, |el| el.cursor_pointer().hover(|el| el.opacity(0.9)))
            .when(!ready, |el| el.opacity(0.5))
            .child(icon("arrow-right").size(px(16.)).text_color(gpui::white()))
            .on_click(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.submit(window, cx));
            });
        let problem = self.problem.clone().map(|text| {
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .px_4()
                .py_3()
                .rounded_2xl()
                .bg(theme.background.alpha(0.9))
                .text_color(theme.destructive)
                .text_size(px(14.))
                .child(icon("triangle-exclamation").size(px(14.)).mt(px(2.)).flex_none().text_color(theme.destructive))
                .child(div().min_w_0().child(text))
        });
        div()
            .id("lock-screen")
            .size_full()
            .relative()
            .occlude()
            .child(crate::wallpaper::wallpaper(window, cx))
            .child(div().absolute().inset_0().child(backdrop_blur(24., 0., Corners::default())))
            .child(div().absolute().inset_0().bg(Color::BLACK.alpha(0.3)))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .px_6()
                    .pt(gpui::relative(0.16))
                    .pb(px(80.))
                    .text_color(gpui::white())
                    .child(
                        div()
                            .font_family(DISPLAY)
                            .font_weight(FontWeight::EXTRA_BOLD)
                            .font_features(tabular())
                            .text_size(px(96.))
                            .line_height(px(104.))
                            .child(now.strftime(crate::format::time()).to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .opacity(0.85)
                            .child(now.strftime("%A, %B %-d").to_string()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .w_full()
                            .max_w(px(360.))
                            .flex()
                            .flex_col()
                            .gap_4()
                            .text_color(theme.foreground)
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(self.password.clone()))
                                    .child(go),
                            )
                            .children(problem),
                    ),
            )
    }
}
