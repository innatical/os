wit_bindgen::generate!({
    path: "wit",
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

struct App;

fn visits() -> Result<i64, String> {
    let rows = storage::query("SELECT count FROM visits WHERE id = 1", &[])?;
    Ok(match rows.rows.first().and_then(|row| row.first()) {
        Some(Value::Integer(n)) => *n,
        _ => 0,
    })
}

fn screen() -> Result<Screen, String> {
    let name = identity::current().map(|p| p.name).unwrap_or_default();
    let nodes = vec![
        Node::Stack(Stack {
            horizontal: false,
            gap: Gap::Medium,
            children: vec![1, 2, 3],
        }),
        Node::Heading(format!("Hello, {name}")),
        Node::Stat(Stat {
            label: "Times you said hi".into(),
            value: visits()?.to_string(),
            fraction: None,
        }),
        Node::Button(Button {
            label: "Say hi".into(),
            icon: None,
            icon_only: false,
            action: "hi".into(),
            tone: Tone::Primary,
            disabled: false,
            shortcut: None,
            menu: Vec::new(),
        }),
    ];
    Ok(Screen {
        tree: Tree { title: None, nodes },
        chrome: Chrome {
            layout: Layout::Page,
            title_style: None,
            tint: None,
            accent: None,
            toolbar_start: vec![],
            toolbar_end: vec![],
            sidebar: vec![],
        },
        state: None,
        route: None,
    })
}

impl app::Guest for App {
    fn view(_context: Context) -> Result<Screen, String> {
        screen()
    }

    fn handle(_context: Context, event: Event) -> Result<Screen, String> {
        if event.action == "hi" {
            storage::execute(
                "INSERT INTO visits (id, count) VALUES (1, 1)
                 ON CONFLICT (id) DO UPDATE SET count = count + 1",
                &[],
            )?;
        }
        screen()
    }

    fn upgrade(_previous: Option<String>) -> Result<(), String> {
        storage::execute(
            "CREATE TABLE IF NOT EXISTS visits (id INTEGER PRIMARY KEY, count INTEGER NOT NULL)",
            &[],
        )
        .map(drop)
    }
}

impl widgets::Guest for App {
    fn render(_name: String, _size: Size) -> Result<Widget, String> {
        let nodes = vec![Node::Stat(Stat {
            label: "Times you said hi".into(),
            value: visits()?.to_string(),
            fraction: None,
        })];
        Ok(Widget {
            tree: Tree { title: None, nodes },
            refresh_seconds: Some(60),
        })
    }

    fn handle(_name: String, _event: Event) -> Result<Option<String>, String> {
        Ok(Some("/".into()))
    }
}

impl search::Guest for App {
    fn find(_query: String) -> Vec<search::Found> {
        Vec::new()
    }
}

impl events::Guest for App {
    fn on_timer(_name: String) {}
    fn on_daemon(_topic: String, _body: Vec<u8>) {}
}

export!(App);
