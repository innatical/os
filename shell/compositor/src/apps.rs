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

#[derive(Serialize, Clone)]
pub struct App {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    #[serde(skip)]
    exec: Vec<String>,
    #[serde(skip)]
    wm_class: Option<String>,
}

impl App {
    pub fn matches(&self, app_id: &str) -> bool {
        let program = self.exec.first().and_then(|p| Path::new(p).file_name()).and_then(|p| p.to_str());
        [Some(self.id.as_str()), self.wm_class.as_deref(), program]
            .into_iter()
            .flatten()
            .any(|name| name.eq_ignore_ascii_case(app_id) || name.rsplit('.').next().is_some_and(|n| n.eq_ignore_ascii_case(app_id)))
    }

    pub fn launch(&self, wayland: &std::ffi::OsStr, x11: Option<&str>) -> Result<(), String> {
        let (program, args) = self.exec.split_first().ok_or("the app has no command")?;
        let mut command = Command::new(program);
        match x11 {
            Some(display) => command.env("DISPLAY", display),
            None => command.env_remove("DISPLAY"),
        };
        let data = env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        let mut child = command
            .args(args)
            .env("WAYLAND_DISPLAY", wayland)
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
    let mut apps: Vec<App> = found.into_values().flatten().collect();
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
    if !exec.first().is_some_and(|p| on_path(p)) {
        return None;
    }
    Some(App {
        id: id.to_owned(),
        name: fields.get("Name")?.to_string(),
        icon: fields.get("Icon").and_then(|icon| find_icon(icon, dirs)),
        exec,
        wm_class: fields.get("StartupWMClass").map(|c| c.to_string()),
    })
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
    args.into_iter()
        .filter(|arg| !(arg.len() == 2 && arg.starts_with('%') && arg != "%%"))
        .map(|arg| arg.replace("%%", "%"))
        .collect()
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
