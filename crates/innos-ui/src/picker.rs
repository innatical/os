//! The file picker: Files in pick mode, in a window of its own that the compositor opens. Our apps
//! ask for it with [`pick`]; Linux apps reach it through the desktop portal.
//!
//! Paths between here and the compositor are absolute, or start with `~/` for the person's home,
//! since the files API's paths are relative to a root that differs between admins and everyone else.

use std::future::Future;

use api::{Api, FilesAt};
use gpui::App;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    apps::files::{base_name, join},
    session::{Session, CompositorRequest},
};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum PickMode {
    #[default]
    Open,
    Save,
    Folder,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Pick {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub mode: PickMode,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub accept_label: Option<String>,
    #[serde(default)]
    pub filters: Vec<PickFilter>,
    #[serde(default)]
    pub filter: Option<usize>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct PickFilter {
    pub name: String,
    #[serde(default)]
    pub globs: Vec<String>,
    #[serde(default)]
    pub mimes: Vec<String>,
}

#[derive(Deserialize, Clone, PartialEq, Debug, Default)]
struct Picked {
    paths: Vec<String>,
}

impl Pick {
    pub fn title(&self) -> String {
        if let Some(title) = self.title.clone().filter(|t| !t.is_empty()) {
            return title;
        }
        match (self.mode, self.multiple) {
            (PickMode::Open, false) => "Open a file",
            (PickMode::Open, true) => "Open files",
            (PickMode::Save, _) => "Save",
            (PickMode::Folder, _) => "Choose a folder",
        }
        .to_owned()
    }

    pub fn accept(&self) -> String {
        if let Some(label) = self.accept_label.clone().filter(|l| !l.is_empty()) {
            return label.replace('_', "");
        }
        match self.mode {
            PickMode::Open => "Open",
            PickMode::Save => "Save",
            PickMode::Folder => "Choose",
        }
        .to_owned()
    }
}

impl PickFilter {
    pub fn matches(&self, name: &str, mime: &str) -> bool {
        (self.globs.is_empty() && self.mimes.is_empty())
            || self.globs.iter().any(|g| glob(g, name))
            || self.mimes.iter().any(|m| mime_matches(m, mime))
    }

    /// One filter from an HTML `accept` list, like `image/png,.zip`.
    pub fn from_accept(accept: &str, name: &str) -> Option<Self> {
        let mut filter = PickFilter {
            name: name.to_owned(),
            ..Default::default()
        };
        for part in accept.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.strip_prefix('.') {
                Some(ext) => filter.globs.push(format!("*.{ext}")),
                None => filter.mimes.push(part.to_owned()),
            }
        }
        (!filter.globs.is_empty() || !filter.mimes.is_empty()).then_some(filter)
    }
}

fn mime_matches(pattern: &str, mime: &str) -> bool {
    let (mime, pattern) = (mime.to_ascii_lowercase(), pattern.to_ascii_lowercase());
    match pattern.strip_suffix("/*") {
        Some(kind) => mime.split('/').next() == Some(kind),
        None => pattern == "*" || pattern == mime,
    }
}

/// Shell-style matching with `*`, `?` and `[…]`, ignoring case since apps rarely list both.
pub fn glob(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    fn class(pattern: &[char], c: char) -> Option<(bool, usize)> {
        let end = pattern.iter().skip(1).position(|&p| p == ']')? + 1;
        let set = &pattern[1..end];
        let (negated, set) = match set.first() {
            Some('!' | '^') => (true, &set[1..]),
            _ => (false, set),
        };
        let mut found = false;
        let mut i = 0;
        while i < set.len() {
            if i + 2 < set.len() && set[i + 1] == '-' {
                found |= set[i] <= c && c <= set[i + 2];
                i += 3;
            } else {
                found |= set[i] == c;
                i += 1;
            }
        }
        Some((found != negated, end + 1))
    }
    fn go(pattern: &[char], name: &[char]) -> bool {
        match pattern.first() {
            None => name.is_empty(),
            Some('*') => (0..=name.len()).any(|skip| go(&pattern[1..], &name[skip..])),
            Some('?') => !name.is_empty() && go(&pattern[1..], &name[1..]),
            Some('[') if !name.is_empty() => match class(pattern, name[0]) {
                Some((true, used)) => go(&pattern[used..], &name[1..]),
                Some((false, _)) => false,
                None => name[0] == '[' && go(&pattern[1..], &name[1..]),
            },
            Some(&c) => name.first() == Some(&c) && go(&pattern[1..], &name[1..]),
        }
    }
    go(&pattern, &name)
}

/// A files API path as the compositor and portal write it. `home` is the home folder's API path.
pub fn to_wire(path: &str, home: Option<&str>) -> String {
    match home {
        Some("") if path.is_empty() => "~".to_owned(),
        Some("") => format!("~/{path}"),
        Some(home) if path == home => "~".to_owned(),
        Some(home) if path.starts_with(&format!("{home}/")) => format!("~{}", &path[home.len()..]),
        _ => format!("/{path}"),
    }
}

/// The files API path for a path from the compositor, if it's one the person can reach.
pub fn from_wire(path: &str, home: Option<&str>) -> Option<String> {
    let path = path.trim_end_matches('/');
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            Some(join(home?, rest.trim_start_matches('/')))
        }
        Some(_) => None,
        None if home == Some("") => None,
        None => path
            .strip_prefix('/')
            .map(str::to_owned)
            .or_else(|| path.is_empty().then(String::new)),
    }
}

