use std::{collections::HashMap, rc::Rc, time::Duration};

use api::{ApiError, DeployedItem, LogLine};
use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, Entity, EntityId, FollowMode, FontWeight, HighlightStyle,
    InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, StyledText, Task, Window, combine_highlights, div, list,
    prelude::FluentBuilder, px,
};

use super::{
    log_text::{LogText, Severity, Terms},
    shared::{GREEN, Level, Live, RESTING, dot, heading, hint, level_dot, level_text},
};
use crate::{
    DISPLAY, MONO,
    apps::sidebar,
    color::Color,
    context_menu::ContextMenuExt,
    errors::error_text,
    measure::Width,
    menu,
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Size, TextInput, Variant, button, icon, icon_button},
};

const KEEP: usize = 5000;
const KEEP_BACK: usize = 20_000;
const AT_ONCE: usize = 1000;
const EVERY: Duration = Duration::from_secs(2);
const TINTS: [u32; 4] = [0x3b82f6, 0xa855f7, 0x14b8a6, 0xec4899];
const ROW: f32 = 22.;
const PAD: f32 = 8.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Span {
    Latest,
    Quarter,
    Hour,
    Day,
    Kept,
}

const SPANS: [(Span, &str, &str); 5] = [
    (Span::Latest, "latest", "Latest"),
    (Span::Quarter, "15m", "Last 15 minutes"),
    (Span::Hour, "1h", "Last hour"),
    (Span::Day, "24h", "Last day"),
    (Span::Kept, "kept", "Everything kept"),
];

const LEVELS: [(Option<Severity>, &str, &str); 4] = [
    (None, "all", "All levels"),
    (Some(Severity::Info), "info", "Hide debug"),
    (Some(Severity::Warn), "warn", "Warnings"),
    (Some(Severity::Error), "error", "Errors"),
];

struct Line {
    from: LogLine,
    part: String,
    text: LogText,
}

#[derive(Default)]
struct Book {
    lines: Vec<Rc<Line>>,
    newest: HashMap<String, String>,
    last: HashMap<(String, String), Option<Severity>>,
}

fn part_of(container: &str, service: &str) -> String {
    let name = container.strip_prefix(&format!("innos-{service}-")).unwrap_or(container);
    name.rsplit_once('-')
        .filter(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        .map_or(name, |(name, _)| name)
        .to_owned()
}

impl Book {
    /// Adds what `source` said since last time, and returns the lines that are new.
    fn add(&mut self, source: &str, service: &str, found: Vec<LogLine>) -> Vec<Rc<Line>> {
        let newest = self.newest.get(source).cloned();
        let mut fresh = Vec::new();
        for line in found {
            let known = newest.as_ref().is_some_and(|newest| match line.at.cmp(newest) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Equal => self.lines.iter().rev().take(KEEP).any(|l| l.from == line),
                std::cmp::Ordering::Greater => false,
            });
            if known {
                continue;
            }
            let mut text = LogText::new(&line.text);
            let last = self.last.entry((line.server.clone(), line.container.clone())).or_default();
            if text.continues() {
                text.severity = *last;
            }
            *last = text.severity;
            let seen = self.newest.entry(source.to_owned()).or_default();
            if line.at > *seen {
                *seen = line.at.clone();
            }
            fresh.push(Rc::new(Line { part: part_of(&line.container, service), from: line, text }));
        }
        if !fresh.is_empty() {
            self.lines.extend(fresh.iter().cloned());
            self.lines.sort_by(|a, b| a.from.at.cmp(&b.from.at));
        }
        fresh
    }

    /// Drops what `server` said before if `found` doesn't carry on from it, so no gap goes unnoticed.
    fn restart(&mut self, server: &str, found: &[LogLine]) {
        let carries_on = match (self.newest.get(server), found.first()) {
            (Some(newest), Some(first)) => first.at <= *newest,
            _ => true,
        };
        if !carries_on {
            self.newest.remove(server);
            self.lines.retain(|line| line.from.server != server);
        }
    }

    fn trim(&mut self, keep: usize) {
        self.lines.drain(..self.lines.len().saturating_sub(keep));
    }
}

