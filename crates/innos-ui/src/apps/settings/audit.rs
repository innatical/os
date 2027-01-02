use api::{ApiError, AuditEntry, AuditLog};
use gpui::{
    AnyElement, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::kit::{TEXT, card, line, nothing, quiet};
use crate::{
    errors::error_text,
    format::time,
    parts::{problem, section, tabular},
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

    fn row(entry: &AuditEntry, at: String, theme: &Theme) -> AnyElement {
        let bad = match entry.result.as_str() {
            "done" => None,
            "refused" => Some("Refused"),
            _ => Some("Failed"),
        };
        let mut from: Vec<String> = Vec::new();
        from.extend((!entry.server.is_empty()).then(|| entry.server.clone()));
        from.extend(entry.address.clone());
        line()
            .gap_x_3()
            .child(
                icon(if entry.token { "key" } else { "user" }).size_4().flex_none().text_color(theme.mist),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(TEXT))
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap_x_2()
                    .child(div().font_weight(FontWeight::MEDIUM).child(entry.action.clone()))
                    .child(div().text_color(theme.mist).child(entry.target.clone())),
            )
            .children(bad.map(|text| quiet(text, theme).text_color(theme.destructive)))
            .child(quiet(entry.who.clone(), theme).text_color(theme.foreground))
            .child(quiet(from.join(", "), theme))
            .child(quiet(at, theme).font_features(tabular()))
            .into_any_element()
    }
}

impl Render for Audit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let mut page = div()
            .flex()
            .flex_col()
            .gap_6()
            .child(self.find.clone())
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
            return page.child(nothing("list", "Nothing here yet", &theme));
        }
        let today = jiff::Zoned::now().date();
        let mut days: Vec<(String, Vec<AnyElement>)> = Vec::new();
        for entry in &log.entries {
            let at = jiff::Timestamp::from_second(entry.at).unwrap_or_default().to_zoned(jiff::tz::TimeZone::system());
            let day = match at.date() {
                day if day == today => "Today".to_owned(),
                day if today.yesterday().is_ok_and(|yesterday| day == yesterday) => "Yesterday".to_owned(),
                _ => at.strftime("%A, %B %-d").to_string(),
            };
            let row = Self::row(entry, at.strftime(time()).to_string(), &theme);
            match days.last_mut().filter(|(name, _)| *name == day) {
                Some((_, rows)) => rows.push(row),
                None => days.push((day, vec![row])),
            }
        }
        let last = log.entries.last().map(|entry| entry.at);
        page.children(days.into_iter().map(|(day, rows)| section(day, None, card(rows, &theme)))).when(self.more, |el| {
            el.child(
                div().flex().child(
                    button("audit-more", "Show older", Variant::Outline, Size::Default, &theme)
                        .disabled(self.pending)
                        .when(!self.pending, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| this.load(last, cx)))
                        }),
                ),
            )
        })
    }
}
