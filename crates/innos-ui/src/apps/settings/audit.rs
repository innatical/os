use api::{ApiError, AuditLog};
use gpui::{
    AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::{kit::TEXT, people::hint};
use crate::{
    errors::error_text,
    format::local_moment,
    parts::problem,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon},
};

const PAGE: u32 = 100;

pub struct Audit {
    find: Entity<TextInput>,
    log: Option<AuditLog>,
    more: bool,
    pending: bool,
    problem: Option<ApiError>,
}

impl Audit {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let find = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("A person or token")
                .leading("magnifying-glass")
                .height(36.)
        });
        let this = cx.entity().downgrade();
        find.update(cx, |input, _| {
            input.on_submit(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.refresh(cx));
            })
        });
        let mut this = Self {
            find,
            log: None,
            more: false,
            pending: false,
            problem: None,
        };
        this.refresh(cx);
        this
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(None, cx);
    }

    fn load(&mut self, until: Option<i64>, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        let who = self.find.read(cx).value().trim().to_owned();
        self.pending = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let who = (!who.is_empty()).then_some(who.as_str());
            let found = api.audit(who, until, PAGE).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match found {
                    Ok(found) => {
                        this.problem = None;
                        this.more = found.entries.len() >= PAGE as usize;
                        match this.log.as_mut().filter(|_| until.is_some()) {
                            Some(log) => {
                                let new = found.entries.into_iter();
                                let new: Vec<_> =
                                    new.filter(|entry| !log.entries.contains(entry)).collect();
                                this.more &= !new.is_empty();
                                log.entries.extend(new);
                                log.unreachable = found.unreachable;
                            }
                            None => this.log = Some(found),
                        }
                    }
                    Err(error) => this.problem = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Audit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut page = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w(px(TEXT))
                            .flex_1()
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Audit log"),
                            )
                            .child(hint(
                                "What people and developer tokens changed, tried to change, or read passwords from in the last 90 days.",
                                &theme,
                            )),
                    )
                    .child(div().w(px(220.)).child(self.find.clone())),
            )
            .children(self.problem.as_ref().map(|error| problem(error_text(error), &theme)));
        let Some(log) = &self.log else {
            return page;
        };
        if !log.unreachable.is_empty() {
            page = page.child(problem(
                format!("Couldn't reach {}, so its entries are missing.", log.unreachable.join(", ")),
                &theme,
            ));
        }
        if log.entries.is_empty() {
            return page.child(hint("Nothing here yet.", &theme));
        }
        let mut list = div()
            .flex()
            .flex_col()
            .rounded_2xl()
            .border_1()
            .border_color(theme.foreground.alpha(0.1));
        for (i, entry) in log.entries.iter().enumerate() {
            let what = match entry.target.is_empty() {
                true => entry.action.clone(),
                false => format!("{}: {}", entry.action, entry.target),
            };
            let mut about = vec![entry.who.clone(), local_moment(entry.at)];
            about.extend((!entry.server.is_empty()).then(|| entry.server.clone()));
            about.extend(entry.address.clone());
            let kept = entry.result == "done";
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .when(i > 0, |el| {
                        el.border_t_1().border_color(theme.foreground.alpha(0.1))
                    })
                    .child(
                        icon(if entry.token { "key" } else { "user" })
                            .size_4()
                            .flex_none()
                            .text_color(theme.mist),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(div().font_weight(FontWeight::MEDIUM).child(what))
                            .child(hint(about.join(" · "), &theme)),
                    )
                    .when(!kept, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_size(px(14.))
                                .text_color(theme.destructive)
                                .child(if entry.result == "refused" { "Refused" } else { "Failed" }),
                        )
                    }),
            );
        }
        let last = log.entries.last().map(|entry| entry.at);
        page.child(list).when(self.more, |el| {
            el.child(
                div().flex().child(
                    button("audit-more", "Show older", Variant::Ghost, Size::Default, &theme)
                        .disabled(self.pending)
                        .when(!self.pending, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| this.load(last, cx)))
                        }),
                ),
            )
        })
    }
}
