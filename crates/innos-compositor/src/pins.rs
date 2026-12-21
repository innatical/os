//! What's kept in the dock, and opening the files and folders kept there.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use innos_desktop_protocol::Pin;
use serde::{Deserialize, Serialize};

const MOST: usize = 64;

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    pins: Vec<Pin>,
}

fn saved_path() -> Option<PathBuf> {
    crate::settings::config_home().map(|dir| dir.join("innos/dock.json"))
}

pub fn load() -> Vec<Pin> {
    saved_path()
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
        .map(|saved| saved.pins)
        .unwrap_or_default()
}

pub fn save(pins: &[Pin]) -> Result<(), String> {
    let path = saved_path().ok_or("there's no home folder")?;
    let text = serde_json::to_vec_pretty(&Saved { pins: pins.to_vec() }).map_err(|e| e.to_string())?;
    crate::settings::write_atomically(&path, &text)
}

/// Puts `pin` at `at`, or at the end if it's new. Answers whether anything changed.
pub fn add(pins: &mut Vec<Pin>, pin: Pin, at: Option<usize>) -> bool {
    let pin = filled(pin);
    let before = pins.clone();
    let existing = pins.iter().position(|p| p.same(&pin));
    match (existing, at) {
        (Some(index), Some(at)) => {
            pins.remove(index);
            pins.insert(at.min(pins.len()), pin);
        }
        (Some(index), None) => pins[index] = pin,
        (None, at) => {
            if pins.len() >= MOST {
                return false;
            }
            pins.insert(at.unwrap_or(pins.len()).min(pins.len()), pin);
        }
    }
    *pins != before
}

pub fn remove(pins: &mut Vec<Pin>, pin: &Pin) -> bool {
    let before = pins.len();
    pins.retain(|p| !p.same(pin));
    pins.len() != before
}

fn filled(pin: Pin) -> Pin {
    match pin {
        Pin::File { path, .. } => {
            let path = path.trim_end_matches('/').to_owned();
            let path = if path.is_empty() { "/".to_owned() } else { path };
            let mime = local(&path).map_or_else(|| OCTET.to_owned(), |local| mime_of(&local));
            Pin::File { path, mime }
        }
        app => app,
    }
}

/// The path on this computer for a path that may start with `~/`.
pub fn local(path: &str) -> Option<PathBuf> {
    let home = || env::var_os("HOME").map(PathBuf::from);
    match path.strip_prefix('~') {
        Some("") => home(),
        Some(rest) => Some(home()?.join(rest.strip_prefix('/')?)),
        None if path.starts_with('/') => Some(PathBuf::from(path)),
        None => None,
    }
}

const OCTET: &str = "application/octet-stream";

struct Glob {
    weight: u32,
    mime: String,
    pattern: String,
}

fn globs() -> &'static [Glob] {
    static GLOBS: OnceLock<Vec<Glob>> = OnceLock::new();
    GLOBS.get_or_init(|| {
        let home = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        let system = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        let dirs = home.into_iter().chain(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
        let mut globs = Vec::new();
        for dir in dirs {
            let Ok(text) = fs::read_to_string(dir.join("mime/globs2")) else { continue };
            globs.extend(parse_globs(&text));
        }
        globs
    })
}

fn parse_globs(text: &str) -> Vec<Glob> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut parts = line.split(':');
            let weight = parts.next()?.parse().ok()?;
            let mime = parts.next()?.to_owned();
            let pattern = parts.next()?.to_lowercase();
            Some(Glob { weight, mime, pattern })
        })
        .collect()
}

fn matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_prefix('*') {
        Some(suffix) if !suffix.contains(['*', '?', '[']) => name.ends_with(suffix),
        Some(_) => false,
        None => !pattern.contains(['*', '?', '[']) && pattern == name,
    }
}

fn guess(globs: &[Glob], name: &str) -> Option<String> {
    let name = name.to_lowercase();
    globs
        .iter()
        .filter(|g| matches(&g.pattern, &name))
        .max_by_key(|g| (g.weight, g.pattern.len()))
        .map(|g| g.mime.clone())
}

pub fn mime_of(path: &Path) -> String {
    if path.is_dir() {
        return Pin::FOLDER.to_owned();
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    guess(globs(), &name).unwrap_or_else(|| OCTET.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBS: &str = "# comment
50:text/plain:*.txt
50:application/x-compressed-tar:*.tar.gz
50:application/gzip:*.gz
50:text/x-makefile:makefile
10:text/x-readme:readme*
";

    #[test]
    fn guesses_by_the_longest_strongest_match() {
        let globs = parse_globs(GLOBS);
        assert_eq!(guess(&globs, "Notes.TXT").as_deref(), Some("text/plain"));
        assert_eq!(guess(&globs, "backup.tar.gz").as_deref(), Some("application/x-compressed-tar"));
        assert_eq!(guess(&globs, "data.gz").as_deref(), Some("application/gzip"));
        assert_eq!(guess(&globs, "Makefile").as_deref(), Some("text/x-makefile"));
        assert_eq!(guess(&globs, "README.md"), None);
    }

    #[test]
    fn keeps_each_thing_once_and_moves_it() {
        let app = |key: &str| Pin::App { key: key.into() };
        let mut pins = vec![app("files"), app("store")];
        assert!(!add(&mut pins, app("files"), None));
        assert!(add(&mut pins, app("files"), Some(5)));
        assert_eq!(pins, [app("store"), app("files")]);
        assert!(add(&mut pins, app("settings"), Some(0)));
        assert_eq!(pins[0], app("settings"));
        assert!(remove(&mut pins, &app("store")));
        assert_eq!(pins, [app("settings"), app("files")]);
    }

    #[test]
    fn reads_home_paths() {
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        assert_eq!(local("~/Documents"), Some(home.join("Documents")));
        assert_eq!(local("~"), Some(home));
        assert_eq!(local("/etc/hosts"), Some(PathBuf::from("/etc/hosts")));
        assert_eq!(local("~other/x"), None);
        assert_eq!(local("relative"), None);
    }
}
