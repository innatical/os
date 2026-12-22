use api::Server;
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
    Focusable, div, prelude::FluentBuilder, px,
};

use crate::{
    apps::sidebar::sidebar_item,
    data,
    errors::error_text,
    parts::problem,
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
    let toolbar = cx.new(|cx| Toolbar::new(terminal.clone(), cx));
    (terminal.into(), Chrome { toolbar: toolbar.into(), scrolls })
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
            Some(Host::Remote(_)) => this.find(cx),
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
                    false => this.select(0, cx),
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
            self.select(at, cx);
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
                        let at = this.add(node, Some(session.id), cx);
                        this.select(at, cx);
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

    fn close(&mut self, at: usize, cx: &mut Context<Self>) {
        if at >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(at);
        tab.view.update(cx, |v, _| v.close());
        if let (Some(id), true) = (tab.id, Self::remote(cx)) {
            let api = cx.global::<Session>().api.clone();
            let node = tab.node;
            cx.background_spawn(async move {
                let _ = api.close_terminal(node.as_deref(), &id).await;
            })
            .detach();
        }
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
    }

    fn name(&self, tab: &Tab, cx: &App) -> SharedString {
        tab.view.read(cx).title.clone().unwrap_or_else(|| format!("Terminal {}", tab.number).into())
    }

    fn heading(text: SharedString, first: bool, theme: &Theme) -> AnyElement {
        div()
            .px(px(14.))
            .when(!first, |el| el.pt(px(14.)))
            .pb_1()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.mist)
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(text.to_uppercase())
            .into_any_element()
    }

    fn section(&self, node: Option<&str>, every: bool, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut items = Vec::new();
        for (at, tab) in self.tabs.iter().enumerate() {
            if !every && tab.node.as_deref() != node {
                continue;
            }
            let ended = tab.view.read(cx).ended.is_some();
            let item = sidebar_item(self.name(tab, cx), if ended { "circle-exclamation" } else { "terminal" }, self.current == Some(at), theme)
                .id(("terminal-tab", at))
                .on_click(cx.listener(move |this, _, _, cx| this.select(at, cx)));
            items.push(item.into_any_element());
        }
        let node = node.map(str::to_owned);
        items.push(
            sidebar_item("New terminal", "plus", false, theme)
                .id(SharedString::from(format!("new-terminal-{}", node.as_deref().unwrap_or(""))))
                .on_click(cx.listener(move |this, _, _, cx| this.create(node.clone(), cx)))
                .into_any_element(),
        );
        items
    }

    fn sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !Self::remote(cx) {
            let mut nav = vec![Self::heading("This computer".into(), true, theme)];
            nav.extend(self.section(None, true, theme, cx));
            return nav;
        }
        let servers = nodes(cx);
        if servers.len() < 2 {
            let me = servers.first().map(|s| s.id.clone());
            let mut nav = vec![Self::heading(
                servers.first().map_or("This server".into(), |s| s.name.clone().into()),
                true,
                theme,
            )];
            nav.extend(self.section(me.as_deref(), true, theme, cx));
            return nav;
        }
        let mut nav = Vec::new();
        for (index, server) in servers.iter().enumerate() {
            let label: SharedString = if server.primary {
                format!("{} · Primary", server.name).into()
            } else {
                server.name.clone().into()
            };
            nav.push(Self::heading(label, index == 0, theme));
            if server.health == "down" && !server.me {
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
        let nav = self.sidebar(&theme, cx);
        let body = self.body(&theme, cx);
        div()
            .relative()
            .size_full()
            .flex()
            .gap_x_3()
            .child(
                div().relative().w(px(176.)).flex_none().ml(px(-16.)).child(
                    div()
                        .id("terminal-sidebar")
                        .track_scroll(&self.sidebar)
                        .overflow_y_scroll()
                        .absolute()
                        .inset_0()
                        .pt(px(BAR))
                        .child(div().flex().flex_col().gap_1().children(nav))
                        .child(div().h_3()),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .mr(px(-8.))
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
                    ),
            )
    }
}

struct Toolbar {
    terminal: Entity<Terminal>,
}

impl Toolbar {
    fn new(terminal: Entity<Terminal>, cx: &mut Context<Self>) -> Self {
        cx.observe(&terminal, |_, _, cx| cx.notify()).detach();
        Self { terminal }
    }
}

impl Render for Toolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let terminal = self.terminal.read(cx);
        let current = terminal.current.and_then(|at| terminal.tabs.get(at).map(|t| (at, t.node.clone())));
        let node = current.as_ref().and_then(|(_, node)| node.clone());
        let entity = self.terminal.clone();
        let close = entity.clone();
        div()
            .flex_1()
            .flex()
            .justify_end()
            .gap_2()
            .when_some(current.map(|(at, _)| at), |el, at| {
                el.child(
                    button("toolbar-close", "Close", Variant::Ghost, Size::Default, &theme)
                        .on_click(move |_, _, cx| close.update(cx, |t, cx| t.close(at, cx))),
                )
            })
            .child(
                button("toolbar-new", "New terminal", Variant::Secondary, Size::Default, &theme)
                    .on_click(move |_, _, cx| entity.update(cx, |t, cx| t.create(node.clone(), cx))),
            )
    }
}
