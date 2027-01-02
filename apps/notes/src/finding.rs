use std::collections::HashMap;

use crate::{
    display_title, encode,
    innos::os::search::{self, Item},
    store::{self, name_of, parent, title_of},
};

const BATCH: usize = 50;
const SEARCHED: usize = 32 * 1024;

/// What to add and what to remove, from what's there now and what was added before.
fn changes(
    now: Vec<(String, i64)>,
    added: Vec<(String, i64)>,
) -> (Vec<(String, i64)>, Vec<String>) {
    let mut added: HashMap<String, i64> = added.into_iter().collect();
    let changed = now
        .into_iter()
        .filter(|(path, modified)| added.remove(path) != Some(*modified))
        .collect();
    (changed, added.into_keys().collect())
}

pub fn catch_up() -> Result<(), String> {
    let now = match store::paths() {
        Err(error) if error == "file_not_found" => vec![],
        found => found?,
    };
    let now = now
        .into_iter()
        .map(|(path, _, modified)| (path, modified))
        .collect();
    let added = search::added()?
        .into_iter()
        .map(|a| (a.id, a.modified))
        .collect();
    let (mut changed, gone) = changes(now, added);
    if !gone.is_empty() {
        search::remove(&gone)?;
    }
    changed.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    for batch in changed.chunks(BATCH) {
        let items: Vec<Item> = batch
            .iter()
            .filter_map(|(path, modified)| {
                let text = store::read(path).ok()?;
                Some(Item {
                    id: path.clone(),
                    title: display_title(title_of(name_of(path))?),
                    detail: Some(store::preview_of(&text))
                        .filter(|preview| !preview.is_empty())
                        .or_else(|| parent(path).map(str::to_owned)),
                    text: Some(text[..text.floor_char_boundary(SEARCHED)].to_owned()),
                    route: format!("/note/{}", encode(path)),
                    file: Some(path.clone()),
                    modified: *modified,
                })
            })
            .collect();
        search::add(&items)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed_is_added_again() {
        let list = |notes: &[(&str, i64)]| {
            notes
                .iter()
                .map(|(path, at)| ((*path).to_owned(), *at))
                .collect::<Vec<_>>()
        };
        let (changed, gone) = changes(
            list(&[("same.md", 1), ("edited.md", 5), ("new.md", 3)]),
            list(&[("same.md", 1), ("edited.md", 2), ("gone.md", 4)]),
        );
        assert_eq!(changed, list(&[("edited.md", 5), ("new.md", 3)]));
        assert_eq!(gone, ["gone.md"]);
    }
}
