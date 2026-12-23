use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

use serde_json::{Value, json};

use crate::run::{Result, output, run};

const WORDS: &str = include_str!("words.txt");
const COUNT: usize = 8;
const TOKEN: &str = "innos-recovery";
const MAPPER: &str = "innos-root";
const SCRATCH: &str = "/run/innos-recovery";
pub const DISK_KEY: &str = "/etc/innos/disk.key";

pub fn words() -> impl Iterator<Item = &'static str> {
    WORDS.lines()
}

pub fn generate() -> Result<String> {
    let list: Vec<&str> = words().collect();
    let len = list.len() as u32;
    let limit = u32::MAX - u32::MAX % len;
    let mut random = fs::File::open("/dev/urandom").map_err(|e| e.to_string())?;
    let mut picked = Vec::with_capacity(COUNT);
    while picked.len() < COUNT {
        let mut bytes = [0u8; 4];
        random.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        let n = u32::from_le_bytes(bytes);
        if n < limit {
            picked.push(list[(n % len) as usize]);
        }
    }
    Ok(picked.join("-"))
}

pub fn normalize(typed: &str) -> String {
    typed
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}

/// Keys made by systemd-cryptenroll before the word list are 8 groups of 8 modhex letters.
fn legacy(key: &str) -> bool {
    let groups: Vec<&str> = key.split('-').collect();
    groups.len() == 8
        && groups
            .iter()
            .all(|g| g.len() == 8 && g.chars().all(|c| "cbdefghijklnrtuv".contains(c)))
}

pub fn unknown_word(key: &str) -> Option<&str> {
    if key.is_empty() || legacy(key) {
        return None;
    }
    key.split('-').find(|w| !words().any(|known| known == *w))
}

pub fn enroll(root: &str, unlock: &str) -> Result<String> {
    let key = generate()?;
    add_key(
        root,
        unlock,
        key.as_bytes(),
        &[],
        |slot| json!({ "type": TOKEN, "keyslots": [slot] }),
    )?;
    Ok(key)
}

/// Adds a key to the disk, with a token that says what it's for.
pub fn add_key(
    root: &str,
    unlock: &str,
    key: &[u8],
    options: &[&str],
    token: impl FnOnce(String) -> Value,
) -> Result<()> {
    let slot = free_slot(&dump(root)?)
        .ok_or("the disk has no free key slots")?
        .to_string();
    scratch("new", key, |path| {
        let mut args = vec![
            "luksAddKey",
            "--batch-mode",
            "--key-file",
            unlock,
            "--new-key-slot",
            &slot,
        ];
        args.extend(options);
        args.extend([root, path]);
        run("cryptsetup", &args)
    })?;
    import(root, &token(slot.clone())).inspect_err(|_| {
        let _ = run(
            "cryptsetup",
            &[
                "luksKillSlot",
                "--batch-mode",
                "--key-file",
                unlock,
                root,
                &slot,
            ],
        );
    })
}

pub fn import(root: &str, token: &Value) -> Result<()> {
    scratch("token", token.to_string().as_bytes(), |path| {
        run(
            "cryptsetup",
            &["token", "import", "--json-file", path, root],
        )
    })
}

pub fn store_disk_key(target: &str, bytes: &[u8]) -> Result<()> {
    let path = format!("{target}{DISK_KEY}");
    if let Some(dir) = Path::new(&path).parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| e.to_string())?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())
}

pub fn replace() -> Result<String> {
    let root = backing()?;
    if !Path::new(DISK_KEY).exists() {
        return Err("This computer was installed before recovery keys could be replaced. Reinstall innaticalOS to get this.".into());
    }
    let old = recovery_tokens(&dump(&root)?);
    let key = enroll(&root, DISK_KEY)?;
    for (token, slots) in old {
        let removed = run(
            "cryptsetup",
            &["token", "remove", "--token-id", &token, &root],
        )
        .and_then(|()| {
            slots.iter().try_for_each(|slot| {
                run(
                    "cryptsetup",
                    &[
                        "luksKillSlot",
                        "--batch-mode",
                        "--key-file",
                        DISK_KEY,
                        &root,
                        slot,
                    ],
                )
            })
        });
        if let Err(e) = removed {
            eprintln!("innos: the old recovery key couldn't be removed: {e}");
            return Err(
                "The new recovery key was added, but the old one couldn't be removed. Try again."
                    .into(),
            );
        }
    }
    Ok(key)
}

