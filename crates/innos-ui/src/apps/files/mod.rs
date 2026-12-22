mod preview;

use std::{collections::HashSet, time::Duration};

use api::{ApiError, FileEntry, FilesAt, FilesUsage, Places, Trashed};
use futures::channel::oneshot;
use gpui::{
    AnimationExt, AnyElement, AnyView, App, AppContext, ClickEvent, Context, Corners, Entity, FocusHandle,
    Focusable, linear_color_stop, linear_gradient,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ObjectFit, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Task, Window, canvas, div, img,
    prelude::FluentBuilder, px,
};

use crate::{
    apps::sidebar::{self, sidebar_item, sidebar_label},
    color::Color,
    motion::{self, Change},
    data, dialog,
    errors::error_text,
    format::{bytes, percent, when},
    measure::Width,
    context_menu::{self, ContextMenuExt},
    menu::{Item, item},
    parts::{meter, problem},
    picker::{Pick, PickMode, to_wire},
    select::Select,
    session::Session,
    compositor,
    theme::Theme,
    widgets::{Disable, Size, TextInput, Variant, backdrop_blur, button, checkbox, icon, icon_button},
    wm::{BAR, Chrome},
};

pub fn receive(view: &AnyView, picked: crate::session::Picked, cx: &mut App) -> bool {
    let Ok(files) = view.clone().downcast::<Files>() else {
        return false;
    };
    files.update(cx, |files, cx| {
        let folder = files.path();
        files.send_files(folder, picked, cx);
    });
    true
}

/// The height of the storage meter at the bottom of the sidebar.
const USAGE_HEIGHT: f32 = 62.;

/// Files, in the compositor's window `view`. Its `route` says where it starts: `folder:` and a
/// folder, or `reveal:` or `open:` and a file to select or preview, with paths as the compositor
/// writes them.
pub fn open(view: Option<u32>, route: Option<&str>, cx: &mut App) -> (AnyView, Chrome) {
    let goto = route.and_then(|r| r.split_once(':')).map(|(how, path)| (how.to_owned(), path.to_owned()));
    chrome_for(
        cx.new(|cx| {
            let mut files = Files::new(cx);
            files.window = view;
            files.goto = goto;
            files
        }),
        cx,
    )
}

/// The files dragged out of a Files window, as the compositor writes their paths, until the
/// pointer lets go.
#[derive(Default)]
struct DraggedOut(Option<Vec<String>>);

impl gpui::Global for DraggedOut {}

/// Files as the file picker, answering the compositor's request `pick`.
pub fn open_picker(pick: Pick, cx: &mut App) -> (AnyView, Chrome) {
    chrome_for(cx.new(|cx| Files::picker(pick, cx)), cx)
}

fn chrome_for(files: Entity<Files>, cx: &mut App) -> (AnyView, Chrome) {
    let scrolls = vec![files.read(cx).scroll.clone(), files.read(cx).sidebar_scroll.clone()];
    let toolbar = cx.new(|cx| Toolbar::new(files.clone(), cx));
    (
        files.into(),
        Chrome {
            toolbar: toolbar.into(),
            scrolls,
        },
    )
}

struct Toolbar {
    files: Entity<Files>,
}

impl Toolbar {
    fn new(files: Entity<Files>, cx: &mut Context<Self>) -> Self {
        cx.observe(&files, |_, _, cx| cx.notify()).detach();
        Self { files }
    }
}

impl Render for Toolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div()
            .flex_1()
            .min_w_0()
            .child(self.files.update(cx, |files, cx| {
                files.collapse_search(window, cx);
                files.toolbar(&theme, cx)
            }))
    }
}

pub fn join(parent: &str, name: &str) -> String {
    [parent, name]
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/")
}

pub fn parent_of(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(p, _)| p.to_owned())
        .unwrap_or_default()
}

pub fn base_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
        _ => (name, ""),
    }
}

pub fn free_name(name: &str, taken: &HashSet<String>, word: &str) -> String {
    if !taken.contains(name) {
        return name.to_owned();
    }
    let (stem, ext) = split_name(name);
    let base = if word.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem} {word}")
    };
    if !word.is_empty() && !taken.contains(&format!("{base}{ext}")) {
        return format!("{base}{ext}");
    }
    (2..)
        .map(|n| format!("{base} {n}{ext}"))
        .find(|c| !taken.contains(c))
        .unwrap_or_default()
}

fn visible(name: &str, hidden: bool) -> bool {
    name != ".DS_Store" && !name.starts_with("._") && (hidden || !name.starts_with('.'))
}

pub fn glyph_for(kind: &str, mime: &str) -> &'static str {
    if kind == "folder" {
        return "folder";
    }
    let has = |words: &[&str]| words.iter().any(|w| mime.contains(w));
    if mime.starts_with("image/") {
        "file-image"
    } else if mime.starts_with("video/") {
        "file-video"
    } else if mime.starts_with("audio/") {
        "file-audio"
    } else if mime == "application/pdf" {
        "file-pdf"
    } else if has(&["zip", "tar", "gzip", "compressed", "x-7z", "rar"]) {
        "file-zipper"
    } else if has(&[
        "javascript",
        "json",
        "xml",
        "x-sh",
        "typescript",
        "x-python",
        "rust",
    ]) {
        "file-code"
    } else if mime.starts_with("text/") {
        "file-lines"
    } else {
        "file"
    }
}

fn kind_name(entry: &FileEntry) -> String {
    if entry.kind == "folder" {
        return "Folder".into();
    }
    if entry.mime == "application/pdf" {
        return "PDF".into();
    }
    match entry.mime.split('/').next() {
        Some("image") => "Image".into(),
        Some("video") => "Video".into(),
        Some("audio") => "Audio".into(),
        Some("text") => "Text".into(),
        _ => match split_name(&entry.name).1 {
            "" => "File".into(),
            ext => format!("{} file", ext[1..].to_uppercase()),
        },
    }
}

fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let chunks = |s: &str| {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, run)) if *d == digit => run.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    };
    for (x, y) in chunks(&a).iter().zip(chunks(&b).iter()) {
        let order = match (x.0 && y.0, x.1.parse::<u128>(), y.1.parse::<u128>()) {
            (true, Ok(m), Ok(n)) => m.cmp(&n),
            _ => x.1.cmp(&y.1),
        };
        if order.is_ne() {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Modified,
    Size,
    Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    List,
    Grid,
}

#[derive(Clone, PartialEq, Debug)]
struct Place {
    trash: bool,
    path: Option<String>,
}

#[derive(Clone)]
struct Clip {
    cut: bool,
    paths: Vec<String>,
    server: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Replace,
    Keep,
    Skip,
}

struct Conflict {
    name: String,
    many: bool,
    all: bool,
    answer: Option<oneshot::Sender<Option<(Choice, bool)>>>,
}

impl Conflict {
    fn reply(&mut self, choice: Option<Choice>, cx: &mut Context<Self>) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(choice.map(|c| (c, self.all)));
        }
        dialog::close(cx);
    }
}

impl Drop for Conflict {
    fn drop(&mut self) {
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(None);
        }
    }
}

impl Render for Conflict {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        dialog::card(528., &theme)
            .child(dialog::header(
                format!("\u{201c}{}\u{201d} is already here", self.name),
                "Replace it, keep both, or skip this one.",
                &theme,
            ))
            .when(self.many, |el| {
                el.child(
                    div()
                        .id("for-the-rest")
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.all = !this.all;
                            cx.notify();
                        }))
                        .child(checkbox("all-box", self.all, theme.primary, &theme))
                        .child("Do this for the rest"),
                )
            })
            .child(dialog::footer([
                button("skip", "Skip", Variant::Outline, Size::Default, &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.reply(Some(Choice::Skip), cx)))
                    .into_any_element(),
                button("keep", "Keep both", Variant::Outline, Size::Default, &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.reply(Some(Choice::Keep), cx)))
                    .into_any_element(),
                button(
                    "replace",
                    "Replace",
                    Variant::Primary,
                    Size::Default,
                    &theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.reply(Some(Choice::Replace), cx)))
                .into_any_element(),
            ]))
    }
}

async fn ask(name: String, many: bool, cx: &mut gpui::AsyncApp) -> Option<(Choice, bool)> {
    let (send, receive) = oneshot::channel();
    cx.update(|cx| {
        let view = cx.new(|_| Conflict {
            name,
            many,
            all: false,
            answer: Some(send),
        });
        dialog::show(view, cx);
    });
    receive.await.ok().flatten()
}

async fn names_in(api: &api::Api, at: &FilesAt, folder: &str) -> HashSet<String> {
    api.files(at, folder)
        .await
        .map(|l| l.entries.into_iter().map(|e| e.name).collect())
        .unwrap_or_default()
}

fn conflict(error: &ApiError) -> bool {
    error.code == "file_exists"
}

