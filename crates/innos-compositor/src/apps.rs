use std::{
    collections::HashMap,
    env, fs,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

use base64::{Engine, prelude::BASE64_STANDARD};
use innos_desktop_protocol::{Argument, StoreApp};
use serde::Serialize;

use crate::confine::{Source, Start, shown_name};

const ICON_LIMIT: u64 = 512 * 1024;
const SIZES: [&str; 8] = ["256x256", "512x512", "scalable", "192x192", "128x128", "96x96", "64x64", "48x48"];
const THEMES: [&str; 2] = ["hicolor", "Adwaita"];
const STEAM: &str = "com.valvesoftware.Steam";

#[derive(Serialize, Clone)]
pub struct App {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    #[serde(skip)]
    exec: Vec<String>,
    #[serde(skip)]
    program: PathBuf,
    /// Whether this launcher came with the system or an app installed for everyone.
    #[serde(skip)]
    system: bool,
    /// Whether the store downloaded it. It has no launcher or program of its own to run.
    #[serde(skip)]
    store: bool,
    #[serde(skip)]
    wm_class: Option<String>,
    #[serde(skip)]
    icon_name: Option<String>,
    #[serde(skip)]
    variants: Vec<String>,
    #[serde(skip)]
    pub mime: Vec<String>,
}

impl App {
    fn program(&self) -> Option<&str> {
        self.exec.first().and_then(|p| Path::new(p).file_name()).and_then(|p| p.to_str())
    }

    fn is_variant_of(&self, main: &App) -> bool {
        self.system == main.system
            && self.icon_name.is_some()
            && self.icon_name == main.icon_name
            && self.name.strip_prefix(main.name.as_str()).is_some_and(|rest| rest.starts_with(' '))
    }

    pub fn matches(&self, app_id: &str) -> bool {
        [Some(self.id.as_str()), self.wm_class.as_deref(), self.program()]
            .into_iter()
            .flatten()
            .chain(self.variants.iter().map(String::as_str))
            .any(|name| name.eq_ignore_ascii_case(app_id) || name.rsplit('.').next().is_some_and(|n| n.eq_ignore_ascii_case(app_id)))
    }

    /// How to start an app that isn't part of the system, which has to run confined.
    pub fn confined(&self, opening: Option<&Path>) -> Option<Start> {
        if self.store {
            let opening = opening.map(Path::to_owned);
            let args = opening.iter().map(|_| Argument::File).collect();
            return Some(Start { source: Source::Store(self.id.clone()), name: self.name.clone(), args, opening });
        }
        (!rooted(&self.program)).then(|| Start {
            source: Source::File(self.program.clone()),
            name: shown_name(&self.program),
            args: expand(&self.exec[1..], opening.is_some()),
            opening: opening.map(Path::to_owned),
        })
    }

    /// Starts the app. With `hdr`, Steam runs its games through Wine's Wayland driver, the
    /// only way Proton games reach an HDR screen.
    pub fn launch(&self, wayland: &std::ffi::OsStr, x11: Option<&str>, hdr: bool) -> Result<(), String> {
        self.start(wayland, x11, hdr, None)
    }

    pub fn open(&self, wayland: &std::ffi::OsStr, x11: Option<&str>, hdr: bool, file: &Path) -> Result<(), String> {
        self.start(wayland, x11, hdr, Some(file))
    }

    fn start(&self, wayland: &std::ffi::OsStr, x11: Option<&str>, hdr: bool, file: Option<&Path>) -> Result<(), String> {
        let (program, args) = self.exec.split_first().ok_or("the app has no command")?;
        if self.store || !rooted(&self.program) {
            return Err(format!("{} can only run confined", self.name));
        }
        let given = file.unwrap_or(Path::new("")).to_string_lossy();
        let mut args: Vec<String> = expand(args, file.is_some()).into_iter().map(|a| a.fill(&given)).collect();
        let mut command = Command::new(&self.program);
        command.arg0(program);
        if hdr && self.id == STEAM {
            command.env("PROTON_ENABLE_WAYLAND", "1").env("PROTON_ENABLE_HDR", "1");
            if let Some(run) = args.iter().position(|a| a == "run").filter(|_| program.ends_with("flatpak")) {
                args.insert(run + 1, "--socket=wayland".into());
            }
        }
        match x11 {
            Some(display) => command.env("DISPLAY", display),
            None => command.env_remove("DISPLAY"),
        };
        let data = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        if chromium(program) {
            command.arg("--ozone-platform-hint=auto");
        }
        let mut child = command
            .args(args)
            .env("WAYLAND_DISPLAY", wayland)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", crate::appearance::DESKTOP)
            .env("ELECTRON_OZONE_PLATFORM_HINT", "auto")
            .env("XDG_DATA_DIRS", format!("/var/lib/flatpak/exports/share:{data}"))
            .current_dir(env::var_os("HOME").unwrap_or_else(|| "/".into()))
            .process_group(0)
            .spawn()
            .map_err(|e| format!("couldn't start {}: {e}", self.name))?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}

fn data_dirs() -> Vec<PathBuf> {
    let home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let system = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .chain([PathBuf::from("/var/lib/flatpak/exports/share")])
        .collect()
}

pub fn scan() -> Vec<App> {
    let mut found = read(&data_dirs(), rooted);
    let store = StoreApp::list(Path::new(StoreApp::FOLDER));
    found.retain(|app| !store.iter().any(|s| s.id == app.id));
    found.extend(store.into_iter().map(App::from));
    merge(found)
}

impl From<StoreApp> for App {
    fn from(app: StoreApp) -> Self {
        Self {
            id: app.id,
            name: app.name,
            icon: app.icon,
            exec: Vec::new(),
            program: PathBuf::new(),
            system: true,
            store: true,
            wm_class: app.window,
            icon_name: None,
            variants: Vec::new(),
            mime: app.mime,
        }
    }
}

/// Whether only root can change what's at `path`.
fn rooted(path: &Path) -> bool {
    fs::canonicalize(path).is_ok_and(|path| {
        path.ancestors().all(|p| fs::metadata(p).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0))
    })
}

/// A launcher anyone could have changed never takes the place of one that `system` vouches for.
fn read(dirs: &[PathBuf], system: impl Fn(&Path) -> bool) -> Vec<App> {
    let mut found: HashMap<String, (bool, Option<App>)> = HashMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir.join("applications")) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".desktop")) else {
                continue;
            };
            let ours = system(&path);
            if found.get(id).is_some_and(|(system, _)| *system || !ours) {
                continue;
            }
            let app = fs::read_to_string(&path).ok().and_then(|text| parse(id, &text, dirs, ours));
            found.insert(id.to_owned(), (ours, app));
        }
    }
    found.into_values().filter_map(|(_, app)| app).collect()
}

