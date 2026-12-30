use api::Server;
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, EmptyView, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
    Focusable, div, prelude::FluentBuilder, px,
};

use crate::{
    apps::sidebar::{self, heading_button, nav_item, section_heading, sidebar_item},
    color::Color,
    data,
    errors::error_text,
    parts::problem,
    screen::Screen,
    session::Session,
    term::{self, Host, TermEvent, TermView},
    theme::Theme,
    widgets::{Size, Variant, button, icon},
    wm::{BAR, Chrome},
};

struct Tab {
    node: Option<String>,
    id: Option<String>,
    number: usize,
    view: Entity<TermView>,
    connected: bool,
    _events: Subscription,
}

pub struct Terminal {
    tabs: Vec<Tab>,
    current: Option<usize>,
    numbered: usize,
    found: bool,
    focus: bool,
    problem: Option<SharedString>,
    sidebar: ScrollHandle,
}

pub fn open(cx: &mut App) -> (AnyView, Chrome) {
    let terminal = cx.new(Terminal::new);
    let scrolls = vec![terminal.read(cx).sidebar.clone()];
    (terminal.into(), Chrome { toolbar: cx.new(|_| EmptyView).into(), scrolls, stacks: true })
}

fn nodes(cx: &App) -> Vec<Server> {
    let mut servers = data::query_ref::<data::Servers>(cx).unwrap_or_default();
    servers.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    servers
}

impl Terminal {
    fn new(cx: &mut Context<Self>) -> Self {
        data::watch::<data::Servers, _>(cx);
        let mut this = Self {
            tabs: Vec::new(),
            current: None,
            numbered: 0,
            found: false,
            focus: false,
            problem: None,
            sidebar: ScrollHandle::new(),
        };
        match term::host(cx) {
            Some(Host::Remote(_)) => {
                crate::sync::on(&["terminals"], cx, |this, cx| this.rescan(cx));
                this.find(cx)
            }
            _ => {
                this.found = true;
                this.create(None, cx);
            }
        }
        this
    }

