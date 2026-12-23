use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    luks::Secret,
    recovery::{self, DISK_KEY},
    run::{Result, input, run},
};

const TOKEN: &str = "innos-password";
const KEYBOARD_TOKEN: &str = "innos-keyboard";
const KEYBOARD: &str = "/etc/default/keyboard";
const KEYMAPS: &str = "/usr/share/innos/keymaps";
/// Where the start leaves the typed password, so innos can sign that person in.
const TYPED: &str = "/run/innos/disk-password";
const LENGTH: std::ops::RangeInclusive<usize> = 12..=256;

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    token: String,
    user: Option<String>,
    pub number: String,
}

#[derive(Deserialize)]
struct Request {
    user: Option<String>,
    password: Option<Secret>,
}

pub fn check(password: &str) -> Result<()> {
    if !LENGTH.contains(&password.chars().count()) {
        return Err("Use a password with at least 12 characters.".into());
    }
    if password.chars().any(char::is_control) {
        return Err(
            "That password has a character that can't be typed when the computer starts.".into(),
        );
    }
    Ok(())
}

/// The first person's password has no name until they make their account.
pub fn add(root: &str, unlock: &str, password: &str, user: Option<&str>) -> Result<()> {
    recovery::add_key(
        root,
        unlock,
        password.as_bytes(),
        &["--iter-time", "1000"],
        |slot| json!({ "type": TOKEN, "keyslots": [slot], "user": user }),
    )
}

pub fn slots(root: &str) -> Vec<Slot> {
    recovery::dump(root)
        .map(|header| found(&header))
        .unwrap_or_default()
}

fn found(header: &Value) -> Vec<Slot> {
    header["tokens"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, t)| t["type"] == TOKEN)
        .filter_map(|(id, t)| {
            Some(Slot {
                token: id.clone(),
                user: t["user"].as_str().map(str::to_owned),
                number: t["keyslots"][0].as_str()?.to_owned(),
            })
        })
        .collect()
}

pub fn open(root: &str, name: &str, password: &str, slots: &[Slot], readonly: bool) -> bool {
    slots.iter().any(|slot| {
        let mut args = vec![
            "open",
            "--type",
            "luks",
            "--allow-discards",
            "--key-slot",
            &slot.number,
            "--key-file=-",
        ];
        if readonly {
            args.push("--readonly");
        }
        args.extend([root, name]);
        input("cryptsetup", &args, password).is_ok()
    })
}

pub fn hand_over(password: &str) {
    let _ = fs::create_dir_all("/run/innos");
    let _ = fs::remove_file(TYPED);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(TYPED)
        .and_then(|mut file| file.write_all(password.as_bytes()));
    if let Err(e) = written {
        eprintln!("innos: signing in will ask for the password again: {e}");
    }
}

pub fn valid_layout(layout: &str) -> bool {
    (2..=12).contains(&layout.len())
        && layout
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The layout sits in the unencrypted disk header, because it's needed to type the password.
pub fn set_layout(root: &str, layout: &str) -> Result<()> {
    if !valid_layout(layout) {
        return Err("that isn't a keyboard layout".into());
    }
    let old = layouts(&recovery::dump(root)?);
    if old.len() == 1 && old[0].1 == layout {
        return Ok(());
    }
    recovery::import(
        root,
        &json!({ "type": KEYBOARD_TOKEN, "keyslots": [], "layout": layout }),
    )?;
    for (token, _) in old {
        run(
            "cryptsetup",
            &["token", "remove", "--token-id", &token, root],
        )?;
    }
    Ok(())
}

fn layouts(header: &Value) -> Vec<(String, String)> {
    header["tokens"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, t)| t["type"] == KEYBOARD_TOKEN)
        .filter_map(|(id, t)| Some((id.clone(), t["layout"].as_str()?.to_owned())))
        .collect()
}

pub fn layout(root: &str) -> Option<String> {
    let (_, layout) = layouts(&recovery::dump(root).ok()?).pop()?;
    Some(layout).filter(|layout| valid_layout(layout))
}

pub fn use_layout(layout: &str) {
    let map = format!("{KEYMAPS}/{layout}.map");
    if !Path::new(&map).exists() {
        return;
    }
    let _ = run("kbd_mode", &["-u", "-C", "/dev/tty0"]);
    if let Err(e) = run("loadkeys", &["-q", "-u", "-C", "/dev/tty0", &map]) {
        eprintln!("innos: the {layout} keyboard layout didn't load: {e}");
    }
}

pub fn save_layout(target: &str, layout: &str) -> Result<()> {
    let path = format!("{target}{KEYBOARD}");
    let current = fs::read_to_string(&path).unwrap_or_default();
    fs::write(&path, with_layout(&current, layout)).map_err(|e| format!("{path}: {e}"))
}

