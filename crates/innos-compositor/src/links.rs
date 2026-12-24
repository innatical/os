//! Links that open in confined apps. The desktop portal picks who opens a link but starts them itself, unconfined,
//! so it only finds launchers written here, which ask us to open the app instead.

use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

use innos_desktop_protocol::Argument;

use crate::{
    apps::App,
    settings::{defaults, write_atomically},
    state::State,
};

const HANDLER: &str = "x-scheme-handler/";
const LONGEST: usize = 64 * 1024;
const MARK: &str = "X-Innos-Link=true";
/// Where the portal looks for the launchers of apps that are part of the system.
const SYSTEM: [&str; 3] = ["/var/lib/flatpak/exports/share", "/usr/local/share", "/usr/share"];
/// Links an app only gets if the person chose it for them, whatever it says it can open.
const CHOSEN: [&str; 14] =
    ["http", "https", "mailto", "file", "ftp", "sftp", "ssh", "smb", "tel", "sms", "data", "javascript", "about", "innos"];

fn scheme(uri: &str) -> Option<String> {
    let (scheme, _) = uri.split_once(':')?;
    let sound = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        && uri.len() <= LONGEST
        && !uri.contains(|c: char| c.is_control() || c.is_whitespace());
    sound.then(|| scheme.to_ascii_lowercase())
}

/// Whether an app can have a kind of link just by saying it opens them.
fn free(mime: &str) -> bool {
    mime.strip_prefix(HANDLER).is_some_and(|s| scheme(&format!("{s}:")).as_deref() == Some(s) && !CHOSEN.contains(&s))
}

fn may_open(app: &App, mime: &str, chosen: impl FnOnce() -> bool) -> bool {
    app.mime.iter().any(|m| m.eq_ignore_ascii_case(mime)) && (free(mime) || chosen())
}

fn file_in(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let mut out = Vec::new();
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let digit = |b: Option<u8>| (b? as char).to_digit(16);
                (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).ok().filter(|p| p.starts_with('/')).map(PathBuf::from)
}

impl State {
    /// Opens a link the portal gave one of the launchers here, always in a confined app.
    pub fn open_link(&mut self, id: &str, uri: &str) -> Result<(), String> {
        let scheme = scheme(uri).ok_or("that isn't a link")?;
        let start = if scheme == "file" {
            let file = file_in(uri).filter(|f| f.exists()).ok_or("there's no such file")?;
            let theirs = self.app_for(&file).filter(|a| a.id == id).ok_or("that app wasn't chosen for this")?;
            theirs.confined(Some(&file))
        } else {
            let app = self.apps.iter().find(|a| a.id == id).ok_or("no such app")?;
            let mime = format!("{HANDLER}{scheme}");
            if !may_open(app, &mime, || defaults::chosen(&mime, &self.apps).is_some_and(|a| a.id == id)) {
                return Err("that app wasn't chosen for these links".into());
            }
            // The app takes a link where it would take a file.
            app.confined(Some(Path::new(uri))).map(|mut start| {
                start.opening = None;
                for arg in start.args.iter_mut().filter(|a| !matches!(a, Argument::Text(_))) {
                    *arg = Argument::Text(uri.to_owned());
                }
                start
            })
        };
        let start = start.ok_or("that app isn't a confined one")?;
        tracing::info!(id, scheme, "opening a link");
        self.spawn_confined(start, None).map_err(|e| e.to_string())?;
        let app = self.apps.iter().find(|a| a.id == id);
        let window = self.natives.iter().rev().find(|n| {
            let theirs = n.info.as_ref().and_then(|i| i.app_id.as_deref());
            theirs.is_some_and(|theirs| app.is_some_and(|a| a.matches(theirs)))
        });
        if let Some(window) = window.map(|n| n.id) {
            self.raise(window);
        }
        Ok(())
    }
}

fn folder() -> Option<PathBuf> {
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share/innos/portals/applications"))
}

/// The kinds of files and links that apps which are part of the system open.
fn taken(dirs: &[&str]) -> HashSet<String> {
    dirs.iter()
        .filter_map(|dir| fs::read_to_string(Path::new(dir).join("applications/mimeinfo.cache")).ok())
        .flat_map(|text| text.lines().filter_map(|l| Some(l.split_once('=')?.0.to_owned())).collect::<Vec<_>>())
        .collect()
}

fn launcher(app: &App) -> String {
    let name: String = app.name.chars().filter(|c| !c.is_control()).collect();
    let id = &app.id;
    format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/usr/local/bin/innos-portal open {id} %u\nNoDisplay=true\n{MARK}\n")
}

