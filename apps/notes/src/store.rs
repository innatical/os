use std::collections::{HashMap, HashSet};

use crate::innos::os::{
    files::{self, Entry},
    identity,
    storage::{self, Value},
};

pub const EXTENSION: &str = ".md";
pub const UNTITLED: &str = "Untitled";
const MAX_TITLE: usize = 80;
const MAX_PREVIEW: usize = 140;

pub struct Note {
    pub path: String,
    pub title: String,
    pub folder: Option<String>,
    pub modified: i64,
    pub pinned: bool,
    pub preview: String,
}

pub fn setup() -> Result<(), String> {
    storage::execute(
        "CREATE TABLE IF NOT EXISTS pins (
            person TEXT NOT NULL,
            path TEXT NOT NULL,
            PRIMARY KEY (person, path)
        )",
        &[],
    )?;
    storage::execute(
        "CREATE TABLE IF NOT EXISTS previews (
            person TEXT NOT NULL,
            path TEXT NOT NULL,
            modified INTEGER NOT NULL,
            preview TEXT NOT NULL,
            PRIMARY KEY (person, path)
        )",
        &[],
    )?;
    Ok(())
}

fn person() -> Value {
    Value::Text(identity::current().map(|p| p.id).unwrap_or_default())
}

fn text(value: &Value) -> Option<&str> {
    match value {
        Value::Text(text) => Some(text),
        _ => None,
    }
}

pub fn title_of(name: &str) -> Option<&str> {
    name.strip_suffix(EXTENSION).filter(|t| !t.is_empty())
}

pub fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

pub fn join(folder: Option<&str>, name: &str) -> String {
    match folder {
        Some(folder) => format!("{folder}/{name}"),
        None => name.to_owned(),
    }
}

fn visible(entry: &Entry) -> bool {
    !entry.name.starts_with('.')
}

pub fn folders() -> Result<Vec<String>, String> {
    let mut names: Vec<String> = files::list("")?
        .into_iter()
        .filter(|e| e.folder && visible(e))
        .map(|e| e.name)
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    Ok(names)
}

fn entries(folder: Option<&str>) -> Result<Vec<(String, Option<String>, i64)>, String> {
    Ok(files::list(folder.unwrap_or(""))?
        .into_iter()
        .filter(|e| !e.folder && visible(e) && title_of(&e.name).is_some())
        .map(|e| (join(folder, &e.name), folder.map(str::to_owned), e.modified))
        .collect())
}

pub fn pins() -> Result<HashSet<String>, String> {
    let rows = storage::query("SELECT path FROM pins WHERE person = ?", &[person()])?;
    Ok(rows
        .rows
        .iter()
        .filter_map(|row| row.first().and_then(text).map(str::to_owned))
        .collect())
}

pub fn pin(path: &str, on: bool) -> Result<(), String> {
    let sql = if on {
        "INSERT OR IGNORE INTO pins (person, path) VALUES (?, ?)"
    } else {
        "DELETE FROM pins WHERE person = ? AND path = ?"
    };
    storage::execute(sql, &[person(), Value::Text(path.into())]).map(drop)
}

pub fn moved(from: &str, to: &str) -> Result<(), String> {
    for table in ["pins", "previews"] {
        storage::execute(
            &format!("UPDATE OR REPLACE {table} SET path = ? WHERE person = ? AND path = ?"),
            &[Value::Text(to.into()), person(), Value::Text(from.into())],
        )?;
    }
    Ok(())
}

pub fn forget(path: &str) -> Result<(), String> {
    for table in ["pins", "previews"] {
        storage::execute(
            &format!("DELETE FROM {table} WHERE person = ? AND path = ?"),
            &[person(), Value::Text(path.into())],
        )?;
    }
    Ok(())
}

fn cached_previews() -> Result<HashMap<String, (i64, String)>, String> {
    let rows = storage::query(
        "SELECT path, modified, preview FROM previews WHERE person = ?",
        &[person()],
    )?;
    Ok(rows
        .rows
        .iter()
        .filter_map(|row| match row.as_slice() {
            [
                Value::Text(path),
                Value::Integer(modified),
                Value::Text(preview),
            ] => Some((path.clone(), (*modified, preview.clone()))),
            _ => None,
        })
        .collect())
}

fn remember_preview(path: &str, modified: i64, preview: &str) -> Result<(), String> {
    storage::execute(
        "INSERT OR REPLACE INTO previews (person, path, modified, preview) VALUES (?, ?, ?, ?)",
        &[
            person(),
            Value::Text(path.into()),
            Value::Integer(modified),
            Value::Text(preview.into()),
        ],
    )
    .map(drop)
}

