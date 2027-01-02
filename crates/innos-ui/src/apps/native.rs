use std::{collections::HashMap, rc::Rc, time::Duration};

use api::{ApiError, FieldKind, NativeApp, NativeScreen, UiIcon, UiLayout, UiMenuItem, UiNode, UiTree};
use gpui::{
    AnyElement, AnyView, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, img, prelude::FluentBuilder, px,
};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde_json::json;

use crate::{
    DISPLAY, MONO,
    apps::{
        sidebar::{self, heading_button, nav_item, section_heading, sidebar_item, split_with},
        vault::{self, Content, Scrolls},
    },
    chart::{dial, sparkline},
    color::Color,
    errors::error_text,
    context_menu::{self, ContextMenuExt},
    menu::{Item, item},
    parts::{meter, problem, tabular},
    select::Select,
    session::Session,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, button, icon, switch},
    wm::lit,
};

fn symbol(name: &str) -> &'static str {
    match name {
        "plus" => "plus",
        "compose" => "pen-to-square",
        "trash" => "trash",
        "pin" => "thumbtack",
        "unpin" => "thumbtack-slash",
        "search" => "magnifying-glass",
        "folder" => "folder",
        "note" => "note-sticky",
        "back" => "arrow-left",
        "more" => "ellipsis",
        "share" => "arrow-up-from-bracket",
        "edit" => "pen",
        "check" => "check",
        "close" => "xmark",
        "settings" => "gear",
        "star" => "star",
        "archive" => "box-archive",
        "download" => "download",
        "upload" => "upload",
        "refresh" => "arrows-rotate",
        "link" => "link",
        "copy" => "copy",
        "calendar" => "calendar",
        "clock" => "clock",
        "list" => "list",
        "grid" => "grid-2",
        "person" => "user",
        _ => "circle",
    }
}

fn icon_view(ui: &UiIcon, size: f32, color: Color, cx: &mut App) -> AnyElement {
    match ui {
        UiIcon::Symbol { symbol: name } => icon(symbol(name))
            .size(px(size))
            .flex_none()
            .text_color(color)
            .into_any_element(),
        UiIcon::Image { image } => match crate::dock::decode_image(image, cx) {
            Some(picture) => img(picture).size(px(size)).flex_none().into_any_element(),
            None => div().size(px(size)).into_any_element(),
        },
    }
}

fn tone_color(tone: &str, theme: &Theme) -> Color {
    match tone {
        "muted" => theme.mist,
        "primary" => theme.primary,
        "good" => Color::hex(0x10b981),
        "warning" => Color::hex(0xf59e0b),
        "danger" => theme.destructive,
        _ => theme.foreground,
    }
}

fn gap(size: &str) -> Pixels {
    match size {
        "small" => px(8.),
        "large" => px(32.),
        _ => px(16.),
    }
}

fn locale() -> serde_json::Value {
    let offset = jiff::Zoned::now().offset().seconds() / 60;
    json!({ "offset": offset, "hour12": false })
}

fn pressed(event: &KeyDownEvent, keys: &str) -> bool {
    let mut parts: Vec<&str> = keys.split('+').collect();
    let key = parts.pop().unwrap_or("");
    let m = event.keystroke.modifiers;
    let mac = crate::apple();
    let want = |name: &str| parts.contains(&name);
    let platform = if mac { want("mod") } else { false };
    let control = if mac {
        want("ctrl")
    } else {
        want("mod") || want("ctrl")
    };
    let name = match key {
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        other => other,
    };
    event.keystroke.key.eq_ignore_ascii_case(name)
        && m.platform == platform
        && m.control == control
        && m.alt == want("alt")
        && m.shift == want("shift")
}

