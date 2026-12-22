//! Tells apps whether the desktop is light or dark the standard way: GNOME's interface settings, which
//! GTK reads directly and the desktop portal passes on to libadwaita, Chrome, Firefox, Electron, Qt
//! and sandboxed apps.

use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub const DESKTOP: &str = "innos";

/// Lets the portal, which the session bus starts on demand, reach our display and pick its backends.
pub fn start(wayland: &OsStr) {
    let display = format!("WAYLAND_DISPLAY={}", wayland.to_string_lossy());
    std::thread::spawn(move || {
        let status = Command::new("dbus-update-activation-environment")
            .args(["--systemd", &display, &format!("XDG_CURRENT_DESKTOP={DESKTOP}")])
            .status();
        if let Err(e) = status {
            tracing::warn!("couldn't hand the session bus our display: {e}");
        }
    });
}

pub fn apply(dark: bool) {
    let (scheme, theme) = if dark { ("prefer-dark", "Innos-dark") } else { ("default", "Innos") };
    std::thread::spawn(move || {
        for (key, value) in [("color-scheme", scheme), ("gtk-theme", theme)] {
            let status = Command::new("gsettings").args(["set", "org.gnome.desktop.interface", key, value]).status();
            if let Err(e) = status {
                tracing::warn!("couldn't set {key}: {e}");
            }
        }
    });
}

const THEMES: [&str; 2] = ["Innos", "Innos-dark"];
const GTK4_STYLE: &str = "/usr/share/themes/Innos/gtk-4.0/titlebuttons.css";

/// Copies our GTK themes and GTK 4 stylesheet into the user's home, the one place sandboxed apps
/// can read them from: themes into the user's data dir, and the stylesheet, which GTK 4 and
/// libadwaita load in place of a theme, into their config dir.
pub fn install() {
    let home = env::var_os("HOME").map(PathBuf::from);
    let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let config = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| home.as_ref().map(|h| h.join(".config")));
    if let Some(data) = data {
        for theme in THEMES {
            let from = Path::new("/usr/share/themes").join(theme).join("gtk-3.0");
            let Ok(files) = fs::read_dir(&from) else { continue };
            for file in files.flatten() {
                if let Ok(contents) = fs::read(file.path()) {
                    sync(&data.join("themes").join(theme).join("gtk-3.0").join(file.file_name()), &contents);
                }
            }
        }
    }
    let Some(config) = config else { return };
    let Ok(style) = fs::read_to_string(GTK4_STYLE) else { return };
    let path = config.join("gtk-4.0/gtk.css");
    // The stylesheet is the user's to edit too, so it's left alone once they've removed our first line.
    let marker = style.lines().next().unwrap_or_default();
    match fs::read_to_string(&path) {
        Ok(current) if current.lines().next() != Some(marker) => {}
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {}
        _ => sync(&path, style.as_bytes()),
    }
}

fn sync(path: &Path, contents: &[u8]) {
    if fs::read(path).is_ok_and(|current| current == contents) {
        return;
    }
    let written = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(path, contents));
    if let Err(e) = written {
        tracing::warn!("couldn't write {}: {e}", path.display());
    }
}