fn with_layout(current: &str, layout: &str) -> String {
    let kept = current
        .lines()
        .filter(|line| !line.starts_with("XKBLAYOUT=") && !line.trim().is_empty());
    let new = format!("XKBLAYOUT=\"{layout}\"");
    let lines: Vec<&str> = kept.chain([new.as_str()]).collect();
    lines.join("\n") + "\n"
}

fn current_layout() -> Option<String> {
    fs::read_to_string(KEYBOARD)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("XKBLAYOUT="))
        .map(|value| {
            value
                .trim_matches('"')
                .split(',')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .filter(|layout| valid_layout(layout))
}

/// Keeps the disk in step with the people who can sign in. Disks that never used a password are left alone.
fn sync(request: &Request) -> Result<()> {
    let Ok(root) = recovery::backing() else {
        return Ok(());
    };
    let before = slots(&root);
    if before.is_empty() {
        return Ok(());
    }
    if let Some(user) = &request.user {
        if let Some(password) = &request.password {
            check(password.text())?;
            add(&root, DISK_KEY, password.text(), Some(user))?;
        }
        for slot in replaced(&before, user, request.password.is_some()) {
            drop_slot(&root, &slot)?;
        }
    }
    current_layout().map_or(Ok(()), |layout| set_layout(&root, &layout))
}

fn replaced(slots: &[Slot], user: &str, adding: bool) -> Vec<Slot> {
    slots
        .iter()
        .filter(|s| s.user.as_deref() == Some(user) || (adding && s.user.is_none()))
        .cloned()
        .collect()
}

fn drop_slot(root: &str, slot: &Slot) -> Result<()> {
    run(
        "cryptsetup",
        &[
            "luksKillSlot",
            "--batch-mode",
            "--key-file",
            DISK_KEY,
            root,
            &slot.number,
        ],
    )?;
    run(
        "cryptsetup",
        &["token", "remove", "--token-id", &slot.token, root],
    )
}

pub fn sync_from(request: &str, reply: &str) -> bool {
    let read = fs::read(request);
    let _ = fs::remove_file(request);
    let result = read
        .map_err(|e| format!("{request}: {e}"))
        .and_then(|bytes| serde_json::from_slice::<Request>(&bytes).map_err(|e| e.to_string()))
        .and_then(|request| sync(&request));
    let ok = result.is_ok();
    let answer = match result {
        Ok(()) => json!({ "ok": true }),
        Err(error) => {
            eprintln!("innos: {error}");
            json!({ "error": error })
        }
    };
    recovery::write_reply(reply, &answer) && ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Value {
        json!({
            "keyslots": {},
            "tokens": {
                "0": { "type": "innos-recovery", "keyslots": ["1"] },
                "1": { "type": "innos-password", "keyslots": ["2"], "user": null },
                "2": { "type": "innos-password", "keyslots": ["3"], "user": "ada" },
                "3": { "type": "innos-password", "keyslots": ["4"], "user": "bob" },
                "4": { "type": "innos-keyboard", "keyslots": [], "layout": "fr" }
            }
        })
    }

    #[test]
    fn finds_who_can_unlock_the_disk() {
        let users: Vec<_> = found(&header())
            .into_iter()
            .map(|s| (s.user, s.number))
            .collect();
        assert_eq!(
            users,
            [
                (None, "2".to_owned()),
                (Some("ada".to_owned()), "3".to_owned()),
                (Some("bob".to_owned()), "4".to_owned())
            ]
        );
        assert_eq!(layouts(&header()), [("4".to_owned(), "fr".to_owned())]);
    }

    #[test]
    fn a_new_password_replaces_that_persons_and_the_installers() {
        let slots = found(&header());
        let numbers = |found: Vec<Slot>| found.into_iter().map(|s| s.number).collect::<Vec<_>>();
        assert_eq!(numbers(replaced(&slots, "ada", true)), ["2", "3"]);
        assert_eq!(numbers(replaced(&slots, "ada", false)), ["3"]);
        assert_eq!(
            numbers(replaced(&slots, "eve", false)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn passwords_must_be_long_and_typeable() {
        assert!(check("correct horse battery").is_ok());
        assert!(check("ünïcödé pässwörd").is_ok());
        assert!(check("too short").is_err());
        assert!(check("has a\nnew line in it").is_err());
    }

    #[test]
    fn the_layout_is_saved_next_to_the_other_keyboard_settings() {
        assert_eq!(
            with_layout("XKBMODEL=\"pc105\"\nXKBLAYOUT=\"us\"\n", "fr"),
            "XKBMODEL=\"pc105\"\nXKBLAYOUT=\"fr\"\n"
        );
        assert_eq!(with_layout("", "de"), "XKBLAYOUT=\"de\"\n");
    }

    #[test]
    fn layouts_are_plain_names() {
        assert!(valid_layout("latam"));
        assert!(!valid_layout("../us"));
        assert!(!valid_layout("u"));
    }
}