/// Opens the picker over this window and answers with the files API paths chosen, or `None` if it
/// was cancelled.
pub fn pick(
    pick: Pick,
    view: Option<u32>,
    cx: &App,
) -> impl Future<Output = Result<Option<Vec<String>>, String>> + use<> {
    let session = cx.global::<Session>();
    let (api, compositor) = (session.api.clone(), session.compositor.clone());
    async move {
        let compositor = compositor.ok_or("This only works inside innaticalOS.")?;
        pick_with(api, compositor, pick, view).await
    }
}

pub async fn pick_with(
    api: Api,
    compositor: CompositorRequest,
    mut pick: Pick,
    view: Option<u32>,
) -> Result<Option<Vec<String>>, String> {
    let home = api
        .file_places(&FilesAt::default())
        .await
        .ok()
        .and_then(|p| p.home);
    pick.folder = pick.folder.map(|f| to_wire(&f, home.as_deref()));
    let mut body = serde_json::to_value(&pick).map_err(|e| e.to_string())?;
    body["type"] = json!("pick_files");
    let answer = compositor(view, body).await?;
    if answer.is_null() {
        return Ok(None);
    }
    let picked: Picked = serde_json::from_value(answer).map_err(|e| e.to_string())?;
    Ok(Some(
        picked
            .paths
            .iter()
            .filter_map(|p| from_wire(p, home.as_deref()))
            .collect(),
    ))
}

/// Picks files the way a browser's file input does, then reads them.
pub async fn pick_bytes(
    api: Api,
    compositor: CompositorRequest,
    accept: &str,
    multiple: bool,
) -> crate::session::Picked {
    let filters = PickFilter::from_accept(accept, "Supported files")
        .into_iter()
        .chain(std::iter::once(PickFilter {
            name: "All files".into(),
            ..Default::default()
        }))
        .collect();
    let pick = Pick {
        multiple,
        filters,
        ..Default::default()
    };
    let Ok(Some(paths)) = pick_with(api.clone(), compositor, pick, None).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for path in paths {
        if let Ok(bytes) = api.file_bytes(&FilesAt::default(), &path, None).await {
            out.push((base_name(&path), bytes));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob("*.png", "Cat.PNG"));
        assert!(glob("*.tar.gz", "a.tar.gz"));
        assert!(!glob("*.png", "a.png.txt"));
        assert!(glob("photo-??.jpg", "photo-01.jpg"));
        assert!(glob("*.[ch]", "main.c"));
        assert!(!glob("*.[!ch]", "main.c"));
        assert!(glob("*", ".hidden"));
    }

    #[test]
    fn filters() {
        let images = PickFilter::from_accept("image/png,image/jpeg,.webp", "Images").unwrap();
        assert!(images.matches("a.png", "image/png"));
        assert!(images.matches("a.webp", ""));
        assert!(!images.matches("a.gif", "image/gif"));
        let any = PickFilter {
            name: "Images".into(),
            mimes: vec!["image/*".into()],
            ..Default::default()
        };
        assert!(any.matches("a.gif", "image/gif"));
        assert!(PickFilter::from_accept("", "None").is_none());
    }

    #[test]
    fn wire_paths_for_admins() {
        let home = Some("home/sam");
        assert_eq!(to_wire("home/sam/Pictures/a.png", home), "~/Pictures/a.png");
        assert_eq!(to_wire("home/sam", home), "~");
        assert_eq!(to_wire("home/samuel", home), "/home/samuel");
        assert_eq!(to_wire("mnt/disk", home), "/mnt/disk");
        assert_eq!(
            from_wire("~/Pictures/a.png", home).as_deref(),
            Some("home/sam/Pictures/a.png")
        );
        assert_eq!(from_wire("~", home).as_deref(), Some("home/sam"));
        assert_eq!(from_wire("/mnt/disk/", home).as_deref(), Some("mnt/disk"));
        assert_eq!(from_wire("/", home).as_deref(), Some(""));
    }

    #[test]
    fn wire_paths_inside_a_home_root() {
        let home = Some("");
        assert_eq!(to_wire("Pictures/a.png", home), "~/Pictures/a.png");
        assert_eq!(to_wire("", home), "~");
        assert_eq!(from_wire("~/Pictures", home).as_deref(), Some("Pictures"));
        assert_eq!(from_wire("~", home).as_deref(), Some(""));
        assert_eq!(from_wire("/etc", home), None);
        assert_eq!(from_wire("~sam/x", home), None);
    }

    #[test]
    fn labels() {
        let pick = Pick {
            accept_label: Some("_Open".into()),
            ..Default::default()
        };
        assert_eq!(pick.accept(), "Open");
        assert_eq!(
            Pick {
                mode: PickMode::Save,
                ..Default::default()
            }
            .title(),
            "Save"
        );
    }
}
