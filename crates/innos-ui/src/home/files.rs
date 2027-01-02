//! The files and folders kept on the home screen.

use std::collections::HashMap;

use api::{FileEntry, FilesAt};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, ImageSource, IntoElement, ObjectFit, ParentElement, Pixels, Point,
    Styled, StyledImage, Task, WeakEntity, div, img, px,
};
use innos_desktop_protocol::Pin;
use serde::{Deserialize, Serialize};

use super::{HomeScreen, ICON, grid::Layout};
use crate::{
    apps::files::{picture_shadow, preview::Thumbs},
    color::Color,
    data,
    picker::from_wire,
    session::Session,
    theme::Theme,
};

/// A file or folder on the home screen, with its path as the compositor writes them.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct Kept {
    pub path: String,
    /// `inode/directory` for a folder.
    #[serde(default)]
    pub mime: String,
}

impl Kept {
    pub fn new(path: String, folder: bool, mime: &str) -> Self {
        Self { path, mime: if folder { Pin::FOLDER } else { mime }.to_owned() }
    }

    pub fn id(&self) -> String {
        id(&self.path)
    }

    pub fn folder(&self) -> bool {
        self.mime == Pin::FOLDER
    }

    pub fn pin(&self) -> Pin {
        Pin::File { path: self.path.clone(), mime: self.mime.clone() }
    }
}

fn id(path: &str) -> String {
    format!("file/{path}")
}

/// The pictures on the home screen, which show what's in them.
pub(super) struct Pictures {
    /// The paths they're kept with, as last looked up.
    kept: Vec<String>,
    entries: HashMap<String, FileEntry>,
    thumbs: Entity<Thumbs>,
    look_up: Task<()>,
}

impl Pictures {
    pub fn new(cx: &mut Context<HomeScreen>) -> Self {
        let thumbs = cx.new(|cx| {
            cx.on_release(|thumbs: &mut Thumbs, cx| thumbs.release(cx)).detach();
            Thumbs::whole()
        });
        cx.observe(&thumbs, |_, _, cx| cx.notify()).detach();
        crate::sync::on(&["files"], cx, |home: &mut HomeScreen, cx| home.look_up_pictures(cx));
        Self { kept: Vec::new(), entries: HashMap::new(), thumbs, look_up: Task::ready(()) }
    }
}

impl HomeScreen {
    pub(super) fn follow_pictures(&mut self, cx: &mut Context<Self>) {
        let files = self.layout(cx).files;
        let kept: Vec<String> = files.into_iter().filter(|f| f.mime.starts_with("image/")).map(|f| f.path).collect();
        if kept != self.pictures.kept {
            self.pictures.kept = kept;
            self.look_up_pictures(cx);
        }
    }

    fn look_up_pictures(&mut self, cx: &mut Context<Self>) {
        let (kept, mut entries) = (self.pictures.kept.clone(), self.pictures.entries.clone());
        entries.retain(|wire, _| kept.contains(wire));
        if kept.is_empty() && self.pictures.entries.is_empty() {
            return;
        }
        let (api, at) = (cx.global::<Session>().api.clone(), FilesAt::default());
        self.pictures.look_up = cx.spawn(async move |this, cx| {
            let home = match kept.is_empty() {
                true => None,
                false => api.file_places(&at).await.ok().and_then(|places| places.home),
            };
            let mut folders = HashMap::new();
            for wire in kept {
                let Some(path) = from_wire(&wire, home.as_deref()) else { continue };
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
                if !folders.contains_key(folder) {
                    folders.insert(folder.to_owned(), api.files(&at, folder).await.ok());
                }
                let Some(listing) = &folders[folder] else { continue };
                match listing.entries.iter().find(|entry| entry.name == name) {
                    Some(entry) => entries.insert(wire, FileEntry { path: path.clone(), ..entry.clone() }),
                    None => entries.remove(&wire),
                };
            }
            let _ = this.update(cx, |this, cx| {
                let shown: Vec<FileEntry> = entries.values().cloned().collect();
                this.pictures.entries = entries;
                this.pictures.thumbs.update(cx, |thumbs, cx| thumbs.want(&at, &shown, ICON as u32 * 2, cx));
                cx.notify();
            });
        });
    }

    /// A picture in its own proportions, once it's loaded.
    pub(super) fn picture(&self, file: &Kept, size: f32, theme: &Theme, cx: &App) -> Option<AnyElement> {
        let entry = self.pictures.entries.get(&file.path)?;
        let image = self.pictures.thumbs.read(cx).get(&FilesAt::default(), entry)?;
        let (width, height) = match &image {
            ImageSource::Render(image) => (image.size(0).width.0 as f32, image.size(0).height.0 as f32),
            _ => (1., 1.),
        };
        let scale = (size - 4.) / width.max(height);
        let picture = img(image)
            .w(px((width * scale).max(size / 4.)))
            .h(px((height * scale).max(size / 4.)))
            .object_fit(ObjectFit::Cover)
            .rounded(px(8.))
            .bg(theme.raised)
            .border(px(size * 3. / 64.))
            .border_color(Color::WHITE)
            .shadow(picture_shadow(size / 2., theme));
        Some(div().flex().size(px(size)).items_center().justify_center().child(picture).into_any_element())
    }
}

