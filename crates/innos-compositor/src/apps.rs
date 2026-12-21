use std::{
    collections::HashMap,
    env, fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

use base64::{Engine, prelude::BASE64_STANDARD};
use serde::Serialize;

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
        self.icon_name.is_some()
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
        let mut args = expand(args, file);
        let mut command = Command::new(program);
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
    let dirs = data_dirs();
    let mut found: HashMap<String, Option<App>> = HashMap::new();
    for dir in &dirs {
        let Ok(entries) = fs::read_dir(dir.join("applications")) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".desktop")) else {
                continue;
            };
            if found.contains_key(id) {
                continue;
            }
            let app = fs::read_to_string(&path).ok().and_then(|text| parse(id, &text, &dirs));
            found.insert(id.to_owned(), app);
        }
    }
    merge(found.into_values().flatten().collect())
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

fn parse(id: &str, text: &str, dirs: &[PathBuf]) -> Option<App> {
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
        if !on_path(program) {
            return None;
        }
    }
    let exec = split_exec(fields.get("Exec")?);
    if !exec.first().is_some_and(|p| !field_code(p) && on_path(p)) {
        return None;
    }
    Some(App {
        id: id.to_owned(),
        name: fields.get("Name")?.to_string(),
        icon: fields.get("Icon").and_then(|icon| find_icon(icon, dirs)),
        exec,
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

fn on_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).exists();
    }
    env::var_os("PATH").is_some_and(|path| env::split_paths(&path).any(|dir| dir.join(program).is_file()))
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

/// Fills in an Exec line's field codes, giving the app `file` where it takes one.
fn expand(args: &[String], file: Option<&Path>) -> Vec<String> {
    let mut given = file.is_none();
    let mut out = Vec::new();
    for arg in args {
        match (arg.as_str(), file) {
            ("%f" | "%F", Some(file)) => {
                out.push(file.to_string_lossy().into_owned());
                given = true;
            }
            ("%u" | "%U", Some(file)) => {
                out.push(file_uri(file));
                given = true;
            }
            (code, _) if field_code(code) => {}
            (arg, _) => out.push(arg.replace("%%", "%")),
        }
    }
    if let (false, Some(file)) = (given, file) {
        out.push(file.to_string_lossy().into_owned());
    }
    out
}

fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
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
        parse(id, &text, &[]).unwrap()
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
        let file = Path::new("/home/me/My Notes.txt");
        let exec = split_exec("flatpak run --file-forwarding org.app @@u %U @@");
        assert_eq!(expand(&exec, Some(file))[4..], ["@@u", "file:///home/me/My%20Notes.txt", "@@"]);
        assert_eq!(expand(&exec, None)[4..], ["@@u", "@@"]);
        assert_eq!(expand(&split_exec("edit --new %f %i"), Some(file)), ["edit", "--new", "/home/me/My Notes.txt"]);
        assert_eq!(expand(&split_exec("viewer"), Some(file)), ["viewer", "/home/me/My Notes.txt"]);
        assert_eq!(expand(&split_exec("echo 100%%"), None), ["echo", "100%"]);
    }
}
