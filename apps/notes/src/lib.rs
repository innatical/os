wit_bindgen::generate!({
    path: "../../crates/innos-sdk/wit",
    world: "native-app",
});

mod store;
mod time;

use exports::innatical::os::{
    app::{self, Context, Screen},
    events,
    search::{self, Found},
    widgets::{self, Size, Widget},
};
use innatical::os::ui::{
    Button, Chrome, Editor, Empty, Event, Field, FieldKind, Form, Icon, MenuItem, Node, NodeId,
    Pane, Row, Search, Section, SidebarItem, Size as Gap, Split, Stack, Text, TitleStyle, Tone,
    Tree,
};
use store::{Note, UNTITLED, name_of, parent, title_of};
use time::Group;

struct Notes;

const ACCENT: &str = "#f5b40b";
const MAX_SEARCHED: usize = 200;
const NEW_NOTE: &str = "New note";
const NEW_NOTE_KEYS: &str = "mod+alt+n";
const MAX_MOVES: usize = 8;
const SEP: char = '\u{1f}';

struct Builder {
    nodes: Vec<Node>,
}

impl Builder {
    fn new() -> Self {
        Self {
            nodes: vec![Node::Divider],
        }
    }

    fn add(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        (self.nodes.len() - 1) as NodeId
    }

    fn root(mut self, node: Node) -> Vec<Node> {
        self.nodes[0] = node;
        self.nodes
    }

    fn button(&mut self, label: &str, action: &str, tone: Tone) -> NodeId {
        self.add(Node::Button(Button {
            label: label.into(),
            icon: None,
            icon_only: false,
            action: action.into(),
            tone,
            disabled: false,
            shortcut: None,
            menu: vec![],
        }))
    }

    fn icon_button(&mut self, label: &str, symbol: &str, action: &str, tone: Tone) -> NodeId {
        self.add(Node::Button(Button {
            label: label.into(),
            icon: Some(Icon::Symbol(symbol.into())),
            icon_only: true,
            action: action.into(),
            tone,
            disabled: false,
            shortcut: None,
            menu: vec![],
        }))
    }

    fn shortcut(&mut self, id: NodeId, keys: &str) {
        if let Some(Node::Button(button)) = self.nodes.get_mut(id as usize) {
            button.shortcut = Some(keys.into());
        }
    }

    fn stack(&mut self, gap: Gap, children: Vec<NodeId>) -> NodeId {
        self.add(Node::Stack(Stack {
            horizontal: false,
            gap,
            children,
        }))
    }
}

fn encode(path: &str) -> String {
    let mut out = String::new();
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = text.get(i + 1..i + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Default)]
struct View {
    folder: Option<String>,
    note: Option<String>,
    query: String,
    seen: Option<i64>,
    creating: bool,
}

impl View {
    fn from(context: &Context) -> Self {
        let route = context.route.as_str();
        let mut lines = context.state.as_deref().unwrap_or("").splitn(3, '\n');
        let folder = lines.next().filter(|f| !f.is_empty()).map(str::to_owned);
        let seen = lines.next().and_then(|s| s.parse().ok());
        let query = lines.next().unwrap_or("").to_owned();
        if let Some(path) = route.strip_prefix("/note/") {
            let note = decode(path);
            let folder = folder.filter(|f| parent(&note) == Some(f.as_str()));
            return View {
                folder,
                note: Some(note),
                query,
                seen,
                creating: false,
            };
        }
        if let Some(name) = route.strip_prefix("/folder/") {
            return View {
                folder: Some(decode(name)),
                note: None,
                query,
                seen: None,
                creating: false,
            };
        }
        View {
            creating: route == "/new-folder",
            folder: if route == "/new-folder" { folder } else { None },
            note: None,
            query,
            seen: None,
        }
    }

    fn route(&self) -> String {
        match (&self.note, &self.folder) {
            (None, _) if self.creating => "/new-folder".into(),
            (Some(note), _) => format!("/note/{}", encode(note)),
            (None, Some(folder)) => format!("/folder/{}", encode(folder)),
            (None, None) => "/".into(),
        }
    }

    fn state(&self) -> String {
        let seen = self.seen.map(|s| s.to_string()).unwrap_or_default();
        format!(
            "{}\n{seen}\n{}",
            self.folder.as_deref().unwrap_or(""),
            self.query
        )
    }

