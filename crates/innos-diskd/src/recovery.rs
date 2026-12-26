use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::run::{Result, input, output, run};

const WORDS: &str = include_str!("words.txt");
const COUNT: usize = 8;
const TOKEN: &str = "innos-recovery";
const MAPPER: &str = "innos-root";
const SCRATCH: &str = "/run/innos-recovery";
const USED: &str = "/run/innos/recovery-key-used";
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

/// Adds a new key next to the old one, which keeps working until [`confirm`] is given the ID.
fn offer(root: &str, unlock: &str) -> Result<(String, String)> {
    let header = dump(root)?;
    let (waiting, settled): (Vec<_>, Vec<_>) = recovery_tokens(&header)
        .into_iter()
        .partition(|(token, _)| {
            let token = &header["tokens"][token];
            token["pending"].is_string() && token["used"] != true
        });
    if !settled.is_empty() {
        remove(root, unlock, waiting)?;
    }
    let key = generate()?;
    let id = random_id()?;
    add_key(
        root,
        unlock,
        key.as_bytes(),
        &[],
        |slot| json!({ "type": TOKEN, "keyslots": [slot], "pending": id }),
    )?;
    Ok((id, key))
}

fn confirm(root: &str, unlock: &str, id: &str) -> Result<()> {
    let header = dump(root)?;
    let (kept, old): (Vec<_>, Vec<_>) = recovery_tokens(&header)
        .into_iter()
        .partition(|(token, _)| header["tokens"][token]["pending"] == id);
    let (token, slots) = kept
        .first()
        .ok_or("A newer recovery key was made. Restart and write that one down instead.")?;
    remove(root, unlock, old)?;
    swap(root, token, &json!({ "type": TOKEN, "keyslots": slots }))
}

fn remove(root: &str, unlock: &str, old: Vec<(String, Vec<String>)>) -> Result<()> {
    for (token, slots) in old {
        for slot in slots {
            run(
                "cryptsetup",
                &[
                    "luksKillSlot",
                    "--batch-mode",
                    "--key-file",
                    unlock,
                    root,
                    &slot,
                ],
            )?;
        }
        remove_token(root, &token)?;
    }
    Ok(())
}

fn remove_token(root: &str, token: &str) -> Result<()> {
    run(
        "cryptsetup",
        &["token", "remove", "--token-id", token, root],
    )
}

fn swap(root: &str, old: &str, token: &Value) -> Result<()> {
    import(root, token)?;
    remove_token(root, old)
}

fn random_id() -> Result<String> {
    let mut bytes = [0u8; 8];
    fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .map_err(|e| e.to_string())?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
}

/// Notes on the disk that a key was used, so it's replaced even if that has to wait for a later start.
pub fn mark_used(root: &str, slot: &str) {
    let marked = dump(root).and_then(|header| {
        let found = recovery_tokens(&header)
            .into_iter()
            .find(|(_, slots)| slots.iter().any(|s| s == slot));
        let Some((id, _)) = found else { return Ok(()) };
        let mut token = header["tokens"][&id].clone();
        if token["used"] == true {
            return Ok(());
        }
        token["used"] = true.into();
        swap(root, &id, &token)
    });
    if let Err(e) = marked {
        eprintln!("innos: couldn't note that the recovery key was used: {e}");
    }
}

pub fn mark_used_key(root: &str, key: &str) {
    let opens = |slot: &String| {
        let args = [
            "open",
            "--type",
            "luks",
            "--test-passphrase",
            "--key-file=-",
            "--key-slot",
            slot,
            root,
        ];
        input("cryptsetup", &args, key).is_ok()
    };
    if let Some(slot) = slots(root).into_iter().find(opens) {
        mark_used(root, &slot);
    }
}

fn used(header: &Value) -> bool {
    recovery_tokens(header)
        .iter()
        .any(|(id, _)| header["tokens"][id]["used"] == true)
}

