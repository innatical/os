const WORDS: &str = include_str!("../../innos-diskd/src/words.txt");
pub const COUNT: usize = 8;
pub const LONGEST: usize = 12;

/// Keys from before the word list are 8 groups of 8 of these letters.
fn old_group(typed: &str) -> bool {
    typed.len() <= 8 && typed.chars().all(|c| "cbdefghijklnrtuv".contains(c))
}

pub fn known(word: &str) -> bool {
    (word.len() == 8 && old_group(word)) || WORDS.lines().any(|known| known == word)
}

/// Whether more letters could still make it a word.
pub fn possible(typed: &str) -> bool {
    old_group(typed) || WORDS.lines().any(|word| word.starts_with(typed))
}

/// The only word that starts with what's typed.
pub fn completion(typed: &str) -> Option<&'static str> {
    if typed.is_empty() || known(typed) {
        return None;
    }
    let mut found = WORDS.lines().filter(|word| word.starts_with(typed));
    found.next().filter(|_| found.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_only_when_one_word_is_left() {
        assert_eq!(completion(""), None);
        assert_eq!(completion("a"), None);
        assert_eq!(completion("wrongdo"), Some("wrongdoer"));
        assert_eq!(completion("wrongdoer"), None);
        assert_eq!(completion("wrongx"), None);
    }

    #[test]
    fn tells_words_from_typos() {
        assert!(known("wrongly") && !known("wrongl"));
        assert!(possible("wrongl") && !possible("wrongx"));
        assert!(known("cbdefghi") && possible("cbdefg") && !known("cbdefg"));
    }

    #[test]
    fn every_word_fits_its_field() {
        assert!(WORDS.lines().all(|word| word.len() <= LONGEST));
    }
}