    fn new_folder(&self) -> Option<&str> {
        self.note
            .as_deref()
            .map(parent)
            .unwrap_or(self.folder.as_deref())
    }
}

fn display_title(note: &Note) -> String {
    if note.title == UNTITLED || note.title.starts_with(&format!("{UNTITLED} ")) {
        NEW_NOTE.into()
    } else {
        note.title.clone()
    }
}

fn matches(note: &Note, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    note.title.to_lowercase().contains(&query)
        || store::read(&note.path).is_ok_and(|text| text.to_lowercase().contains(&query))
}

fn row(
    b: &mut Builder,
    note: &Note,
    view: &View,
    folders: &[String],
    today: &time::Local,
) -> NodeId {
    let preview = if note.preview.is_empty() {
        "No additional text"
    } else {
        &note.preview
    };
    let mut detail = format!("{}  {preview}", time::short(note.modified, today));
    if view.folder.is_none()
        && let Some(folder) = &note.folder
    {
        detail = format!("{}  {folder}", time::short(note.modified, today));
    }
    let (pin_label, pin_symbol, pin_action) = if note.pinned {
        ("Unpin", "unpin", "unpin:")
    } else {
        ("Pin", "pin", "pin:")
    };
    b.add(Node::Row(Row {
        title: display_title(note),
        detail: Some(detail),
        icon: None,
        action: Some(format!("open:{}", note.path)),
        selected: view.note.as_deref() == Some(note.path.as_str()),
        trailing: vec![],
        menu: menu(note, folders, pin_label, pin_symbol, pin_action),
    }))
}

fn menu(
    note: &Note,
    folders: &[String],
    pin_label: &str,
    pin_symbol: &str,
    pin_action: &str,
) -> Vec<MenuItem> {
    let mut items = vec![MenuItem {
        label: pin_label.into(),
        icon: Some(Icon::Symbol(pin_symbol.into())),
        action: format!("{pin_action}{}", note.path),
        tone: Tone::Normal,
    }];
    if note.folder.is_some() {
        items.push(MenuItem {
            label: "Move out of folder".into(),
            icon: Some(Icon::Symbol("note".into())),
            action: format!("move:{SEP}{}", note.path),
            tone: Tone::Normal,
        });
    }
    items.extend(
        folders
            .iter()
            .filter(|f| note.folder.as_ref() != Some(*f))
            .take(MAX_MOVES)
            .map(|f| MenuItem {
                label: format!("Move to {f}"),
                icon: Some(Icon::Symbol("folder".into())),
                action: format!("move:{f}{SEP}{}", note.path),
                tone: Tone::Normal,
            }),
    );
    items.push(MenuItem {
        label: "Move to Trash".into(),
        icon: Some(Icon::Symbol("trash".into())),
        action: format!("trash:{}", note.path),
        tone: Tone::Danger,
    });
    items
}

fn items(b: &mut Builder, view: &View, notes: &[&Note], folders: &[String]) -> NodeId {
    let today = time::local(time::now());
    let search = b.add(Node::Search(Search {
        name: "query".into(),
        value: view.query.clone(),
        placeholder: Some("Search notes".into()),
        action: "search".into(),
    }));
    let shown: Vec<&Note> = notes
        .iter()
        .copied()
        .take(if view.query.is_empty() {
            usize::MAX
        } else {
            MAX_SEARCHED
        })
        .filter(|note| matches(note, &view.query))
        .collect();
    let mut children = vec![search];
    if shown.is_empty() {
        let empty = if view.query.is_empty() {
            let action = b.button(NEW_NOTE, "new", Tone::Primary);
            Empty {
                title: "No notes yet".into(),
                detail: Some(
                    "Notes are Markdown files in the Notes folder of your home, so Files can open them too."
                        .into(),
                ),
                action: Some(action),
            }
        } else {
            Empty {
                title: "No results".into(),
                detail: Some(format!("No notes mention \u{201c}{}\u{201d}.", view.query)),
                action: None,
            }
        };
        children.push(b.add(Node::Empty(empty)));
        return b.stack(Gap::Medium, children);
    }
    let pinned: Vec<NodeId> = shown
        .iter()
        .filter(|note| note.pinned)
        .map(|note| row(b, note, view, folders, &today))
        .collect();
    if !pinned.is_empty() {
        children.push(b.add(Node::Section(Section {
            title: "Pinned".into(),
            children: pinned,
        })));
    }
    let mut groups: Vec<(Group, Vec<NodeId>)> = Vec::new();
    for note in shown.iter().filter(|note| !note.pinned) {
        let group = Group::of(note.modified, &today);
        let id = row(b, note, view, folders, &today);
        match groups.last_mut() {
            Some((last, rows)) if *last == group => rows.push(id),
            _ => groups.push((group, vec![id])),
        }
    }
    for (group, rows) in groups {
        children.push(b.add(Node::Section(Section {
            title: group.title(&today),
            children: rows,
        })));
    }
    b.stack(Gap::Medium, children)
}