pub fn markdown(text: &str, theme: &Theme) -> AnyElement {
    let mut blocks: Vec<AnyElement> = Vec::new();
    let mut spans: Vec<(String, bool, bool, bool, bool)> = Vec::new();
    let (mut strong, mut em, mut strike) = (false, false, false);
    let mut heading: Option<HeadingLevel> = None;
    let mut list: Vec<Option<u64>> = Vec::new();
    let mut quote = 0;
    let mut code_block: Option<String> = None;
    let flush = |spans: &mut Vec<(String, bool, bool, bool, bool)>,
                 blocks: &mut Vec<AnyElement>,
                 heading: Option<HeadingLevel>,
                 prefix: Option<String>,
                 quote: usize| {
        if spans.is_empty() {
            return;
        }
        let size = match heading {
            Some(HeadingLevel::H1) => 24.,
            Some(HeadingLevel::H2) => 20.,
            Some(HeadingLevel::H3) => 18.,
            _ => 16.,
        };
        let mut line = div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .text_size(px(size))
            .when(heading.is_some(), |el| el.font_weight(FontWeight::SEMIBOLD));
        for (text, bold, italic, mono, cross) in spans.drain(..) {
            for word in text.split_inclusive(' ') {
                line = line.child(
                    div()
                        .whitespace_nowrap()
                        .when(bold, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .when(italic, |el| el.italic())
                        .when(cross, |el| el.line_through())
                        .when(mono, |el| {
                            el.font_family(MONO)
                                .text_size(px(size * 0.9))
                                .px_1()
                                .rounded_sm()
                                .bg(theme.foreground.alpha(0.1))
                        })
                        .child(word.replace(' ', "\u{00a0}")),
                );
            }
        }
        let row = div()
            .flex()
            .gap_2()
            .children(prefix.map(|p| div().flex_none().text_color(theme.mist).child(p)))
            .child(line.min_w_0().flex_1());
        let row = if quote > 0 {
            div()
                .pl_3()
                .border_l_2()
                .border_color(theme.border)
                .text_color(theme.mist)
                .child(row)
        } else {
            row
        };
        blocks.push(row.into_any_element());
    };
    let mut prefix: Option<String> = None;
    for event in Parser::new_ext(
        text,
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    ) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => heading = Some(level),
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut spans, &mut blocks, heading, prefix.take(), quote);
                heading = None;
            }
            Event::End(TagEnd::Paragraph) => {
                flush(&mut spans, &mut blocks, None, prefix.take(), quote)
            }
            Event::Start(Tag::BlockQuote(_)) => quote += 1,
            Event::End(TagEnd::BlockQuote(_)) => quote = quote.saturating_sub(1),
            Event::Start(Tag::List(start)) => list.push(start),
            Event::End(TagEnd::List(_)) => {
                list.pop();
            }
            Event::Start(Tag::Item) => {
                let depth = list.len().saturating_sub(1);
                let mark = match list.last_mut() {
                    Some(Some(n)) => {
                        let mark = format!("{n}.");
                        *n += 1;
                        mark
                    }
                    _ => "\u{2022}".into(),
                };
                prefix = Some(format!("{}{mark}", "\u{00a0}".repeat(depth * 4)));
            }
            Event::End(TagEnd::Item) => flush(&mut spans, &mut blocks, None, prefix.take(), quote),
            Event::TaskListMarker(done) => {
                prefix = Some(if done {
                    "\u{2611}".into()
                } else {
                    "\u{2610}".into()
                })
            }
            Event::Start(Tag::Strong) => strong = true,
            Event::End(TagEnd::Strong) => strong = false,
            Event::Start(Tag::Emphasis) => em = true,
            Event::End(TagEnd::Emphasis) => em = false,
            Event::Start(Tag::Strikethrough) => strike = true,
            Event::End(TagEnd::Strikethrough) => strike = false,
            Event::Start(Tag::CodeBlock(_)) => code_block = Some(String::new()),
            Event::End(TagEnd::CodeBlock) => {
                if let Some(body) = code_block.take() {
                    blocks.push(
                        div()
                            .p_3()
                            .rounded_xl()
                            .bg(theme.foreground.alpha(0.05))
                            .font_family(MONO)
                            .text_size(px(13.))
                            .children(body.lines().map(|l| {
                                div().whitespace_nowrap().child(if l.is_empty() {
                                    " ".to_owned()
                                } else {
                                    l.to_owned()
                                })
                            }))
                            .into_any_element(),
                    );
                }
            }
            Event::Code(text) => spans.push((text.to_string(), strong, em, true, strike)),
            Event::Text(text) => match code_block.as_mut() {
                Some(body) => body.push_str(&text),
                None => spans.push((text.to_string(), strong, em, false, strike)),
            },
            Event::SoftBreak => spans.push((" ".into(), strong, em, false, strike)),
            Event::HardBreak => flush(&mut spans, &mut blocks, heading, prefix.take(), quote),
            Event::Rule => blocks.push(div().h(px(1.)).bg(theme.line).into_any_element()),
            _ => {}
        }
    }
    flush(&mut spans, &mut blocks, heading, prefix.take(), quote);
    div()
        .flex()
        .flex_col()
        .gap_3()
        .line_height(px(26.))
        .children(blocks)
        .into_any_element()
}

struct Editor {
    input: Entity<TextInput>,
    sent: String,
    timer: Option<Task<()>>,
}

pub struct WidgetSource {
    pub name: String,
    pub size: &'static str,
    pub open: Rc<dyn Fn(String, &mut App)>,
}

pub fn open(app: NativeApp, route: String, cx: &mut App) -> (AnyView, AnyView) {
    let window = cx.new(|cx| NativeWindow::new(app, route, cx));
    let tools = cx.new(|cx| Tools::new(window.clone(), cx));
    (window.into(), tools.into())
}

struct Tools {
    window: Entity<NativeWindow>,
}

impl Tools {
    fn new(window: Entity<NativeWindow>, cx: &mut Context<Self>) -> Self {
        cx.observe(&window, |_, _, cx| cx.notify()).detach();
        Self { window }
    }
}

impl Render for Tools {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window.update(cx, |window, cx| {
            let mut theme = window.theme(cx);
            theme.kit.raised = lit(&theme);
            let toolbar = window.toolbar(&theme, cx);
            let current = window.chrome.sidebar.iter().find(|e| e.current).map(|e| e.label.clone());
            div().flex_1().min_w_0().map(|el| match current.filter(|_| sidebar::line(cx.entity_id(), cx).is_some()) {
                Some(title) => el.child(sidebar::heading(title, None, toolbar, &theme)),
                None => el.children(toolbar),
            })
        })
    }
}

/// Which pane of a split a narrow window is on.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Items,
    Detail,
    /// Back was pressed, and the app hasn't answered yet.
    Leaving,
}

pub struct NativeWindow {
    widget: Option<WidgetSource>,
    refresh: Option<Task<()>>,
    app: NativeApp,
    route: String,
    state: Option<String>,
    tree: Option<UiTree>,
    chrome: api::UiChrome,
    busy: bool,
    error: Option<SharedString>,
    queue: Vec<(serde_json::Value, bool)>,
    /// Where to go once what's queued for the current place is done.
    next: Option<String>,
    running: bool,
    forms: HashMap<usize, HashMap<String, String>>,
    inputs: HashMap<String, Entity<TextInput>>,
    editors: HashMap<String, Editor>,
    searches: HashMap<String, (Entity<TextInput>, Option<Task<()>>)>,
    select: Option<String>,
    shown: Shown,
    scrolls: Scrolls,
}