pub fn read(path: &str) -> Result<String, String> {
    files::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn plain(line: &str) -> String {
    let line = line.trim();
    let line = line.trim_start_matches(['#', '>', ' ']);
    let line = ["- [ ] ", "- [x] ", "- [X] ", "- ", "* ", "+ "]
        .iter()
        .find_map(|marker| line.strip_prefix(marker))
        .unwrap_or(line);
    line.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim()
        .to_owned()
}

pub fn preview_of(text: &str) -> String {
    let mut lines = text.lines().map(plain).filter(|l| !l.is_empty());
    lines.next();
    let rest: Vec<String> = lines.take(3).collect();
    rest.join(" ").chars().take(MAX_PREVIEW).collect()
}

/// Every note's path, folder and modified time.
pub fn paths() -> Result<Vec<(String, Option<String>, i64)>, String> {
    let mut found = entries(None)?;
    for name in folders()? {
        found.extend(entries(Some(&name))?);
    }
    Ok(found)
}

pub fn notes(folder: Option<&str>) -> Result<Vec<Note>, String> {
    let found = match folder {
        None => paths()?,
        folder => entries(folder)?,
    };
    let pins = pins()?;
    let mut cache = cached_previews()?;
    let mut notes = Vec::with_capacity(found.len());
    for (path, folder, modified) in found {
        let preview = match cache.remove(&path) {
            Some((at, preview)) if at == modified => preview,
            _ => {
                let preview = read(&path).map(|t| preview_of(&t)).unwrap_or_default();
                remember_preview(&path, modified, &preview)?;
                preview
            }
        };
        notes.push(Note {
            title: title_of(name_of(&path)).unwrap_or_default().to_owned(),
            pinned: pins.contains(&path),
            path,
            folder,
            modified,
            preview,
        });
    }
    notes.sort_by_key(|note| std::cmp::Reverse(note.modified));
    Ok(notes)
}

pub fn free_name(
    folder: Option<&str>,
    title: &str,
    current: Option<&str>,
) -> Result<String, String> {
    for n in 1.. {
        let name = match n {
            1 => format!("{title}{EXTENSION}"),
            _ => format!("{title} {n}{EXTENSION}"),
        };
        let path = join(folder, &name);
        if Some(path.as_str()) == current || files::stat(&path)?.is_none() {
            return Ok(path);
        }
    }
    unreachable!()
}

pub fn wanted_title(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_start_matches('#').trim();
    let clean: String = line
        .chars()
        .map(|c| if c == '/' || c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.trim().trim_start_matches('.').trim();
    let title: String = clean.chars().take(MAX_TITLE).collect();
    let title = title.trim_end().to_owned();
    (!title.is_empty()).then_some(title)
}

pub fn is_numbered(current: Option<&str>, title: &str) -> bool {
    current
        .and_then(|c| c.strip_prefix(title))
        .and_then(|rest| rest.strip_prefix(' '))
        .is_some_and(|n| n.parse::<u32>().is_ok_and(|n| n > 1))
}

pub fn create(folder: Option<&str>) -> Result<String, String> {
    let path = free_name(folder, UNTITLED, None)?;
    files::write(&path, &[], None)?;
    Ok(path)
}

pub fn save(path: &str, text: &str, seen: Option<i64>) -> Result<String, String> {
    match files::write(path, text.as_bytes(), seen) {
        Ok(_) => {}
        Err(error) if error == "file_changed" => {
            let title = wanted_title(text).unwrap_or_else(|| UNTITLED.into());
            let copy = free_name(parent(path), &title, None)?;
            files::write(&copy, text.as_bytes(), None)?;
            return Ok(copy);
        }
        Err(error) => return Err(error),
    }
    let title = wanted_title(text);
    let current = title_of(name_of(path));
    match title.as_deref() {
        Some(title) if Some(title) != current && !is_numbered(current, title) => {
            let to = free_name(parent(path), title, Some(path))?;
            if to != path && files::rename(path, &to).is_ok() {
                moved(path, &to)?;
                return Ok(to);
            }
            Ok(path.to_owned())
        }
        _ => Ok(path.to_owned()),
    }
}

pub fn create_folder(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err("A folder name can't be empty, start with a dot, or contain a slash.".into());
    }
    match files::create_folder(name) {
        Ok(()) => Ok(name.to_owned()),
        Err(error) if error == "file_exists" => {
            Err(format!("There's already a folder called {name}."))
        }
        Err(error) => Err(error),
    }
}

pub fn move_note(path: &str, folder: Option<&str>) -> Result<String, String> {
    let title = title_of(name_of(path)).unwrap_or(UNTITLED);
    let to = free_name(folder, title, None)?;
    files::rename(path, &to)?;
    moved(path, &to)?;
    Ok(to)
}

pub fn trash(path: &str) -> Result<(), String> {
    files::trash(path)?;
    forget(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_come_from_the_first_line() {
        assert_eq!(
            wanted_title("# Groceries\n- milk").as_deref(),
            Some("Groceries")
        );
        assert_eq!(
            wanted_title("\n\n  Plans / ideas  ").as_deref(),
            Some("Plans   ideas")
        );
        assert_eq!(wanted_title("...hidden").as_deref(), Some("hidden"));
        assert_eq!(wanted_title("   \n#  "), None);
    }

    #[test]
    fn previews_skip_the_title_and_markup() {
        assert_eq!(
            preview_of("# Groceries\n\n- [ ] **milk**\n- eggs\n"),
            "milk eggs"
        );
        assert_eq!(preview_of("Just a title"), "");
    }

    #[test]
    fn numbered_names_stay_put() {
        assert!(is_numbered(Some("Untitled 2"), "Untitled"));
        assert!(!is_numbered(Some("Untitled"), "Untitled"));
        assert!(!is_numbered(Some("Untitled x"), "Untitled"));
    }
}
