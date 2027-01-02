wit_bindgen::generate!({
    path: "../../wit",
    world: "native-app",
});

use exports::innos::os::{
    app::{self, Context, Screen},
    events,
    widgets::{self, Size, Widget},
};
use innos::os::{
    search,
    ui::{
        Button, Chrome, Empty, Event, Field, FieldKind, Form, Gauge, Icon, Image, Layout, MenuItem, Node, NodeId,
        Row, SidebarItem, Size as Gap, Sparkline, Stack, Stat, Text, TitleStyle, Tone, Tree,
    },
};

struct Showcase;

const PAGES: [(&str, &str); 9] = [
    ("/", "Overview"),
    ("/rows", "Rows"),
    ("/fixed", "Fixed"),
    ("/toolbar", "Toolbar"),
    ("/large-toolbar", "Large + toolbar"),
    ("/forms", "Forms"),
    ("/empty", "Empty"),
    ("/tints", "Tints"),
    ("/plain", "No sidebar"),
];

const TINTS: [(&str, &str); 5] = [
    ("Emerald", "#10b981"),
    ("Violet", "#8b5cf6"),
    ("Amber", "#f59e0b"),
    ("Rose", "#f43f5e"),
    ("Sky", "#0ea5e9"),
];

const WAVE: [f32; 12] = [
    0.2, 0.35, 0.3, 0.5, 0.45, 0.6, 0.4, 0.55, 0.7, 0.5, 0.65, 0.8,
];

const DOT: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'><circle cx='8' cy='8' r='6' fill='%238da0c4'/></svg>";
const SQUARE: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'><rect x='2' y='2' width='12' height='12' rx='3' fill='%238da0c4'/></svg>";
const PICTURE: &str = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 640 240'><defs><linearGradient id='g' x1='0' y1='0' x2='1' y2='1'><stop offset='0' stop-color='%233b82f6'/><stop offset='1' stop-color='%238b5cf6'/></linearGradient></defs><rect width='640' height='240' rx='24' fill='url(%23g)'/><circle cx='520' cy='70' r='34' fill='white' fill-opacity='.8'/><path d='M0 240 L200 110 L330 200 L440 140 L640 240 Z' fill='white' fill-opacity='.35'/></svg>";

struct State {
    tint: Option<String>,
    note: Option<String>,
}

impl State {
    fn read(raw: Option<&str>) -> Self {
        let mut lines = raw.unwrap_or("").splitn(2, '\n');
        let tint = lines.next().filter(|t| !t.is_empty()).map(str::to_owned);
        let note = lines.next().filter(|n| !n.is_empty()).map(str::to_owned);
        State { tint, note }
    }

    fn write(&self) -> String {
        format!(
            "{}\n{}",
            self.tint.as_deref().unwrap_or(""),
            self.note.as_deref().unwrap_or("")
        )
    }
}

struct Ui {
    nodes: Vec<Node>,
    body: Vec<NodeId>,
    chrome: Chrome,
}

impl Ui {
    fn new(route: &str, sidebar: bool) -> Self {
        let items = if sidebar {
            PAGES
                .iter()
                .enumerate()
                .map(|(n, (path, label))| SidebarItem {
                    label: (*label).into(),
                    icon: match n % 3 {
                        0 => Some(Icon::Image(DOT.into())),
                        1 => Some(Icon::Symbol("star".into())),
                        _ => None,
                    },
                    action: format!("go:{path}"),
                    current: *path == route,
                    count: (n == 1).then_some(3),
                })
                .collect()
        } else {
            Vec::new()
        };
        Ui {
            nodes: vec![Node::Divider],
            body: Vec::new(),
            chrome: Chrome {
                layout: Layout::Page,
                title_style: None,
                tint: None,
                accent: None,
                toolbar_start: Vec::new(),
                toolbar_end: Vec::new(),
                sidebar: items,
            },
        }
    }

    fn node(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        (self.nodes.len() - 1) as NodeId
    }

    fn put(&mut self, node: Node) -> NodeId {
        let id = self.node(node);
        self.body.push(id);
        id
    }

    fn heading(&mut self, text: &str) {
        self.put(Node::Heading(text.into()));
    }

    fn text(&mut self, text: &str, tone: Tone, size: Gap, strong: bool) {
        self.put(Node::Text(Text {
            value: text.into(),
            tone,
            size,
            strong,
        }));
    }

    fn button(&mut self, label: &str, action: &str, tone: Tone) -> NodeId {
        self.node(Node::Button(Button {
            label: label.into(),
            icon: None,
            icon_only: false,
            action: action.into(),
            tone,
            disabled: false,
            shortcut: None,
            menu: Vec::new(),
        }))
    }