pub fn replace_into(out: &str) -> bool {
    let (ok, reply) = match replace() {
        Ok(key) => (true, json!({ "key": key })),
        Err(error) => (false, json!({ "error": error })),
    };
    write_reply(out, &reply) && ok
}

pub fn write_reply(out: &str, reply: &Value) -> bool {
    if let Some(dir) = Path::new(out).parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::remove_file(out);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(out)
        .and_then(|mut f| f.write_all(reply.to_string().as_bytes()));
    if let Err(e) = &written {
        eprintln!("{out}: {e}");
    }
    written.is_ok()
}

pub fn backing() -> Result<String> {
    let status = output("cryptsetup", &["status", MAPPER])
        .map_err(|_| "This disk isn't encrypted.".to_owned())?;
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_owned()))
    };
    if !field("type:").is_some_and(|t| t.starts_with("LUKS")) {
        return Err("This disk isn't encrypted.".into());
    }
    field("device:").ok_or_else(|| "couldn't find the encrypted partition".into())
}

pub fn dump(root: &str) -> Result<Value> {
    serde_json::from_str(&output(
        "cryptsetup",
        &["luksDump", "--dump-json-metadata", root],
    )?)
    .map_err(|e| e.to_string())
}

fn free_slot(header: &Value) -> Option<u32> {
    let used = header["keyslots"].as_object()?;
    (0..32).find(|n| !used.contains_key(&n.to_string()))
}

pub fn slots(root: &str) -> Vec<String> {
    dump(root)
        .map(|header| {
            recovery_tokens(&header)
                .into_iter()
                .flat_map(|(_, slots)| slots)
                .collect()
        })
        .unwrap_or_default()
}

fn recovery_tokens(header: &Value) -> Vec<(String, Vec<String>)> {
    header["tokens"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, t)| t["type"] == TOKEN || t["type"] == "systemd-recovery")
        .map(|(id, t)| {
            let slots = t["keyslots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect();
            (id.clone(), slots)
        })
        .collect()
}

fn scratch<T>(name: &str, bytes: &[u8], f: impl FnOnce(&str) -> Result<T>) -> Result<T> {
    fs::create_dir_all(SCRATCH).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(SCRATCH, fs::Permissions::from_mode(0o700));
    let path = format!("{SCRATCH}/{name}");
    let _ = fs::remove_file(&path);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|e| e.to_string());
    let result = written.and_then(|()| f(&path));
    let _ = fs::write(&path, vec![0u8; bytes.len()]);
    let _ = fs::remove_file(&path);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_list_is_big_plain_and_unique() {
        let list: Vec<&str> = words().collect();
        assert_eq!(list.len(), 7772);
        assert!(
            list.iter()
                .all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase()))
        );
        let mut sorted = list.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), list.len());
    }

    #[test]
    fn generated_keys_are_eight_known_words() {
        let key = generate().unwrap();
        assert_eq!(key.split('-').count(), COUNT);
        assert_eq!(unknown_word(&key), None);
    }

    #[test]
    fn typed_keys_normalize_to_dashed_lowercase() {
        assert_eq!(
            normalize(" Abacus  ZOOM\ncable-dial,  "),
            "abacus-zoom-cable-dial"
        );
        assert_eq!(normalize("ABCD-efgh"), "abcd-efgh");
    }

    #[test]
    fn typos_are_named_but_old_keys_pass() {
        assert_eq!(unknown_word("abacus-abdomen-abacuss"), Some("abacuss"));
        assert_eq!(
            unknown_word("cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv-cbdefghi-jklnrtuv"),
            None
        );
    }

    #[test]
    fn finds_free_slots_and_recovery_tokens() {
        let header = json!({
            "keyslots": { "0": {}, "1": {}, "3": {} },
            "tokens": {
                "0": { "type": "systemd-tpm2", "keyslots": ["3"] },
                "1": { "type": "innos-recovery", "keyslots": ["1"] },
                "2": { "type": "systemd-recovery", "keyslots": ["4"] }
            }
        });
        assert_eq!(free_slot(&header), Some(2));
        assert_eq!(
            recovery_tokens(&header),
            vec![
                ("1".to_owned(), vec!["1".to_owned()]),
                ("2".to_owned(), vec!["4".to_owned()])
            ]
        );
    }
}