fn write(folder: &Path, apps: &[&App], taken: &HashSet<String>) -> Result<(), String> {
    let mut wanted = Vec::new();
    let mut cache = String::from("[MIME Cache]\n");
    for app in apps {
        wanted.push((format!("{}.desktop", app.id), launcher(app)));
    }
    let mut kinds: Vec<&str> = apps.iter().flat_map(|a| &a.mime).map(String::as_str).filter(|m| free(m) && !taken.contains(*m)).collect();
    kinds.sort_unstable();
    kinds.dedup();
    for kind in kinds {
        let able = apps.iter().filter(|a| a.mime.iter().any(|m| m == kind));
        let able: String = able.map(|a| format!("{}.desktop;", a.id)).collect();
        cache.push_str(&format!("{kind}={able}\n"));
    }
    for file in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = file.file_name();
        let kept = wanted.iter().any(|(wanted, _)| name == wanted.as_str());
        if !kept && fs::read_to_string(file.path()).is_ok_and(|t| t.lines().any(|l| l == MARK)) {
            fs::remove_file(file.path()).map_err(|e| e.to_string())?;
        }
    }
    if wanted.is_empty() && !folder.exists() {
        return Ok(());
    }
    wanted.push(("mimeinfo.cache".into(), cache));
    for (name, text) in wanted {
        let path = folder.join(name);
        if fs::read_to_string(&path).ok().as_ref() != Some(&text) {
            write_atomically(&path, text.as_bytes())?;
        }
    }
    Ok(())
}

/// Tells the portal which confined apps there are.
pub fn publish(apps: &[App]) {
    let named = |a: &&App| a.id.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)) && !a.id.starts_with('-');
    let confined: Vec<&App> = apps.iter().filter(|a| !a.mime.is_empty() && a.confined(None).is_some()).filter(named).collect();
    let Some(folder) = folder() else { return };
    if let Err(error) = write(&folder, &confined, &taken(&SYSTEM)) {
        tracing::warn!(error, "links won't open in confined apps");
    }
}

#[cfg(test)]
mod tests {
    use innos_desktop_protocol::StoreApp;

    use super::*;

    fn app(id: &str, mime: &[&str]) -> App {
        let app = serde_json::json!({ "id": id, "name": "Acme\nExec=evil", "version": "1", "sha256": "", "publisher": "acme.com", "mime": mime });
        serde_json::from_value::<StoreApp>(app).unwrap().into()
    }

    #[test]
    fn a_link_cant_be_an_option_or_two_arguments() {
        assert_eq!(scheme("Acme:hi").as_deref(), Some("acme"));
        for bad in ["--no-sandbox", "-a:b", "acme", "/etc/passwd", ":x", "acme:a b", "acme:a\nb", "1a:b", "ac me:x"] {
            assert_eq!(scheme(bad), None, "{bad}");
        }
        assert_eq!(scheme(&format!("acme:{}", "a".repeat(LONGEST))), None);
    }

    #[test]
    fn an_app_only_opens_its_own_links() {
        let app = app("com.acme.notes", &["x-scheme-handler/acme", "x-scheme-handler/https"]);
        assert!(may_open(&app, "x-scheme-handler/acme", || false));
        assert!(!may_open(&app, "x-scheme-handler/other", || true));
        assert!(!may_open(&app, "x-scheme-handler/https", || false));
        assert!(may_open(&app, "x-scheme-handler/https", || true));
    }

    #[test]
    fn file_links_become_paths() {
        assert_eq!(file_in("file:///home/me/My%20Notes.html"), Some("/home/me/My Notes.html".into()));
        for bad in ["file://host/x", "file:///a%2", "file:///a%zz", "https://acme.com"] {
            assert_eq!(file_in(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_portal_finds_who_opens_what() {
        let folder = env::temp_dir().join(format!("innos-links-{}", std::process::id()));
        let apps = [app("com.acme.notes", &["x-scheme-handler/acme", "x-scheme-handler/https", "x-scheme-handler/mail2", "text/plain"])];
        let taken = HashSet::from(["x-scheme-handler/mail2".to_owned()]);
        write(&folder, &[&apps[0]], &taken).unwrap();
        fs::write(folder.join("mine.desktop"), "[Desktop Entry]\n").unwrap();
        let read = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
        assert_eq!(read("mimeinfo.cache"), "[MIME Cache]\nx-scheme-handler/acme=com.acme.notes.desktop;\n");
        let entry = read("com.acme.notes.desktop");
        assert_eq!(entry.lines().filter(|l| l.starts_with("Exec=")).collect::<Vec<_>>(), ["Exec=/usr/local/bin/innos-portal open com.acme.notes %u"]);
        write(&folder, &[], &taken).unwrap();
        assert!(!folder.join("com.acme.notes.desktop").exists() && folder.join("mine.desktop").exists());
        fs::remove_dir_all(folder).unwrap();
    }
}
