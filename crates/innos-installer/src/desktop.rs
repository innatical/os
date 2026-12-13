use std::{env, fs, path::PathBuf};

const ICON: &[u8] = include_bytes!("../icons/icon.png");

pub fn register() {
    let Some(appimage) = env::var_os("APPIMAGE") else {
        return;
    };
    let Some(data) = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".local/share")))
    else {
        return;
    };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=innatical OS Installer\nExec=\"{}\"\nIcon=innos-installer\nTerminal=false\nNoDisplay=true\n",
        appimage.to_string_lossy()
    );
    let icons = data.join("icons/hicolor/512x512/apps");
    let apps = data.join("applications");
    let wrote = fs::create_dir_all(&icons)
        .and_then(|_| fs::write(icons.join("innos-installer.png"), ICON))
        .and_then(|_| fs::create_dir_all(&apps))
        .and_then(|_| fs::write(apps.join("innos-installer.desktop"), entry));
    if let Err(error) = wrote {
        log::warn!("couldn't register the icon: {error}");
    }
}
