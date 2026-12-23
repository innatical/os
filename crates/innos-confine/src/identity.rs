//! Which app a program is, which decides what it may do and which files are its own. Someone who
//! vouches for it gives it an ID that lasts across versions. Otherwise it's known by its contents.

use std::{
    fs::{self, File},
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use innos_desktop_protocol::Publisher;
use serde::{Deserialize, Serialize};

use crate::{
    desktop::Desktop,
    grants::Records,
    publisher::{self, Verdict},
    store::Program,
};

const KEYS: &str = "/var/lib/innos/publishers";
/// How long before a publisher who didn't vouch for a file is asked again.
const AGAIN: u64 = 7 * 24 * 60 * 60;

pub struct Identity {
    pub id: String,
    pub publisher: Option<Publisher>,
}

/// What a publisher said about one program, kept next to it.
#[derive(Serialize, Deserialize)]
struct Told {
    id: Option<String>,
    publisher: Option<Publisher>,
    asked: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

fn write(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let new = path.with_extension(format!("new-{}", std::process::id()));
    fs::write(&new, serde_json::to_vec(value)?)?;
    fs::rename(new, path)
}

fn known_keys(id: &str) -> io::Result<Vec<String>> {
    match fs::read(Path::new(KEYS).join(format!("{id}.json"))) {
        Ok(keys) => Ok(serde_json::from_slice(&keys)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn told(program: &Program, records: &Records) -> io::Result<Option<Told>> {
    let path = program.path.with_file_name("publisher.json");
    let before = fs::read(&path)
        .ok()
        .and_then(|told| serde_json::from_slice::<Told>(&told).ok());
    if let Some(told) = before
        && (told.id.is_some() || now().saturating_sub(told.asked) < AGAIN)
    {
        return Ok(Some(told));
    }
    let file = File::open(&program.path)?;
    let Some(claim) = publisher::claim(&file) else {
        return Ok(None);
    };
    let size = file.metadata()?.len();
    // Unreadable keys can't be told from none, so they count as ones nobody can sign with.
    let known = |id: &str| known_keys(id).unwrap_or_else(|_| vec![String::new()]);
    let verdict = match publisher::ask(&claim, &program.sha256, size, known, publisher::fetch) {
        Ok(verdict) => verdict,
        Err(error) => {
            eprintln!("innos-confine: asking {claim} about an app: {error}");
            // Started as something else, it would seem to have lost its files and permissions.
            if records.has_publisher(&claim.to_string())? {
                return Err(io::Error::other(format!(
                    "this is a new version, and {claim} couldn't be reached to check it. Try again when you're online"
                )));
            }
            return Ok(None);
        }
    };
    let (id, publisher) = match verdict {
        Verdict::Theirs { id, name, keys } => {
            if !keys.is_empty() {
                fs::create_dir_all(KEYS)?;
                write(&Path::new(KEYS).join(format!("{id}.json")), &keys)?;
            }
            let vouched = true;
            (Some(id), Some(Publisher { name, vouched }))
        }
        Verdict::NotTheirs => {
            let (name, vouched) = (claim.to_string(), false);
            (None, Some(Publisher { name, vouched }))
        }
        Verdict::Silent => (None, None),
    };
    let told = Told {
        id,
        publisher,
        asked: now(),
    };
    write(&path, &told)?;
    Ok(Some(told))
}

pub fn of(
    program: &Program,
    name: &str,
    records: &Records,
    desktop: Option<&mut Desktop>,
) -> io::Result<Identity> {
    let contents = format!("x-{}", &program.sha256[..40]);
    let told = told(program, records)?;
    let (id, publisher) = told.map_or((None, None), |t| (t.id, t.publisher));
    let id = id.unwrap_or_else(|| contents.clone());
    if !records.is_new(&id)? {
        return Ok(Identity { id, publisher });
    }
    if id != contents && !records.is_new(&contents)? {
        records.hand_over(&contents, &id)?;
    } else if let Some(desktop) = desktop
        && let Some(older) = records.similar(name)?
    {
        match desktop.same(&older.name) {
            Some(true) => records.hand_over(&older.id, &id)?,
            Some(false) => {}
            None => return Err(io::Error::other("it needs an answer first")),
        }
    }
    Ok(Identity { id, publisher })
}
