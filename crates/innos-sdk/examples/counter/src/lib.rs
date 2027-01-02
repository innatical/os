wit_bindgen::generate!({
    path: "../../wit",
    world: "native-app",
});

use exports::innos::os::{
    app::{self, Context, Screen},
    events, search,
    widgets::{self, Size, Widget},
};
use innos::os::{
    identity,
    storage::{self, Value},
    ui::{Button, Chrome, Event, Layout, Node, Size as Gap, Stack, Stat, Tone, Tree},
};

struct Counter;

fn count() -> Result<i64, String> {
    let rows = storage::query("SELECT value FROM counter WHERE id = 1", &[])?;
    Ok(match rows.rows.first().and_then(|row| row.first()) {
        Some(Value::Integer(n)) => *n,
        _ => 0,
    })
}

fn screen() -> Result<Screen, String> {
    let who = identity::current().map(|p| p.name).unwrap_or_default();
    let nodes = vec![
        Node::Stack(Stack {
            horizontal: false,
            gap: Gap::Medium,
            children: vec![1, 2, 3],
        }),
        Node::Heading(format!("Hello, {who}")),
        Node::Stat(Stat {
            label: "Count".into(),
            value: count()?.to_string(),
            fraction: None,
        }),
        Node::Button(Button {
            label: "Add one".into(),
            icon: None,
            icon_only: false,
            action: "add".into(),
            tone: Tone::Primary,
            disabled: false,
            shortcut: None,
            menu: Vec::new(),
        }),
        Node::Button(Button {
            label: "Reset".into(),
            icon: None,
            icon_only: false,
            action: "reset".into(),
            tone: Tone::Normal,
            disabled: false,
            shortcut: None,
            menu: Vec::new(),
        }),
    ];
    Ok(Screen {
        tree: Tree {
            title: None,
            nodes,
        },
        chrome: Chrome {
            layout: Layout::Page,
            title_style: None,
            tint: Some("#10b981".into()),
            accent: None,
            toolbar_start: vec![],
            toolbar_end: vec![4],
            sidebar: vec![],
        },
        state: None,
        route: None,
    })
}

impl app::Guest for Counter {
    fn view(_context: Context) -> Result<Screen, String> {
        screen()
    }

    fn handle(_context: Context, event: Event) -> Result<Screen, String> {
        if event.action == "add" {
            storage::execute(
                "INSERT INTO counter (id, value) VALUES (1, 1)
                 ON CONFLICT (id) DO UPDATE SET value = value + 1",
                &[],
            )?;
        }
        if event.action == "reset" {
            storage::execute("DELETE FROM counter", &[])?;
        }
        screen()
    }

    fn upgrade(_previous: Option<String>) -> Result<(), String> {
        storage::execute(
            "CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY, value INTEGER NOT NULL)",
            &[],
        )
        .map(drop)
    }
}

impl widgets::Guest for Counter {
    fn render(_name: String, _size: Size) -> Result<Widget, String> {
        Ok(Widget {
            tree: Tree {
                title: None,
                nodes: vec![Node::Stat(Stat {
                    label: "Count".into(),
                    value: count()?.to_string(),
                    fraction: None,
                })],
            },
            refresh_seconds: Some(60),
        })
    }

    fn handle(_name: String, _event: Event) -> Result<Option<String>, String> {
        Ok(Some("/".into()))
    }
}

impl search::Guest for Counter {
    fn find(_query: String) -> Vec<search::Found> {
        Vec::new()
    }
}

impl events::Guest for Counter {
    fn on_timer(_name: String) {}
    fn on_daemon(_topic: String, _body: Vec<u8>) {}
}

export!(Counter);
