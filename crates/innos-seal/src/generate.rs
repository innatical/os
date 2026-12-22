#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub length: usize,
    pub uppercase: bool,
    pub digits: bool,
    pub symbols: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            length: 20,
            uppercase: true,
            digits: true,
            symbols: true,
        }
    }
}

const LOWER: &str = "abcdefghijkmnopqrstuvwxyz";
const UPPER: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ";
const DIGITS: &str = "23456789";
const SYMBOLS: &str = "!#$%&*+-=?@^_";

pub fn password(options: Options) -> crate::Result<String> {
    let mut sets = vec![LOWER];
    if options.uppercase {
        sets.push(UPPER);
    }
    if options.digits {
        sets.push(DIGITS);
    }
    if options.symbols {
        sets.push(SYMBOLS);
    }
    let length = options.length.clamp(sets.len().max(8), 128);
    let all: Vec<char> = sets.concat().chars().collect();
    loop {
        let mut out = String::with_capacity(length);
        for _ in 0..length {
            out.push(all[pick(all.len())?]);
        }
        if sets.iter().all(|set| out.chars().any(|c| set.contains(c))) {
            return Ok(out);
        }
    }
}

fn pick(len: usize) -> crate::Result<usize> {
    let len = len as u32;
    let limit = u32::MAX - u32::MAX % len;
    loop {
        let value = u32::from_le_bytes(crate::random()?);
        if value < limit {
            return Ok((value % len) as usize);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_every_chosen_kind() {
        let made = password(Options::default()).unwrap();
        assert_eq!(made.chars().count(), 20);
        assert!(made.chars().any(|c| SYMBOLS.contains(c)));
        let plain = password(Options {
            length: 3,
            uppercase: false,
            digits: false,
            symbols: false,
        })
        .unwrap();
        assert_eq!(plain.len(), 8);
        assert!(plain.chars().all(|c| LOWER.contains(c)));
    }
}
