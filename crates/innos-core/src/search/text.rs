/// Chinese and Japanese are written without spaces, so each character counts as a word.
fn alone(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c as u32, 0x300..=0x36F)
}

pub fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        if in_word(c) && !alone(c) {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        if alone(c) {
            out.push(c.to_string());
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// The words inside one like `MyReport2024`.
fn inner(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut out = vec![String::new()];
    for (i, &c) in chars.iter().enumerate() {
        let before = i.checked_sub(1).map(|i| chars[i]);
        let starts = before.is_some_and(|b| {
            b.is_lowercase() && c.is_uppercase()
                || b.is_numeric() != c.is_numeric()
                || b.is_uppercase() && c.is_uppercase() && chars.get(i + 1).is_some_and(|n| n.is_lowercase())
        });
        if starts {
            out.push(String::new());
        }
        out.last_mut().expect("there's always a word").push(c);
    }
    out
}

pub fn all_words(name: &str) -> String {
    let whole = words(name);
    let parts: Vec<String> = whole.iter().map(|w| inner(w)).filter(|parts| parts.len() > 1).flatten().collect();
    whole.into_iter().chain(parts).collect::<Vec<_>>().join(" ")
}

/// An FTS5 query for files with every word in their name or their folder's, and at least one in their own.
pub fn matching(words: &[String]) -> String {
    let all: Vec<String> = words.iter().map(|w| format!("\"{w}\"*")).collect();
    let name: Vec<String> = all.iter().map(|w| format!("name : {w}")).collect();
    if let [only] = name.as_slice() {
        return only.clone();
    }
    format!("({}) AND ({})", all.join(" AND "), name.join(" OR "))
}

/// How well a name fits what was typed, which is already in lowercase.
pub fn score(name: &str, typed: &str, typed_words: &[String]) -> i32 {
    let name = name.to_lowercase();
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
    if name == typed || stem == typed {
        return 100;
    }
    if name.starts_with(typed) {
        return 80;
    }
    let inside = words(&name);
    let fits = typed_words.iter().all(|typed| inside.iter().any(|word| word.starts_with(typed.as_str())));
    if fits { 60 } else { 40 }
}
