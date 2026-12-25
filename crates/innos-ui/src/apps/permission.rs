//! The question an app is paused on, like using a folder, in a window the compositor opens.

use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use innos_desktop_protocol::{Permission, Publisher, Question, service::Power};
use serde_json::json;

use super::service::{Approval, effect};
use crate::{
    compositor,
    theme::Theme,
    widgets::{Size, Variant, button, icon},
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

struct Ask {
    asked: Permission,
    /// For a service, which takes a password.
    approval: Option<Entity<Approval>>,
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
        let approval = match &asked.about {
            Question::Service { app, powers, .. } => {
                let (this, app, powers) = (cx.entity().downgrade(), app.clone(), powers.clone());
                let allowed = move |_: &mut Window, cx: &mut gpui::App| {
                    let _ = this.update(cx, |this, cx| this.answer(true, cx));
                };
                let approval = cx.new(|cx| Approval::new(app, powers, allowed, cx));
                cx.observe(&approval, |_, _, cx| cx.notify()).detach();
                Some(approval)
            }
            _ => None,
        };
        Ask { asked, approval, ready: false }
    });
    let toolbar = cx.new(|_| gpui::Empty).into();
    (view.into(), Chrome { toolbar, scrolls: Vec::new(), stacks: false })
}

impl Ask {
    fn answer(&self, allow: bool, cx: &mut Context<Self>) {
        compositor::send(json!({ "type": "permit", "id": self.asked.id, "allow": allow }), cx);
    }
}

impl Render for Ask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let ready = self.ready;
        let filled = self.approval.as_ref().is_none_or(|a| a.read(cx).ready(cx));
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
        div()
            .size_full()
            .flex()
            .flex_col()
            .pt(px(BAR + 8.))
            .pb_5()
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
                            .children(self.approval.clone().map(|a| div().pt_2().child(a))),
                    ),
            )
            .child(div().flex_1())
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
                            .when(ready && filled, |el| el.on_click(cx.listener(|this, _, window, cx| match &this.approval {
                                Some(approval) => approval.clone().update(cx, |a, cx| a.submit(window, cx)),
                                None => this.answer(true, cx),
                            }))),
                    ),
            )
    }
}