    fn row_of(&mut self, children: Vec<NodeId>) {
        self.put(Node::Stack(Stack {
            horizontal: true,
            gap: Gap::Small,
            children,
        }));
    }

    fn rows(&mut self, count: usize, prefix: &str) {
        for n in 1..=count {
            self.put(Node::Row(Row {
                title: format!("{prefix} {n}"),
                detail: Some(format!("Row number {n}, choose it to see the event")),
                icon: None,
                action: Some(format!("row:{prefix} {n}")),
                trailing: Vec::new(),
                selected: false,
                menu: Vec::new(),
            }));
        }
    }

    fn note(&mut self, state: &State) {
        if let Some(note) = &state.note {
            self.text(note, Tone::Primary, Gap::Small, true);
        }
    }

    fn finish(mut self, state: &State, route: Option<String>) -> Screen {
        let body = std::mem::take(&mut self.body);
        self.nodes[0] = Node::Stack(Stack {
            horizontal: false,
            gap: Gap::Medium,
            children: body,
        });
        Screen {
            tree: Tree {
                title: None,
                nodes: self.nodes,
            },
            chrome: self.chrome,
            state: Some(state.write()),
            route,
        }
    }
}

fn overview(ui: &mut Ui, state: &State) {
    ui.heading("Every kind of node");
    ui.note(state);
    ui.text(
        "Text comes in tones and sizes.",
        Tone::Normal,
        Gap::Large,
        true,
    );
    for (label, tone) in [
        ("Normal", Tone::Normal),
        ("Muted", Tone::Muted),
        ("Primary", Tone::Primary),
        ("Good", Tone::Good),
        ("Warning", Tone::Warning),
        ("Danger", Tone::Danger),
    ] {
        ui.text(&format!("{label} text"), tone, Gap::Medium, false);
    }
    ui.text(
        "Small print sits under things.",
        Tone::Muted,
        Gap::Small,
        false,
    );
    ui.put(Node::Divider);
    let stats = vec![
        ui.node(Node::Stat(Stat {
            label: "Visitors".into(),
            value: "1,204".into(),
            fraction: None,
        })),
        ui.node(Node::Stat(Stat {
            label: "Storage".into(),
            value: "62%".into(),
            fraction: Some(0.62),
        })),
        ui.node(Node::Stat(Stat {
            label: "Battery".into(),
            value: "18%".into(),
            fraction: Some(0.18),
        })),
    ];
    ui.put(Node::Stack(Stack {
        horizontal: true,
        gap: Gap::Large,
        children: stats,
    }));
    ui.put(Node::Divider);
    let gauges = vec![
        ui.node(Node::Gauge(Gauge {
            label: "CPU".into(),
            detail: Some("4 cores".into()),
            fraction: 0.37,
        })),
        ui.node(Node::Gauge(Gauge {
            label: "Memory".into(),
            detail: Some("2.1 GB / 8 GB".into()),
            fraction: 0.26,
        })),
    ];
    ui.put(Node::Stack(Stack {
        horizontal: true,
        gap: Gap::Large,
        children: gauges,
    }));
    ui.put(Node::Sparkline(Sparkline {
        points: WAVE.to_vec(),
    }));
    ui.put(Node::Divider);
    let buttons = vec![
        ui.button("Primary", "press:Primary", Tone::Primary),
        ui.button("Normal", "press:Normal", Tone::Normal),
        ui.button("Muted", "press:Muted", Tone::Muted),
        ui.button("Danger", "press:Danger", Tone::Danger),
        ui.node(Node::Button(Button {
            label: "Disabled".into(),
            icon: None,
            icon_only: false,
            action: "press:Disabled".into(),
            tone: Tone::Normal,
            disabled: true,
            shortcut: None,
            menu: Vec::new(),
        })),
    ];
    ui.row_of(buttons);
    ui.put(Node::Divider);
    ui.put(Node::Markdown(
        "Markdown keeps its line breaks.\nThis is the second line, and **bold** stays as typed for now.".into(),
    ));
}