async fn transfer_all(
    api: api::Api,
    at: FilesAt,
    paths: Vec<String>,
    folder: String,
    copy: bool,
    cx: &mut gpui::AsyncApp,
) -> Result<(), ApiError> {
    let mut always: Option<Choice> = None;
    let many = paths.len() > 1;
    for path in paths {
        if folder == path || folder.starts_with(&format!("{path}/")) {
            return Err(ApiError::new("into_itself"));
        }
        let name = base_name(&path);
        let here = parent_of(&path) == folder;
        if here && !copy {
            continue;
        }
        let mut to = join(
            &folder,
            &if here {
                free_name(&name, &names_in(&api, &at, &folder).await, "copy")
            } else {
                name.clone()
            },
        );
        let run = async |target: &str, replace: bool| {
            if copy {
                api.copy_file(&at, &path, target, replace).await
            } else {
                api.move_file(&at, &path, target, replace).await
            }
        };
        match run(&to, false).await {
            Ok(_) => continue,
            Err(error) if !conflict(&error) => return Err(error),
            Err(_) => {}
        }
        let choice = match always {
            Some(choice) => choice,
            None => {
                let Some((choice, all)) = ask(name.clone(), many, cx).await else {
                    return Ok(());
                };
                if all {
                    always = Some(choice);
                }
                choice
            }
        };
        if choice == Choice::Skip {
            continue;
        }
        if choice == Choice::Keep {
            to = join(
                &folder,
                &free_name(&name, &names_in(&api, &at, &folder).await, ""),
            );
        }
        run(&to, choice == Choice::Replace).await?;
    }
    Ok(())
}

struct Picking {
    pick: Pick,
    filter: usize,
    filter_open: bool,
    name: Option<Entity<TextInput>>,
    folder: Option<String>,
}

struct Uploading {
    name: String,
    done: usize,
    count: usize,
}

pub struct Files {
    focus: FocusHandle,
    server: Option<String>,
    places: Option<Result<Places, ApiError>>,
    place: Place,
    back: Vec<Place>,
    ahead: Vec<Place>,
    view: View,
    sort: (SortBy, bool),
    hidden: bool,
    search: Entity<TextInput>,
    search_open: bool,
    search_shown: Change<bool>,
    query: String,
    listing: Option<Result<Vec<FileEntry>, ApiError>>,
    found: Option<Result<Vec<FileEntry>, ApiError>>,
    trash: Option<Result<Vec<Trashed>, ApiError>>,
    usage: Option<FilesUsage>,
    selected: Vec<String>,
    anchor: Option<String>,
    renaming: Option<(String, Entity<TextInput>)>,
    clip: Option<Clip>,
    system: bool,
    asked_system: bool,
    uploading: Option<Uploading>,
    pending: bool,
    problem: Option<SharedString>,
    generation: u64,
    _poll: Task<()>,
    debounce: Option<Task<()>>,
    width: Width,
    scroll: ScrollHandle,
    sidebar_scroll: ScrollHandle,
    thumbs: Entity<preview::Thumbs>,
    picking: Option<Picking>,
    /// The compositor's window it's in.
    window: Option<u32>,
    goto: Option<(String, String)>,
    preview: Option<String>,
    route: Option<String>,
}

