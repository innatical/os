use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use api::{
    ServiceVault,
    passwords::{Entry, Kind},
};
use gpui::{
    AnyElement, App, ClipboardItem, EntityId, FontWeight, InteractiveElement, IntoElement, ParentElement, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use crate::{
    MONO,
    apps::{
        files::{EDGE, scroll_edge},
        sidebar::{self, GAP, TITLE},
    },
    theme::Theme,
    widgets::icon,
};

const CLIPBOARD_CLEAR: Duration = Duration::from_secs(60);
const COPIED: Duration = Duration::from_millis(1500);
const SIDE_BY_SIDE: f32 = 600.;
/// The space around a page on its sheet.
const SHEET: f32 = 16.;
const SHORTEST: usize = 10;

fn room(owner: EntityId, cx: &App) -> f32 {
    sidebar::window_width(owner, cx) - sidebar::width(owner, "secrets", cx) - GAP * 3. - 32.
}

/// Whether what's in a vault and the one that's picked fit next to each other.
pub fn side_by_side(owner: EntityId, cx: &App) -> bool {
    !sidebar::stacked(owner, cx) && room(owner, cx) >= SIDE_BY_SIDE
}

/// Where the list and the page next to it are scrolled to.
#[derive(Clone, Default)]
pub struct Scrolls {
    pub list: ScrollHandle,
    pub page: ScrollHandle,
}

impl Scrolls {
    pub fn to_top(&self) {
        self.list.set_offset(Default::default());
        self.page.set_offset(Default::default());
    }
}

pub enum Content {
    Page(AnyElement),
    /// A list, and what's picked in it when there's space for both.
    List(gpui::Div, Option<AnyElement>),
}

/// What's on the sheet. The sheet keeps to the window's height and scrolls inside, except in a narrow
/// window, where it scrolls along with the large title.
pub fn page(
    owner: EntityId,
    header: Option<Header>,
    trouble: Option<AnyElement>,
    content: Content,
    scrolls: &Scrolls,
    theme: &Theme,
    cx: &App,
) -> AnyElement {
    let rows = |list: gpui::Div| list.flex().flex_col().gap_1().m(px(GAP - SHEET));
    let header = header.map(|header| header.render(theme));
    if sidebar::stacked(owner, cx) {
        let content = match content {
            Content::Page(page) => page,
            Content::List(list, _) => rows(list).into_any_element(),
        };
        return div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .gap_4()
            .children(header)
            .children(trouble)
            .child(content)
            .into_any_element();
    }
    let body = match content {
        Content::Page(page) => scrolling("page", page, &scrolls.page, theme).flex_1(),
        Content::List(list, None) => scrolling("list", rows(list), &scrolls.list, theme).flex_1(),
        Content::List(list, Some(detail)) => {
            let width = (room(owner, cx) * 0.38).clamp(220., 340.) + SHEET * 2.;
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(scrolling("list", rows(list), &scrolls.list, theme).flex_none().w(px(width)))
                .child(div().flex_none().w(px(1.)).bg(theme.foreground.alpha(0.08)))
                .child(scrolling("page", detail, &scrolls.page, theme).flex_1())
        }
    };
    div()
        .relative()
        .flex_grow(1.)
        .child(
            div()
                .absolute()
                .inset(px(-SHEET))
                .flex()
                .flex_col()
                .children(header.map(|header| div().flex_none().px(px(SHEET)).pt(px(SHEET)).child(header)))
                .children(trouble.map(|trouble| div().flex_none().px(px(SHEET)).pt(px(SHEET)).child(trouble)))
                .child(body),
        )
        .into_any_element()
}

fn scrolling(id: &'static str, content: impl IntoElement, scroll: &ScrollHandle, theme: &Theme) -> gpui::Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .min_w_0()
        .min_h_0()
        .child(
            div()
                .id(id)
                .track_scroll(scroll)
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(div().flex().flex_col().flex_grow(1.).flex_shrink_0().p(px(SHEET)).child(content)),
        )
        .child(scroll_edge(scroll, false, EDGE, 0., theme.sheet))
        .child(scroll_edge(scroll, true, EDGE, 14., theme.sheet))
}

pub struct Header {
    /// None in a narrow window, which has it in large above the page.
    title: Option<SharedString>,
    about: SharedString,
    pub actions: Vec<AnyElement>,
}

impl Header {
    pub fn new(owner: EntityId, title: impl Into<SharedString>, about: String, actions: Vec<AnyElement>, cx: &App) -> Self {
        let title = (!sidebar::stacked(owner, cx)).then(|| title.into());
        Self { title, about: about.into(), actions }
    }

    fn render(self, theme: &Theme) -> gpui::Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_h(px(32. + SHEET))
            .mx(px(-SHEET))
            .pl(px(TITLE))
            .pr(px(SHEET))
            .pb(px(SHEET))
            .border_b_1()
            .border_color(theme.foreground.alpha(0.08))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap_3()
                    .children(self.title.map(|title| div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child(title)))
                    .child(div().flex_none().text_size(px(14.)).text_color(theme.mist).child(self.about)),
            )
            .child(div().flex().flex_none().gap_2().children(self.actions))
    }
}