fn rows(ui: &mut Ui, state: &State) {
    ui.chrome.tint = Some("#8b5cf6".into());
    ui.heading("Rows and images");
    ui.note(state);
    ui.put(Node::Image(Image {
        source: PICTURE.into(),
        alt: "Mountains under a sun".into(),
    }));
    for (n, icon) in [(1, Some(DOT)), (2, Some(SQUARE)), (3, None)] {
        let trailing = vec![ui.button("Open", &format!("press:Open {n}"), Tone::Normal)];
        ui.put(Node::Row(Row {
            title: format!("A row with a button ({n})"),
            detail: Some("Trailing nodes sit on the right".into()),
            icon: icon.map(|i| Icon::Image(i.to_owned())),
            action: None,
            selected: n == 2,
            trailing,
            menu: vec![MenuItem {
                label: "Remove".into(),
                icon: Some(Icon::Symbol("trash".into())),
                action: format!("press:Remove {n}"),
                tone: Tone::Danger,
            }],
        }));
    }
    ui.put(Node::Row(Row {
        title: "A row you can choose".into(),
        detail: None,
        icon: Some(Icon::Symbol("check".into())),
        action: Some("row:chosen".into()),
        trailing: Vec::new(),
        selected: false,
        menu: Vec::new(),
    }));
}

fn fixed(ui: &mut Ui, state: &State) {
    ui.chrome.layout = Layout::Fixed;
    ui.heading("Scrolls inside its card");
    ui.note(state);
    ui.rows(30, "Item");
}

fn toolbar(ui: &mut Ui, state: &State, large: bool) {
    let refresh = ui.button("Refresh", "press:Refresh", Tone::Muted);
    let filter = ui.button("Filter", "press:Filter", Tone::Muted);
    let delete = ui.button("Delete", "press:Delete", Tone::Danger);
    let add = ui.button("New item", "press:New item", Tone::Primary);
    ui.chrome.toolbar_start = vec![refresh, filter];
    ui.chrome.toolbar_end = vec![delete, add];
    if large {
        ui.chrome.title_style = Some(TitleStyle::Large);
        ui.chrome.tint = Some("#0ea5e9".into());
    }
    ui.note(state);
    ui.text(
        if large {
            "A large title with a toolbar. The buttons stay beside the window's controls as the title shrinks."
        } else {
            "A toolbar's buttons sit in the window's header, beside its controls."
        },
        Tone::Muted,
        Gap::Medium,
        false,
    );
    ui.rows(30, "Item");
}

fn forms(ui: &mut Ui, state: &State) {
    ui.chrome.title_style = Some(TitleStyle::Collapsed);
    ui.heading("Every kind of field");
    ui.note(state);
    let fields = vec![
        field(
            ui,
            "name",
            "Name",
            Some("Plain text"),
            FieldKind::Text,
            "Ada",
            true,
        ),
        field(ui, "email", "Email", None, FieldKind::Email, "", false),
        field(ui, "site", "Website", None, FieldKind::Url, "", false),
        field(
            ui,
            "secret",
            "Password",
            Some("Never shown back"),
            FieldKind::Password,
            "",
            false,
        ),
        field(
            ui,
            "about",
            "About you",
            None,
            FieldKind::Multiline,
            "",
            false,
        ),
        field(
            ui,
            "age",
            "Age",
            Some("Between 13 and 120"),
            FieldKind::Number((Some(13), Some(120))),
            "30",
            false,
        ),
        field(
            ui,
            "news",
            "Send me news",
            None,
            FieldKind::Switch,
            "true",
            false,
        ),
        field(
            ui,
            "plan",
            "Plan",
            None,
            FieldKind::Choice(vec![
                ("free".into(), "Free".into()),
                ("plus".into(), "Plus".into()),
                ("team".into(), "Team".into()),
            ]),
            "plus",
            false,
        ),
    ];
    let submit = ui.button("Save", "save", Tone::Primary);
    ui.put(Node::Form(Form { fields, submit }));
}

fn field(
    ui: &mut Ui,
    name: &str,
    label: &str,
    description: Option<&str>,
    kind: FieldKind,
    value: &str,
    required: bool,
) -> NodeId {
    ui.node(Node::Field(Field {
        name: name.into(),
        label: label.into(),
        description: description.map(str::to_owned),
        kind,
        value: value.into(),
        required,
    }))
}

fn empty(ui: &mut Ui, state: &State) {
    ui.note(state);
    let action = ui.button("Make something", "press:Make something", Tone::Primary);
    ui.put(Node::Empty(Empty {
        title: "Nothing here yet".into(),
        detail: Some("Empty states have a title, a line of detail and an optional button.".into()),
        action: Some(action),
    }));
}

fn tints(ui: &mut Ui, state: &State) {
    ui.chrome.tint = state.tint.clone();
    ui.heading("Pick a tint");
    ui.text(
        "The wash behind the title follows the color you pick.",
        Tone::Muted,
        Gap::Medium,
        false,
    );
    let mut buttons: Vec<NodeId> = TINTS
        .iter()
        .map(|(name, hex)| {
            let tone = if state.tint.as_deref() == Some(*hex) {
                Tone::Primary
            } else {
                Tone::Normal
            };
            ui.button(name, &format!("tint:{hex}"), tone)
        })
        .collect();
    buttons.push(ui.button("Accent", "tint:", Tone::Muted));
    ui.row_of(buttons);
    ui.rows(12, "Tinted row");
}