impl Files {
    fn picker(pick: Pick, cx: &mut Context<Self>) -> Self {
        let name = (pick.mode == PickMode::Save).then(|| {
            let start = pick.name.clone().unwrap_or_default();
            let this = cx.entity().downgrade();
            cx.new(|cx| {
                let mut field = TextInput::new(cx).placeholder("Name").height(36.);
                field.set_value(start, cx);
                field.on_submit(move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.accept(window, cx));
                });
                field
            })
        });
        let mut files = Self::new(cx);
        files.picking = Some(Picking {
            filter: pick.filter.filter(|f| *f < pick.filters.len()).unwrap_or(0),
            filter_open: false,
            folder: pick.folder.clone(),
            pick,
            name,
        });
        files
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picking) = &self.picking else { return };
        let picked = self.picked();
        match picking.pick.mode {
            PickMode::Open => {
                let chosen: Vec<String> = picked.iter().filter(|e| e.kind == "file").map(|e| e.path.clone()).collect();
                if chosen.is_empty() {
                    if let Some(folder) = picked.into_iter().find(|e| e.kind == "folder") {
                        self.open(&folder, cx);
                    }
                    return;
                }
                let count = if picking.pick.multiple { chosen.len() } else { 1 };
                self.answer(chosen.into_iter().take(count).collect(), cx);
            }
            PickMode::Folder => {
                let folder = match picked.as_slice() {
                    [one] if one.kind == "folder" => one.path.clone(),
                    _ => self.path(),
                };
                self.answer(vec![folder], cx);
            }
            PickMode::Save => {
                let Some(field) = &picking.name else { return };
                let name = field.read(cx).value().trim().to_owned();
                if name.is_empty() {
                    window.focus(&field.focus_handle(cx), cx);
                    return;
                }
                if name.contains('/') || name == "." || name == ".." {
                    self.problem = Some("A name can't contain \"/\".".into());
                    cx.notify();
                    return;
                }
                let path = join(&self.path(), &name);
                let taken = self.listing.as_ref().and_then(|l| l.as_ref().ok()).and_then(|l| l.iter().find(|e| e.name == name));
                match taken {
                    Some(entry) if entry.kind == "folder" => {
                        let entry = entry.clone();
                        self.open(&entry, cx);
                    }
                    Some(_) => {
                        let this = cx.entity().downgrade();
                        dialog::confirm(
                            format!("Replace \u{201c}{name}\u{201d}?"),
                            "A file with that name is already in this folder. Saving replaces it.",
                            "Replace",
                            move |_, cx| {
                                let _ = this.update(cx, |this, cx| this.answer(vec![path.clone()], cx));
                            },
                            cx,
                        );
                    }
                    None => self.answer(vec![path], cx),
                }
            }
        }
    }

    fn answer(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let Some(picking) = &self.picking else { return };
        let home = self.home();
        let paths: Vec<String> = paths.iter().map(|p| to_wire(p, home.as_deref())).collect();
        let filter = (!picking.pick.filters.is_empty()).then_some(picking.filter);
        let id = picking.pick.id;
        compositor::send(serde_json::json!({ "type": "picked", "id": id, "paths": paths, "filter": filter }), cx);
    }

    fn cancel_pick(&mut self, cx: &mut Context<Self>) {
        if let Some(picking) = &self.picking {
            let id = picking.pick.id;
            compositor::send(serde_json::json!({ "type": "picked", "id": id, "paths": null }), cx);
        }
    }

    fn footer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picking = self.picking.as_ref()?;
        let picked = self.picked();
        let ready = match picking.pick.mode {
            PickMode::Open => !picked.is_empty(),
            PickMode::Folder => picked.len() <= 1,
            PickMode::Save => picking.name.as_ref().is_some_and(|n| !n.read(cx).value().trim().is_empty()),
        };
        let filters = &picking.pick.filters;
        let select = (filters.len() > 1).then(|| {
            let options = filters.iter().enumerate().map(|(i, f)| (i.to_string().into(), f.name.clone().into())).collect();
            let mut select = Select::new("pick-filter", options, picking.filter.to_string());
            select.open = picking.filter_open;
            select.width = 200.;
            select.height = 36.;
            let (toggle, choose) = (cx.entity().downgrade(), cx.entity().downgrade());
            select.render(
                theme,
                move |open, _, cx| {
                    let _ = toggle.update(cx, |this, cx| {
                        if let Some(picking) = this.picking.as_mut() {
                            picking.filter_open = open;
                        }
                        cx.notify();
                    });
                },
                move |value, _, cx| {
                    let _ = choose.update(cx, |this, cx| {
                        if let Some(picking) = this.picking.as_mut() {
                            picking.filter = value.parse().unwrap_or(0);
                            picking.filter_open = false;
                        }
                        this.selected.clear();
                        cx.notify();
                    });
                },
            )
        });
        let accept = picking.pick.accept();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .pt_3()
                .pb_1()
                .when_some(picking.name.clone(), |el, name| el.child(div().flex_1().min_w_0().max_w(px(360.)).child(name)))
                .children(select)
                .child(div().flex_1())
                .child(
                    button("pick-cancel", "Cancel", Variant::Outline, Size::Default, theme)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_pick(cx))),
                )
                .child(
                    button("pick-accept", "", Variant::Primary, Size::Default, theme)
                        .child(accept)
                        .disabled(!ready)
                        .when(ready, |el| el.on_click(cx.listener(|this, _, window, cx| this.accept(window, cx)))),
                )
                .into_any_element(),
        )
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        data::watch::<data::Servers, _>(cx);
        data::watch::<data::Status, _>(cx);
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .ringless()
                .placeholder("Search")
                .leading("magnifying-glass")
                .height(36.)
        });
        let this = cx.entity().downgrade();
        search.update(cx, |field, _| {
            let change = this.clone();
            field.on_change(move |_, cx| {
                let _ = change.update(cx, |this, cx| this.searched(cx));
            });
            field.on_cancel(move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.search.update(cx, |f, cx| f.clear(cx));
                    this.search_open = false;
                    this.searched(cx);
                    window.focus(&this.focus, cx);
                });
            });
        });
        let poll = cx.spawn(async move |this, cx| {
            loop {
                crate::poll::wait(Duration::from_secs(15), cx).await;
                if this.update(cx, |this, cx| this.load(false, cx)).is_err() {
                    break;
                }
            }
        });
        let thumbs = cx.new(|cx| {
            cx.on_release(|thumbs: &mut preview::Thumbs, cx| thumbs.release(cx))
                .detach();
            preview::Thumbs::default()
        });
        cx.observe(&thumbs, |_, _, cx| cx.notify()).detach();
        let mut files = Self {
            focus: cx.focus_handle(),
            server: None,
            places: None,
            place: Place {
                trash: false,
                path: None,
            },
            back: Vec::new(),
            ahead: Vec::new(),
            view: View::List,
            sort: (SortBy::Name, true),
            hidden: false,
            search,
            search_open: false,
            search_shown: Change::default(),
            query: String::new(),
            listing: None,
            found: None,
            trash: None,
            usage: None,
            selected: Vec::new(),
            anchor: None,
            renaming: None,
            clip: None,
            system: false,
            asked_system: false,
            uploading: None,
            pending: false,
            problem: None,
            generation: 0,
            _poll: poll,
            debounce: None,
            width: Width::default(),
            scroll: ScrollHandle::new(),
            sidebar_scroll: ScrollHandle::new(),
            thumbs,
            picking: None,
            window: None,
            goto: None,
            preview: None,
            route: None,
        };
        files.load_places(cx);
        files
    }

    fn at(&self) -> FilesAt {
        FilesAt {
            server: self.server.clone(),
            system: self.system,
        }
    }

    fn home(&self) -> Option<String> {
        self.places
            .as_ref()
            .and_then(|p| p.as_ref().ok())
            .and_then(|p| p.home.clone())
    }

    fn path(&self) -> String {
        self.place
            .path
            .clone()
            .or_else(|| self.home())
            .unwrap_or_default()
    }

    /// Whether its files are this computer's, which the dock can keep.
    fn dockable(&self, cx: &gpui::App) -> bool {
        self.server.is_none() && self.picking.is_none() && !self.place.trash && compositor::present(cx)
    }

    fn wire(&self, path: &str) -> String {
        to_wire(path, self.home().as_deref())
    }

    fn pin(&self, cx: &mut Context<Self>) {
        for entry in self.picked() {
            let pin = serde_json::json!({ "kind": "file", "path": self.wire(&entry.path) });
            compositor::send(serde_json::json!({ "type": "add_pin", "pin": pin }), cx);
        }
    }

    fn take_goto(&mut self) {
        let Some((how, path)) = self.goto.take() else { return };
        let Some(path) = crate::picker::from_wire(&path, self.home().as_deref()) else { return };
        if how == "folder" {
            self.place.path = Some(path);
            return;
        }
        self.place.path = Some(parent_of(&path));
        self.selected = vec![path.clone()];
        self.anchor = Some(path.clone());
        if how == "open" {
            self.preview = Some(path);
        }
    }

    /// Tells the compositor which folder it's showing, so opening that folder again just brings
    /// it forward and it reopens there.
    fn report_route(&mut self, cx: &mut Context<Self>) {
        if self.window.is_none() || !self.dockable(cx) || self.searching() {
            return;
        }
        let route = format!("folder:{}", self.wire(&self.path()));
        if self.route.as_ref() != Some(&route) {
            self.route = Some(route.clone());
            compositor::send_as(self.window, serde_json::json!({ "type": "route", "route": route }), cx);
        }
    }

    fn admin(&self, cx: &gpui::App) -> bool {
        data::query_ref::<data::Status>(cx)
            .and_then(|s| s.user.clone())
            .is_none_or(|u| u.role != "standard")
    }

    fn load_places(&mut self, cx: &mut Context<Self>) {
        let (api, at) = (cx.global::<Session>().api.clone(), self.at());
        cx.spawn(async move |this, cx| {
            let places = api.file_places(&at).await;
            let _ = this.update(cx, |this, cx| {
                this.places = Some(places);
                let home = this.home();
                if let Some(folder) = this.picking.as_mut().and_then(|p| p.folder.take()) {
                    this.place.path = crate::picker::from_wire(&folder, home.as_deref()).or(this.place.path.take());
                }
                this.take_goto();
                this.load(true, cx);
            });
        })
        .detach();
    }

    fn load(&mut self, fresh: bool, cx: &mut Context<Self>) {
        if self.place.path.is_none() && self.places.is_none() && !self.place.trash {
            return;
        }
        if fresh {
            self.generation += 1;
            self.report_route(cx);
        }
        let generation = self.generation;
        let (api, at, path, query, trash) = (
            cx.global::<Session>().api.clone(),
            self.at(),
            self.path(),
            self.query.clone(),
            self.place.trash,
        );
        cx.spawn(async move |this, cx| {
            if trash {
                let found = api.trashed(&at).await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation == generation {
                        this.trash = Some(found);
                        cx.notify();
                    }
                });
                return;
            }
            let (listing, usage) =
                futures::join!(api.files(&at, &path), api.files_usage(&at, &path));
            let found = if query.is_empty() {
                None
            } else {
                Some(api.search_files(&at, &path, &query).await)
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if let Err(error) = &listing {
                    if error.code == "file_not_found" && !path.is_empty() {
                        this.place.path = Some(parent_of(&path));
                        this.load(true, cx);
                        return;
                    }
                }
                this.listing = Some(listing.map(|l| {
                    l.entries
                        .into_iter()
                        .map(|mut e| {
                            e.path = join(&path, &e.name);
                            e
                        })
                        .collect()
                }));
                this.found = found;
                if let Ok(usage) = usage {
                    this.usage = usage;
                }
                if let Some(path) = this.preview.take() {
                    if let Some(entry) = this.items().into_iter().find(|e| e.path == path) {
                        this.open(&entry, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn searched(&mut self, cx: &mut Context<Self>) {
        let value = self.search.read(cx).value().trim().to_owned();
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.query != value {
                    this.query = value;
                    this.found = None;
                    this.load(true, cx);
                }
            });
        }));
        cx.notify();
    }

    fn searching(&self) -> bool {
        !self.place.trash && !self.query.is_empty()
    }

    fn items(&self) -> Vec<FileEntry> {
        let raw = if self.searching() {
            self.found.as_ref()
        } else {
            self.listing.as_ref()
        };
        let mut items: Vec<FileEntry> = raw
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| visible(&i.name, self.hidden))
            .filter(|i| self.choosable(i))
            .collect();
        let (by, up) = self.sort;
        items.sort_by(|a, b| {
            if a.kind != b.kind {
                return if a.kind == "folder" {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                };
            }
            let order = match by {
                SortBy::Name => natural(&a.name, &b.name),
                SortBy::Modified => a.modified.cmp(&b.modified),
                SortBy::Size => a.size.cmp(&b.size),
                SortBy::Kind => natural(&kind_name(a), &kind_name(b)),
            }
            .then_with(|| natural(&a.name, &b.name));
            if up { order } else { order.reverse() }
        });
        items
    }

    fn choosable(&self, entry: &FileEntry) -> bool {
        let Some(picking) = &self.picking else { return true };
        if entry.kind == "folder" {
            return true;
        }
        match picking.pick.mode {
            PickMode::Folder => false,
            _ => picking.pick.filters.get(picking.filter).is_none_or(|f| f.matches(&entry.name, &entry.mime)),
        }
    }

    fn picked(&self) -> Vec<FileEntry> {
        self.items()
            .into_iter()
            .filter(|i| self.selected.contains(&i.path))
            .collect()
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.anchor = None;
        self.renaming = None;
        self.query.clear();
        self.search.update(cx, |f, cx| f.clear(cx));
        self.listing = None;
        self.found = None;
        self.trash = None;
        self.problem = None;
        self.asked_system = false;
    }

    fn go(&mut self, to: Place, cx: &mut Context<Self>) {
        if to.trash == self.place.trash && to.path.as_deref().unwrap_or(&self.path()) == self.path()
        {
            return;
        }
        let from = self.place.clone();
        self.back.push(Place {
            path: Some(self.path()),
            ..from
        });
        if self.back.len() > 50 {
            self.back.remove(0);
        }
        self.ahead.clear();
        self.place = to;
        self.reset_view(cx);
        self.load(true, cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let target = if forward {
            self.ahead.pop()
        } else {
            self.back.pop()
        };
        let Some(target) = target else { return };
        let here = Place {
            path: Some(self.path()),
            ..self.place.clone()
        };
        if forward {
            self.back.push(here)
        } else {
            self.ahead.push(here)
        }
        self.place = target;
        self.reset_view(cx);
        self.load(true, cx);
        cx.notify();
    }

    fn switch_server(&mut self, server: Option<String>, cx: &mut Context<Self>) {
        if server == self.server {
            return;
        }
        self.server = server;
        self.back.clear();
        self.ahead.clear();
        self.place = Place {
            trash: false,
            path: None,
        };
        self.places = None;
        self.usage = None;
        self.reset_view(cx);
        self.load_places(cx);
        cx.notify();
    }

    fn act(
        &mut self,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(api::Api, FilesAt, &mut gpui::AsyncApp) -> Result<(), ApiError> + 'static,
    ) {
        let (api, at) = (cx.global::<Session>().api.clone(), self.at());
        self.pending = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = work(api, at, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Err(error) if error.code == "system_files" && !this.system => {
                        this.ask_system(cx)
                    }
                    Err(error) => this.problem = Some(error_text(&error).into()),
                    Ok(()) => {}
                }
                this.load(false, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_system(&mut self, cx: &mut Context<Self>) {
        if self.asked_system {
            return;
        }
        self.asked_system = true;
        let this = cx.entity().downgrade();
        dialog::ask(
            "Open system files?",
            crate::place::pick(
                "This is outside your home folder and drives. These files keep the server running, and changing or deleting them can break it.",
                "This is outside your home folder and drives. These files keep this computer running, and changing or deleting them can break it.",
            ),
            "Open system files",
            Variant::Destructive,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.system = true;
                    this.load(true, cx);
                    cx.notify();
                });
            },
            cx,
        );
    }

    fn lock_system(&mut self, cx: &mut Context<Self>) {
        self.system = false;
        let home = self.home();
        self.go(
            Place {
                trash: false,
                path: Some(home.unwrap_or_default()),
            },
            cx,
        );
    }

    fn transfer(&mut self, paths: Vec<String>, folder: String, copy: bool, cx: &mut Context<Self>) {
        self.act(cx, async move |api, at, cx| {
            transfer_all(api, at, paths, folder, copy, cx).await
        });
    }

    fn to_trash(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.selected.clear();
        self.act(cx, async move |api, at, _| {
            api.trash_files(&at, &paths).await.map(drop)
        });
    }

    fn new_folder(&mut self, cx: &mut Context<Self>) {
        let taken: HashSet<String> = self
            .listing
            .as_ref()
            .and_then(|l| l.as_ref().ok())
            .map(|l| l.iter().map(|e| e.name.clone()).collect())
            .unwrap_or_default();
        let path = join(&self.path(), &free_name("New folder", &taken, ""));
        let (api, at) = (cx.global::<Session>().api.clone(), self.at());
        cx.spawn(async move |this, cx| {
            let result = api.create_folder(&at, &path).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => {
                    this.search.update(cx, |f, cx| f.clear(cx));
                    this.query.clear();
                    let mut entry = FileEntry {
                        name: base_name(&path),
                        kind: "folder".into(),
                        size: 0,
                        modified: 0,
                        mime: String::new(),
                        path: path.clone(),
                    };
                    entry.modified = jiff::Timestamp::now().as_second();
                    if let Some(Ok(list)) = this.listing.as_mut() {
                        list.push(entry);
                    }
                    this.selected = vec![path.clone()];
                    this.start_rename(path, cx);
                    this.load(false, cx);
                }
                Err(error) if error.code == "system_files" && !this.system => this.ask_system(cx),
                Err(error) => {
                    this.problem = Some(error_text(&error).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_rename(&mut self, path: String, cx: &mut Context<Self>) {
        let name = base_name(&path);
        let input = cx.new(|cx| TextInput::new(cx).height(32.));
        input.update(cx, |field, cx| field.set_value(name, cx));
        let this = cx.entity().downgrade();
        input.update(cx, |field, _| {
            let submit = this.clone();
            field.on_submit(move |_, cx| {
                let _ = submit.update(cx, |this, cx| this.finish_rename(true, cx));
            });
            field.on_cancel(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.finish_rename(false, cx));
            });
        });
        self.renaming = Some((path, input.clone()));
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, cx| {
                    input.read(cx).focus_handle(cx).focus(window, cx)
                });
            }
        });
        cx.notify();
    }

    fn finish_rename(&mut self, commit: bool, cx: &mut Context<Self>) {
        let Some((path, input)) = self.renaming.take() else {
            return;
        };
        let name = input.read(cx).value().trim().to_owned();
        cx.defer({
            let focus = self.focus.clone();
            move |cx| {
                if let Some(window) = cx.active_window() {
                    let _ = window.update(cx, |_, window, cx| focus.focus(window, cx));
                }
            }
        });
        cx.notify();
        if !commit || name.is_empty() || name == base_name(&path) {
            return;
        }
        let to = join(&parent_of(&path), &name);
        self.selected = vec![to.clone()];
        self.act(cx, async move |api, at, _| {
            api.move_file(&at, &path, &to, false).await.map(drop)
        });
    }

    fn open(&mut self, entry: &FileEntry, cx: &mut Context<Self>) {
        if let (Some(picking), true) = (&self.picking, entry.kind == "file") {
            match (picking.pick.mode, &picking.name) {
                (PickMode::Save, Some(field)) => {
                    let name = entry.name.clone();
                    field.update(cx, |field, cx| field.set_value(name, cx));
                }
                _ => self.answer(vec![entry.path.clone()], cx),
            }
            return;
        }
        if entry.kind == "folder" {
            self.go(
                Place {
                    trash: false,
                    path: Some(entry.path.clone()),
                },
                cx,
            );
        } else {
            let entries: Vec<FileEntry> = self
                .items()
                .into_iter()
                .filter(|e| e.kind == "file")
                .collect();
            let index = entries
                .iter()
                .position(|e| e.path == entry.path)
                .unwrap_or(0);
            let at = self.at();
            dialog::show(
                cx.new(|cx| preview::Preview::new(at, entries, index, cx)),
                cx,
            );
        }
    }

    fn download(&mut self, chosen: Vec<FileEntry>, save: bool, cx: &mut Context<Self>) {
        let key = data::query_ref::<data::Status>(cx).and_then(|s| s.media_key.clone());
        let (api, at) = (cx.global::<Session>().api.clone(), self.at());
        let url = match chosen.as_slice() {
            [] => return,
            [one] if one.kind == "file" => api.file_url(&at, &one.path, save, key.as_deref()),
            many => api.archive_url(
                &at,
                &many.iter().map(|e| e.path.clone()).collect::<Vec<_>>(),
                key.as_deref(),
            ),
        };
        cx.open_url(&url);
    }

    fn copy(&mut self, cut: bool) {
        let paths: Vec<String> = self.selected.clone();
        if !paths.is_empty() {
            self.clip = Some(Clip {
                cut,
                paths,
                server: self.server.clone(),
            });
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(clip) = self.clip.clone() else {
            return;
        };
        if self.place.trash {
            return;
        }
        if clip.cut {
            self.clip = None;
        }
        let folder = self.path();
        if clip.server != self.server {
            let servers = data::query_ref::<data::Servers>(cx).unwrap_or_default();
            let Some(from) = clip
                .server
                .clone()
                .or_else(|| servers.iter().find(|s| s.me).map(|s| s.id.clone()))
            else {
                return;
            };
            self.act(cx, async move |api, at, _| {
                api.import_files(&at, &from, &clip.paths, &folder, clip.cut)
                    .await
                    .map(drop)
            });
            return;
        }
        self.transfer(clip.paths, folder, !clip.cut, cx);
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let Some(pick) = cx.global::<Session>().pick_file.clone() else {
            return;
        };
        let folder = self.path();
        cx.spawn(async move |this, cx| {
            let picked = pick("", true).await;
            let _ = this.update(cx, |this, cx| this.send_files(folder, picked, cx));
        })
        .detach();
    }

    pub fn send_files(&mut self, folder: String, picked: crate::session::Picked, cx: &mut Context<Self>) {
        if picked.is_empty() || self.place.trash {
            return;
        }
        let (api, at) = (cx.global::<Session>().api.clone(), self.at());
        cx.spawn(async move |this, cx| {
            let mut made = HashSet::new();
            for (name, _) in &picked {
                let parts: Vec<&str> = name.split('/').collect();
                for depth in 1..parts.len() {
                    let dir = parts[..depth].join("/");
                    if made.insert(dir.clone()) {
                        let _ = api.create_folder(&at, &join(&folder, &dir)).await;
                    }
                }
            }
            let count = picked.len();
            let _ = this.update(cx, |this, cx| {
                this.uploading = Some(Uploading {
                    name: String::new(),
                    done: 0,
                    count,
                });
                cx.notify();
            });
            let mut always: Option<Choice> = None;
            let mut failed = None;
            for (index, (name, bytes)) in picked.into_iter().enumerate() {
                let stop = this
                    .update(cx, |this, cx| {
                        let Some(up) = this.uploading.as_mut() else {
                            return true;
                        };
                        up.name = name.clone();
                        up.done = index;
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if stop {
                    break;
                }
                let target = join(&folder, &name);
                let result = match api.upload_file(&at, &target, bytes.clone(), false).await {
                    Err(error) if conflict(&error) => {
                        let choice = match always {
                            Some(choice) => Some(choice),
                            None => ask(name.clone(), count > 1, cx).await.map(|(choice, all)| {
                                if all {
                                    always = Some(choice);
                                }
                                choice
                            }),
                        };
                        match choice {
                            None => break,
                            Some(Choice::Skip) => Ok(()),
                            Some(Choice::Replace) => {
                                api.upload_file(&at, &target, bytes, true).await.map(drop)
                            }
                            Some(Choice::Keep) => {
                                let free =
                                    free_name(&name, &names_in(&api, &at, &folder).await, "");
                                api.upload_file(&at, &join(&folder, &free), bytes, false)
                                    .await
                                    .map(drop)
                            }
                        }
                    }
                    other => other.map(drop),
                };
                if let Err(error) = result {
                    failed = Some(error);
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.uploading = None;
                if let Some(error) = failed {
                    this.problem = Some(error_text(&error).into());
                }
                this.load(false, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, path: &str, event: &ClickEvent, cx: &mut Context<Self>) {
        let modifiers = event.modifiers();
        let multi = modifiers.platform || modifiers.control;
        let items = self.items();
        if modifiers.shift {
            if let Some(anchor) = &self.anchor {
                let from = items.iter().position(|i| &i.path == anchor).unwrap_or(0);
                let to = items.iter().position(|i| i.path == path).unwrap_or(0);
                let range: Vec<String> = items[from.min(to)..=from.max(to)]
                    .iter()
                    .map(|i| i.path.clone())
                    .collect();
                if !multi {
                    self.selected.clear();
                }
                for p in range {
                    if !self.selected.contains(&p) {
                        self.selected.push(p);
                    }
                }
                cx.notify();
                return;
            }
        }
        if multi {
            if let Some(at) = self.selected.iter().position(|p| p == path) {
                self.selected.remove(at);
            } else {
                self.selected.push(path.to_owned());
            }
        } else {
            self.selected = vec![path.to_owned()];
        }
        self.anchor = Some(path.to_owned());
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || self.renaming.is_some() || self.place.trash {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;
        let multi = mods.platform || mods.control;
        let key = keystroke.key.as_str();
        let items = self.items();
        let picked = self.picked();
        let first = picked.first().cloned();
        match (multi, key) {
            (true, "a") => self.selected = items.iter().map(|i| i.path.clone()).collect(),
            (true, "c") => self.copy(false),
            (true, "x") => self.copy(true),
            (true, "v") => self.paste(cx),
            (true, "d") if !picked.is_empty() => self.transfer(
                picked.iter().map(|i| i.path.clone()).collect(),
                self.path(),
                true,
                cx,
            ),
            (true, "n") if mods.shift => self.new_folder(cx),
            (true, "up") if !self.path().is_empty() && !self.searching() => self.go(
                Place {
                    trash: false,
                    path: Some(parent_of(&self.path())),
                },
                cx,
            ),
            (false, "enter") if self.picking.is_some() => self.accept(window, cx),
            (true, "down") | (false, "enter") => {
                if let Some(first) = first {
                    self.open(&first, cx);
                }
            }
            (false, "escape") if self.picking.is_some() && self.selected.is_empty() => self.cancel_pick(cx),
            (false, "space") => match first {
                Some(file) if file.kind == "file" => self.open(&file, cx),
                _ => return,
            },
            (false, "f2") if picked.len() == 1 => self.start_rename(picked[0].path.clone(), cx),
            (false, "delete") | (true, "backspace") => {
                self.to_trash(picked.iter().map(|i| i.path.clone()).collect(), cx)
            }
            (false, "escape") => self.selected.clear(),
            (_, "up" | "down" | "left" | "right") if !items.is_empty() => {
                let columns = if self.view == View::Grid { 4 } else { 1 } as isize;
                let delta = match key {
                    "up" => -columns,
                    "down" => columns,
                    "left" if self.view == View::Grid => -1,
                    "right" if self.view == View::Grid => 1,
                    _ => return,
                };
                let at = self
                    .anchor
                    .as_ref()
                    .and_then(|a| items.iter().position(|i| &i.path == a));
                let next = match at {
                    None => 0,
                    Some(at) => (at as isize + delta).clamp(0, items.len() as isize - 1) as usize,
                };
                let path = items[next].path.clone();
                if mods.shift {
                    if let Some(from) = at {
                        self.selected = items[from.min(next)..=from.max(next)]
                            .iter()
                            .map(|i| i.path.clone())
                            .collect();
                    }
                } else {
                    self.selected = vec![path.clone()];
                    self.anchor = Some(path);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn context(
        &mut self,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        match path {
            Some(path) if !self.selected.contains(&path) => {
                self.selected = vec![path.clone()];
                self.anchor = Some(path);
            }
            Some(_) => {}
            None => self.selected.clear(),
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn menu_items(&self, cx: &mut Context<Self>) -> Vec<Item> {
        let mac = crate::apple();
        let modifier = if mac { "⌘" } else { "Ctrl+" };
        let this = cx.entity().downgrade();
        let call = move |f: fn(&mut Self, &mut Context<Self>)| {
            let this = this.clone();
            move |window: &mut Window, cx: &mut gpui::App| {
                let _ = this.update(cx, |this, cx| {
                    window.focus(&this.focus, cx);
                    f(this, cx);
                    cx.notify();
                });
            }
        };
        let picked = self.picked();
        if picked.is_empty() {
            let mut items = vec![
                item("New folder", call(|this, cx| this.new_folder(cx))).shortcut(if mac {
                    "⇧⌘N"
                } else {
                    "Ctrl+Shift+N"
                }),
                item("Upload files…", call(|this, cx| this.upload(cx))),
            ];
            if let Some(clip) = &self.clip {
                let count = if clip.paths.len() == 1 {
                    "1 item".to_owned()
                } else {
                    format!("{} items", clip.paths.len())
                };
                items.push(
                    item(format!("Paste {count}"), call(|this, cx| this.paste(cx)))
                        .shortcut(crate::copy_shortcut("V")),
                );
            }
            items.push(Item::Separator);
            items.push(item(
                if self.hidden {
                    "Hide hidden files"
                } else {
                    "Show hidden files"
                },
                call(|this, cx| {
                    this.hidden = !this.hidden;
                    cx.notify();
                }),
            ));
            return items;
        }
        let mut items = Vec::new();
        if picked.len() == 1 {
            items.push(item(
                "Open",
                call(|this, cx| {
                    if let Some(first) = this.picked().into_iter().next() {
                        this.open(&first, cx);
                    }
                }),
            ));
        }
        items.push(item(
            "Download",
            call(|this, cx| {
                let picked = this.picked();
                this.download(picked, true, cx);
            }),
        ));
        if picked.len() == 1 {
            items.push(
                item(
                    "Rename",
                    call(|this, cx| {
                        if let Some(path) = this.selected.first().cloned() {
                            this.start_rename(path, cx);
                        }
                    }),
                )
                .shortcut("F2"),
            );
        }
        if self.dockable(cx) {
            items.push(item("Pin to dock", call(|this, cx| this.pin(cx))));
        }
        items.push(Item::Separator);
        items.push(item("Copy", call(|this, _| this.copy(false))).shortcut(crate::copy_shortcut("C")));
        items.push(item("Cut", call(|this, _| this.copy(true))).shortcut(crate::copy_shortcut("X")));
        items.push(
            item(
                "Duplicate",
                call(|this, cx| {
                    let paths = this.selected.clone();
                    let folder = this.path();
                    this.transfer(paths, folder, true, cx);
                }),
            )
            .shortcut(format!("{modifier}D")),
        );
        items.push(Item::Separator);
        items.push(
            item(
                "Move to Trash",
                call(|this, cx| {
                    let paths = this.selected.clone();
                    this.to_trash(paths, cx);
                }),
            )
            .shortcut(if mac { "⌘⌫" } else { "Del" })
            .destructive(),
        );
        items
    }

    fn drop_zone(
        &self,
        zone: gpui::Stateful<gpui::Div>,
        target: Option<String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let lit = theme.primary.alpha(0.2);
        zone.drag_over::<Dragged>(move |style, _, _, _| style.bg(lit))
            .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                this.dropped(target.clone(), dragged, window.modifiers().alt, cx)
            }))
    }

    fn dropped(&mut self, target: Option<String>, dragged: &Dragged, copy: bool, cx: &mut Context<Self>) {
        if dragged.server != self.server || self.place.trash {
            return;
        }
        let Some(folder) = target else {
            self.to_trash(dragged.paths.clone(), cx);
            return;
        };
        let paths: Vec<String> = dragged
            .paths
            .iter()
            .filter(|p| **p != folder && !folder.starts_with(&format!("{p}/")))
            .filter(|p| copy || parent_of(p) != folder)
            .cloned()
            .collect();
        if !paths.is_empty() {
            self.transfer(paths, folder, copy, cx);
        }
    }

    fn crumbs(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut trail: Vec<(String, Option<String>, Option<&'static str>)> = Vec::new();
        if self.place.trash {
            trail.push(("Trash".into(), None, Some("trash")));
        } else {
            let path = self.path();
            let home = self.home();
            let in_home = home
                .as_ref()
                .is_some_and(|h| h.is_empty() || path == *h || path.starts_with(&format!("{h}/")));
            if self.admin(cx) {
                trail.push(("Machine".into(), Some(String::new()), Some("server")));
            }
            let base = if in_home {
                home.clone().unwrap_or_default()
            } else {
                String::new()
            };
            if in_home {
                trail.push(("Home".into(), home.clone(), Some("house")));
            }
            let rest = if in_home && !base.is_empty() {
                path.get(base.len() + 1..).unwrap_or("").to_owned()
            } else {
                path.clone()
            };
            let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
            for i in 0..parts.len() {
                trail.push((
                    parts[i].to_owned(),
                    Some(join(&base, &parts[..=i].join("/"))),
                    None,
                ));
            }
        }
        let mist = theme.mist;
        let foreground = theme.foreground;
        let hover = theme.foreground.alpha(0.05);
        let last = trail.len().saturating_sub(1);
        let mut nav = div()
            .flex()
            .min_w_0()
            .flex_1()
            .items_center()
            .gap(px(2.))
            .overflow_hidden();
        for (i, (name, path, glyph)) in trail.into_iter().enumerate() {
            if i > 0 {
                nav = nav.child(
                    icon("chevron-right")
                        .size(px(10.))
                        .flex_none()
                        .text_color(theme.mist),
                );
            }
            let content = div()
                .flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .children(glyph.map(|g| {
                    icon(g).size(px(14.)).flex_none().text_color(if i == last {
                        foreground
                    } else {
                        mist
                    })
                }))
                .child(div().truncate().child(name));
            nav = nav.child(if i == last {
                div()
                    .flex()
                    .flex_none()
                    .px(px(10.))
                    .py_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(content)
                    .into_any_element()
            } else {
                let to = path.unwrap_or_default();
                let zone = div().id(SharedString::from(format!("crumb-{i}")));
                self.drop_zone(zone, Some(to.clone()), theme, cx)
                    .flex()
                    .flex_none()
                    .max_w(px(192.))
                    .px(px(10.))
                    .py_1()
                    .rounded_full()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(mist)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover).text_color(foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(
                            Place {
                                trash: false,
                                path: Some(to.clone()),
                            },
                            cx,
                        )
                    }))
                    .child(content)
                    .into_any_element()
            });
        }
        nav.into_any_element()
    }

    /// The search field shrinks back to its button once it loses focus while empty.
    fn collapse_search(&mut self, window: &Window, cx: &App) {
        if self.search_open && self.query.is_empty() && !self.search.focus_handle(cx).is_focused(window) {
            self.search_open = false;
        }
        self.search_shown.track(self.search_open || !self.query.is_empty());
    }

    fn toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                icon_button("back", "arrow-left", theme)
                    .disabled(self.back.is_empty())
                    .when(!self.back.is_empty(), |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.step(false, cx)))
                    }),
            )
            .child(
                icon_button("forward", "arrow-right", theme)
                    .disabled(self.ahead.is_empty())
                    .when(!self.ahead.is_empty(), |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.step(true, cx)))
                    }),
            );
        bar = bar.child(self.crumbs(theme, cx));
        if self.place.trash {
            let empty = self
                .trash
                .as_ref()
                .and_then(|t| t.as_ref().ok())
                .is_none_or(|t| t.is_empty())
                || self.pending;
            let this = cx.entity().downgrade();
            return bar
                .child(
                    button(
                        "empty-trash",
                        "Empty trash",
                        Variant::Outline,
                        Size::Default,
                        theme,
                    )
                    .disabled(empty)
                    .when(!empty, |el| {
                        el.on_click(move |_, _, cx| {
                            let this = this.clone();
                            dialog::confirm(
                                "Empty the trash?",
                                "Everything in it is deleted for good.",
                                "Empty trash",
                                move |_, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        this.act(cx, async |api, at, _| {
                                            api.empty_trash(&at).await.map(drop)
                                        })
                                    });
                                },
                                cx,
                            );
                        })
                    }),
                )
                .into_any_element();
        }
        if self.system {
            bar = bar.child(
                button(
                    "lock-system",
                    "",
                    Variant::Destructive,
                    Size::Default,
                    theme,
                )
                .child(icon("lock").size(px(14.)).text_color(theme.destructive))
                .child("Lock system files")
                .on_click(cx.listener(|this, _, _, cx| this.lock_system(cx))),
            );
        }
        let view = |id: &'static str, glyph: &'static str, which: View, theme: &Theme| {
            let on = self.view == which;
            div()
                .id(id)
                .flex()
                .size(px(30.))
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .when(on, |el| el.bg(theme.raised))
                .child(icon(glyph).size(px(13.)).text_color(theme.foreground))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.view = which;
                    cx.notify();
                }))
        };
        let uploading = self.uploading.is_some();
        let shown = self.search_open || !self.query.is_empty();
        let open = std::rc::Rc::new(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.search_open = true;
            window.focus(&this.search.focus_handle(cx), cx);
            cx.notify();
        }));
        let input = self.search.clone();
        let look = *theme;
        // Open is 1, collapsed is 0; the field and its button cross-fade as it widens.
        let field = move |el: gpui::Div, t: f32| {
            let open = open.clone();
            el.w(px(36. + (224. - 36.) * t))
                .when(t > 0.0, |el| el.child(div().w(px(224.)).opacity(t).child(input.clone())))
                .when(t < 1.0, |el| {
                    el.child(
                        icon_button("open-search", "magnifying-glass", &look)
                            .absolute()
                            .top_0()
                            .left_0()
                            .opacity(1.0 - t)
                            .on_click(move |event, window, cx| open(event, window, cx)),
                    )
                })
        };
        let container = div().relative().h(px(36.)).flex_none().overflow_hidden().rounded_full();
        let search = if self.search_shown.moved() {
            let (from, to) = if shown { (0., 1.) } else { (1., 0.) };
            container
                .with_animation(("search-width", self.search_shown.generation), motion::spring(), move |el, t| {
                    field(el, from + (to - from) * t)
                })
                .into_any_element()
        } else {
            field(container, if shown { 1. } else { 0. }).into_any_element()
        };
        bar.child(search)
            .child(
                div()
                    .flex()
                    .p(px(2.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .child(view("list-view", "list", View::List, theme))
                    .child(view("grid-view", "grid-2", View::Grid, theme)),
            )
            .when(cx.global::<Session>().pick_file.is_some() && !compositor::present(cx), |el| {
                el.child(
                    button("upload", "", Variant::Primary, Size::Default, theme)
                        .disabled(uploading)
                        .child(icon("upload").size(px(14.)).text_color(Color::WHITE))
                        .child("Upload")
                        .when(!uploading, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| this.upload(cx)))
                        }),
                )
            })
            .into_any_element()
    }

    fn sort_button(
        &self,
        by: SortBy,
        label: &'static str,
        end: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (current, up) = self.sort;
        let active = current == by;
        let foreground = theme.foreground;
        div()
            .id(label)
            .flex()
            .items_center()
            .gap(px(6.))
            .when(end, |el| el.justify_end())
            .cursor_pointer()
            .when(active, |el| el.text_color(theme.foreground))
            .hover(move |s| s.text_color(foreground))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sort = (by, if active { !up } else { by == SortBy::Name });
                cx.notify();
            }))
            .child(label)
            .when(active, |el| {
                el.child(
                    icon(if up {
                        "arrow-up-wide-short"
                    } else {
                        "arrow-down-wide-short"
                    })
                    .size(px(12.))
                    .text_color(theme.foreground),
                )
            })
            .into_any_element()
    }

    fn row(
        &self,
        entry: &FileEntry,
        wide: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.selected.contains(&entry.path);
        let cut = self
            .clip
            .as_ref()
            .is_some_and(|c| c.cut && c.paths.contains(&entry.path));
        let renaming = self
            .renaming
            .as_ref()
            .filter(|(p, _)| *p == entry.path)
            .map(|(_, i)| i.clone());
        let hover = theme.foreground.alpha(0.05);
        let tone = |el: gpui::Stateful<gpui::Div>| {
            el.when(selected, |el| el.bg(theme.primary.alpha(0.15)))
                .when(!selected, |el| el.hover(move |s| s.bg(hover)))
                .when(cut, |el| el.opacity(0.5))
        };
        let (click, double, right) = (entry.path.clone(), entry.clone(), entry.path.clone());
        let name: AnyElement = match renaming {
            Some(input) => div()
                .flex_1()
                .min_w_0()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(input)
                .into_any_element(),
            None => div()
                .truncate()
                .child(entry.name.clone())
                .into_any_element(),
        };
        let glyph = glyph_for(&entry.kind, &entry.mime);
        let tint = if entry.kind == "folder" {
            theme.primary
        } else {
            theme.mist
        };
        let base = div()
            .id(SharedString::from(format!("entry-{}", entry.path)))
            .cursor_default()
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                window.focus(&this.focus, cx);
                if this.renaming.is_some() {
                    this.finish_rename(true, cx);
                }
                if event.click_count() >= 2 {
                    this.open(&double, cx);
                } else {
                    this.select(&click, event, cx);
                }
            }))
            .context_menu(context_menu::items(cx, move |this, _, window, cx| {
                this.context(Some(right.clone()), window, cx);
                this.menu_items(cx)
            }));
        let paths = if selected { self.selected.clone() } else { vec![entry.path.clone()] };
        let label: SharedString = match paths.len() {
            1 => entry.name.clone().into(),
            n => format!("{n} items").into(),
        };
        let home = self.dockable(cx).then(|| self.home());
        let base = base.on_drag(
            Dragged { paths, label, glyph, server: self.server.clone() },
            move |dragged, _, _, cx| {
                if let Some(home) = &home {
                    let paths = dragged.paths.iter().map(|p| to_wire(p, home.as_deref())).collect();
                    cx.set_global(DraggedOut(Some(paths)));
                }
                cx.new(|_| dragged.clone())
            },
        );
        let base = if entry.kind == "folder" {
            self.drop_zone(base, Some(entry.path.clone()), theme, cx)
        } else {
            base
        };
        if self.view == View::Grid {
            return tone(base)
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .p_3()
                .rounded_2xl()
                .child(
                    div()
                        .flex()
                        .size(px(96.))
                        .items_center()
                        .justify_center()
                        .child(match self.thumbs.read(cx).get(&self.at(), entry) {
                            Some(image) => img(image)
                                .size_full()
                                .object_fit(ObjectFit::Cover)
                                .rounded_xl()
                                .bg(theme.foreground.alpha(0.05))
                                .into_any_element(),
                            None => icon(glyph)
                                .size(px(56.))
                                .text_color(tint)
                                .into_any_element(),
                        }),
                )
                .child(
                    div()
                        .flex()
                        .w_full()
                        .justify_center()
                        .text_center()
                        .text_size(px(14.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(name),
                )
                .into_any_element();
        }
        let searching = self.searching();
        let mut row = tone(base)
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_xl()
            .child(
                div()
                    .flex()
                    .w_8()
                    .flex_none()
                    .justify_center()
                    .child(icon(glyph).size(px(20.)).text_color(tint)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name)
                    .when(searching, |el| {
                        el.child(
                            div()
                                .truncate()
                                .text_size(px(14.))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(theme.mist)
                                .child(format!("/{}", parent_of(&entry.path))),
                        )
                    }),
            );
        if wide {
            row = row.child(
                div()
                    .w(px(176.))
                    .flex_none()
                    .truncate()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(when(entry.modified * 1000)),
            );
        }
        row = row.child(
            div()
                .w(px(if wide { 96. } else { 112. }))
                .flex_none()
                .text_right()
                .text_size(px(14.))
                .text_color(theme.mist)
                .child(if entry.kind == "file" {
                    bytes(entry.size as f64)
                } else {
                    "–".into()
                }),
        );
        if wide {
            row = row.child(
                div()
                    .w(px(128.))
                    .flex_none()
                    .truncate()
                    .text_size(px(14.))
                    .text_color(theme.mist)
                    .child(kind_name(entry)),
            );
        }
        row.into_any_element()
    }

    fn trash_list(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(Ok(items)) = &self.trash else {
            return div().into_any_element();
        };
        if items.is_empty() {
            return div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .py_24()
                .text_center()
                .child(icon("trash").size(px(40.)).text_color(theme.mist))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("The trash is empty"),
                )
                .child(
                    div()
                        .text_color(theme.mist)
                        .child("Deleted items stay here for 30 days."),
                )
                .into_any_element();
        }
        let hover = theme.foreground.alpha(0.05);
        let mut list = div().flex().flex_col().gap_1();
        for entry in items {
            let (restore, gone) = (entry.id.clone(), entry.clone());
            let deleted = when(entry.deleted_at * 1000);
            let deleted = deleted
                .chars()
                .next()
                .map(|c| c.to_lowercase().collect::<String>() + &deleted[c.len_utf8()..])
                .unwrap_or_default();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py(px(10.))
                    .rounded_2xl()
                    .hover(move |s| s.bg(hover))
                    .child(
                        div()
                            .flex()
                            .size_8()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .child(icon(glyph_for(&entry.kind, "")).size(px(20.)).text_color(
                                if entry.kind == "folder" {
                                    theme.primary
                                } else {
                                    theme.mist
                                },
                            )),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_x_3()
                                    .text_size(px(14.))
                                    .text_color(theme.mist)
                                    .child(
                                        div()
                                            .truncate()
                                            .child(format!("From /{}", parent_of(&entry.path))),
                                    )
                                    .child(format!("Deleted {deleted}"))
                                    .child(bytes(entry.size as f64)),
                            ),
                    )
                    .child(
                        button(
                            SharedString::from(format!("restore-{}", entry.id)),
                            "Put back",
                            Variant::Outline,
                            Size::Small,
                            theme,
                        )
                        .disabled(self.pending)
                        .when(!self.pending, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                let id = restore.clone();
                                this.act(cx, async move |api, at, _| {
                                    api.restore_trashed(&at, &id).await.map(drop)
                                });
                            }))
                        }),
                    )
                    .child(
                        icon_button(
                            SharedString::from(format!("purge-{}", entry.id)),
                            "xmark",
                            theme,
                        )
                        .disabled(self.pending)
                        .when(!self.pending, |el| {
                            let this = cx.entity().downgrade();
                            el.on_click(move |_, _, cx| {
                                let this = this.clone();
                                let id = gone.id.clone();
                                dialog::confirm(
                                    format!("Delete \u{201c}{}\u{201d} now?", gone.name),
                                    "It's deleted for good.",
                                    "Delete",
                                    move |_, cx| {
                                        let id = id.clone();
                                        let _ = this.update(cx, |this, cx| {
                                            this.act(cx, async move |api, at, _| {
                                                api.delete_trashed(&at, &id).await.map(drop)
                                            })
                                        });
                                    },
                                    cx,
                                );
                            })
                        }),
                    ),
            );
        }
        list.into_any_element()
    }

    /// The sidebar's places, and the storage meter that stays at its bottom.
    fn sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> (Vec<AnyElement>, Option<AnyElement>) {
        let picking = self.picking.is_some();
        let servers = data::query_ref::<data::Servers>(cx).unwrap_or_default();
        let mut nav = Vec::new();
        if servers.len() > 1 && !picking {
            nav.push(sidebar_label("Servers", theme));
            let me = servers.iter().find(|s| s.me).map(|s| s.id.clone());
            for s in &servers {
                let current = self.server.clone().or(me.clone()).as_ref() == Some(&s.id);
                let target = if s.me { None } else { Some(s.id.clone()) };
                let down = s.health == "down";
                nav.push(
                    sidebar_item(s.name.clone(), "server", current, theme)
                        .when(down, |el| el.opacity(0.5))
                        .when(!down, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.switch_server(target.clone(), cx)
                            }))
                        })
                        .into_any_element(),
                );
            }
            nav.push(sidebar_label("Places", theme));
        }
        let mut spots: Vec<(String, String, &'static str, bool)> = Vec::new();
        if let Some(home) = self.home() {
            spots.push(("Home".into(), home, "house", false));
        }
        if self.admin(cx) {
            spots.push(("Machine".into(), String::new(), "server", false));
        }
        if let Some(Ok(places)) = &self.places {
            for disk in &places.disks {
                spots.push((disk.name.clone(), disk.path.clone(), "hard-drive", false));
            }
        }
        if !picking {
            spots.push(("Trash".into(), String::new(), "trash", true));
        }
        let path = self.path();
        for (name, spot, glyph, trash) in spots {
            let current = if trash {
                self.place.trash
            } else {
                !self.place.trash && path == spot
            };
            let target = (!trash).then(|| spot.clone());
            nav.push(
                self.drop_zone(sidebar_item(name, glyph, current, theme), target, theme, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(
                            Place {
                                trash,
                                path: Some(spot.clone()),
                            },
                            cx,
                        )
                    }))
                    .into_any_element(),
            );
        }
        let usage = (!self.place.trash && !picking).then_some(()).and(self.usage.as_ref()).map(|usage| {
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_4()
                    .pb_3()
                    .pl(px(14.))
                    .pr(px(14.))
                    .child(meter("usage-meter", percent(usage.used, usage.total), 6., theme))
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(theme.mist)
                            .child(format!("{} free", bytes(usage.free as f64))),
                    )
                    .into_any_element()
        });
        (nav, usage)
    }
}