fn folder_form(b: &mut Builder, problem: Option<&str>) -> NodeId {
    let heading = b.add(Node::Heading("New folder".into()));
    let field = b.add(Node::Field(Field {
        name: "name".into(),
        label: "Name".into(),
        description: Some("It's a folder inside Notes in your home, so Files shows it too.".into()),
        kind: FieldKind::Text,
        value: String::new(),
        required: true,
    }));
    let submit = b.button("Create folder", "create-folder", Tone::Primary);
    let form = b.add(Node::Form(Form {
        fields: vec![field],
        submit,
    }));
    let mut children = vec![heading];
    if let Some(problem) = problem {
        children.push(b.add(Node::Text(Text {
            value: problem.into(),
            tone: Tone::Danger,
            size: Gap::Medium,
            strong: false,
        })));
    }
    children.push(form);
    b.stack(Gap::Medium, children)
}

fn detail(b: &mut Builder, note: Option<(&str, &str, i64)>) -> NodeId {
    let Some((_, text, modified)) = note else {
        let action = b.button(NEW_NOTE, "new", Tone::Normal);
        return b.add(Node::Empty(Empty {
            title: "No note open".into(),
            detail: Some("Choose a note from the list, or start a new one.".into()),
            action: Some(action),
        }));
    };
    let when = b.add(Node::Text(Text {
        value: time::long(modified),
        tone: Tone::Muted,
        size: Gap::Small,
        strong: false,
    }));
    let editor = b.add(Node::Editor(Editor {
        name: "body".into(),
        value: text.to_owned(),
        placeholder: Some("Start writing. The first line becomes the note's name.".into()),
        action: "save".into(),
    }));
    b.stack(Gap::Medium, vec![when, editor])
}

fn sidebar(view: &View, notes: &[Note]) -> Result<Vec<SidebarItem>, String> {
    let folders = store::folders()?;
    if folders.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = vec![SidebarItem {
        label: "All notes".into(),
        icon: Some(Icon::Symbol("note".into())),
        action: "folder:".into(),
        current: view.folder.is_none(),
        count: Some(notes.len() as u32),
    }];
    for name in folders.into_iter().take(23) {
        let count = notes
            .iter()
            .filter(|note| note.folder.as_deref() == Some(name.as_str()))
            .count();
        items.push(SidebarItem {
            current: view.folder.as_deref() == Some(name.as_str()),
            action: format!("folder:{name}"),
            label: name.chars().take(40).collect(),
            icon: Some(Icon::Symbol("folder".into())),
            count: Some(count as u32),
        });
    }
    Ok(items)
}

fn screen(view: View) -> Result<Screen, String> {
    screen_with(view, None)
}