/// How to turn the list showing `old` into one showing `new`: the ranges to replace, in order,
/// and how many lines go in each.
fn changes(old: &[Rc<Line>], new: &[Rc<Line>]) -> Vec<(std::ops::Range<usize>, usize)> {
    let mut out = Vec::new();
    let gone = match new.first() {
        Some(first) => old.iter().position(|l| Rc::ptr_eq(l, first)),
        None => None,
    };
    let old = match gone {
        Some(0) => old,
        Some(gone) => {
            out.push((0..gone, 0));
            &old[gone..]
        }
        None => old,
    };
    let same = old.iter().zip(new).take_while(|(a, b)| Rc::ptr_eq(a, b)).count();
    let (old, new) = (&old[same..], &new[same..]);
    let tail = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| Rc::ptr_eq(a, b)).count();
    let (gone, added) = (old.len() - tail, new.len() - tail);
    if gone > 0 || added > 0 {
        out.push((same..same + gone, added));
    }
    out
}

pub struct Logs {
    item: DeployedItem,
    live: Entity<Live>,
    owner: EntityId,
    pub full: bool,
    book: Book,
    shown: Rc<Vec<Rc<Line>>>,
    loaded: bool,
    resting: bool,
    failed: Option<ApiError>,
    unseen: usize,
    span: Span,
    level: Option<Severity>,
    server: String,
    part: String,
    open: Option<&'static str>,
    copied: bool,
    filter: Entity<TextInput>,
    list: ListState,
    width: Width,
    _poll: Task<()>,
}

