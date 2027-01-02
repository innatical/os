use std::{
    fs, io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use innos_nearby::{Battery, Computer};

const SUPPLIES: &str = "/sys/class/power_supply";
const MOST_ADDRESSES: usize = 4;

pub fn now(locked: bool) -> Computer {
    Computer {
        name: name(),
        locked,
        battery: battery(Path::new(SUPPLIES)),
    }
}

fn name() -> String {
    let mut buffer = [0u8; 256];
    let read = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    match std::str::from_utf8(&buffer[..end]) {
        Ok(name) if read == 0 && !name.is_empty() => name.trim_end_matches(".local").to_owned(),
        _ => "Computer".to_owned(),
    }
}

fn battery(supplies: &Path) -> Option<Battery> {
    let mut found: Vec<PathBuf> = fs::read_dir(supplies)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    found.sort();
    found.into_iter().find_map(|supply| {
        let value = |file: &str| {
            fs::read_to_string(supply.join(file))
                .ok()
                .map(|v| v.trim().to_owned())
        };
        if value("type")? != "Battery" || value("scope").as_deref() == Some("Device") {
            return None;
        }
        let percent = value("capacity")?.parse::<u8>().ok()?.min(100);
        let charging = matches!(
            value("status").as_deref(),
            Some("Charging" | "Full" | "Not charging")
        );
        Some(Battery { percent, charging })
    })
}

/// Where phones on the same network can find this computer, likeliest first.
pub fn addresses(port: u16) -> Vec<SocketAddr> {
    let found = if_addrs::get_if_addrs().unwrap_or_default();
    let mut found: Vec<IpAddr> = found
        .iter()
        .filter(|i| !i.is_loopback())
        .map(|i| i.ip())
        .collect();
    found.retain(|ip| match ip {
        IpAddr::V4(ip) => !ip.is_link_local(),
        IpAddr::V6(ip) => !ip.is_unicast_link_local(),
    });
    found.sort_by_key(|ip| match ip {
        IpAddr::V4(ip) => !ip.is_private() as u8,
        IpAddr::V6(ip) => 2 + !ip.is_unique_local() as u8,
    });
    found.truncate(MOST_ADDRESSES);
    found
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect()
}

pub fn downloads() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| io::Error::other("there's no home folder"))?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|c| c.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let chosen = fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    Ok(downloads_in(&chosen, &home))
}

fn downloads_in(user_dirs: &str, home: &Path) -> PathBuf {
    user_dirs
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("XDG_DOWNLOAD_DIR=")?
                .strip_prefix('"')?
                .strip_suffix('"')
        })
        .and_then(|folder| match folder.strip_prefix("$HOME/") {
            Some(inside) if !inside.is_empty() => Some(home.join(inside)),
            _ => Some(PathBuf::from(folder)).filter(|f| f.is_absolute()),
        })
        .unwrap_or_else(|| home.join("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloads_follow_what_was_chosen() {
        let home = Path::new("/home/sam");
        let of = |text: &str| downloads_in(text, home);
        assert_eq!(of(""), home.join("Downloads"));
        assert_eq!(
            of("# x\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n"),
            home.join("Téléchargements")
        );
        assert_eq!(of("XDG_DOWNLOAD_DIR=\"/data/in\""), Path::new("/data/in"));
        assert_eq!(of("XDG_DOWNLOAD_DIR=\"$HOME/\""), home.join("Downloads"));
    }

    #[test]
    fn the_battery_is_the_computers_own() {
        let root =
            std::env::temp_dir().join(format!("innos-companion-battery-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            fs::create_dir_all(root.join(name)).unwrap();
            for (file, text) in files {
                fs::write(root.join(name).join(file), text).unwrap();
            }
        };
        supply("AC", &[("type", "Mains\n")]);
        supply(
            "A-mouse",
            &[
                ("type", "Battery\n"),
                ("scope", "Device\n"),
                ("capacity", "9\n"),
            ],
        );
        assert_eq!(battery(&root), None);
        supply(
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("capacity", "81\n"),
                ("status", "Discharging\n"),
            ],
        );
        let found = battery(&root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            found,
            Some(Battery {
                percent: 81,
                charging: false
            })
        );
    }
}
