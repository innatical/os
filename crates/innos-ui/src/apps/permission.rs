//! The question an app is paused on, like using a folder, in a window the compositor opens.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    App, AppContext, Bounds, Context, Entity, Focusable, FontWeight, IntoElement, ParentElement, Pixels, Render, StatefulInteractiveElement,
    Styled, Window, canvas, div, prelude::FluentBuilder, px,
};
use innos_desktop_protocol::{Permission, Publisher, Question, service::Power};
use serde_json::json;

use crate::{
    compositor, launch,
    theme::Theme,
    widgets::{Size, TextInput, Variant, button, icon},
    wm::{BAR, Chrome},
};

/// Long enough that a click or key meant for what was there before can't answer.
const PATIENCE: Duration = Duration::from_millis(700);

fn who(publisher: Option<&Publisher>) -> String {
    match publisher {
        Some(Publisher { name, vouched: true }) => format!("It’s from {name}."),
        Some(Publisher { name, .. }) => format!("It says it’s from {name}, but they don’t list it as theirs."),
        None => "innaticalOS can’t check who made this app.".into(),
    }
}

/// What a store app's service would be able to do.
fn effect(powers: &[Power]) -> &'static str {
    if powers.contains(&Power::Network) {
        "It can see and change where everyone’s internet traffic goes, even when the app is closed."
    } else {
        "Part of it keeps running for everyone who uses this computer, even when the app is closed. It can reach the internet, but not anyone’s files."
    }
}

/// The person's password, or an administrator's, which only the compositor gets.
struct Password {
    id: u64,
    /// The administrator's account, when it takes one and the person isn't.
    name: Option<Entity<TextInput>>,
    input: Entity<TextInput>,
    pending: bool,
    problem: Option<&'static str>,
    focus: bool,
}

impl Password {
    fn new(id: u64, administrator: bool, cx: &mut Context<Self>) -> Self {
        let name = (administrator && !launch::admin(cx)).then(|| cx.new(|cx| TextInput::new(cx).placeholder("Administrator’s account name")));
        let label = if name.is_some() { "Administrator’s password" } else { "Your password" };
        let input = cx.new(|cx| TextInput::new(cx).placeholder(label).secret());
        for field in name.iter().chain([&input]) {
            cx.observe(field, |_, _, cx| cx.notify()).detach();
            let (submit, cancel) = (cx.entity().downgrade(), cx.entity().downgrade());
            field.update(cx, |field, _| {
                field.on_submit(move |_, cx| {
                    let _ = submit.update(cx, |this, cx| this.submit(cx));
                });
                field.on_cancel(move |_, cx| {
                    let _ = cancel.update(cx, |this, cx| this.cancel(cx));
                });
            });
        }
        if let Some(name) = &name {
            for (from, to) in [(name, &input), (&input, name)] {
                let to = to.downgrade();
                from.update(cx, |field, _| {
                    field.on_tab(move |_, window, cx| {
                        if let Some(to) = to.upgrade() {
                            window.focus(&to.read(cx).focus_handle(cx), cx);
                        }
                    });
                });
            }
            let (this, password) = (cx.entity().downgrade(), input.downgrade());
            name.update(cx, |name, _| {
                name.on_submit(move |window, cx| match password.upgrade() {
                    Some(password) if password.read(cx).value().is_empty() => window.focus(&password.read(cx).focus_handle(cx), cx),
                    _ => drop(this.update(cx, |this, cx| this.submit(cx))),
                });
            });
        }
        Self { id, name, input, pending: false, problem: None, focus: true }
    }

    fn username(&self, cx: &App) -> Option<String> {
        self.name.as_ref().map(|name| name.read(cx).value().trim().to_owned())
    }

    fn ready(&self, cx: &App) -> bool {
        !self.pending && !self.input.read(cx).value().is_empty() && self.username(cx).is_none_or(|name| !name.is_empty())
    }