impl Logs {
    pub fn new(item: DeployedItem, live: Entity<Live>, owner: EntityId, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextInput::new(cx)
                .placeholder("Search, or -word to hide")
                .leading("magnifying-glass")
                .height(32.)
        });
        let this = cx.entity().downgrade();
        filter.update(cx, |field, _| {
            field.on_change(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.sift(true, cx));
            })
        });
        let state = ListState::new(0, ListAlignment::Top, px(400.));
        state.set_follow_mode(FollowMode::Tail);
        let this = cx.entity().downgrade();
        state.set_scroll_handler(move |_, _, cx| {
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        let poll = Self::poll(cx);
        Self {
            item,
            live,
            owner,
            full: false,
            book: Book::default(),
            shown: Rc::default(),
            loaded: false,
            resting: false,
            failed: None,
            unseen: 0,
            span: Span::Latest,
            level: None,
            server: String::new(),
            part: String::new(),
            open: None,
            copied: false,
            filter,
            list: state,
            width: Width::default(),
            _poll: poll,
        }
    }

    pub fn set_item(&mut self, item: DeployedItem) {
        self.item = item;
    }

    pub fn rest(&mut self, resting: bool) {
        self.resting = resting;
        self.full &= !resting;
    }

    fn poll(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((resting, api, item, span, newest, may)) = this.update(cx, |this, cx| {
                    (
                        this.resting,
                        cx.global::<Session>().api.clone(),
                        this.item.clone(),
                        this.span,
                        this.book.newest.clone(),
                        crate::launch::may_in("logs", this.item.project.as_deref(), cx),
                    )
                }) else {
                    break;
                };
                if resting {
                    crate::poll::wait(RESTING, cx).await;
                    continue;
                }
                if may {
                    let found = if span == Span::Latest {
                        let up: Vec<_> = item.servers.iter().filter(|s| s.up).cloned().collect();
                        let asks = up.iter().map(|s| {
                            api.service_logs(&item.name, &s.id, AT_ONCE as u32,newest.get(&s.id).map(String::as_str))
                        });
                        let found = futures::future::join_all(asks).await;
                        up.into_iter()
                            .zip(found)
                            .map(|(server, found)| {
                                let found = found.map(|mut lines| {
                                    for line in &mut lines {
                                        line.server = server.id.clone();
                                        line.server_name = server.name.clone();
                                    }
                                    lines
                                });
                                (server.id, found)
                            })
                            .collect()
                    } else {
                        let first = SPANS.iter().find(|s| s.0 == span && span != Span::Kept).map(|s| s.1);
                        let since = newest.get("").map(String::as_str).or(first);
                        vec![(String::new(), api.service_history(&item.name, KEEP as u32, since).await)]
                    };
                    if this.update(cx, |this, cx| this.take(found, cx)).is_err() {
                        break;
                    }
                }
                crate::poll::wait(EVERY, cx).await;
            }
        })
    }

    fn take(&mut self, found: Vec<(String, Result<Vec<LogLine>, ApiError>)>, cx: &mut Context<Self>) {
        self.failed = None;
        let mut fresh = Vec::new();
        for (source, found) in found {
            match found {
                Ok(lines) => {
                    if self.span == Span::Latest && lines.len() >= AT_ONCE {
                        self.book.restart(&source, &lines);
                    }
                    fresh.extend(self.book.add(&source, &self.item.name, lines));
                }
                Err(error) => self.failed = Some(error),
            }
        }
        let first = !std::mem::replace(&mut self.loaded, true);
        if self.list.is_following_tail() {
            self.unseen = 0;
            self.book.trim(KEEP);
        } else {
            let terms = Terms::new(self.filter.read(cx).value());
            self.unseen += fresh.iter().filter(|l| self.allows(l, &terms)).count();
            self.book.trim(KEEP_BACK);
        }
        if first || !fresh.is_empty() {
            self.sift(first, cx);
        }
        cx.notify();
    }

    fn allows(&self, line: &Line, terms: &Terms) -> bool {
        (self.server.is_empty() || line.from.server == self.server)
            && (self.part.is_empty() || line.part == self.part)
            && self.level.is_none_or(|level| line.text.severity.unwrap_or(Severity::Info) >= level)
            && terms.allow(&line.text.text)
    }

    fn sift(&mut self, jump: bool, cx: &mut Context<Self>) {
        let terms = Terms::new(self.filter.read(cx).value());
        let shown: Vec<_> = self.book.lines.iter().filter(|l| self.allows(l, &terms)).cloned().collect();
        if jump {
            self.list.reset(shown.len());
            self.list.set_follow_mode(FollowMode::Tail);
            self.unseen = 0;
        } else {
            for (range, count) in changes(&self.shown, &shown) {
                self.list.splice(range, count);
            }
        }
        self.shown = Rc::new(shown);
        cx.notify();
    }

    fn latest(&mut self, cx: &mut Context<Self>) {
        self.unseen = 0;
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn choose_span(&mut self, span: Span, cx: &mut Context<Self>) {
        self.span = span;
        self.book = Book::default();
        (self.loaded, self.failed) = (false, None);
        self.sift(true, cx);
        self._poll = Self::poll(cx);
    }

    pub fn expand(&mut self, full: bool, cx: &mut Context<Self>) {
        self.full = full;
        self.latest(cx);
        sidebar::to_top(self.owner, cx);
        cx.notify();
        gpui::App::notify(cx, self.owner);
    }

    pub fn title(&self) -> String {
        format!("{} logs", self.item.label())
    }

    fn filtered(&self, cx: &gpui::App) -> bool {
        let words = !Terms::new(self.filter.read(cx).value()).is_empty();
        words || self.level.is_some() || !self.server.is_empty() || !self.part.is_empty()
    }

    /// How much is showing, whether it's live, and the buttons beside the title.
    pub fn actions(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (count, total) = (self.shown.len(), self.book.lines.len());
        let amount = if self.filtered(cx) {
            format!("{count} of {total} lines")
        } else if self.span != Span::Latest && total >= KEEP {
            format!("The newest {total} lines")
        } else {
            String::new()
        };
        let up = self.item.servers.iter().any(|s| s.up);
        let live = up && self.list.is_following_tail() && self.loaded && self.failed.is_none();
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(div().text_size(px(14.)).text_color(theme.mist).child(amount))
            .when(live, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .ml_2()
                        .mr_1()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(dot(Color::hex(GREEN)))
                        .child("Live"),
                )
            })
            .child(
                icon_button("copy-logs", if self.copied { "check" } else { "copy" }, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            )
            .when(!self.full, |el| {
                el.child(
                    icon_button("expand-logs", "expand", theme)
                        .on_click(cx.listener(|this, _, _, cx| this.expand(true, cx))),
                )
            })
            .into_any_element()
    }

    fn picker(
        &self,
        id: &'static str,
        options: Vec<(SharedString, SharedString)>,
        value: impl Into<SharedString>,
        width: f32,
        pick: fn(&mut Self, &str, &mut Context<Self>),
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut select = Select::new(id, options, value);
        (select.open, select.width, select.height) = (self.open == Some(id), width, 32.);
        let (toggled, picked) = (cx.entity().downgrade(), cx.entity().downgrade());
        select.render(
            theme,
            move |open, _, cx| {
                let _ = toggled.update(cx, |this, cx| {
                    this.open = open.then_some(id);
                    cx.notify();
                });
            },
            move |value, _, cx| {
                let _ = picked.update(cx, |this, cx| pick(this, &value, cx));
            },
        )
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(written(&self.shown)));
        self.copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            crate::poll::wait(Duration::from_secs(2), cx).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn servers(&self) -> Vec<(String, String)> {
        let running = self.item.servers.iter().map(|s| (s.id.clone(), s.name.clone()));
        let logged = self.book.lines.iter().map(|l| (l.from.server.clone(), l.from.server_name.clone()));
        let mut servers: Vec<_> = running.chain(logged).filter(|(id, _)| !id.is_empty()).collect();
        servers.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        servers.dedup_by(|a, b| a.0 == b.0);
        servers
    }

    fn controls(&self, servers: &[(String, String)], theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let options = |list: Vec<(&str, &str)>| {
            list.into_iter().map(|(id, name)| (id.to_owned().into(), name.to_owned().into())).collect::<Vec<_>>()
        };
        let span = SPANS.iter().find(|s| s.0 == self.span).map_or("", |s| s.1);
        let level = LEVELS.iter().find(|l| l.0 == self.level).map_or("", |l| l.1);
        let mut parts: Vec<&str> = self.book.lines.iter().map(|l| l.part.as_str()).filter(|p| !p.is_empty()).collect();
        parts.sort();
        parts.dedup();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w(px(200.)).child(self.filter.clone()))
            .child(self.picker(
                "log-span",
                options(SPANS.iter().map(|s| (s.1, s.2)).collect()),
                span,
                164.,
                |this, value, cx| {
                    if let Some((span, ..)) = SPANS.iter().find(|s| s.1 == value) {
                        this.choose_span(*span, cx);
                    }
                },
                theme,
                cx,
            ))
            .child(self.picker(
                "log-level",
                options(LEVELS.iter().map(|l| (l.1, l.2)).collect()),
                level,
                128.,
                |this, value, cx| {
                    this.level = LEVELS.iter().find(|l| l.1 == value).and_then(|l| l.0);
                    this.sift(true, cx);
                },
                theme,
                cx,
            ))
            .when(servers.len() > 1, |el| {
                let mut list = vec![("", "All servers")];
                list.extend(servers.iter().map(|(id, name)| (id.as_str(), name.as_str())));
                el.child(self.picker(
                    "log-server",
                    options(list),
                    self.server.clone(),
                    140.,
                    |this, value, cx| {
                        this.server = value.to_owned();
                        this.sift(true, cx);
                    },
                    theme,
                    cx,
                ))
            })
            .when(parts.len() > 1, |el| {
                let mut list = vec![("", "All containers")];
                list.extend(parts.iter().map(|p| (*p, *p)));
                el.child(self.picker(
                    "log-part",
                    options(list),
                    self.part.clone(),
                    156.,
                    |this, value, cx| {
                        this.part = value.to_owned();
                        this.sift(true, cx);
                    },
                    theme,
                    cx,
                ))
            })
            .into_any_element()
    }

    fn empty(&self, up: bool, filtered: bool, cx: &gpui::App) -> String {
        if let Some(error) = &self.failed {
            return error_text(error);
        }
        if filtered && !self.book.lines.is_empty() {
            return "No lines match.".into();
        }
        if !self.loaded {
            return "Loading\u{2026}".into();
        }
        match self.span {
            Span::Latest if !up => "It isn't running anywhere right now.".into(),
            Span::Latest => "Nothing logged yet.".into(),
            Span::Quarter => "Nothing logged in the last 15 minutes.".into(),
            Span::Hour => "Nothing logged in the last hour.".into(),
            Span::Day => "Nothing logged in the last day.".into(),
            Span::Kept => {
                let hours = self.live.read(cx).view.as_ref().and_then(|v| v.logs.as_ref().map(|k| k.hours));
                match hours.unwrap_or(7 * 24) {
                    1 => "Nothing logged in the last hour.".into(),
                    24 => "Nothing logged in the last day.".into(),
                    hours if hours % 24 != 0 => format!("Nothing logged in the last {hours} hours."),
                    hours => format!("Nothing logged in the last {} days.", hours / 24),
                }
            }
        }
    }

    fn height(&self, cx: &gpui::App) -> f32 {
        if !self.full {
            return (self.shown.len() as f32 * ROW + PAD * 2.).clamp(160., 440.);
        }
        let page = sidebar::scroll(self.owner, cx).map_or(0., |s| f32::from(s.bounds().size.height));
        let above = if sidebar::stacked(self.owner, cx) { crate::wm::BAR + 132. } else { crate::wm::BAR + 72. };
        (page - above - if self.width.get() < 780. { 44. } else { 0. }).max(320.)
    }
}