impl NativeWindow {
    pub fn widget(app: NativeApp, source: WidgetSource, cx: &mut Context<Self>) -> Self {
        let mut window = Self::blank(app, "/".into(), Some(source));
        window.follow(cx);
        window.enqueue(serde_json::Value::Null, false, cx);
        window
    }

    pub fn new(app: NativeApp, route: String, cx: &mut Context<Self>) -> Self {
        let mut window = Self::blank(app, route, None);
        window.follow(cx);
        window.enqueue(serde_json::Value::Null, false, cx);
        window
    }

    pub fn show(&mut self, route: &str, cx: &mut Context<Self>) {
        self.flush_editors(cx);
        self.next = Some(route.to_owned());
        if !self.running {
            self.pump(cx);
        }
    }

    fn follow(&self, cx: &mut Context<Self>) {
        crate::sync::on(&["native"], cx, |this, cx| {
            if !this.queue.iter().any(|(event, _)| event.is_null()) {
                this.enqueue(serde_json::Value::Null, true, cx);
            }
        });
    }

    fn blank(app: NativeApp, route: String, widget: Option<WidgetSource>) -> Self {
        Self {
            widget,
            refresh: None,
            app,
            route,
            state: None,
            tree: None,
            chrome: Default::default(),
            busy: true,
            error: None,
            queue: Vec::new(),
            next: None,
            running: false,
            forms: HashMap::new(),
            inputs: HashMap::new(),
            editors: HashMap::new(),
            searches: HashMap::new(),
            select: None,
            shown: Shown::Items,
            scrolls: Scrolls::default(),
        }
    }

    fn fixed(&self, cx: &Context<Self>) -> bool {
        self.chrome.layout == UiLayout::Fixed && !sidebar::stacked(cx.entity_id(), cx)
    }

    fn send(
        &mut self,
        action: &str,
        values: Option<HashMap<String, String>>,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        if !quiet {
            self.flush_editors(cx);
        }
        let mut event = json!({ "action": action });
        if let Some(values) = values {
            event["values"] = json!(values);
        }
        self.enqueue(event, quiet, cx);
    }