    fn remote(cx: &App) -> bool {
        matches!(term::host(cx), Some(Host::Remote(_)))
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let servers = api.servers().await.unwrap_or_default();
            let mut found = Vec::new();
            if servers.is_empty() {
                found.extend(api.terminals(None).await.unwrap_or_default().into_iter().map(|t| (None, t)));
            }
            for server in servers.iter().filter(|s| s.me || s.health != "down") {
                let listed = api.terminals(Some(&server.id)).await.unwrap_or_default();
                found.extend(listed.into_iter().map(|t| (Some(server.id.clone()), t)));
            }
            let _ = this.update(cx, |this, cx| {
                this.found = true;
                for (node, session) in found {
                    this.add(node, Some(session.id), cx);
                }
                match this.tabs.is_empty() {
                    true => {
                        let first = nodes(cx).into_iter().next().map(|s| s.id);
                        this.create(first, cx);
                    }
                    false => this.show(0, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, node: Option<String>, id: Option<String>, cx: &mut Context<Self>) -> usize {
        self.numbered += 1;
        let view = cx.new(TermView::new);
        let events = cx.subscribe(&view, |this, view, event, cx| {
            if let TermEvent::Ended = event
                && let Some(at) = this.tabs.iter().position(|t| t.view == view)
            {
                this.tabs[at].connected = false;
            }
            cx.notify();
        });
        self.tabs.push(Tab { node, id, number: self.numbered, view, connected: false, _events: events });
        self.tabs.len() - 1
    }

    fn select(&mut self, at: usize, cx: &mut Context<Self>) {
        if at >= self.tabs.len() {
            return;
        }
        self.current = Some(at);
        self.focus = true;
        if !self.tabs[at].connected && self.tabs[at].view.read(cx).ended.is_none() {
            self.connect(at, cx);
        }
        cx.notify();
    }

    /// Selects a terminal and, in a narrow window, opens it over the list.
    fn show(&mut self, at: usize, cx: &mut Context<Self>) {
        self.select(at, cx);
        if let Some(tab) = self.tabs.get(at) {
            sidebar::show(cx.entity_id(), self.name(tab, cx), cx);
        }
    }

    fn connect(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(host) = term::host(cx) else { return };
        let tab = &mut self.tabs[at];
        tab.connected = true;
        let view = tab.view.clone();
        let (cols, rows) = view.read(cx).grid().unwrap_or((80, 24));
        match host {
            Host::Local(spawn) => {
                let (sender, receiver) = futures::channel::mpsc::unbounded();
                match spawn(cols, rows, sender) {
                    Ok(link) => view.update(cx, |v, cx| v.listen(link, receiver, cx)),
                    Err(error) => view.update(cx, |v, cx| v.fail(error, cx)),
                }
            }
            Host::Remote(socket) => {
                let Some(id) = tab.id.clone() else { return };
                let node = tab.node.clone();
                let api = cx.global::<Session>().api.clone();
                cx.spawn(async move |_, cx| {
                    let url = api.terminal_socket(node.as_deref(), &id, cols, rows).await;
                    let _ = view.update(cx, |view, cx| match url {
                        Ok(url) => {
                            let (sender, receiver) = futures::channel::mpsc::unbounded();
                            let link = socket(url, sender);
                            view.reset();
                            view.listen(link, receiver, cx);
                        }
                        Err(error) => view.fail(error_text(&error), cx),
                    });
                })
                .detach();
            }
        }
    }

    fn create(&mut self, node: Option<String>, cx: &mut Context<Self>) {
        self.problem = None;
        if !Self::remote(cx) {
            let at = self.add(None, None, cx);
            self.show(at, cx);
            return;
        }
        let api = cx.global::<Session>().api.clone();
        let (cols, rows) = self
            .current
            .and_then(|at| self.tabs.get(at))
            .and_then(|t| t.view.read(cx).grid())
            .unwrap_or((80, 24));
        cx.spawn(async move |this, cx| {
            let opened = api.open_terminal(node.as_deref(), cols, rows).await;
            let _ = this.update(cx, |this, cx| {
                match opened {
                    Ok(session) => {
                        let at = match this.tabs.iter().position(|t| t.id.as_ref() == Some(&session.id)) {
                            Some(at) => at,
                            None => this.add(node, Some(session.id), cx),
                        };
                        this.show(at, cx);
                    }
                    Err(error) => {
                        this.problem = Some(match error.code.as_str() {
                            "no_account" => "You don't have an account on this server yet.".into(),
                            "too_many_terminals" => "Close a terminal on this server to open another.".into(),
                            _ => error_text(&error).into(),
                        })
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        if !self.found {
            return;
        }
        let api = cx.global::<Session>().api.clone();
        cx.spawn(async move |this, cx| {
            let servers = api.servers().await.unwrap_or_default();
            let mut nodes: Vec<Option<String>> = Vec::new();
            if servers.is_empty() {
                nodes.push(None);
            }
            nodes.extend(servers.iter().filter(|s| s.me || s.health != "down").map(|s| Some(s.id.clone())));
            let mut reached = Vec::new();
            let mut listed = Vec::new();
            for node in nodes {
                if let Ok(found) = api.terminals(node.as_deref()).await {
                    listed.extend(found.into_iter().map(|t| (node.clone(), t.id)));
                    reached.push(node);
                }
            }
            let _ = this.update(cx, |this, cx| {
                let gone: Vec<usize> = this
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(at, t)| {
                        let watching = this.current == Some(*at) && t.view.read(cx).ended.is_some();
                        !watching
                            && reached.contains(&t.node)
                            && t.id.as_ref().is_some_and(|id| !listed.iter().any(|(n, i)| i == id && *n == t.node))
                    })
                    .map(|(at, _)| at)
                    .collect();
                for at in gone.into_iter().rev() {
                    this.remove(at, cx);
                }
                for (node, id) in listed {
                    if !this.tabs.iter().any(|t| t.id.as_ref() == Some(&id)) {
                        this.add(node, Some(id), cx);
                    }
                }
                if this.current.is_none() && !this.tabs.is_empty() {
                    this.select(0, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.remove(at, cx) else { return };
        if let (Some(id), true) = (tab.id, Self::remote(cx)) {
            let api = cx.global::<Session>().api.clone();
            let node = tab.node;
            cx.background_spawn(async move {
                let _ = api.close_terminal(node.as_deref(), &id).await;
            })
            .detach();
        }
    }

    fn remove(&mut self, at: usize, cx: &mut Context<Self>) -> Option<Tab> {
        if at >= self.tabs.len() {
            return None;
        }
        let tab = self.tabs.remove(at);
        tab.view.update(cx, |v, _| v.close());
        self.current = match self.current {
            _ if self.tabs.is_empty() => None,
            Some(current) if current > at => Some(current - 1),
            Some(current) => Some(current.min(self.tabs.len() - 1)),
            None => None,
        };
        if let Some(current) = self.current {
            self.select(current, cx);
        }
        cx.notify();
        Some(tab)
    }

    fn name(&self, tab: &Tab, cx: &App) -> SharedString {
        tab.view.read(cx).process.clone().unwrap_or_else(|| format!("Terminal {}", tab.number).into())
    }

    fn section(&self, node: Option<&str>, every: bool, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let owner = cx.entity_id();
        let listing = sidebar::listing(owner, cx);
        let mut items = Vec::new();
        for (at, tab) in self.tabs.iter().enumerate() {
            if !every && tab.node.as_deref() != node {
                continue;
            }
            let ended = tab.view.read(cx).ended.is_some();
            let group = SharedString::from(format!("terminal-tab-{at}"));
            let close = SharedString::from(format!("terminal-close-{at}"));
            let glyph = if ended { "circle-exclamation" } else { "terminal" };
            let mist = theme.mist;
            let foreground = theme.foreground;
            let item = nav_item(owner, self.name(tab, cx), glyph, self.current == Some(at), theme, cx)
                .id(("terminal-tab", at))
                .group(group.clone())
                .relative()
                .pr(px(if listing { 64. } else { 36. }))
                .on_click(cx.listener(move |this, _, _, cx| this.show(at, cx)))
                .child(
                    div()
                        .id(("terminal-close", at))
                        .absolute()
                        .right(px(if listing { 38. } else { 12. }))
                        .top_0()
                        .bottom_0()
                        .flex()
                        .items_center()
                        .group(close.clone())
                        .when(!listing, |el| el.invisible().group_hover(group, |s| s.visible()))
                        .child(
                            icon("xmark")
                                .size_3p5()
                                .text_color(mist)
                                .group_hover(close, move |s| s.text_color(foreground)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close(at, cx);
                        })),
                );
            items.push(item.into_any_element());
        }
        if every {
            let node = node.map(str::to_owned);
            items.push(
                sidebar_item("New terminal", "plus", false, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.create(node.clone(), cx)))
                    .into_any_element(),
            );
        }
        items
    }

    fn sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !Self::remote(cx) {
            return self.section(None, true, theme, cx);
        }
        let servers = nodes(cx);
        if servers.len() < 2 {
            let me = servers.first().map(|s| s.id.clone());
            return self.section(me.as_deref(), true, theme, cx);
        }
        let mut nav = Vec::new();
        for (index, server) in servers.iter().enumerate() {
            let label: SharedString = if server.primary {
                format!("{} · Primary", server.name).into()
            } else {
                server.name.clone().into()
            };
            let down = server.health == "down" && !server.me;
            let add = (!down).then(|| {
                let node = Some(server.id.clone());
                heading_button(format!("new-terminal-{}", server.id), "plus", theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.create(node.clone(), cx)))
                    .into_any_element()
            });
            nav.push(section_heading(&label, index == 0, add, theme));
            if down {
                nav.push(
                    div()
                        .px(px(14.))
                        .py_1()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child("Can't reach this server.")
                        .into_any_element(),
                );
                continue;
            }
            nav.extend(self.section(Some(&server.id), false, theme, cx));
        }
        nav
    }

    /// The keys a phone's keyboard doesn't have, shown above it.
    fn keys(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.current.and_then(|at| self.tabs.get(at))?;
        let view = &tab.view;
        let (held, selected) = {
            let shown = view.read(cx);
            (shown.holding, shown.selected_text().is_some())
        };
        let key = |id: &'static str, face: AnyElement, on: bool, press: fn(&mut TermView, &mut Window, &mut Context<TermView>)| {
            let view = view.clone();
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(38.))
                .min_w(px(40.))
                .px(px(11.))
                .rounded(px(12.))
                .text_size(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|el| match on {
                    true => el.bg(theme.primary).text_color(Color::WHITE),
                    false => el.bg(theme.raised).text_color(theme.foreground),
                })
                // Keeps the terminal focused, so the keyboard stays open.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| view.update(cx, |view, cx| press(view, window, cx)))
                .child(face)
        };
        let word = |text: &'static str| text.into_any_element();
        let glyph = |glyph: gpui::Svg| glyph.size(px(15.)).text_color(theme.foreground).into_any_element();
        let row = div()
            .id("terminal-keys")
            .flex()
            .flex_none()
            .gap(px(6.))
            .overflow_x_scroll()
            .when(selected, |el| {
                el.child(key("key-copy", word("Copy"), false, |view, _, cx| view.copy(cx)))
            })
            .child(key("key-escape", word("esc"), false, |view, _, cx| view.tap("escape", cx)))
            .child(key("key-tab", word("tab"), false, |view, _, cx| view.tap("tab", cx)))
            .child(key("key-control", word("ctrl"), held.control, |view, _, cx| {
                view.hold(|held| held.control = !held.control, cx)
            }))
            .child(key("key-alt", word("alt"), held.alt, |view, _, cx| view.hold(|held| held.alt = !held.alt, cx)))
            .child(key("key-up", glyph(icon("arrow-up")), false, |view, _, cx| view.tap("up", cx)))
            .child(key("key-down", glyph(icon("arrow-down")), false, |view, _, cx| view.tap("down", cx)))
            .child(key("key-left", glyph(icon("arrow-left")), false, |view, _, cx| view.tap("left", cx)))
            .child(key("key-right", glyph(icon("arrow-right")), false, |view, _, cx| view.tap("right", cx)))
            .child(key("key-paste", word("Paste"), false, |view, window, cx| view.paste(window, cx)))
            .child(key("key-slash", word("/"), false, |view, _, cx| view.tap("/", cx)))
            .child(key("key-dash", word("-"), false, |view, _, cx| view.tap("-", cx)))
            .child(key("key-pipe", word("|"), false, |view, _, cx| view.tap("|", cx)))
            .child(key("key-tilde", word("~"), false, |view, _, cx| view.tap("~", cx)));
        Some(row.into_any_element())
    }

    fn body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.current.and_then(|at| self.tabs.get(at)) else {
            let text = if self.found { "Open a terminal to get started." } else { "Looking for your terminals…" };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(theme.mist)
                .child(icon("terminal").size(px(28.)).text_color(theme.mist))
                .child(text)
                .into_any_element();
        };
        let ended = tab.view.read(cx).ended.clone();
        let at = self.current.unwrap_or(0);
        div()
            .relative()
            .size_full()
            .child(tab.view.clone())
            .children(ended.map(|reason| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded_b(px(14.))
                    .bg(theme.card)
                    .border_t_1()
                    .border_color(theme.line)
                    .child(div().flex_1().min_w_0().text_size(px(14.)).child(reason))
                    .when(Self::remote(cx) && tab.id.is_some(), |el| {
                        el.child(
                            button("reconnect", "Reconnect", Variant::Outline, Size::Default, theme)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(tab) = this.tabs.get(at) {
                                        tab.view.update(cx, |v, _| v.ended = None);
                                    }
                                    this.connect(at, cx);
                                })),
                        )
                    })
                    .child(
                        button("close-terminal", "Close", Variant::Secondary, Size::Default, theme)
                            .on_click(cx.listener(move |this, _, _, cx| this.close(at, cx))),
                    )
            }))
            .into_any_element()
    }
}

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.focus)
            && let Some(tab) = self.current.and_then(|at| self.tabs.get(at))
        {
            let focus = tab.view.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        let owner = cx.entity_id();
        let title = self.current.and_then(|at| self.tabs.get(at)).map(|tab| self.name(tab, cx));
        sidebar::retitle(owner, title, cx);
        let nav = self.sidebar(&theme, cx);
        if sidebar::listing(owner, cx) {
            return div()
                .flex()
                .flex_col()
                .flex_grow(1.)
                .gap_3()
                .children(self.problem.clone().map(|p| problem(p, &theme)))
                .child(sidebar::list(nav));
        }
        let body = self.body(&theme, cx);
        let keys = (Screen::of(window).keyboard > 0.).then(|| self.keys(&theme, cx)).flatten();
        let beside = !sidebar::stacked(owner, cx);
        let width = sidebar::width(owner, "terminal", cx);
        div()
            .relative()
            .size_full()
            .flex()
            .gap_x(px(sidebar::GAP))
            .children(beside.then(|| {
                div().relative().w(px(width)).flex_none().ml(px(-sidebar::OUTSET)).child(
                    div()
                        .id("terminal-sidebar")
                        .track_scroll(&self.sidebar)
                        .overflow_y_scroll()
                        .absolute()
                        .inset_0()
                        .pt(px(BAR))
                        .child(div().flex().flex_col().gap_1().children(nav))
                        .child(div().h_3()),
                )
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .mr(px(-8.))
                    .when(!beside, |el| el.ml(px(-8.)))
                    .pt(px(BAR))
                    .pb_3()
                    .gap_3()
                    .children(self.problem.clone().map(|p| problem(p, &theme)))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .rounded(px(14.))
                            .overflow_hidden()
                            .bg(theme.sheet)
                            .child(body),
                    )
                    .children(keys),
            )
            .children(beside.then(|| sidebar::grip(owner, "terminal", width - sidebar::OUTSET, cx)))
    }
}
