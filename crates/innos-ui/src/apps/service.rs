//! Letting a store app's service run, which takes an administrator's password that only innos checks.

use std::rc::Rc;

use gpui::{App, AppContext, Context, Entity, Focusable, IntoElement, ParentElement, Render, SharedString, Styled, Window, div, px};
use innos_desktop_protocol::service::Power;
use serde_json::{Value, json};

use crate::{errors::error_text, input::TextInput, parts::problem, session::Session, theme::Theme};

/// What the service would be able to do, in the question and in Settings.
pub fn effect(powers: &[Power]) -> &'static str {
    if powers.contains(&Power::Network) {
        "It can see and change where everyone’s internet traffic goes, even when the app is closed."
    } else {
        "Part of it keeps running for everyone who uses this computer, even when the app is closed. It can reach the internet, but not anyone’s files."
    }
}

type Done = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Approval {
    app: String,
    powers: Vec<Power>,
    name: Option<Entity<TextInput>>,
    password: Entity<TextInput>,
    pub pending: bool,
    problem: Option<SharedString>,
    focus: bool,
    done: Done,
}

impl Approval {
    pub fn new(app: String, powers: Vec<Power>, done: impl Fn(&mut Window, &mut App) + 'static, cx: &mut Context<Self>) -> Self {
        let name = (!crate::launch::admin(cx)).then(|| cx.new(|cx| TextInput::new(cx).placeholder("Administrator’s account name")));
        let label = if name.is_some() { "Administrator’s password" } else { "Your password" };
        let password = cx.new(|cx| TextInput::new(cx).placeholder(label).secret());
        for input in name.iter().chain([&password]) {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
            let this = cx.entity().downgrade();
            input.update(cx, |input, _| {
                input.on_submit(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.submit(window, cx));
                });
            });
        }
        Self { app, powers, name, password, pending: false, problem: None, focus: true, done: Rc::new(done) }
    }

    pub fn ready(&self, cx: &App) -> bool {
        let named = self.name.as_ref().is_none_or(|n| !n.read(cx).value().trim().is_empty());
        !self.pending && named && !self.password.read(cx).value().is_empty()
    }

    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let username = self.name.as_ref().map(|n| n.read(cx).value().trim().to_owned());
        let password = self.password.read(cx).value().to_owned();
        let body = json!({ "username": username, "password": password, "powers": self.powers });
        let path = format!("/linux/{}/service", self.app);
        let api = cx.global::<Session>().api.clone();
        (self.pending, self.problem) = (true, None);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = api.post::<Value>(&path, body).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = false;
                this.password.update(cx, |input, cx| input.clear(cx));
                match result {
                    Ok(_) => {
                        let done = this.done.clone();
                        window.defer(cx, move |window, cx| done(window, cx));
                    }
                    Err(error) => {
                        this.problem = Some(match error.code.as_str() {
                            "invalid_credentials" if this.name.is_none() => "That password isn’t right.".into(),
                            _ => error_text(&error).into(),
                        });
                        this.focus = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Approval {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.focus) {
            let unnamed = self.name.as_ref().filter(|n| n.read(cx).value().is_empty());
            let focus = unnamed.unwrap_or(&self.password).read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .children(self.name.clone())
            .child(self.password.clone())
            .children(self.problem.clone().map(|p| problem(p, &theme)))
    }
}