    fn enqueue(&mut self, event: serde_json::Value, quiet: bool, cx: &mut Context<Self>) {
        self.queue.push((event, quiet));
        if !self.running {
            self.pump(cx);
        }
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        if self.queue.is_empty()
            && let Some(route) = self.next.take()
        {
            self.route = route;
            self.state = None;
            self.scrolls.to_top();
            self.queue.push((serde_json::Value::Null, false));
        }
        if self.queue.is_empty() {
            self.running = false;
            return;
        }
        let (event, quiet) = self.queue.remove(0);
        self.running = true;
        if !quiet {
            self.busy = true;
            cx.notify();
        }
        let (api, id, route, state) = (
            cx.global::<Session>().api.clone(),
            self.app.id.clone(),
            self.route.clone(),
            self.state.clone(),
        );
        let event = (!event.is_null()).then_some(event);
        if let Some(source) = &self.widget {
            let (name, size, open) = (source.name.clone(), source.size, source.open.clone());
            cx.spawn(async move |this, cx| {
                if let Some(event) = event {
                    if let Ok(reply) = api.native_widget_event(&id, &name, event, locale()).await {
                        if let Some(route) = reply.route {
                            cx.update(|cx| open(route, cx));
                        }
                    }
                }
                let result = api.native_widget(&id, &name, size, locale()).await;
                let _ = this.update(cx, |this, cx| {
                    if !quiet {
                        this.busy = false;
                    }
                    match result {
                        Ok(view) => {
                            let every = Duration::from_secs(view.refresh_seconds.unwrap_or(300).max(5));
                            this.adopt(NativeScreen { tree: view.tree, chrome: Default::default(), state: None, route: None }, cx);
                            this.refresh = Some(cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(every).await;
                                let _ = this.update(cx, |this, cx| this.enqueue(serde_json::Value::Null, true, cx));
                            }));
                        }
                        Err(error) => this.error = Some(failure(&error)),
                    }
                    cx.notify();
                    this.pump(cx);
                });
            })
            .detach();
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = api
                .native_view(&id, &route, state.as_deref(), event, locale())
                .await;
            let _ = this.update(cx, |this, cx| {
                if !quiet {
                    this.busy = false;
                }
                match result {
                    Ok(screen) => {
                        if !quiet && screen.route.as_ref().is_some_and(|next| *next != route) {
                            this.scrolls.to_top();
                        }
                        this.adopt(screen, cx)
                    }
                    Err(error) => this.error = Some(failure(&error)),
                }
                cx.notify();
                this.pump(cx);
            });
        })
        .detach();
    }

    fn adopt(&mut self, screen: NativeScreen, cx: &mut Context<Self>) {
        if let Some(route) = screen.route {
            self.route = route;
        }
        self.state = screen.state;
        self.error = None;
        let mut live_editors = Vec::new();
        let mut live_searches = Vec::new();
        for node in &screen.tree.nodes {
            match node {
                UiNode::Editor {
                    name,
                    value,
                    placeholder,
                    ..
                } => {
                    live_editors.push(name.clone());
                    let editor = self.editors.entry(name.clone()).or_insert_with(|| {
                        let input = cx.new(|cx| {
                            TextInput::new(cx)
                                .rows(18)
                                .bare()
                                .markdown()
                                .placeholder(placeholder.clone().unwrap_or_default())
                        });
                        Editor {
                            input,
                            sent: String::new(),
                            timer: None,
                        }
                    });
                    if editor.sent != *value && editor.timer.is_none() {
                        editor.sent = value.clone();
                        let value = value.clone();
                        editor
                            .input
                            .update(cx, |input, cx| input.set_value(value, cx));
                    }
                }
                UiNode::Search {
                    name,
                    value,
                    placeholder,
                    ..
                } => {
                    live_searches.push(name.clone());
                    let (input, timer) = self.searches.entry(name.clone()).or_insert_with(|| {
                        let input = cx.new(|cx| {
                            TextInput::new(cx)
                                .placeholder(placeholder.clone().unwrap_or_else(|| "Search".into()))
                                .leading("magnifying-glass")
                                .height(40.)
                        });
                        (input, None)
                    });
                    if input.read(cx).value() != value && timer.is_none() {
                        let value = value.clone();
                        input.update(cx, |input, cx| input.set_value(value, cx));
                    }
                }
                _ => {}
            }
        }
        self.editors.retain(|name, _| live_editors.contains(name));
        self.searches.retain(|name, _| live_searches.contains(name));
        self.wire(cx);
        if self.tree.as_ref().map(|t| &t.nodes) != Some(&screen.tree.nodes) {
            self.forms.clear();
        }
        self.tree = Some(screen.tree);
        self.chrome = screen.chrome;
        self.turn(cx);
    }

    fn theme(&self, cx: &App) -> Theme {
        let mut theme = *cx.global::<Theme>();
        if let Some(accent) = self.chrome.accent.as_deref().and_then(Color::parse) {
            theme.primary = accent;
        }
        theme
    }

    fn root_split(&self) -> Option<(usize, usize, bool, Option<String>)> {
        match self.tree.as_ref()?.nodes.first()? {
            UiNode::Split { items, detail, focus, back } => Some((*items, *detail, focus == "detail", back.clone())),
            _ => None,
        }
    }

    fn page_title(&self) -> SharedString {
        self.tree
            .as_ref()
            .and_then(|t| t.title.clone())
            .unwrap_or_else(|| self.app.name.clone())
            .into()
    }

    /// Follows the pane the app put in front, for windows too narrow for both.
    fn turn(&mut self, cx: &mut Context<Self>) {
        if self.widget.is_some() {
            return;
        }
        let Some((_, _, detail, _)) = self.root_split() else {
            return;
        };
        match (detail, self.shown) {
            (true, Shown::Items) => {
                self.shown = Shown::Detail;
                sidebar::show(cx.entity_id(), self.page_title(), cx);
            }
            (false, Shown::Detail | Shown::Leaving) => {
                self.shown = Shown::Items;
                sidebar::back(cx.entity_id(), cx);
            }
            _ => {}
        }
    }

    fn wire(&mut self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let nodes = self.tree_nodes_snapshot();
        for (name, editor) in &self.editors {
            let (this, name) = (this.clone(), name.clone());
            let action = nodes.iter().find_map(|n| match n {
                UiNode::Editor {
                    name: n, action, ..
                } if *n == name => Some(action.clone()),
                _ => None,
            });
            editor.input.update(cx, |input, _| {
                input.on_change(move |_, cx| {
                    let (name, action) = (name.clone(), action.clone());
                    let _ = this.update(cx, |this, cx| this.edited(&name, action, cx));
                })
            });
        }
        for (name, (input, _)) in &self.searches {
            let (this, name) = (this.clone(), name.clone());
            input.update(cx, |input, _| {
                input.on_change(move |_, cx| {
                    let name = name.clone();
                    let _ = this.update(cx, |this, cx| this.searched(&name, cx));
                })
            });
        }
    }

    fn tree_nodes_snapshot(&self) -> Vec<UiNode> {
        self.tree
            .as_ref()
            .map(|t| t.nodes.clone())
            .unwrap_or_default()
    }

    fn edited(&mut self, name: &str, action: Option<String>, cx: &mut Context<Self>) {
        let Some(editor) = self.editors.get_mut(name) else {
            return;
        };
        let name = name.to_owned();
        editor.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(700))
                .await;
            let _ = this.update(cx, |this, cx| this.save_editor(&name, action, cx));
        }));
    }

    fn save_editor(&mut self, name: &str, action: Option<String>, cx: &mut Context<Self>) {
        let action = action.or_else(|| {
            self.tree.as_ref()?.nodes.iter().find_map(|n| match n {
                UiNode::Editor {
                    name: n, action, ..
                } if n == name => Some(action.clone()),
                _ => None,
            })
        });
        let Some(editor) = self.editors.get_mut(name) else {
            return;
        };
        editor.timer = None;
        let text = editor.input.read(cx).value().to_owned();
        if text == editor.sent {
            return;
        }
        editor.sent = text.clone();
        if let Some(action) = action {
            self.send(
                &action,
                Some(HashMap::from([(name.to_owned(), text)])),
                true,
                cx,
            );
        }
    }

    fn flush_editors(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<String> = self
            .editors
            .iter()
            .filter(|(_, e)| e.timer.is_some())
            .map(|(n, _)| n.clone())
            .collect();
        for name in pending {
            self.save_editor(&name, None, cx);
        }
    }

    fn searched(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some((_, timer)) = self.searches.get_mut(name) else {
            return;
        };
        let name = name.to_owned();
        *timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some((input, _)) = this.searches.get(&name) else {
                    return;
                };
                let text = input.read(cx).value().to_owned();
                let action = this.tree.as_ref().and_then(|t| {
                    t.nodes.iter().find_map(|n| match n {
                        UiNode::Search {
                            name: n, action, ..
                        } if *n == name => Some(action.clone()),
                        _ => None,
                    })
                });
                if let Some(action) = action {
                    this.send(
                        &action,
                        Some(HashMap::from([(name.clone(), text)])),
                        true,
                        cx,
                    );
                }
            });
        }));
    }

    /// The context menu items for a protocol menu.
    fn entries(&self, items: Vec<UiMenuItem>, cx: &mut Context<Self>) -> Vec<Item> {
        let this = cx.entity().downgrade();
        let entries: Vec<Item> = items
            .into_iter()
            .map(|m| {
                let (this, action) = (this.clone(), m.action.clone());
                let entry = item(m.label, move |_, cx| {
                    let action = action.clone();
                    let _ = this.update(cx, |this, cx| this.send(&action, None, false, cx));
                });
                if m.tone == "danger" {
                    entry.destructive()
                } else {
                    entry
                }
            })
            .collect();
        entries
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(tree) = &self.tree else { return };
        let hit = tree.nodes.iter().find_map(|n| match n {
            UiNode::Button {
                shortcut: Some(keys),
                disabled: false,
                menu,
                action,
                ..
            } if menu.is_empty() && pressed(event, keys) => Some(action.clone()),
            _ => None,
        });
        if let Some(action) = hit {
            cx.stop_propagation();
            self.send(&action, None, false, cx);
        }
    }

    fn button(
        &self,
        index: usize,
        node: &UiNode,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let UiNode::Button {
            label,
            icon: glyph,
            icon_only,
            action,
            tone,
            disabled,
            menu,
            ..
        } = node
        else {
            return div().into_any_element();
        };
        let off = *disabled || self.busy;
        let id = SharedString::from(format!("native-button-{index}"));
        let variant = match tone.as_str() {
            "primary" => Variant::Primary,
            "danger" => Variant::Destructive,
            "muted" => Variant::Ghost,
            _ => Variant::Outline,
        };
        let ink = match variant {
            Variant::Primary => Color::WHITE,
            Variant::Destructive => theme.destructive,
            _ => theme.foreground,
        };
        let mut el = if *icon_only && glyph.is_some() {
            button(
                id,
                "",
                if tone == "primary" {
                    Variant::Primary
                } else {
                    Variant::Ghost
                },
                Size::Default,
                theme,
            )
            .w(px(36.))
            .px_0()
        } else {
            button(
                id,
                if glyph.is_some() {
                    String::new()
                } else {
                    label.clone()
                },
                variant,
                Size::Default,
                theme,
            )
        };
        if let Some(glyph) = glyph {
            el = el.child(icon_view(
                glyph,
                16.,
                if tone == "danger" {
                    theme.destructive
                } else {
                    ink
                },
                cx,
            ));
            if !*icon_only {
                el = el.child(label.clone());
            }
        }
        let (action, menu) = (action.clone(), menu.clone());
        el.disabled(off)
            .when(!off, |el| {
                el.on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                    if menu.is_empty() {
                        this.send(&action, None, false, cx);
                    } else {
                        let entries = this.entries(menu.clone(), cx);
                        context_menu::show(event.position(), entries, cx);
                    }
                }))
            })
            .into_any_element()
    }

    fn field(
        &self,
        form: usize,
        node: &UiNode,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let UiNode::Field {
            name,
            label,
            description,
            kind,
            value,
            ..
        } = node
        else {
            return div().into_any_element();
        };
        let current = self
            .forms
            .get(&form)
            .and_then(|f| f.get(name))
            .cloned()
            .unwrap_or_else(|| value.clone());
        let heading = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(label.clone()))
            .children(
                description
                    .clone()
                    .map(|d| div().text_size(px(14.)).text_color(theme.mist).child(d)),
            );
        let key = format!("{form}/{name}");
        let set = {
            let name = name.clone();
            move |this: &mut Self, value: String, cx: &mut Context<Self>| {
                this.forms
                    .entry(form)
                    .or_default()
                    .insert(name.clone(), value);
                cx.notify();
            }
        };
        let control: AnyElement = match kind {
            FieldKind::Switch => {
                let on = current == "true";
                let set = set.clone();
                return div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .child(heading)
                    .child(
                        switch(SharedString::from(format!("field-{key}")), on, false, theme)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                set(this, if on { "false".into() } else { "true".into() }, cx)
                            })),
                    )
                    .into_any_element();
            }
            FieldKind::Choice { choices } => {
                let mut select = Select::new(
                    SharedString::from(format!("field-{key}")),
                    choices
                        .iter()
                        .map(|c| {
                            (
                                SharedString::from(c.value.clone()),
                                SharedString::from(c.label.clone()),
                            )
                        })
                        .collect(),
                    current,
                );
                select.open = self.select.as_deref() == Some(key.as_str());
                select.width = 384.;
                let (toggle, pick) = (cx.entity().downgrade(), cx.entity().downgrade());
                let open_key = key.clone();
                select.render(
                    theme,
                    move |open, _, cx| {
                        let key = open_key.clone();
                        let _ = toggle.update(cx, |this, cx| {
                            this.select = open.then_some(key);
                            cx.notify();
                        });
                    },
                    move |value, _, cx| {
                        let set = set.clone();
                        let _ = pick.update(cx, |this, cx| set(this, value.to_string(), cx));
                    },
                )
            }
            _ => match self.inputs.get(&key) {
                Some(input) => div()
                    .max_w(px(384.))
                    .w_full()
                    .when(matches!(kind, FieldKind::Multiline), |el| el.max_w_full())
                    .child(input.clone())
                    .into_any_element(),
                None => div().into_any_element(),
            },
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading)
            .child(control)
            .into_any_element()
    }

    fn ensure_inputs(&mut self, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else {
            return;
        };
        for (form, node) in tree.nodes.iter().enumerate() {
            let UiNode::Form { fields, .. } = node else {
                continue;
            };
            for &i in fields {
                let Some(UiNode::Field {
                    name, kind, value, ..
                }) = tree.nodes.get(i)
                else {
                    continue;
                };
                if matches!(kind, FieldKind::Switch | FieldKind::Choice { .. }) {
                    continue;
                }
                let key = format!("{form}/{name}");
                if self.inputs.contains_key(&key) {
                    continue;
                }
                let (secret, rows) = (
                    matches!(kind, FieldKind::Password),
                    if matches!(kind, FieldKind::Multiline) {
                        6
                    } else {
                        1
                    },
                );
                let input = cx.new(|cx| {
                    let input = TextInput::new(cx).rows(rows);
                    if secret { input.secret() } else { input }
                });
                let value = value.clone();
                input.update(cx, |input, cx| input.set_value(value, cx));
                let this = cx.entity().downgrade();
                let (field, watched) = (name.clone(), input.clone());
                input.update(cx, |input, _| {
                    input.on_change(move |_, cx| {
                        let value = watched.read(cx).value().to_owned();
                        let field = field.clone();
                        let _ = this.update(cx, |this, cx| {
                            this.forms.entry(form).or_default().insert(field, value);
                            cx.notify();
                        });
                    })
                });
                self.inputs.insert(key, input);
            }
        }
    }

    fn node(
        &self,
        index: usize,
        seen: &mut Vec<usize>,
        dense: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tree) = &self.tree else {
            return div().into_any_element();
        };
        let Some(node) = tree.nodes.get(index).cloned() else {
            return div().into_any_element();
        };
        if seen.contains(&index) {
            return div().into_any_element();
        }
        seen.push(index);
        let out = match &node {
            UiNode::Stack {
                horizontal,
                gap: size,
                children,
            } => {
                let mut el = div().flex().gap(gap(size));
                el = if *horizontal {
                    el.flex_row().flex_wrap().items_center()
                } else {
                    el.flex_col()
                };
                for &child in children {
                    el = el.child(self.node(child, seen, dense, theme, cx));
                }
                el.into_any_element()
            }
            UiNode::Heading { text } => div()
                .font_family(DISPLAY)
                .font_weight(FontWeight::EXTRA_BOLD)
                .text_size(px(30.))
                .line_height(px(36.))
                .child(text.clone())
                .into_any_element(),
            UiNode::Text {
                text,
                tone,
                size,
                strong,
            } => div()
                .text_color(tone_color(tone, theme))
                .text_size(px(match size.as_str() {
                    "small" => 14.,
                    "large" => 18.,
                    _ => 16.,
                }))
                .when(*strong, |el| el.font_weight(FontWeight::SEMIBOLD))
                .child(text.clone())
                .into_any_element(),
            UiNode::Markdown { text } => markdown(text, theme),
            UiNode::Button { .. } => self.button(index, &node, theme, cx),
            UiNode::Row {
                title,
                detail,
                icon: glyph,
                action,
                selected,
                trailing,
                menu,
            } => {
                let current = dense && *selected;
                let base = *cx.global::<Theme>();
                let chosen = base.primary.mix_oklch(12.0, base.panel);
                let hover = theme.hover;
                let border_hover = theme.foreground.alpha(0.2);
                let (fixed, card, card_hover) = (self.fixed(cx), theme.card, theme.card_hover);
                let id = SharedString::from(format!("native-row-{index}"));
                let plain = match glyph {
                    Some(UiIcon::Symbol { symbol: name })
                        if dense && self.widget.is_none() && detail.is_none() && trailing.is_empty() =>
                    {
                        Some(symbol(name))
                    }
                    _ => None,
                };
                let mut row = if let Some(glyph) = plain {
                    div().id(id).child(sidebar_item(title.clone(), glyph, *selected, &base))
                } else {
                    let mut row = div()
                        .id(id)
                        .flex()
                        .items_center()
                        .gap_3()
                        .rounded_2xl()
                        .when(dense, |el| el.px(px(14.)).py(px(10.)))
                        .when(!dense, |el| {
                            el.px_4()
                                .py_3()
                                .border_1()
                                .border_color(if *selected {
                                    theme.primary.alpha(0.5)
                                } else {
                                    theme.foreground.alpha(if fixed { 0.1 } else { 0. })
                                })
                                .when(!fixed, |el| el.bg(card))
                                .when(fixed || action.is_some(), |el| {
                                    el.hover(move |s| if fixed { s.border_color(border_hover) } else { s.bg(card_hover) })
                                })
                        })
                        .when(current, |el| el.bg(chosen))
                        .when(dense && !current, |el| el.hover(move |s| s.bg(hover)));
                    if let Some(glyph) = glyph {
                        let tint = if current {
                            base.primary
                        } else if *selected {
                            theme.primary
                        } else {
                            theme.mist
                        };
                        let size = if matches!(glyph, UiIcon::Symbol { .. }) {
                            16.
                        } else {
                            36.
                        };
                        row = row.child(icon_view(glyph, size, tint, cx));
                    }
                    row = row.child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(if dense {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .child(title.clone()),
                            )
                            .children(detail.clone().map(|d| {
                                div()
                                    .truncate()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(d)
                            })),
                    );
                    for &child in trailing {
                        row = row.child(self.node(child, seen, dense, theme, cx));
                    }
                    row
                };
                if let Some(action) = action.clone().filter(|_| !self.busy) {
                    row = row.cursor_pointer().on_click(
                        cx.listener(move |this, _, _, cx| this.send(&action, None, false, cx)),
                    );
                }
                if !menu.is_empty() {
                    let items = menu.clone();
                    row = row.context_menu(context_menu::items(cx, move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.entries(items.clone(), cx)
                    }));
                }
                row.into_any_element()
            }
            UiNode::Stat {
                label,
                value,
                fraction,
            } => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.mist)
                        .child(label.clone()),
                )
                .child(
                    div()
                        .font_family(DISPLAY)
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_size(px(48.))
                        .line_height(px(48.))
                        .font_features(tabular())
                        .child(value.clone()),
                )
                .children(fraction.map(|f| meter("progress-meter", f * 100., 12., theme)))
                .into_any_element(),
            UiNode::Gauge {
                label,
                detail,
                fraction,
            } => div()
                .flex()
                .items_center()
                .gap_3()
                .child(dial("progress-dial", fraction * 100., 56., 14., theme))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::MEDIUM).child(label.clone()))
                        .children(detail.clone().map(|d| {
                            div()
                                .truncate()
                                .text_size(px(14.))
                                .text_color(theme.mist)
                                .child(d)
                        })),
                )
                .into_any_element(),
            UiNode::Sparkline { points } => div()
                .h_16()
                .min_w(px(128.))
                .flex_1()
                .child(sparkline(points.iter().map(|p| p * 100.).collect(), theme))
                .into_any_element(),
            UiNode::Image { source, .. } => match crate::dock::decode_image(source, cx) {
                Some(picture) => img(picture).max_w_full().rounded_2xl().into_any_element(),
                None => img(SharedString::from(cx.global::<Session>().api.url(source)))
                    .max_w_full()
                    .rounded_2xl()
                    .into_any_element(),
            },
            UiNode::Empty {
                title,
                detail,
                action,
            } => div()
                .flex()
                .flex_col()
                .items_center()
                .when(self.widget.is_some(), |el| el.gap_1())
                .when(self.widget.is_none(), |el| el.gap_3().py_12())
                .text_center()
                .child(
                    div()
                        .text_size(px(if self.widget.is_some() { 15. } else { 18. }))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.clone()),
                )
                .children(
                    detail
                        .clone()
                        .map(|d| div().max_w(px(448.)).text_color(theme.mist).child(d)),
                )
                .children(action.map(|a| self.node(a, seen, dense, theme, cx)))
                .into_any_element(),
            UiNode::Form { fields, submit } => {
                let mut form = div().flex().flex_col().gap_5();
                for &field in fields {
                    if let Some(f) = tree.nodes.get(field) {
                        form = form.child(self.field(index, f, theme, cx));
                    }
                }
                if let Some(UiNode::Button {
                    label,
                    action,
                    tone,
                    disabled,
                    ..
                }) = tree.nodes.get(*submit)
                {
                    let off = *disabled || self.busy;
                    let action = action.clone();
                    let defaults: HashMap<String, String> = fields
                        .iter()
                        .filter_map(|&f| match tree.nodes.get(f) {
                            Some(UiNode::Field { name, value, .. }) => {
                                Some((name.clone(), value.clone()))
                            }
                            _ => None,
                        })
                        .collect();
                    form = form.child(
                        div().flex().child(
                            button(
                                SharedString::from(format!("native-submit-{index}")),
                                label.clone(),
                                if tone == "danger" {
                                    Variant::Destructive
                                } else if tone == "primary" || tone == "normal" {
                                    Variant::Primary
                                } else {
                                    Variant::Outline
                                },
                                Size::Large,
                                theme,
                            )
                            .disabled(off)
                            .when(!off, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    let mut values = defaults.clone();
                                    values.extend(
                                        this.forms.get(&index).cloned().unwrap_or_default(),
                                    );
                                    this.send(&action, Some(values), false, cx);
                                }))
                            }),
                        ),
                    );
                }
                form.into_any_element()
            }
            UiNode::Field { .. } => div().into_any_element(),
            UiNode::Divider => div()
                .h(px(1.))
                .bg(theme.foreground.alpha(0.1))
                .into_any_element(),
            UiNode::Section { title, children } => {
                let mut el = div().flex().flex_col().gap_1();
                let mut rest = children.as_slice();
                if !title.is_empty() {
                    let mut add = None;
                    if let Some((&first, others)) = children.split_first()
                        && let Some(UiNode::Button { icon: Some(UiIcon::Symbol { symbol: name }), icon_only: true, action, menu, disabled: false, .. }) =
                            tree.nodes.get(first)
                        && menu.is_empty()
                    {
                        let action = action.clone();
                        rest = others;
                        add = Some(
                            heading_button(format!("native-add-{index}"), symbol(name), theme)
                                .when(!self.busy, |el| {
                                    el.on_click(cx.listener(move |this, _, _, cx| this.send(&action, None, false, cx)))
                                })
                                .into_any_element(),
                        );
                    }
                    el = el.child(section_heading(title, false, add, theme));
                }
                for &child in rest {
                    el = el.child(self.node(child, seen, dense, theme, cx));
                }
                el.into_any_element()
            }
            UiNode::Search { name, .. } => match self.searches.get(name) {
                Some((input, _)) => input.clone().into_any_element(),
                None => div().into_any_element(),
            },
            UiNode::Editor { name, .. } => match self.editors.get(name) {
                Some(editor) => div()
                    .min_h(px(400.))
                    .mx(px(-4.))
                    .text_size(px(17.))
                    .child(editor.input.clone())
                    .into_any_element(),
                None => div().into_any_element(),
            },
            UiNode::Split {
                items,
                detail,
                ..
            } => {
                let mut list = div().flex().flex_col().gap_1().w(px(288.)).flex_none();
                list = list.child(self.node(*items, seen, true, theme, cx));
                let body = div()
                    .min_w_0()
                    .flex_1()
                    .child(self.node(*detail, seen, false, theme, cx));
                div()
                    .flex()
                    .gap_6()
                    .min_h_full()
                    .child(list)
                    .child(body)
                    .into_any_element()
            }
            UiNode::Unknown => div().into_any_element(),
        };
        seen.pop();
        out
    }

    fn toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chrome.toolbar_start.is_empty() && self.chrome.toolbar_end.is_empty() {
            return None;
        }
        let mut start = div().flex().min_w_0().items_center().gap_2();
        for &i in &self.chrome.toolbar_start {
            start = start.child(self.node(i, &mut Vec::new(), false, theme, cx));
        }
        let mut end = div().ml_auto().flex().flex_none().items_center().gap_2();
        for &i in &self.chrome.toolbar_end {
            end = end.child(self.node(i, &mut Vec::new(), false, theme, cx));
        }
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(start)
                .child(end)
                .into_any_element(),
        )
    }
}