fn plain(ui: &mut Ui, state: &State) {
    ui.heading("No sidebar, no toolbar");
    ui.note(state);
    ui.text("The default window: a title over plain content. Make the window narrow to get a large title that shrinks into the bar as you scroll.", Tone::Muted, Gap::Medium, false);
    let back = ui.button("Back to the overview", "go:/", Tone::Primary);
    ui.row_of(vec![back]);
    ui.rows(8, "Plain row");
}

fn page(route: &str, state: &State, moved: Option<String>) -> Screen {
    let route = PAGES
        .iter()
        .map(|(path, _)| *path)
        .find(|path| *path == route)
        .unwrap_or("/");
    let mut ui = Ui::new(route, route != "/plain");
    match route {
        "/rows" => rows(&mut ui, state),
        "/fixed" => fixed(&mut ui, state),
        "/toolbar" => toolbar(&mut ui, state, false),
        "/large-toolbar" => toolbar(&mut ui, state, true),
        "/forms" => forms(&mut ui, state),
        "/empty" => empty(&mut ui, state),
        "/tints" => tints(&mut ui, state),
        "/plain" => plain(&mut ui, state),
        _ => overview(&mut ui, state),
    }
    ui.finish(state, moved)
}

impl app::Guest for Showcase {
    fn view(context: Context) -> Result<Screen, String> {
        let mut state = State::read(context.state.as_deref());
        state.note = None;
        Ok(page(&context.route, &state, None))
    }

    fn handle(context: Context, event: Event) -> Result<Screen, String> {
        let mut state = State::read(context.state.as_deref());
        state.note = None;
        let action = event.action.as_str();
        if let Some(path) = action.strip_prefix("go:") {
            return Ok(page(path, &state, Some(path.into())));
        }
        if let Some(hex) = action.strip_prefix("tint:") {
            state.tint = (!hex.is_empty()).then(|| hex.into());
        } else if let Some(label) = action.strip_prefix("press:") {
            state.note = Some(format!("You pressed {label}."));
        } else if let Some(label) = action.strip_prefix("row:") {
            state.note = Some(format!("You chose {label}."));
        } else if action == "save" {
            let values: Vec<String> = event
                .values
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            state.note = Some(format!("Saved {}.", values.join(", ")));
        }
        Ok(page(&context.route, &state, None))
    }

    fn upgrade(_previous: Option<String>) -> Result<(), String> {
        Ok(())
    }
}

impl widgets::Guest for Showcase {
    fn render(_name: String, size: Size) -> Result<Widget, String> {
        let mut nodes = vec![Node::Stat(Stat {
            label: "Pages".into(),
            value: PAGES.len().to_string(),
            fraction: None,
        })];
        if matches!(size, Size::Medium | Size::Large) {
            nodes[0] = Node::Stack(Stack {
                horizontal: false,
                gap: Gap::Small,
                children: vec![1, 2],
            });
            nodes.push(Node::Stat(Stat {
                label: "Pages".into(),
                value: PAGES.len().to_string(),
                fraction: Some(0.5),
            }));
            nodes.push(Node::Button(Button {
                label: "Open forms".into(),
                icon: None,
                icon_only: false,
                action: "forms".into(),
                tone: Tone::Primary,
                disabled: false,
                shortcut: None,
                menu: Vec::new(),
            }));
        }
        Ok(Widget {
            tree: Tree { title: None, nodes },
            refresh_seconds: None,
        })
    }

    fn handle(_name: String, event: Event) -> Result<Option<String>, String> {
        Ok(Some(if event.action == "forms" {
            "/forms".into()
        } else {
            "/".into()
        }))
    }
}

impl events::Guest for Showcase {
    fn on_timer(_name: String) {}
    fn on_daemon(_topic: String, _body: Vec<u8>) {}
    fn on_search() -> Result<(), String> {
        if !search::added()?.is_empty() {
            return Ok(());
        }
        let items: Vec<search::Item> = PAGES
            .iter()
            .map(|(path, label)| search::Item {
                id: (*path).into(),
                title: (*label).into(),
                detail: None,
                text: None,
                route: (*path).into(),
                file: None,
                modified: 0,
            })
            .collect();
        search::add(&items)
    }
}

export!(Showcase);
