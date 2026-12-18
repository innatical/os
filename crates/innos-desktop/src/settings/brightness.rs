use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use innos_desktop_protocol::Brightness;

const ROOT: &str = "/sys/class/backlight";

struct Panel {
    name: String,
    dir: PathBuf,
    max: u32,
}

fn number(dir: &Path, file: &str) -> Option<u32> {
    fs::read_to_string(dir.join(file)).ok()?.trim().parse().ok()
}

fn panel_in(root: &Path) -> Option<Panel> {
    let rank = |kind: Option<String>| match kind.as_deref().map(str::trim) {
        Some("firmware") => 0,
        Some("platform") => 1,
        _ => 2,
    };
    fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            let max = number(&dir, "max_brightness").filter(|max| *max > 0)?;
            let kind = fs::read_to_string(dir.join("type")).ok();
            Some((rank(kind), Panel { name: entry.file_name().to_string_lossy().into_owned(), dir, max }))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)))
        .map(|(_, panel)| panel)
}

fn level_of(panel: &Panel) -> Option<f32> {
    let now = number(&panel.dir, "brightness")?;
    Some((now as f32 / panel.max as f32).clamp(0.0, 1.0))
}

fn value_for(level: f32, max: u32) -> u32 {
    let lowest = (max / 100).max(1);
    ((level.clamp(0.0, 1.0) * max as f32).round() as u32).clamp(lowest, max)
}

pub fn get() -> Brightness {
    match panel_in(Path::new(ROOT)).and_then(|panel| level_of(&panel)) {
        Some(level) => Brightness { available: true, level },
        None => Brightness::default(),
    }
}

pub fn set(level: f32) -> Result<(), String> {
    let panel = panel_in(Path::new(ROOT)).ok_or("this screen's brightness can't be changed")?;
    let value = value_for(level, panel.max).to_string();
    let output = Command::new("busctl")
        .args([
            "call",
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.login1.Session",
            "SetBrightness",
            "ssu",
            "backlight",
            &panel.name,
            &value,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run busctl: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(root: &Path, name: &str, kind: &str, now: u32, max: u32) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("type"), format!("{kind}\n")).unwrap();
        fs::write(dir.join("brightness"), format!("{now}\n")).unwrap();
        fs::write(dir.join("max_brightness"), format!("{max}\n")).unwrap();
    }

    #[test]
    fn prefers_the_firmware_backlight() {
        let root = std::env::temp_dir().join(format!("innos-backlight-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        device(&root, "acpi_video0", "firmware", 50, 100);
        device(&root, "intel_backlight", "raw", 300, 1200);
        let panel = panel_in(&root).unwrap();
        assert_eq!(panel.name, "acpi_video0");
        assert_eq!(level_of(&panel), Some(0.5));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn never_turns_the_screen_fully_off() {
        assert_eq!(value_for(0.0, 1200), 12);
        assert_eq!(value_for(0.0, 15), 1);
        assert_eq!(value_for(1.0, 1200), 1200);
        assert_eq!(value_for(0.5, 255), 128);
    }
}