pub struct Item {
    pub id: SharedString,
    pub glyph: &'static str,
    pub title: SharedString,
    pub about: SharedString,
    pub pinned: bool,
    pub mono: bool,
    pub flagged: bool,
    /// Shows in place of `about`.
    pub warning: Option<SharedString>,
}

pub fn item(item: Item, current: bool, theme: &Theme) -> Stateful<gpui::Div> {
    let amber = super::deploy::amber_text(theme);
    let warned = item.warning.is_some();
    div()
        .id(item.id)
        .flex()
        .items_center()
        .gap_3()
        .px(px(TITLE - GAP))
        .py_2()
        .rounded(px(18.))
        .cursor_pointer()
        .map(|el| if current { el.bg(theme.foreground.alpha(0.07)) } else { el.hover(|el| el.bg(theme.hover)) })
        .child(icon(item.glyph).size(px(15.)).flex_none().text_color(if warned { amber } else { theme.mist }))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .truncate()
                                .text_size(if item.mono { px(14.) } else { px(15.) })
                                .line_height(px(20.))
                                .font_weight(FontWeight::MEDIUM)
                                .when(item.mono, |el| el.font_family(MONO))
                                .child(item.title),
                        )
                        .when(item.pinned, |el| {
                            el.child(icon("solid-star").size(px(10.)).flex_none().text_color(theme.mist))
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .text_color(if warned { amber } else { theme.mist })
                        .child(item.warning.unwrap_or(item.about)),
                ),
        )
        .when(item.flagged, |el| el.child(icon("triangle-exclamation").size(px(13.)).flex_none().text_color(amber)))
}

pub fn detail(
    glyph: &str,
    title: impl Into<SharedString>,
    about: impl Into<SharedString>,
    mono: bool,
    actions: Vec<AnyElement>,
    theme: &Theme,
) -> gpui::Div {
    div().flex().flex_col().gap_4().child(
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .size(px(40.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(12.))
                    .bg(theme.foreground.alpha(0.06))
                    .child(icon(glyph).size(px(17.)).text_color(theme.foreground.alpha(0.75))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(if mono { px(16.) } else { px(18.) })
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(mono, |el| el.font_family(MONO))
                            .child(title.into()),
                    )
                    .child(div().truncate().text_size(px(13.)).text_color(theme.mist).child(about.into())),
            )
            .children(actions),
    )
}

pub fn warning(text: impl Into<SharedString>, action: Option<AnyElement>, theme: &Theme) -> AnyElement {
    let amber = super::deploy::amber_text(theme);
    div()
        .flex()
        .items_center()
        .gap_3()
        .text_size(px(14.))
        .text_color(amber)
        .child(icon("triangle-exclamation").size(px(14.)).flex_none().text_color(amber))
        .child(div().flex_1().min_w_0().child(text.into()))
        .children(action)
        .into_any_element()
}

/// A card of values, whose first and last follow its corners.
pub fn fields(values: Vec<Value>, theme: &Theme, cx: &App) -> gpui::Div {
    let last = values.len().saturating_sub(1);
    let rows = values.into_iter().enumerate().map(|(n, value)| {
        field(value, theme, cx)
            .when(n == 0, |el| el.rounded_t(px(15.)))
            .when(n > 0, |el| el.border_t_1().border_color(theme.foreground.alpha(0.08)))
            .when(n == last, |el| el.rounded_b(px(15.)))
    });
    div().flex().flex_col().rounded(px(16.)).border_1().border_color(theme.border).children(rows)
}

#[derive(Default)]
pub struct Value {
    pub id: SharedString,
    pub label: SharedString,
    pub shown: SharedString,
    pub mono: bool,
    pub large: bool,
    /// Shows every line, rather than one that's cut short.
    pub whole: bool,
    pub extra: Option<SharedString>,
    pub copy: Option<Clip>,
    pub actions: Vec<AnyElement>,
}

