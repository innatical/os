use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};

const ZONEINFO: &str = "/usr/share/zoneinfo";
const REGIONS: [&str; 11] = [
    "Africa",
    "America",
    "Antarctica",
    "Arctic",
    "Asia",
    "Atlantic",
    "Australia",
    "Etc",
    "Europe",
    "Indian",
    "Pacific",
];
const KEYBOARD: &str = "/etc/default/keyboard";

#[derive(Serialize)]
pub struct Settings {
    pub timezone: String,
    pub hostname: String,
    pub keyboard: String,
    pub timezones: Vec<String>,
    pub terms: Option<Terms>,
    pub managed: bool,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Terms {
    pub version: String,
    pub accepted_at: i64,
    pub by: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Change {
    pub timezone: Option<String>,
    pub hostname: Option<String>,
    pub keyboard: Option<String>,
    pub terms: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Invalid {
    Timezone,
    Hostname,
    Keyboard,
    Terms,
}

impl Invalid {
    pub fn code(&self) -> &'static str {
        match self {
            Invalid::Timezone => "invalid_timezone",
            Invalid::Hostname => "invalid_hostname",
            Invalid::Keyboard => "invalid_keyboard",
            Invalid::Terms => "invalid_terms",
        }
    }
}

pub fn managed() -> bool {
    Path::new("/usr/bin/timedatectl").exists() && unsafe { libc::geteuid() } == 0
}

pub fn read(data_dir: &Path) -> Settings {
    Settings {
        timezone: current_timezone(),
        hostname: sysinfo::System::host_name().unwrap_or_default(),
        keyboard: current_keyboard().unwrap_or_else(|| "us".into()),
        timezones: timezones(),
        terms: fs::read(terms_path(data_dir))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok()),
        managed: managed(),
    }
}

pub fn check(change: &Change) -> Result<(), Invalid> {
    if change
        .timezone
        .as_deref()
        .is_some_and(|zone| !valid_timezone(zone))
    {
        return Err(Invalid::Timezone);
    }
    if change
        .hostname
        .as_deref()
        .is_some_and(|name| !valid_hostname(name))
    {
        return Err(Invalid::Hostname);
    }
    if change
        .keyboard
        .as_deref()
        .is_some_and(|layout| !valid_keyboard(layout))
    {
        return Err(Invalid::Keyboard);
    }
    if change
        .terms
        .as_deref()
        .is_some_and(|version| version.is_empty() || version.len() > 32)
    {
        return Err(Invalid::Terms);
    }
    Ok(())
}

pub fn apply(change: &Change, data_dir: &Path, by: &str) -> io::Result<()> {
    if let Some(version) = &change.terms {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let terms = Terms {
            version: version.clone(),
            accepted_at: now,
            by: by.to_owned(),
        };
        fs::write(terms_path(data_dir), serde_json::to_vec(&terms)?)?;
    }
    if !managed() {
        return Ok(());
    }
    if let Some(zone) = &change.timezone {
        run("timedatectl", &["set-timezone", zone])?;
    }
    if let Some(name) = &change.hostname {
        run("hostnamectl", &["set-hostname", name])?;
    }
    if let Some(layout) = &change.keyboard {
        let current = fs::read_to_string(KEYBOARD).unwrap_or_default();
        fs::write(KEYBOARD, with_layout(&current, layout))?;
    }
    Ok(())
}

fn run(program: &str, args: &[&str]) -> io::Result<()> {
    let status = Command::new(program).args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} failed: {status}")))
    }
}

fn terms_path(data_dir: &Path) -> PathBuf {
    data_dir.join("terms.json")
}

fn current_timezone() -> String {
    fs::read_link("/etc/localtime")
        .ok()
        .and_then(|target| {
            let target = target.to_string_lossy().into_owned();
            target
                .split_once("zoneinfo/")
                .map(|(_, zone)| zone.to_owned())
        })
        .or_else(|| {
            fs::read_to_string("/etc/timezone")
                .ok()
                .map(|zone| zone.trim().to_owned())
        })
        .filter(|zone| !zone.is_empty())
        .unwrap_or_else(|| "UTC".into())
}

fn timezones() -> Vec<String> {
    let mut found = vec!["UTC".to_owned()];
    for region in REGIONS {
        collect(&Path::new(ZONEINFO).join(region), region, &mut found);
    }
    found.sort();
    found
}

fn collect(dir: &Path, prefix: &str, found: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let zone = format!("{prefix}/{name}");
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect(&entry.path(), &zone, found),
            Ok(_) if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) => {
                found.push(zone)
            }
            _ => {}
        }
    }
}

fn valid_timezone(zone: &str) -> bool {
    let shaped = zone == "UTC"
        || (zone.len() <= 64
            && zone.split('/').count() >= 2
            && REGIONS.contains(&zone.split('/').next().unwrap_or_default())
            && zone.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-+".contains(c))
            }));
    shaped && (!Path::new(ZONEINFO).exists() || Path::new(ZONEINFO).join(zone).is_file())
}

fn valid_hostname(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

fn valid_keyboard(layout: &str) -> bool {
    (2..=12).contains(&layout.len())
        && layout
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn current_keyboard() -> Option<String> {
    let text = fs::read_to_string(KEYBOARD).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("XKBLAYOUT="))
        .map(|value| {
            value
                .trim_matches('"')
                .split(',')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .filter(|layout| !layout.is_empty())
}

fn with_layout(current: &str, layout: &str) -> String {
    let line = format!("XKBLAYOUT=\"{layout}\"");
    if current.lines().any(|l| l.starts_with("XKBLAYOUT=")) {
        let mut out: String = current
            .lines()
            .map(|l| {
                if l.starts_with("XKBLAYOUT=") {
                    line.clone()
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        out.push('\n');
        out
    } else if current.trim().is_empty() {
        format!("XKBMODEL=\"pc105\"\n{line}\nXKBVARIANT=\"\"\nXKBOPTIONS=\"\"\n")
    } else {
        format!("{}\n{line}\n", current.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostnames_are_single_dns_labels() {
        assert!(valid_hostname("innos"));
        assert!(valid_hostname("adams-pc-2"));
        assert!(!valid_hostname("-innos"));
        assert!(!valid_hostname("in nos"));
        assert!(!valid_hostname("a.b"));
        assert!(!valid_hostname(&"a".repeat(64)));
    }

    #[test]
    fn time_zones_cannot_escape_zoneinfo() {
        assert!(valid_timezone("UTC"));
        assert!(valid_timezone("Etc/UTC"));
        assert!(!valid_timezone("../../etc/passwd"));
        assert!(!valid_timezone("Europe/../../etc"));
        assert!(!valid_timezone("Mars/Base"));
        assert!(!valid_timezone("posixrules"));
    }

    #[test]
    fn keyboard_layouts_are_plain_names() {
        assert!(valid_keyboard("us"));
        assert!(valid_keyboard("gb"));
        assert!(!valid_keyboard("us\"; rm"));
        assert!(!valid_keyboard("U"));
    }

    #[test]
    fn writing_a_layout_keeps_the_rest_of_the_file() {
        assert_eq!(
            with_layout(
                "XKBMODEL=\"pc105\"\nXKBLAYOUT=\"us\"\nXKBOPTIONS=\"\"\n",
                "de"
            ),
            "XKBMODEL=\"pc105\"\nXKBLAYOUT=\"de\"\nXKBOPTIONS=\"\"\n"
        );
        assert!(with_layout("", "fr").contains("XKBLAYOUT=\"fr\""));
    }
}