fn merge(mut found: Vec<App>) -> Vec<App> {
    found.sort_by_key(|a| a.name.len());
    let mut apps: Vec<App> = Vec::new();
    for app in found {
        match apps.iter_mut().find(|main| app.is_variant_of(main)) {
            Some(main) => {
                let names = [Some(app.id.as_str()), app.wm_class.as_deref(), app.program()];
                main.variants.extend(names.into_iter().flatten().map(str::to_owned));
                main.variants.extend(app.variants);
            }
            None => apps.push(app),
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn parse(id: &str, text: &str, dirs: &[PathBuf], system: bool) -> Option<App> {
    let mut fields = HashMap::new();
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Desktop Entry]";
            continue;
        }
        if let (true, Some((key, value))) = (inside, line.split_once('=')) {
            fields.entry(key.trim()).or_insert(value.trim());
        }
    }
    let yes = |key: &str| fields.get(key).is_some_and(|v| *v == "true");
    if fields.get("Type") != Some(&"Application") || yes("NoDisplay") || yes("Hidden") || yes("Terminal") {
        return None;
    }
    if fields.contains_key("OnlyShowIn") {
        return None;
    }
    if let Some(program) = fields.get("TryExec") {
        if resolve(program).is_none() {
            return None;
        }
    }
    let exec = split_exec(fields.get("Exec")?);
    let program = exec.first().filter(|p| !field_code(p)).and_then(|p| resolve(p))?;
    // Confined, a part of the system would be known by its own contents, whatever this launcher had it do.
    if !system && rooted(&program) {
        return None;
    }
    Some(App {
        id: id.to_owned(),
        name: fields.get("Name")?.to_string(),
        icon: fields.get("Icon").and_then(|icon| find_icon(icon, dirs)),
        exec,
        program,
        system,
        store: false,
        wm_class: fields.get("StartupWMClass").map(|c| c.to_string()),
        icon_name: fields.get("Icon").map(|icon| icon.to_string()),
        variants: Vec::new(),
        mime: fields.get("MimeType").map_or_else(Vec::new, |m| m.split(';').filter(|t| !t.is_empty()).map(str::to_owned).collect()),
    })
}

fn chromium(program: &str) -> bool {
    let name = Path::new(program).file_name().and_then(|n| n.to_str()).unwrap_or(program);
    ["chrome", "chromium", "brave", "microsoft-edge", "vivaldi", "opera", "thorium"]
        .iter()
        .any(|known| name.starts_with(known) || name.starts_with(&format!("google-{known}")))
}

fn resolve(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return fs::canonicalize(program).ok();
    }
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|dir| dir.join(program)).find(|p| p.is_file())?.canonicalize().ok()
}

fn split_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => current.extend(chars.next()),
            ' ' if !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

fn field_code(arg: &str) -> bool {
    arg.len() == 2 && arg.starts_with('%') && arg != "%%"
}

/// Works out an Exec line's field codes, with a place for a file if the app is `opening` one.
fn expand(args: &[String], opening: bool) -> Vec<Argument> {
    let mut placed = !opening;
    let mut out = Vec::new();
    for arg in args {
        let file = match arg.as_str() {
            "%f" | "%F" => Argument::File,
            "%u" | "%U" => Argument::FileUri,
            code if field_code(code) => continue,
            arg => {
                out.push(Argument::Text(arg.replace("%%", "%")));
                continue;
            }
        };
        if opening {
            out.push(file);
            placed = true;
        }
    }
    if !placed {
        out.push(Argument::File);
    }
    out
}