fn written(lines: &[Rc<Line>]) -> String {
    let mut out = String::new();
    for line in lines {
        out.push_str(&[line.from.at.as_str(), &line.from.server_name, &line.part, &line.text.text].join(" "));
        out.push('\n');
    }
    out
}

fn stamp(at: &str, dated: bool) -> String {
    let Ok(at) = at.parse::<jiff::Timestamp>() else {
        return "\u{2014}".into();
    };
    let at = at.to_zoned(jiff::tz::TimeZone::system());
    let time = at.strftime(crate::format::time_seconds());
    if dated { format!("{} {time}", at.strftime("%b %-d")) } else { time.to_string() }
}

struct Columns {
    time: Pixels,
    dated: bool,
    servers: Option<HashMap<String, Color>>,
    parts: bool,
}

fn row(index: usize, shown: &Rc<Vec<Rc<Line>>>, columns: &Columns, terms: &Terms, theme: &Theme) -> AnyElement {
    let Some(line) = shown.get(index) else {
        return div().into_any_element();
    };
    let looks = line.text.looks.iter().map(|(range, look)| (range.clone(), look.style(theme)));
    let mark = HighlightStyle { background_color: Some(theme.primary.alpha(0.35).into()), ..Default::default() };
    let found = terms.found(&line.text.text).into_iter().map(|range| (range, mark));
    let looks: Vec<_> = combine_highlights(looks, found).collect();
    let level = match line.text.severity {
        Some(Severity::Error) => Some(Level::Bad),
        Some(Severity::Warn) => Some(Level::Warn),
        _ => None,
    };
    let hover = theme.card_hover;
    let (one, all) = (line.clone(), shown.clone());
    div()
        .id(index)
        .w_full()
        .flex()
        .gap_3()
        .px_4()
        .min_h(px(ROW))
        .when_some(level, |el, level| el.bg(level_dot(level, theme).alpha(0.08)))
        .hover(move |s| s.bg(hover))
        .context_menu(move |_, _, _| {
            let (line, all) = (one.clone(), all.clone());
            vec![
                menu::item("Copy line", move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(line.text.text.clone()))
                }),
                menu::item("Copy everything shown", move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(written(&all)))
                }),
            ]
        })
        .child(
            div()
                .w(columns.time)
                .flex_none()
                .whitespace_nowrap()
                .text_color(level.map_or(theme.mist, |level| level_text(level, theme)))
                .child(stamp(&line.from.at, columns.dated)),
        )
        .children(columns.servers.as_ref().map(|tints| {
            let tint = tints.get(&line.from.server).copied().unwrap_or(theme.mist);
            div().w(px(88.)).flex_none().truncate().text_color(tint).child(line.from.server_name.clone())
        }))
        .when(columns.parts, |el| {
            el.child(div().w(px(88.)).flex_none().truncate().text_color(theme.mist).child(line.part.clone()))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(StyledText::new(line.text.text.clone()).with_highlights(looks)),
        )
        .into_any_element()
}