/// Tells the running system when a used key is still waiting to be replaced.
pub fn announce_used(root: &str) {
    if dump(root).is_ok_and(|header| used(&header)) {
        let _ = fs::create_dir_all("/run/innos");
        let _ = fs::write(USED, "");
    }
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

fn replace(root: &str, unlock: &str) -> Result<String> {
    let old = recovery_tokens(&dump(root)?);
    let key = enroll(root, unlock)?;
    remove(root, unlock, old).map_err(|e| {
        eprintln!("innos: the old recovery key couldn't be removed: {e}");
        "The new recovery key was added, but the old one couldn't be removed. Try again."
    })?;
    Ok(key)
}

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
enum Step {
    Replace,
    Offer,
    Confirm { id: String },
}

fn step(request: Option<&str>) -> Result<Step> {
    let Some(path) = request else {
        return Ok(Step::Replace);
    };
    let read = fs::read(path);
    let _ = fs::remove_file(path);
    match read {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Step::Replace),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

fn change(step: Step) -> Result<Value> {
    let root = backing()?;
    if !Path::new(DISK_KEY).exists() {
        return Err("This computer was installed before recovery keys could be replaced. Reinstall innaticalOS to get this.".into());
    }
    let reply = match step {
        Step::Replace => json!({ "key": replace(&root, DISK_KEY)? }),
        Step::Offer => {
            let (id, key) = offer(&root, DISK_KEY)?;
            return Ok(json!({ "id": id, "key": key }));
        }
        Step::Confirm { id } => {
            confirm(&root, DISK_KEY, &id)?;
            json!({ "ok": true })
        }
    };
    let _ = fs::remove_file(USED);
    Ok(reply)
}

pub fn change_into(out: &str, request: Option<&str>) -> bool {
    let (ok, reply) = match step(request).and_then(change) {
        Ok(reply) => (true, reply),
        Err(error) => {
            eprintln!("innos: {error}");
            (false, json!({ "error": error }))
        }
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
    #[ignore = "needs cryptsetup and root"]
    fn a_used_key_works_until_the_new_one_is_confirmed() {
        let dir = std::env::temp_dir().join(format!("innos-recovery-{}", random_id().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let (disk, unlock) = (path("disk"), path("key"));
        fs::write(&unlock, "disk key").unwrap();
        fs::File::create(&disk).unwrap().set_len(64 << 20).unwrap();
        run("cryptsetup", &["luksFormat", "--batch-mode", "--type", "luks2", "--key-file", &unlock, &disk]).unwrap();
        let works = |key: &str| {
            input("cryptsetup", &["open", "--test-passphrase", "--key-file=-", &disk], key).is_ok()
        };
        let is_used = || used(&dump(&disk).unwrap());

        let first = enroll(&disk, &unlock).unwrap();
        assert!(!is_used());
        mark_used_key(&disk, "not the key");
        assert!(!is_used());
        mark_used_key(&disk, &first);
        mark_used_key(&disk, &first);
        assert!(is_used() && works(&first));
        assert_eq!(slots(&disk).len(), 1);

        let (skipped_id, skipped) = offer(&disk, &unlock).unwrap();
        assert!(works(&first) && works(&skipped) && is_used());
        let (id, second) = offer(&disk, &unlock).unwrap();
        assert!(works(&first) && !works(&skipped) && works(&second));
        assert!(confirm(&disk, &unlock, &skipped_id).is_err());
        assert!(works(&first) && works(&second));

        confirm(&disk, &unlock, &id).unwrap();
        assert!(!works(&first) && works(&second) && !is_used());
        assert_eq!(slots(&disk).len(), 1);

        let (_, unsaved) = offer(&disk, &unlock).unwrap();
        mark_used_key(&disk, &unsaved);
        let third = replace(&disk, &unlock).unwrap();
        assert!(!works(&second) && !works(&unsaved) && works(&third) && works("disk key"));
        assert_eq!(slots(&disk).len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replaces_right_away_unless_asked_otherwise() {
        assert!(matches!(step(None), Ok(Step::Replace)));
        assert!(matches!(step(Some("/nonexistent/request")), Ok(Step::Replace)));
        let path = std::env::temp_dir().join(format!("innos-step-{}", random_id().unwrap()));
        let path = path.to_str().unwrap();
        fs::write(path, r#"{"step":"confirm","id":"7"}"#).unwrap();
        assert!(matches!(step(Some(path)), Ok(Step::Confirm { id }) if id == "7"));
        assert!(!Path::new(path).exists());
        fs::write(path, "{").unwrap();
        assert!(step(Some(path)).is_err());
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