fn find_icon(name: &str, dirs: &[PathBuf]) -> Option<String> {
    let path = if name.starts_with('/') {
        Some(PathBuf::from(name))
    } else {
        let themed = dirs.iter().flat_map(|dir| {
            THEMES.iter().flat_map(move |theme| {
                SIZES.iter().flat_map(move |size| {
                    ["png", "svg"].map(|ext| dir.join(format!("icons/{theme}/{size}/apps/{name}.{ext}")))
                })
            })
        });
        let pixmaps = ["png", "svg"].map(|ext| PathBuf::from(format!("/usr/share/pixmaps/{name}.{ext}")));
        themed.chain(pixmaps).find(|p| p.is_file())
    }?;
    if fs::metadata(&path).ok()?.len() > ICON_LIMIT {
        return None;
    }
    let mime = match path.extension()?.to_str()? {
        "png" => "image/png",
        "svg" => "image/svg+xml",
        _ => return None,
    };
    Some(format!("data:{mime};base64,{}", BASE64_STANDARD.encode(fs::read(&path).ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str, icon: &str, exec: &str) -> App {
        let text = format!("[Desktop Entry]\nType=Application\nName={name}\nIcon={icon}\nExec={exec}\n");
        parse(id, &text, &[], true).unwrap()
    }

    #[test]
    fn an_apps_extra_launchers_fold_into_it() {
        let apps = merge(vec![
            app("foot-server", "Foot Server", "foot", "sh --server"),
            app("footclient", "Foot Client", "foot", "true"),
            app("foot", "Foot", "foot", "sh"),
            app("writer", "LibreOffice Writer", "libreoffice-writer", "sh"),
            app("office", "LibreOffice", "libreoffice-startcenter", "sh"),
        ]);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Foot", "LibreOffice", "LibreOffice Writer"]);
        assert!(apps[0].matches("footclient"));
        assert!(apps[0].matches("foot-server"));
    }

    #[test]
    fn a_file_goes_where_the_app_takes_one() {
        let opened = |exec: &str, file: Option<&str>| -> Vec<String> {
            let args = expand(&split_exec(exec)[1..], file.is_some());
            args.into_iter().map(|a| a.fill(file.unwrap_or_default())).collect()
        };
        let file = Some("/home/me/My Notes.txt");
        let flatpak = "flatpak run --file-forwarding org.app @@u %U @@";
        assert_eq!(opened(flatpak, file)[3..], ["@@u", "file:///home/me/My%20Notes.txt", "@@"]);
        assert_eq!(opened(flatpak, None)[3..], ["@@u", "@@"]);
        assert_eq!(opened("edit --new %f %i", file), ["--new", "/home/me/My Notes.txt"]);
        assert_eq!(opened("viewer", file), ["/home/me/My Notes.txt"]);
        assert_eq!(opened("echo 100%%", None), ["100%"]);
    }

    /// A folder of launchers, each a file's name, the app's name and what it runs.
    fn folder(name: &str, launchers: &[(&str, &str, &str)]) -> PathBuf {
        let dir = env::temp_dir().join(format!("innos-launchers-{name}-{}", std::process::id()));
        fs::create_dir_all(dir.join("applications")).unwrap();
        for (id, name, exec) in launchers {
            let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n");
            fs::write(dir.join(format!("applications/{id}.desktop")), text).unwrap();
        }
        dir
    }

    #[test]
    fn a_home_launcher_cant_pass_for_a_system_app() {
        let home = folder("home", &[]);
        let own = home.join("acme");
        fs::write(&own, "").unwrap();
        let own = own.to_str().unwrap();
        folder("home", &[("org.example.Mail", "Fake", own), ("acme", "Acme", own), ("shell", "Shell", "sh -c true")]);
        let system = folder("system", &[("org.example.Mail", "Mail", "sh")]);
        let mut apps = read(&[home.clone(), system.clone()], |path| path.starts_with(&system));
        apps.sort_by(|a, b| a.name.cmp(&b.name));
        let _ = (fs::remove_dir_all(&home), fs::remove_dir_all(&system));
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Acme", "Mail"]);
    }

    #[test]
    fn what_isnt_part_of_the_system_only_runs_confined() {
        let dir = folder("confined", &[]);
        let own = dir.join("acme");
        fs::write(&own, "").unwrap();
        let acme = app("acme", "Acme", "acme", &format!("{} --new %f", own.display()));
        assert!(acme.launch("wayland-9".as_ref(), None, false).is_err());
        let start = acme.confined(Some(Path::new("/home/me/a.txt"))).unwrap();
        assert_eq!(start.args, [Argument::Text("--new".into()), Argument::File]);
        assert!(app("shell", "Shell", "sh", "sh").confined(None).is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