impl Layout {
    /// Keeps up with a file or folder that went from `from` to `to`, or is gone, along with what was inside it.
    pub fn follow(&mut self, from: &str, to: Option<&str>) {
        let inside = |path: &str| {
            path.strip_prefix(from).filter(|rest| rest.is_empty() || rest.starts_with('/')).map(str::to_owned)
        };
        self.dock.retain_mut(|pin| {
            let Pin::File { path, .. } = pin else { return true };
            let Some(rest) = inside(path) else { return true };
            let Some(to) = to else { return false };
            *path = format!("{to}{rest}");
            true
        });
        let mut files = std::mem::take(&mut self.files);
        files.retain_mut(|file| {
            let Some(rest) = inside(&file.path) else { return true };
            let old = file.id();
            let new = to.map(|to| format!("{to}{rest}"));
            for spots in self.spots.values_mut() {
                if let (Some(spot), Some(new)) = (spots.remove(&old), &new) {
                    spots.insert(id(new), spot);
                }
            }
            match new {
                Some(new) => file.path = new,
                None => return false,
            }
            true
        });
        self.files = files;
    }
}

pub(super) struct Current(pub WeakEntity<HomeScreen>);

impl gpui::Global for Current {}

fn screen(cx: &App) -> Option<Entity<HomeScreen>> {
    cx.try_global::<Current>()?.0.upgrade()
}

/// Whether there's a home screen here to keep files on.
pub fn present(cx: &App) -> bool {
    screen(cx).is_some()
}

pub fn has(path: &str, cx: &App) -> bool {
    screen(cx).is_some_and(|home| home.read(cx).layout(cx).files.iter().any(|f| f.path == path))
}

/// Puts files on the home screen, near `at` or in the first open space.
pub fn keep(files: Vec<Kept>, at: Option<Point<Pixels>>, cx: &mut App) {
    if let Some(home) = screen(cx) {
        home.update(cx, |home, cx| home.keep(files, at, cx));
    }
}

/// What's kept in the dock, when it isn't the compositor's.
pub fn pins(cx: &App) -> Vec<Pin> {
    data::query_ref::<data::HomeLayout>(cx)
        .and_then(|home| serde_json::from_value(home.get("dock")?.clone()).ok())
        .unwrap_or_default()
}

pub fn pin(pins: Vec<Pin>, cx: &mut App) {
    if let Some(home) = screen(cx) {
        home.update(cx, |home, cx| home.pin(pins, None, cx));
    }
}

pub fn remove(files: &[Kept], cx: &mut App) {
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    if let Some(home) = screen(cx) {
        home.update(cx, |home, cx| home.unkeep(&paths, cx));
    }
}

pub fn follow(from: &str, to: Option<&str>, cx: &mut App) {
    if let Some(home) = screen(cx) {
        home.update(cx, |home, cx| home.change(|layout| layout.follow(from, to), cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::grid::Spot;

    fn layout(paths: &[&str]) -> Layout {
        let files: Vec<Kept> = paths.iter().map(|p| Kept::new((*p).into(), false, "")).collect();
        let spots = files.iter().enumerate().map(|(x, f)| (f.id(), Spot { x: x as i32, y: 0 })).collect();
        Layout { files, spots: [("6".to_owned(), spots)].into(), ..Default::default() }
    }

    #[test]
    fn a_renamed_folder_keeps_its_place_and_what_is_inside_it() {
        let mut home = layout(&["~/Work", "~/Work/plan.txt", "~/Workshop"]);
        home.follow("~/Work", Some("~/Job"));
        assert_eq!(home, layout(&["~/Job", "~/Job/plan.txt", "~/Workshop"]));
    }

    #[test]
    fn what_is_gone_leaves_the_home_screen() {
        let mut home = layout(&["~/Workshop", "~/Work", "~/Work/plan.txt"]);
        home.follow("~/Work", None);
        assert_eq!(home, layout(&["~/Workshop"]));
    }

    #[test]
    fn the_dock_follows_files_too() {
        let pin = |path: &str| Kept::new(path.into(), false, "").pin();
        let app = Pin::App { key: "files".into() };
        let mut home = Layout { dock: vec![pin("~/Work/plan.txt"), app.clone(), pin("~/Workshop")], ..Default::default() };
        home.follow("~/Work", Some("~/Job"));
        assert_eq!(home.dock, [pin("~/Job/plan.txt"), app.clone(), pin("~/Workshop")]);
        home.follow("~/Job", None);
        assert_eq!(home.dock, [app, pin("~/Workshop")]);
    }

    #[test]
    fn layouts_from_before_files_still_load() {
        let home: Layout = serde_json::from_str(r#"{"greeted":true}"#).unwrap();
        assert!(home.greeted && home.files.is_empty());
    }
}