fn failure(error: &ApiError) -> SharedString {
    if error.code == "app_failed" {
        return match &error.detail {
            Some(detail) => format!("The app ran into a problem: {detail}").into(),
            None => "The app ran into a problem.".into(),
        };
    }
    error_text(error).into()
}

impl Render for NativeWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_inputs(cx);
        let theme = self.theme(cx);
        if self.widget.is_some() {
            let error = self.error.clone().map(|e| div().text_size(px(14.)).text_color(theme.mist).child(e));
            // Widgets are small, so their rows take the compact style rather than bordered cards.
            let tree = self.tree.is_some().then(|| self.node(0, &mut Vec::new(), true, &theme, cx));
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .min_h_0()
                .children(error)
                .children(tree)
                .into_any_element();
        }
        let panes = self.root_split();
        if let Some((_, _, _, Some(back))) = &panes
            && self.shown == Shown::Detail
            && sidebar::listing(cx.entity_id(), cx)
        {
            self.shown = Shown::Leaving;
            self.send(back, None, false, cx);
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap_6()
            .when(panes.is_none(), |el| el.max_w(px(768.)))
            .when(self.busy, |el| el.opacity(0.85));
        body = body.children(self.error.clone().map(|e| problem(e, &theme)));
        if self.tree.is_some() {
            let shown = panes.as_ref().map_or(0, |(_, detail, ..)| *detail);
            body = body.child(self.node(shown, &mut Vec::new(), false, &theme, cx));
        }
        let current = self.chrome.sidebar.iter().find(|e| e.current);
        let title = current.map(|e| SharedString::from(e.label.clone()));
        if panes.is_some() {
            sidebar::retitle(cx.entity_id(), Some(self.page_title()), cx);
        } else if title.is_some() || self.chrome.sidebar.is_empty() {
            sidebar::retitle(cx.entity_id(), title, cx);
        }
        let fixed = self.fixed(cx);
        let body = if fixed {
            vault::page(cx.entity_id(), None, None, Content::Page(body.into_any_element()), &self.scrolls, &theme, cx)
        } else {
            body.into_any_element()
        };
        let content: AnyElement = if self.chrome.sidebar.is_empty() && panes.is_none() {
            if fixed {
                div().flex().flex_col().flex_grow(1.).mx(px(-8.)).p_4().rounded(px(14.)).bg(theme.sheet).child(body).into_any_element()
            } else {
                body
            }
        } else {
            let base = *cx.global::<Theme>();
            let mut nav = Vec::new();
            for (i, entry) in self.chrome.sidebar.clone().into_iter().enumerate() {
                let glyph = match &entry.icon {
                    Some(UiIcon::Symbol { symbol: s }) => symbol(s),
                    _ => "circle",
                };
                let action = entry.action.clone();
                let label = panes.is_none().then(|| entry.label.clone());
                let mut el = if panes.is_some() {
                    sidebar_item(entry.label.clone(), glyph, entry.current, &base)
                } else {
                    nav_item(cx.entity_id(), entry.label.clone(), glyph, entry.current, &base, cx)
                }
                .id(SharedString::from(format!("native-side-{i}")));
                if let Some(count) = entry.count {
                    el = el.child(
                        div()
                            .ml_auto()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(count.to_string()),
                    );
                }
                nav.push(
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(label) = label.clone() {
                            sidebar::show(cx.entity_id(), label, cx);
                        }
                        this.send(&action, None, false, cx);
                    }))
                    .into_any_element(),
                );
            }
            if let Some((items, ..)) = panes {
                let gap = !nav.is_empty();
                nav.push(
                    div()
                        .when(gap, |el| el.pt_2())
                        .child(self.node(items, &mut Vec::new(), true, &theme, cx))
                        .into_any_element(),
                );
            }
            split_with(cx.entity_id(), &self.app.id, nav, body, fixed, &theme, cx)
        };
        div()
            .flex()
            .flex_col()
            .flex_grow(1.)
            .on_key_down(cx.listener(Self::key))
            .child(content)
            .into_any_element()
    }
}
