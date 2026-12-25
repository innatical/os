use gpui::App;

use crate::{
    picker::{from_wire, to_wire},
    prefs::{self, Prefs},
};

const DEFAULTS: [(&str, &str); 7] = [
    ("~/Desktop", "display"),
    ("~/Documents", "file-lines"),
    ("~/Downloads", "download"),
    ("~/Pictures", "image"),
    ("~/Music", "music"),
    ("~/Videos", "film"),
    ("~/Movies", "film"),
];

/// The favorite folders, as the compositor writes paths so they fit any computer's home folder.
fn wires(cx: &App) -> Vec<String> {
    cx.try_global::<Prefs>()
        .and_then(|p| p.look.favorites.clone())
        .unwrap_or_else(|| DEFAULTS.iter().map(|(path, _)| (*path).to_owned()).collect())
}

fn change(cx: &mut App, change: impl FnOnce(&mut Vec<String>)) {
    let before = wires(cx);
    let mut after = before.clone();
    change(&mut after);
    if after != before {
        prefs::set_look(|look| look.favorites = Some(after), cx);
    }
}

pub fn list(home: Option<&str>, cx: &App) -> Vec<String> {
    wires(cx).iter().filter_map(|wire| from_wire(wire, home)).collect()
}

pub fn glyph(path: &str, home: Option<&str>) -> &'static str {
    symbol(&to_wire(path, home)).unwrap_or("solid-folder")
}

/// What's on the front of a folder that's for something, like Music.
pub fn symbol(wire: &str) -> Option<&'static str> {
    DEFAULTS.iter().find(|(at, _)| *at == wire).map(|(_, glyph)| *glyph)
}

pub fn add(paths: &[String], home: Option<&str>, cx: &mut App) {
    change(cx, |all| {
        for wire in paths.iter().map(|p| to_wire(p, home)) {
            if !all.contains(&wire) && wire != "~" {
                all.push(wire);
            }
        }
    });
}

pub fn remove(paths: &[String], home: Option<&str>, cx: &mut App) {
    let gone: Vec<String> = paths.iter().map(|p| to_wire(p, home)).collect();
    change(cx, |all| all.retain(|wire| !gone.contains(wire)));
}

/// Puts folders in the gap `at` of the favorites `shown`, adding the ones that are new.
pub fn place(paths: &[String], shown: &[String], at: usize, home: Option<&str>, cx: &mut App) {
    let before = shown.iter().skip(at).find(|p| !paths.contains(p)).map(|p| to_wire(p, home));
    let moved: Vec<String> = paths.iter().map(|p| to_wire(p, home)).filter(|wire| wire != "~").collect();
    change(cx, |all| {
        all.retain(|wire| !moved.contains(wire));
        let at = before.and_then(|before| all.iter().position(|w| *w == before)).unwrap_or(all.len());
        all.splice(at..at, moved);
    });
}

/// Keeps favorites pointing at a folder that was renamed, or inside one that was.
pub fn renamed(from: &str, to: &str, home: Option<&str>, cx: &mut App) {
    let (from, to) = (to_wire(from, home), to_wire(to, home));
    change(cx, |all| {
        for wire in all {
            if let Some(rest) = wire.strip_prefix(&from).filter(|rest| rest.is_empty() || rest.starts_with('/')) {
                *wire = format!("{to}{rest}");
            }
        }
    });
}