pub struct Clip {
    pub value: String,
    /// Takes it off the clipboard again after a minute.
    pub secret: bool,
}

/// One value of a secret. Clicking anywhere on it copies it.
fn field(value: Value, theme: &Theme, cx: &App) -> Stateful<gpui::Div> {
    let copied = cx.try_global::<Copied>().is_some_and(|c| c.0.as_ref() == Some(&value.id));
    let hover = theme.hover;
    let id = value.id.clone();
    div()
        .id(value.id)
        .flex()
        .items_center()
        .gap_2()
        .min_h(px(56.))
        .pl_4()
        .pr_2()
        .py_2()
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(div().text_size(px(12.)).line_height(px(16.)).text_color(theme.mist).child(value.label))
                .child(
                    div()
                        .text_size(if value.large { px(20.) } else { px(14.) })
                        .line_height(if value.large { px(26.) } else { px(20.) })
                        .when(value.mono, |el| el.font_family(MONO))
                        .when(!value.whole, |el| el.truncate())
                        .child(value.shown),
                ),
        )
        .children(value.extra.map(|extra| div().flex_none().text_size(px(12.)).text_color(theme.mist).child(extra)))
        .children(value.actions)
        .map(|el| match value.copy {
            Some(copy) => el
                .cursor_pointer()
                .hover(move |el| el.bg(hover))
                .on_click(move |_, _, cx| {
                    super::passwords::touch(cx);
                    copy_from(id.clone(), &copy, cx);
                })
                .child(
                    div().size(px(36.)).flex_none().flex().items_center().justify_center().child(
                        icon(if copied { "check" } else { "copy" })
                            .size(px(14.))
                            .text_color(if copied { theme.primary } else { theme.mist }),
                    ),
                ),
            None => el,
        })
}

/// Which value was copied a moment ago.
#[derive(Default)]
struct Copied(Option<SharedString>);

impl gpui::Global for Copied {}

