use std::rc::Rc;

use api::NextRecoveryKey;
use gpui::{
    App, Context, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};

use crate::{
    errors::error_text,
    parts::problem,
    session::Session,
    theme::Theme,
    welcome::{card, page, recovery_words, wrote_down},
    widgets::{Disable, Size, Variant, button},
};

type Leave = Rc<dyn Fn(&mut Window, &mut App)>;

/// Replaces the disk's recovery key after someone used it.
pub struct NewKey {
    made: Option<NextRecoveryKey>,
    saved: bool,
    busy: bool,
    problem: Option<SharedString>,
    leave: Leave,
}

impl NewKey {
    pub fn new(leave: impl Fn(&mut Window, &mut App) + 'static, cx: &mut Context<Self>) -> Self {
        let mut this = Self { made: None, saved: false, busy: false, problem: None, leave: Rc::new(leave) };
        this.make(cx);
        this
    }

    fn make(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.problem = None;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let made = api.next_disk_recovery_key().await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match made {
                    Ok(made) => this.made = Some(made),
                    Err(error) => this.problem = Some(error_text(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.made.as_ref().map(|made| made.id.clone()).filter(|_| self.saved && !self.busy) else { return };
        self.busy = true;
        self.problem = None;
        cx.notify();
        let api = cx.global::<Session>().api.clone();
        cx.spawn_in(window, async move |this, cx| {
            let confirmed = api.confirm_disk_recovery_key(&id).await;
            let _ = this.update_in(cx, |this, window, cx| match confirmed {
                Ok(()) => (this.leave)(window, cx),
                Err(error) => {
                    this.busy = false;
                    this.problem = Some(error_text(&error).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for NewKey {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let main = match (&self.made, self.busy) {
            (Some(_), busy) => button(
                "new-key-continue",
                if busy { "Replacing the old key…" } else { "Continue" },
                Variant::Primary,
                Size::Large,
                &theme,
            )
            .disabled(busy || !self.saved)
            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            (None, busy) => button(
                "new-key-make",
                if busy { "Making a new key…" } else { "Try again" },
                Variant::Primary,
                Size::Large,
                &theme,
            )
            .disabled(busy)
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.busy {
                    this.make(cx);
                }
            })),
        };
        let leave = self.leave.clone();
        let later = button("new-key-later", "Not now", Variant::Ghost, Size::Large, &theme)
            .w_full()
            .on_click(move |_, window, cx| leave(window, cx));
        let body = div()
            .flex()
            .flex_col()
            .gap_6()
            .when_some(self.made.as_ref(), |el, made| {
                el.child(recovery_words(&made.key, &theme)).child(wrote_down(
                    self.saved,
                    &theme,
                    cx.listener(|this, _, _, cx| {
                        this.saved = !this.saved;
                        cx.notify();
                    }),
                ))
            })
            .children(self.problem.clone().map(|text| problem(text, &theme)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(main.w_full())
                    .when(!(self.busy && self.made.is_some()), |el| el.child(later)),
            );
        let content = card(
            "Save your new recovery key",
            Some("Your recovery key was used to unlock this computer, so it's time for a new one. Write these 8 words down in order and keep them somewhere safe. The old key works until you continue.".into()),
            Vec::new(),
            body.into_any_element(),
            &theme,
        );
        page(content, None, window, cx)
    }
}