impl Render for Files {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        let wide = self.width.get() > 760.;
        let items = self.items();
        if self.view == View::Grid && !self.place.trash {
            let at = self.at();
            self.thumbs
                .update(cx, |thumbs, cx| thumbs.want(&at, &items, cx));
        }
        let searching = self.searching();
        let error = if self.place.trash {
            self.trash.as_ref().and_then(|r| r.as_ref().err())
        } else if searching {
            self.found.as_ref().and_then(|r| r.as_ref().err())
        } else {
            self.listing.as_ref().and_then(|r| r.as_ref().err())
        };
        if error.is_some_and(|e| e.code == "system_files") && !self.system {
            cx.defer_in(window, |this, _, cx| this.ask_system(cx));
        }
        let trouble = self.problem.clone().or_else(|| {
            error
                .filter(|e| e.code != "system_files")
                .map(|e| error_text(e).into())
        });
        let loaded = if searching {
            self.found.as_ref().is_some_and(|r| r.is_ok())
        } else {
            self.listing.as_ref().is_some_and(|r| r.is_ok())
        };

        let mut body = div().flex().flex_col().flex_grow(1.).gap_3();
        body = body.children(trouble.map(|p| problem(p, &theme)));
        if self.place.trash {
            body = body.child(self.trash_list(&theme, cx));
        } else {
            let mut area = div()
                .id("file-area")
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::key))
                .flex()
                .flex_col()
                .min_h(px(160.))
                .rounded(px(24.))
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    if this.renaming.is_some() {
                        this.finish_rename(true, cx);
                    }
                    this.selected.clear();
                    cx.notify();
                }))
                .context_menu(context_menu::items(cx, |this, _, window, cx| {
                    this.context(None, window, cx);
                    this.menu_items(cx)
                }));
            if self.view == View::List && !items.is_empty() {
                let mut header = div()
                    .flex()
                    .gap_3()
                    .px_3()
                    .pb_2()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.mist)
                    .child(div().w_8().flex_none());
                header = header.child(div().flex_1().min_w_0().child(self.sort_button(
                    SortBy::Name,
                    "Name",
                    false,
                    &theme,
                    cx,
                )));
                if wide {
                    header = header.child(div().w(px(176.)).flex_none().child(self.sort_button(
                        SortBy::Modified,
                        "Modified",
                        false,
                        &theme,
                        cx,
                    )));
                }
                header = header.child(
                    div()
                        .w(px(if wide { 96. } else { 112. }))
                        .flex_none()
                        .child(self.sort_button(SortBy::Size, "Size", true, &theme, cx)),
                );
                if wide {
                    header = header.child(div().w(px(128.)).flex_none().child(self.sort_button(
                        SortBy::Kind,
                        "Kind",
                        false,
                        &theme,
                        cx,
                    )));
                }
                area = area.child(header);
            }
            let rows: Vec<AnyElement> = items
                .iter()
                .map(|e| self.row(e, wide, &theme, cx))
                .collect();
            area = area.child(if self.view == View::Grid {
                let columns = ((self.width.get() - 230.) / 136.).floor().clamp(2., 10.) as u16;
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap_2()
                    .children(rows)
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(rows)
                    .into_any_element()
            });
            if loaded && items.is_empty() {
                let query = self.query.clone();
                area = area.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .py_16()
                        .text_center()
                        .child(
                            icon(if searching {
                                "magnifying-glass"
                            } else {
                                "folder"
                            })
                            .size(px(40.))
                            .text_color(theme.mist),
                        )
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if searching {
                                    "Nothing found"
                                } else if self.picking.is_some() {
                                    "Nothing to choose here"
                                } else {
                                    "This folder is empty"
                                }),
                        )
                        .when(searching || self.picking.is_none(), |el| {
                            el.child(div().text_color(theme.mist).child(if searching {
                                format!("Nothing here is called \u{201c}{query}\u{201d}.")
                            } else {
                                "Upload files to put them here.".into()
                            }))
                        }),
                );
            }
            body = body.child(area);
            if !items.is_empty() {
                let picked = self
                    .selected
                    .iter()
                    .filter(|p| items.iter().any(|i| &i.path == *p))
                    .count();
                let status = if picked > 0 {
                    format!("{picked} of {} selected", items.len())
                } else if items.len() == 1 {
                    "1 item".into()
                } else {
                    format!("{} items", items.len())
                };
                body = body.child(
                    div()
                        .mt_auto()
                        .px_3()
                        .text_size(px(14.))
                        .text_color(theme.mist)
                        .child(status),
                );
            }
        }
        if let Some(up) = &self.uploading {
            let label = if up.count > 1 {
                format!("Uploading {} of {}", up.done + 1, up.count)
            } else {
                "Uploading".into()
            };
            let label = if up.name.is_empty() {
                label
            } else {
                format!("{label} · {}", up.name)
            };
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .p_4()
                    .rounded(px(24.))
                    .border_1()
                    .border_color(theme.foreground.alpha(0.1))
                    .bg(theme.panel)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(label),
                            )
                            .child(meter(
                                "upload-meter",
                                if up.count == 0 {
                                    0.
                                } else {
                                    up.done as f64 / up.count as f64 * 100.
                                },
                                6.,
                                &theme,
                            )),
                    )
                    .child(
                        button(
                            "stop-upload",
                            "Stop",
                            Variant::Outline,
                            Size::Default,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.uploading = None;
                            cx.notify();
                        })),
                    ),
            );
        }
        let (nav, usage) = self.sidebar(&theme, cx);
        let footer = self.footer(&theme, cx);
        let width = sidebar::width(cx);
        div()
            .relative()
            .size_full()
            .flex()
            .gap_x(px(sidebar::GAP))
            .child(self.width.probe(cx.entity_id()))
            .child(canvas(|_, _, _| {}, |_, _, window, _| window.on_mouse_event(drop_on_dock)).absolute().size_0())
            .child(
                div()
                    .relative()
                    .w(px(width))
                    .flex_none()
                    .ml(px(-16.))
                    .child(
                        div()
                            .id("files-sidebar")
                            .track_scroll(&self.sidebar_scroll)
                            .overflow_y_scroll()
                            .absolute()
                            .inset_0()
                            .pt(px(BAR))
                            .child(div().flex().flex_col().gap_1().children(nav))
                            .child(div().h(px(if usage.is_some() { USAGE_HEIGHT } else { 12. }))),
                    )
                    .children(usage.map(|usage| {
                        let under = f32::from(self.sidebar_scroll.max_offset().y)
                            > -f32::from(self.sidebar_scroll.offset().y) + 1.;
                        let height = USAGE_HEIGHT + 16.;
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .when(under, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .right(px(-12.))
                                        .bottom_0()
                                        .h(px(height))
                                        .child(backdrop_blur(16., -height, Corners::default()))
                                        .child(div().absolute().inset_0().bg(linear_gradient(
                                            0.,
                                            linear_color_stop(theme.panel.alpha(0.55), 0.),
                                            linear_color_stop(theme.panel.alpha(0.), 1.),
                                        ))),
                                )
                            })
                            .child(div().relative().child(usage))
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("files-scroll")
                            .track_scroll(&self.scroll)
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .mr(px(-8.))
                            .pt(px(BAR))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(1.)
                                    .flex_shrink_0()
                                    .rounded(px(14.))
                                    .bg(theme.sheet)
                                    .p_4()
                                    .child(body),
                            )
                            .when(footer.is_none(), |el| el.child(div().h_3().flex_none())),
                    )
                    .children(footer.map(|footer| div().pb_3().child(footer))),
            )
            .child(sidebar::grip(width - 16., cx))
    }
}

/// Asks the compositor to keep files dragged out of Files in the dock, if they were let go of over it.
fn drop_on_dock(_: &gpui::MouseUpEvent, phase: gpui::DispatchPhase, _: &mut Window, cx: &mut App) {
    if phase != gpui::DispatchPhase::Bubble {
        return;
    }
    if let Some(paths) = cx.try_global::<DraggedOut>().and_then(|d| d.0.clone()) {
        cx.set_global(DraggedOut(None));
        compositor::send(serde_json::json!({ "type": "drop_on_dock", "paths": paths }), cx);
    }
}

#[derive(Clone)]
struct Dragged {
    paths: Vec<String>,
    label: SharedString,
    glyph: &'static str,
    server: Option<String>,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        div()
            .font_family(crate::FONT)
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_full()
            .bg(theme.panel)
            .border_1()
            .border_color(theme.foreground.alpha(0.1))
            .shadow_lg()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.foreground)
            .child(icon(self.glyph).size(px(14.)).text_color(theme.mist))
            .child(self.label.clone())
    }
}
