use std::{
    env, fs,
    path::{Path, PathBuf},
};

use innos_desktop_protocol::{AppChoice, DefaultApp};

use crate::apps::App;

const SECTION: &str = "[Default Applications]";

struct Kind {
    name: &'static str,
    shown_for: &'static [&'static str],
    types: &'static [&'static str],
}

const KINDS: [Kind; 8] = [
    Kind {
        name: "browser",
        shown_for: &["x-scheme-handler/http"],
        types: &["x-scheme-handler/http", "x-scheme-handler/https", "text/html", "application/xhtml+xml"],
    },
    Kind { name: "mail", shown_for: &["x-scheme-handler/mailto"], types: &["x-scheme-handler/mailto"] },
    Kind { name: "files", shown_for: &["inode/directory"], types: &["inode/directory"] },
    Kind { name: "text", shown_for: &["text/plain"], types: &["text/plain"] },
    Kind { name: "image", shown_for: &["image/png", "image/jpeg"], types: &["image/png", "image/jpeg", "image/gif", "image/webp"] },
    Kind { name: "video", shown_for: &["video/mp4"], types: &["video/mp4", "video/webm", "video/x-matroska"] },
    Kind { name: "music", shown_for: &["audio/mpeg"], types: &["audio/mpeg", "audio/flac", "audio/ogg"] },
    Kind { name: "pdf", shown_for: &["application/pdf"], types: &["application/pdf"] },
];

fn user_list() -> Option<PathBuf> {
    super::config_home().map(|dir| dir.join("mimeapps.list"))
}

fn lists() -> Vec<PathBuf> {
    let config_dirs = env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into());
    let data_home =
        env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let data_dirs = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    user_list()
        .into_iter()
        .chain(config_dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("mimeapps.list")))
        .chain(data_home.map(|d| d.join("applications/mimeapps.list")))
        .chain(data_dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("applications/mimeapps.list")))
        .collect()
}

pub fn defaults_in<'a>(text: &'a str, mime: &str) -> Vec<&'a str> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == SECTION;
            continue;
        }
        if let (true, Some((key, value))) = (inside, line.split_once('=')) {
            if key.trim() == mime {
                return value.split(';').map(str::trim).filter(|v| !v.is_empty()).collect();
            }
        }
    }
    Vec::new()
}

pub fn with_defaults(text: &str, types: &[&str], desktop: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let start = match lines.iter().position(|l| l.trim() == SECTION) {
        Some(start) => start,
        None => {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(SECTION.into());
            lines.len() - 1
        }
    };
    let mut end = lines[start + 1..].iter().position(|l| l.trim().starts_with('[')).map_or(lines.len(), |i| start + 1 + i);
    for mime in types {
        let entry = format!("{mime}={desktop};");
        let existing = (start + 1..end).find(|&i| lines[i].split_once('=').is_some_and(|(key, _)| key.trim() == *mime));
        match existing {
            Some(i) => lines[i] = entry,
            None => {
                let mut at = end;
                while at > start + 1 && lines[at - 1].trim().is_empty() {
                    at -= 1;
                }
                lines.insert(at, entry);
                end += 1;
            }
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn current(kind: &Kind, apps: &[App], texts: &[String]) -> Option<String> {
    let mime = kind.shown_for[0];
    texts.iter().flat_map(|text| defaults_in(text, mime)).find_map(|desktop| {
        let id = desktop.strip_suffix(".desktop").unwrap_or(desktop);
        apps.iter().any(|a| a.id == id).then(|| id.to_owned())
    })
}

pub fn list(apps: &[App]) -> Vec<DefaultApp> {
    let texts: Vec<String> = lists().iter().filter_map(|path| fs::read_to_string(path).ok()).collect();
    KINDS
        .iter()
        .map(|kind| DefaultApp {
            kind: kind.name.into(),
            current: current(kind, apps, &texts),
            choices: apps
                .iter()
                .filter(|a| a.mime.iter().any(|m| kind.shown_for.contains(&m.as_str())))
                .map(|a| AppChoice { id: a.id.clone(), name: a.name.clone() })
                .collect(),
        })
        .collect()
}

/// The app someone chose for `mime`, whether or not others can open it too.
pub fn chosen<'a>(mime: &str, apps: &'a [App]) -> Option<&'a App> {
    let texts: Vec<String> = lists().iter().filter_map(|path| fs::read_to_string(path).ok()).collect();
    texts.iter().flat_map(|text| defaults_in(text, mime)).find_map(|desktop| {
        let id = desktop.strip_suffix(".desktop").unwrap_or(desktop);
        apps.iter().find(|a| a.id == id)
    })
}

/// The app that opens `mime`: the one chosen for it, or else one that says it can, except for
/// folders, which Files opens unless another app was chosen.
pub fn app_for<'a>(mime: &str, apps: &'a [App]) -> Option<&'a App> {
    let chosen = |mime: &str| chosen(mime, apps);
    let able = |mime: &str| apps.iter().find(|a| a.mime.iter().any(|m| m == mime));
    if mime == "inode/directory" {
        return chosen(mime);
    }
    chosen(mime).or_else(|| able(mime)).or_else(|| {
        let text = mime.starts_with("text/") && mime != "text/plain";
        text.then(|| chosen("text/plain").or_else(|| able("text/plain"))).flatten()
    })
}

pub fn set(apps: &[App], kind: &str, id: &str) -> Result<(), String> {
    let kind = KINDS.iter().find(|k| k.name == kind).ok_or_else(|| format!("no default app kind called {kind}"))?;
    if !apps.iter().any(|a| a.id == id) {
        return Err("no such app".into());
    }
    let path = user_list().ok_or("there's no home folder")?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("couldn't read {}: {e}", path.display())),
    };
    super::write_atomically(&path, with_defaults(&text, kind.types, &format!("{id}.desktop")).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "[Added Associations]
text/plain=org.gnome.TextEditor.desktop;

[Default Applications]
text/html=chromium.desktop;
x-scheme-handler/http=chromium.desktop;firefox-esr.desktop;

[Removed Associations]
image/png=gimp.desktop;
";

    #[test]
    fn reads_defaults_only_from_their_section() {
        assert_eq!(defaults_in(LIST, "x-scheme-handler/http"), ["chromium.desktop", "firefox-esr.desktop"]);
        assert!(defaults_in(LIST, "text/plain").is_empty());
        assert!(defaults_in(LIST, "image/png").is_empty());
    }

    #[test]
    fn writes_defaults_and_keeps_the_rest() {
        let written = with_defaults(LIST, &["x-scheme-handler/http", "x-scheme-handler/https"], "firefox-esr.desktop");
        assert_eq!(
            written,
            "[Added Associations]
text/plain=org.gnome.TextEditor.desktop;

[Default Applications]
text/html=chromium.desktop;
x-scheme-handler/http=firefox-esr.desktop;
x-scheme-handler/https=firefox-esr.desktop;

[Removed Associations]
image/png=gimp.desktop;
"
        );
        assert_eq!(defaults_in(&written, "x-scheme-handler/https"), ["firefox-esr.desktop"]);
    }

    #[test]
    fn adds_the_section_when_missing() {
        assert_eq!(with_defaults("", &["text/plain"], "mousepad.desktop"), "[Default Applications]\ntext/plain=mousepad.desktop;\n");
        assert_eq!(
            with_defaults("[Added Associations]\ntext/plain=a.desktop;\n\n", &["text/plain"], "b.desktop"),
            "[Added Associations]\ntext/plain=a.desktop;\n\n[Default Applications]\ntext/plain=b.desktop;\n"
        );
    }
}