fn screen_with(mut view: View, problem: Option<&str>) -> Result<Screen, String> {
    let all = store::notes(None)?;
    let opened = match view.note.as_deref() {
        Some(path) => match store::read(path) {
            Ok(text) => {
                let modified = all
                    .iter()
                    .find(|n| n.path == path)
                    .map_or_else(time::now, |n| n.modified);
                Some((path.to_owned(), text, modified))
            }
            Err(error) if error == "file_not_found" => None,
            Err(error) => return Err(error),
        },
        None => None,
    };
    if opened.is_none() {
        view.note = None;
    }
    view.seen = opened.as_ref().map(|(_, _, modified)| *modified);
    let listed: Vec<&Note> = all
        .iter()
        .filter(|n| view.folder.is_none() || n.folder == view.folder)
        .collect();

    let mut b = Builder::new();
    let compose = b.icon_button(NEW_NOTE, "compose", "new", Tone::Normal);
    b.shortcut(compose, NEW_NOTE_KEYS);
    let more = b.icon_button("More", "more", "more", Tone::Normal);
    if let Some(Node::Button(button)) = b.nodes.get_mut(more as usize) {
        button.menu = vec![MenuItem {
            label: "New folder".into(),
            icon: Some(Icon::Symbol("folder".into())),
            action: "new-folder".into(),
            tone: Tone::Normal,
        }];
    }
    let mut toolbar_end = vec![more, compose];
    if let Some((path, _, _)) = &opened {
        let pinned = all.iter().any(|n| &n.path == path && n.pinned);
        let pin = if pinned {
            b.icon_button("Unpin", "unpin", "unpin", Tone::Normal)
        } else {
            b.icon_button("Pin", "pin", "pin", Tone::Normal)
        };
        let trash = b.icon_button("Move to Trash", "trash", "trash", Tone::Danger);
        toolbar_end = vec![pin, trash, more, compose];
    }
    let creating = view.creating && opened.is_none();
    let detail = if creating {
        folder_form(&mut b, problem)
    } else {
        detail(
            &mut b,
            opened
                .as_ref()
                .map(|(path, text, modified)| (path.as_str(), text.as_str(), *modified)),
        )
    };
    let folders = store::folders()?;
    let items = items(&mut b, &view, &listed, &folders);
    let root = Node::Split(Split {
        items,
        detail,
        focus: if opened.is_some() || creating {
            Pane::Detail
        } else {
            Pane::Items
        },
        back: Some("back".into()),
    });
    let title = match &opened {
        Some((path, _, _)) => title_of(name_of(path)).map(str::to_owned),
        None => Some(view.folder.clone().unwrap_or_else(|| "Notes".into())),
    };
    Ok(Screen {
        tree: Tree {
            title,
            nodes: b.root(root),
        },
        chrome: Chrome {
            title_style: Some(TitleStyle::Collapsed),
            tint: None,
            accent: Some(ACCENT.into()),
            toolbar_start: vec![],
            toolbar_end,
            sidebar: sidebar(&view, &all)?,
        },
        state: Some(view.state()),
        route: Some(view.route()),
    })
}

fn value<'a>(event: &'a Event, name: &str) -> &'a str {
    event
        .values
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .unwrap_or_default()
}

fn handle(mut view: View, event: Event) -> Result<Screen, String> {
    let action = event.action.as_str();
    let current = view.note.clone();
    view.creating = false;
    let (verb, target) = match action.split_once(':') {
        Some((verb, target)) => (verb, Some(target.to_owned())),
        None => (action, current.clone()),
    };
    match verb {
        "open" => view.note = target,
        "folder" => {
            view.folder = target.filter(|t| !t.is_empty());
            view.note = None;
        }
        "new" => {
            let path = store::create(view.new_folder())?;
            view.query.clear();
            view.note = Some(path);
        }
        "back" => view.note = None,
        "new-folder" => {
            view.note = None;
            view.creating = true;
        }
        "create-folder" => match store::create_folder(value(&event, "name")) {
            Ok(name) => {
                view.folder = Some(name);
                view.note = None;
            }
            Err(problem) => {
                view.creating = true;
                return screen_with(view, Some(&problem));
            }
        },
        "move" => {
            if let Some((dest, path)) = target.as_deref().and_then(|t| t.split_once(SEP)) {
                let dest = (!dest.is_empty()).then_some(dest);
                let moved = store::move_note(path, dest)?;
                if current.as_deref() == Some(path) {
                    view.note = Some(moved);
                }
            }
        }
        "search" => view.query = value(&event, "query").trim().to_owned(),
        "save" => {
            if let Some(path) = &current {
                view.note = Some(store::save(path, value(&event, "body"), view.seen)?);
            }
        }
        "pin" | "unpin" => {
            if let Some(path) = &target {
                store::pin(path, verb == "pin")?;
            }
        }
        "trash" => {
            if let Some(path) = &target {
                store::trash(path)?;
                if current.as_ref() == Some(path) {
                    view.note = None;
                }
            }
        }
        _ => {}
    }
    screen(view)
}

impl app::Guest for Notes {
    fn view(context: Context) -> Result<Screen, String> {
        let view = View::from(&context);
        if context.route == "/new" {
            return handle(
                view,
                Event {
                    action: "new".into(),
                    values: vec![],
                },
            );
        }
        screen(view)
    }

    fn handle(context: Context, event: Event) -> Result<Screen, String> {
        handle(View::from(&context), event)
    }

    fn upgrade(_previous: Option<String>) -> Result<(), String> {
        store::setup()
    }
}