pub fn copy_from(id: SharedString, copy: &Clip, cx: &mut App) {
    if copy.secret {
        copy_secret(copy.value.clone(), cx);
    } else {
        cx.write_to_clipboard(ClipboardItem::new_string(copy.value.clone()));
    }
    cx.default_global::<Copied>().0 = Some(id.clone());
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED).await;
        cx.update(|cx| {
            if cx.default_global::<Copied>().0.as_ref() == Some(&id) {
                cx.default_global::<Copied>().0 = None;
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

fn copy_secret(value: String, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(CLIPBOARD_CLEAR).await;
        cx.update(|cx| {
            let same = cx.read_from_clipboard().and_then(|item| item.text()).is_some_and(|text| text == value);
            if same {
                cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
            }
        });
    })
    .detach();
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trouble {
    pub weak: bool,
    /// The other logins with the same password.
    pub reused: Vec<String>,
}

impl Trouble {
    pub fn text(&self) -> String {
        let others = names(&self.reused);
        match (self.reused.is_empty(), self.weak) {
            (true, _) => "This password is easy to guess.".into(),
            (false, false) => format!("Same password as {others}."),
            (false, true) => format!("Easy to guess, and the same as {others}."),
        }
    }
}

/// The names in a sentence, which stops at three.
pub fn names(all: &[String]) -> String {
    match all {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}

fn weak(password: &str) -> bool {
    let length = password.chars().count();
    let different = password.chars().collect::<HashSet<_>>().len();
    let digits = password.chars().all(|c| c.is_ascii_digit());
    let letters = password.chars().all(char::is_lowercase);
    length < SHORTEST || different < 5 || ((digits || letters) && length < 14)
}

/// The logins in a vault with a password worth changing.
pub fn troubles(entries: &[(String, Entry)]) -> HashMap<String, Trouble> {
    let logins = || entries.iter().filter(|(_, e)| e.kind == Kind::Login && !e.value("password").is_empty());
    let mut same: HashMap<&str, Vec<&(String, Entry)>> = HashMap::new();
    for login in logins() {
        same.entry(login.1.value("password")).or_default().push(login);
    }
    logins()
        .filter_map(|(id, entry)| {
            let password = entry.value("password");
            let reused = same[password].iter().filter(|(other, _)| other != id).map(|(_, e)| e.title.clone()).collect();
            let trouble = Trouble { weak: weak(password), reused };
            (trouble != Trouble::default()).then(|| (id.clone(), trouble))
        })
        .collect()
}

fn asks_for(which: &str, written: &str) -> Option<String> {
    match (which, written.split_once('/')) {
        ("server", None) => Some(written.to_owned()),
        ("server", Some(_)) => None,
        (_, Some((vault, name))) if vault == which => Some(name.to_owned()),
        _ => None,
    }
}

/// The services that start with `name` from the vault.
pub fn used_by(which: &str, name: &str, services: &[ServiceVault]) -> Vec<String> {
    let elsewhere = ["service", "inherited", "project"];
    services
        .iter()
        .filter(|v| {
            v.needs.iter().any(|n| {
                let from = n.from.as_deref();
                let here = match which {
                    "server" => from.is_some_and(|from| !elsewhere.contains(&from) && from != "vault"),
                    _ => from == Some("vault"),
                };
                here && asks_for(which, &n.name).as_deref() == Some(name)
            })
        })
        .map(|v| v.service.clone())
        .collect()
}

/// What services wait for that the vault could give them, with the services.
pub fn wanted(which: &str, services: &[ServiceVault]) -> Vec<(String, Vec<String>)> {
    let mut wanted: Vec<(String, Vec<String>)> = Vec::new();
    for vault in services {
        if which == "server" && vault.project.is_some() {
            continue;
        }
        for name in vault.needs.iter().filter(|n| n.from.is_none()).filter_map(|n| asks_for(which, &n.name)) {
            match wanted.iter_mut().find(|(other, _)| *other == name) {
                Some((_, services)) => services.push(vault.service.clone()),
                None => wanted.push((name, vec![vault.service.clone()])),
            }
        }
    }
    wanted.sort();
    wanted
}

#[cfg(test)]
mod tests {
    use api::Need;

    use super::*;

    fn login(id: &str, title: &str, password: &str) -> (String, Entry) {
        let mut entry = Entry::new(Kind::Login);
        entry.title = title.into();
        entry.fields.iter_mut().find(|f| f.key == "password").unwrap().value = password.into();
        (id.into(), entry)
    }

    #[test]
    fn weak_and_reused_passwords_stand_out() {
        let good = "Vq7!mzPw2#xKtr9b";
        let found = troubles(&[
            login("1", "Mail", good),
            login("2", "Shop", "correct horse battery"),
            login("3", "Trains", "correct horse battery"),
            login("4", "Bank", "1234"),
            login("5", "Empty", ""),
        ]);
        assert_eq!(found.len(), 3);
        assert_eq!(found["2"], Trouble { weak: false, reused: vec!["Trains".into()] });
        assert_eq!(found["2"].text(), "Same password as Trains.");
        assert_eq!(found["4"], Trouble { weak: true, reused: Vec::new() });
        for (password, expected) in [("aaaaaaaaaaaaaaaaaaaa", true), ("8402918374", true), ("sunflowers", true), (good, false)] {
            assert_eq!(weak(password), expected, "{password}");
        }
    }

    #[test]
    fn several_logins_with_one_password_read_well() {
        let trouble = |n: usize| Trouble { weak: false, reused: (0..n).map(|n| format!("Site {n}")).collect() };
        assert_eq!(trouble(2).text(), "Same password as Site 0 and Site 1.");
        assert_eq!(trouble(5).text(), "Same password as Site 0, Site 1 and 3 others.");
    }

    fn service(service: &str, project: Option<&str>, needs: &[(&str, Option<&str>)]) -> ServiceVault {
        ServiceVault {
            service: service.into(),
            project: project.map(Into::into),
            needs: needs.iter().map(|(name, from)| Need { name: (*name).into(), from: from.map(Into::into), vault: None }).collect(),
            own: Vec::new(),
            removed: false,
            locked: false,
        }
    }

    #[test]
    fn a_vault_knows_what_uses_it_and_what_waits_for_it() {
        let services = vec![
            service("api", None, &[("DB_PASSWORD", Some("server")), ("API_KEY", None), ("mail/SMTP_KEY", Some("vault"))]),
            service("worker", None, &[("DB_PASSWORD", Some("service")), ("API_KEY", None), ("mail/SMTP_USER", None)]),
            service("web", Some("shop"), &[("DB_PASSWORD", Some("server")), ("SESSION_KEY", None)]),
        ];
        assert_eq!(used_by("server", "DB_PASSWORD", &services), ["api", "web"]);
        assert_eq!(used_by("mail", "SMTP_KEY", &services), ["api"]);
        assert_eq!(wanted("server", &services), [("API_KEY".to_owned(), vec!["api".to_owned(), "worker".to_owned()])]);
        assert_eq!(wanted("mail", &services),[("SMTP_USER".to_owned(), vec!["worker".to_owned()])]);
    }
}