    fn cancel(&self, cx: &mut Context<Self>) {
        compositor::send(json!({ "type": "confirmed", "id": self.id }), cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        let (username, password) = (self.username(cx), self.input.read(cx).value().to_owned());
        let named = username.is_some();
        (self.pending, self.problem) = (true, None);
        self.input.update(cx, |input, cx| input.clear(cx));
        let checked = compositor::request(json!({ "type": "confirmed", "id": self.id, "username": username, "password": password }), cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let Err(error) = checked.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.problem = Some(match error.as_str() {
                    "wrong_password" if named => "That name or password isn’t right.",
                    "wrong_password" => "That password isn’t right.",
                    "not_an_administrator" => "That account isn’t an administrator’s.",
                    "service_changed" => "The app was just updated. Open it again.",
                    "rate_limited" => "Too many tries. Wait a few minutes.",
                    _ => "Your password couldn’t be checked. Try again.",
                });
                (this.pending, this.focus) = (false, true);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Password {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.focus) {
            let unnamed = self.name.as_ref().filter(|name| name.read(cx).value().is_empty());
            let focus = unnamed.unwrap_or(&self.input).read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        // Always there, so the window doesn't grow when a password is wrong.
        let problem = div().h(px(20.)).text_size(px(14.)).line_height(px(20.)).text_color(theme.destructive).children(self.problem);
        div().flex().flex_col().gap_2().children(self.name.clone()).child(self.input.clone()).child(problem)
    }
}

struct Ask {
    asked: Permission,
    password: Option<Entity<Password>>,
    /// The height the window was last asked to have.
    fitted: Rc<Cell<i32>>,
    ready: bool,
}

pub fn open(asked: Permission, cx: &mut gpui::App) -> (gpui::AnyView, Chrome) {
    let view = cx.new(|cx| {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PATIENCE).await;
            let _ = this.update(cx, |this: &mut Ask, cx| {
                this.ready = true;
                cx.notify();
            });
        })
        .detach();
        let service = matches!(asked.about, Question::Service { .. });
        let password = (service || matches!(asked.about, Question::Password { .. })).then(|| {
            let password = cx.new(|cx| Password::new(asked.id, service, cx));
            cx.observe(&password, |_, _, cx| cx.notify()).detach();
            password
        });
        Ask { asked, password, fitted: Rc::default(), ready: false }
    });
    let toolbar = cx.new(|_| gpui::Empty).into();
    (view.into(), Chrome { toolbar, scrolls: Vec::new(), stacks: false })
}

impl Ask {
    fn answer(&self, allow: bool, cx: &mut Context<Self>) {
        if let Some(password) = self.password.as_ref().filter(|_| allow) {
            return password.update(cx, |password, cx| password.submit(cx));
        }
        compositor::send(json!({ "type": "permit", "id": self.asked.id, "allow": allow }), cx);
    }
}

impl Render for Ask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.ready;
        let filled = self.password.as_ref().is_none_or(|p| p.read(cx).ready(cx));
        let Permission { app, publisher, about, .. } = &self.asked;
        let (glyph, title, detail, refuse, allow) = match about {
            Question::Folder(folder) => (
                "folder",
                format!("“{app}” wants to use your {folder} folder"),
                format!("It could read, change and delete everything in it. {}", who(publisher.as_ref())),
                "Don’t Allow",
                "Allow",
            ),
            Question::Same(older) => (
                "arrows-rotate",
                format!("Is “{app}” a new version of “{older}”?"),
                "If it is, it gets that app’s files and what you’ve allowed it. Say yes only if you got both from the same place, because innaticalOS can’t check.".into(),
                "No, It’s Separate",
                "Yes",
            ),
            Question::Password { reason, own: true } => {
                ("lock", reason.clone(), format!("{app} needs your password."), "Cancel", "Continue")
            }
            Question::Password { reason, .. } => (
                "lock",
                format!("“{app}” wants to know it’s you"),
                format!("It says: “{reason}” It won’t see your password."),
                "Cancel",
                "Confirm",
            ),
            Question::Service { powers, more, .. } => {
                let network = powers.contains(&Power::Network);
                let again = if *more { "It needs more than it did before. " } else { "" };
                (
                    if network { "globe" } else { "gear" },
                    match network {
                        true => format!("Allow “{app}” to run in the background and control this computer’s network?"),
                        false => format!("Allow “{app}” to run in the background?"),
                    },
                    format!("{again}{} {}", effect(powers), who(publisher.as_ref())),
                    "Don’t Allow",
                    "Allow",
                )
            }
        };
        let (id, fitted) = (self.asked.id, self.fitted.clone());
        let fit = move |content: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
            let height = f32::from(content.size.height).ceil() as i32;
            if fitted.replace(height) != height {
                compositor::send(json!({ "type": "fit", "id": id, "height": height }), cx);
            }
        };
        let content = div()
            .relative()
            .w_full()
            .flex()
            .flex_none()
            .flex_col()
            .gap_4()
            .pt(px(BAR + 8.))
            .pb_5()
            .child(canvas(fit, |_, _, _, _| {}).absolute().inset_0())
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .size(px(44.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(theme.primary.alpha(0.14))
                            .child(icon(glyph).size_5().text_color(theme.primary)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .line_height(px(22.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(20.))
                                    .text_color(theme.mist)
                                    .child(detail),
                            )
                            .children(self.password.clone().map(|p| div().pt_2().child(p))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_3()
                    .child(
                        button("refuse", refuse, Variant::Outline, Size::Default, &theme)
                            .when(ready, |el| el.on_click(cx.listener(|this, _, _, cx| this.answer(false, cx)))),
                    )
                    .child(
                        button("allow", allow, Variant::Primary, Size::Default, &theme)
                            .when(!ready || !filled, |el| el.opacity(0.5))
                            .when(ready && filled, |el| el.on_click(cx.listener(|this, _, _, cx| this.answer(true, cx)))),
                    ),
            );
        div().size_full().flex().flex_col().child(content)
    }
}
