#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Escape,
    Backspace,
    Delete,
    Clear,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// Turns what a Linux console sends for each key press back into keys.
#[derive(Default)]
pub struct Decoder {
    partial: Vec<u8>,
}

impl Decoder {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Key> {
        self.partial.extend_from_slice(bytes);
        let input = std::mem::take(&mut self.partial);
        let mut keys = Vec::new();
        let mut rest = &input[..];
        while let Some(&first) = rest.first() {
            let used = match first {
                0x1b => {
                    let (key, used) = escape(rest);
                    keys.extend(key);
                    used
                }
                b'\r' | b'\n' => {
                    keys.push(Key::Enter);
                    1
                }
                b'\t' => {
                    keys.push(Key::Tab);
                    1
                }
                0x08 | 0x7f => {
                    keys.push(Key::Backspace);
                    1
                }
                0x15 => {
                    keys.push(Key::Clear);
                    1
                }
                0..0x20 => 1,
                _ => {
                    let len = match first {
                        0xf0.. => 4,
                        0xe0.. => 3,
                        0xc0.. => 2,
                        _ => 1,
                    };
                    if rest.len() < len && rest.iter().skip(1).all(|b| b & 0xc0 == 0x80) {
                        self.partial = rest.to_vec();
                        break;
                    }
                    match std::str::from_utf8(&rest[..len.min(rest.len())]) {
                        Ok(text) => {
                            keys.extend(text.chars().filter(|c| !c.is_control()).map(Key::Char));
                            len
                        }
                        Err(_) => 1,
                    }
                }
            };
            rest = &rest[used..];
        }
        keys
    }
}

fn escape(input: &[u8]) -> (Option<Key>, usize) {
    match input.get(1) {
        None => (Some(Key::Escape), 1),
        Some(b'\t') => (Some(Key::BackTab), 2),
        Some(b'[') => {
            if input.get(2) == Some(&b'[') {
                return (None, input.len().min(4));
            }
            let Some(end) = input[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                return (None, input.len());
            };
            let key = match (input[2 + end], &input[2..2 + end]) {
                (b'A', _) => Some(Key::Up),
                (b'B', _) => Some(Key::Down),
                (b'C', _) => Some(Key::Right),
                (b'D', _) => Some(Key::Left),
                (b'H', _) | (b'~', b"1") => Some(Key::Home),
                (b'F', _) | (b'~', b"4") => Some(Key::End),
                (b'Z', _) => Some(Key::BackTab),
                (b'~', b"3") => Some(Key::Delete),
                _ => None,
            };
            (key, end + 3)
        }
        Some(0x1b) => (Some(Key::Escape), 1),
        Some(_) => (None, 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_console_sends() {
        let mut decoder = Decoder::default();
        assert_eq!(decoder.feed("aé я".as_bytes()), "aé я".chars().map(Key::Char).collect::<Vec<_>>());
        assert_eq!(decoder.feed(b"\x1b[A\x1b[3~\x1b\t\t\r\x7f"), [Key::Up, Key::Delete, Key::BackTab, Key::Tab, Key::Enter, Key::Backspace]);
        assert_eq!(decoder.feed(b"\x1b"), [Key::Escape]);
        assert_eq!(decoder.feed(b"\x1b[[Ax"), [Key::Char('x')]);
        assert_eq!(decoder.feed(b"\x03\x1b[5~b"), [Key::Char('b')]);
    }

    #[test]
    fn waits_for_the_rest_of_a_letter() {
        let mut decoder = Decoder::default();
        assert_eq!(decoder.feed(&[0xc3]), []);
        assert_eq!(decoder.feed(&[0xa9, b'x']), [Key::Char('é'), Key::Char('x')]);
        assert_eq!(decoder.feed(&[0xff, b'y']), [Key::Char('y')]);
    }
}