impl widgets::Guest for Notes {
    fn render(_name: String, size: Size) -> Result<Widget, String> {
        let found = store::notes(None)?;
        let today = time::local(time::now());
        let mut b = Builder::new();
        let root = match (size, found.first()) {
            (_, None) => {
                let action = b.button(NEW_NOTE, "new", Tone::Primary);
                Node::Empty(Empty {
                    title: "No notes yet".into(),
                    detail: None,
                    action: Some(action),
                })
            }
            (Size::Small, Some(note)) => {
                let title = b.add(Node::Text(Text {
                    value: display_title(note),
                    tone: Tone::Normal,
                    size: Gap::Medium,
                    strong: true,
                }));
                let detail = b.add(Node::Text(Text {
                    value: if note.preview.is_empty() {
                        time::short(note.modified, &today)
                    } else {
                        note.preview.clone()
                    },
                    tone: Tone::Muted,
                    size: Gap::Small,
                    strong: false,
                }));
                Node::Stack(Stack {
                    horizontal: false,
                    gap: Gap::Small,
                    children: vec![title, detail],
                })
            }
            _ => {
                let mut ordered: Vec<&Note> = found.iter().filter(|n| n.pinned).collect();
                ordered.extend(found.iter().filter(|n| !n.pinned));
                let rows = ordered
                    .into_iter()
                    .take(3)
                    .map(|note| {
                        b.add(Node::Row(Row {
                            title: display_title(note),
                            detail: Some(time::short(note.modified, &today)),
                            icon: note.pinned.then(|| Icon::Symbol("pin".into())),
                            action: Some(format!("open:{}", note.path)),
                            selected: false,
                            trailing: vec![],
                            menu: vec![],
                        }))
                    })
                    .collect();
                Node::Stack(Stack {
                    horizontal: false,
                    gap: Gap::Small,
                    children: rows,
                })
            }
        };
        Ok(Widget {
            tree: Tree {
                title: None,
                nodes: b.root(root),
            },
            refresh_seconds: Some(60),
        })
    }

    fn handle(_name: String, event: Event) -> Result<Option<String>, String> {
        Ok(Some(match event.action.strip_prefix("open:") {
            Some(path) => format!("/note/{}", encode(path)),
            None if event.action == "new" => "/new".into(),
            None => match store::notes(None)?.first() {
                Some(note) => format!("/note/{}", encode(&note.path)),
                None => "/".into(),
            },
        }))
    }
}

impl search::Guest for Notes {
    fn find(query: String) -> Vec<Found> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let Ok(found) = store::notes(None) else {
            return Vec::new();
        };
        found
            .into_iter()
            .take(MAX_SEARCHED)
            .filter_map(|note| {
                let in_title = note.title.to_lowercase().contains(&query);
                let line = store::read(&note.path).ok().and_then(|text| {
                    text.lines()
                        .find(|l| l.to_lowercase().contains(&query))
                        .map(|l| l.trim().chars().take(120).collect::<String>())
                });
                (in_title || line.is_some()).then(|| Found {
                    detail: line.or(note.folder.clone()),
                    route: format!("/note/{}", encode(&note.path)),
                    title: display_title(&note),
                })
            })
            .take(20)
            .collect()
    }
}

impl events::Guest for Notes {
    fn on_timer(_name: String) {}
    fn on_daemon(_topic: String, _body: Vec<u8>) {}
}

export!(Notes);

#[cfg(test)]
mod tests {
    use super::*;

    fn context(route: &str, state: Option<&str>) -> Context {
        Context {
            route: route.into(),
            state: state.map(str::to_owned),
        }
    }

    #[test]
    fn routes_round_trip() {
        let path = "Work/Q4 plan #2 (50%).md";
        let view = View {
            folder: Some("Work".into()),
            note: Some(path.into()),
            query: "plan\nwith a line break".into(),
            seen: Some(1_772_323_200),
            creating: false,
        };
        let back = View::from(&context(&view.route(), Some(&view.state())));
        assert_eq!(back.note.as_deref(), Some(path));
        assert_eq!(back.folder.as_deref(), Some("Work"));
        assert_eq!(back.query, "plan\nwith a line break");
        assert_eq!(back.seen, Some(1_772_323_200));
    }

    #[test]
    fn a_note_outside_the_folder_shows_all_notes() {
        let back = View::from(&context("/note/Ideas.md", Some("Work\n\n")));
        assert_eq!(back.folder, None);
    }
}