impl Render for Logs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let servers = self.servers();
        let up = self.item.servers.iter().any(|s| s.up);
        let terms = Terms::new(self.filter.read(cx).value());
        let filtered = self.filtered(cx);
        let following = self.list.is_following_tail();
        let count = self.shown.len();
        let barred = self.full && sidebar::line(self.owner, cx).is_some();
        let title = (!barred).then(|| if self.full {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    icon_button("shrink-logs", "chevron-left", &theme)
                        .ml(px(-8.))
                        .on_click(cx.listener(|this, _, _, cx| this.expand(false, cx))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(DISPLAY)
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_size(px(24.))
                        .child(self.title()),
                )
                .child(self.actions(&theme, cx))
                .into_any_element()
        } else {
            heading("Logs", Some(self.actions(&theme, cx))).into_any_element()
        });
        let sent = self.live.read(cx).view.as_ref().and_then(|v| v.logs.as_ref()?.to.clone());

        let wide = self.width.get() >= 620.;
        let tints = servers.iter().enumerate().map(|(i, (id, _))| (id.clone(), Color::hex(TINTS[i % TINTS.len()])));
        let dated = matches!(self.span, Span::Day | Span::Kept);
        let several = self.shown.iter().any(|l| !l.part.is_empty() && l.part != self.shown[0].part);
        let columns = Columns {
            time: px(if dated { 148. } else { 92. }),
            dated,
            servers: (wide && servers.len() > 1 && self.server.is_empty()).then(|| tints.collect()),
            parts: wide && several && self.part.is_empty(),
        };
        let content = if count == 0 {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child(self.empty(up, filtered, cx))
                .into_any_element()
        } else {
            let shown = self.shown.clone();
            let state = self.list.clone();
            div()
                .id("log-lines")
                .size_full()
                .font_family(MONO)
                .text_size(px(13.))
                .line_height(px(ROW))
                .on_scroll(move |_, _, cx| {
                    if state.max_offset_for_scrollbar().y > px(0.) {
                        cx.stop_propagation();
                    }
                })
                .child(
                    list(self.list.clone(), move |i, _, cx| {
                        row(i, &shown, &columns, &terms, cx.global::<Theme>())
                    })
                    .size_full(),
                )
                .into_any_element()
        };
        let unseen = self.unseen;
        let jump = (count > 0 && !following).then(|| {
            let label = match unseen {
                0 => "Jump to latest".to_owned(),
                1 => "1 new line".to_owned(),
                n => format!("{n} new lines"),
            };
            div().absolute().bottom_3().left_0().right_0().flex().justify_center().child(
                button("log-latest", "", Variant::Primary, Size::Small, &theme)
                    .shadow_lg()
                    .child(icon("arrow-down").size(px(12.)).text_color(Color::WHITE))
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| this.latest(cx))),
            )
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.width.probe(cx.entity_id()))
            .children(title)
            .child(self.controls(&servers, &theme, cx))
            .children(self.failed.as_ref().filter(|_| count > 0).map(|error| {
                hint(format!("Some lines are missing: {}", error_text(error)), &theme)
                    .text_color(level_text(Level::Warn, &theme))
            }))
            .children(sent.map(|to| hint(format!("New lines are also sent to {to}."), &theme)))
            .child(
                div()
                    .relative()
                    .h(px(self.height(cx)))
                    .py(px(PAD))
                    .rounded_2xl()
                    .bg(theme.card)
                    .overflow_hidden()
                    .child(content)
                    .children(jump),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(at: &str, text: &str) -> LogLine {
        LogLine {
            container: "innos-api-web-1".into(),
            server: "one".into(),
            server_name: "north".into(),
            at: at.into(),
            text: text.into(),
        }
    }

    fn texts(book: &Book) -> Vec<&str> {
        book.lines.iter().map(|l| l.text.text.as_str()).collect()
    }

    #[test]
    fn asking_again_only_adds_what_is_new() {
        let mut book = Book::default();
        assert_eq!(book.add("one", "api", vec![said("1", "a"), said("2", "b")]).len(), 2);
        assert_eq!(book.add("one", "api", vec![said("2", "b"), said("2", "c"), said("3", "d")]).len(), 2);
        assert_eq!(texts(&book), ["a", "b", "c", "d"]);
        book.add("two", "api", vec![said("2", "late")]);
        assert_eq!(texts(&book), ["a", "b", "c", "late", "d"]);
        assert_eq!(book.lines[0].part, "web");
    }

    #[test]
    fn lines_that_do_not_carry_on_replace_the_ones_before() {
        let mut book = Book::default();
        book.add("one", "api", vec![said("1", "a"), said("2", "b")]);
        book.restart("one", &[said("2", "b"), said("3", "c")]);
        assert_eq!(texts(&book), ["a", "b"]);
        let later = vec![said("5", "e"), said("6", "f")];
        book.restart("one", &later);
        book.add("one", "api", later);
        assert_eq!(texts(&book), ["e", "f"]);
    }

    #[test]
    fn the_rest_of_a_trace_is_as_bad_as_its_start() {
        let mut book = Book::default();
        book.add("one", "api", vec![said("1", "ERROR it broke"), said("2", "    at a.js"), said("3", "back up")]);
        let levels: Vec<_> = book.lines.iter().map(|l| l.text.severity).collect();
        assert_eq!(levels, [Some(Severity::Error), Some(Severity::Error), None]);
    }

    #[test]
    fn changes_keep_the_lines_that_stay() {
        let mut book = Book::default();
        book.add("one", "api", (1..7).map(|i| said(&i.to_string(), "x")).collect());
        let l = &book.lines;
        let pick = |at: &[usize]| at.iter().map(|i| l[*i].clone()).collect::<Vec<_>>();
        let turned = |old: &[usize], new: &[usize]| {
            let mut list = pick(old);
            let new = pick(new);
            let steps = changes(&list, &new);
            for (range, count) in &steps {
                let start = range.start;
                list.splice(range.clone(), new[start..start + count].iter().cloned());
            }
            assert!(list.len() == new.len() && list.iter().zip(&new).all(|(a, b)| Rc::ptr_eq(a, b)));
            steps
        };
        assert_eq!(turned(&[0, 1, 2], &[0, 1, 2, 3]), [(3..3, 1)]);
        assert_eq!(turned(&[0, 1, 2], &[1, 2, 3]), [(0..1, 0), (2..2, 1)]);
        assert_eq!(turned(&[0, 1, 3], &[0, 1, 2, 3, 4]), [(2..3, 3)]);
        assert_eq!(turned(&[0, 1, 2], &[]), [(0..3, 0)]);
        assert_eq!(turned(&[], &[0, 1]), [(0..0, 2)]);
        assert!(turned(&[0, 1], &[0, 1]).is_empty());
    }
}
