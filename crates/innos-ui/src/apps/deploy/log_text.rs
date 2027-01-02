use std::ops::Range;

use gpui::{FontStyle, FontWeight, HighlightStyle, UnderlineStyle, px};
use serde_json::{Map, Value};

use crate::{color::Color, theme::Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Basic(u8),
    Exact(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub ink: Option<Ink>,
    pub back: Option<Ink>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

pub type Looks = Vec<(Range<usize>, Look)>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogText {
    pub text: String,
    pub looks: Looks,
    pub severity: Option<Severity>,
}

const DARK: [u32; 16] = [
    0x6b7280, 0xf87171, 0x4ade80, 0xfbbf24, 0x60a5fa, 0xc084fc, 0x22d3ee, 0xe5e7eb, 0x9ca3af, 0xfca5a5, 0x86efac,
    0xfcd34d, 0x93c5fd, 0xd8b4fe, 0x67e8f9, 0xffffff,
];
const LIGHT: [u32; 16] = [
    0x374151, 0xdc2626, 0x15803d, 0xa16207, 0x2563eb, 0x9333ea, 0x0e7490, 0x6b7280, 0x6b7280, 0xef4444, 0x16a34a,
    0xca8a04, 0x3b82f6, 0xa855f7, 0x0891b2, 0x111827,
];

impl Ink {
    fn indexed(n: u8) -> Self {
        match n {
            0..=15 => Self::Basic(n),
            16..=231 => {
                let n = n - 16;
                let part = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Self::Exact(part(n / 36), part(n / 6 % 6), part(n % 6))
            }
            _ => {
                let v = 8 + (n - 232) * 10;
                Self::Exact(v, v, v)
            }
        }
    }

    fn color(self, theme: &Theme) -> Color {
        match self {
            Self::Basic(n) => Color::hex(if theme.dark { DARK } else { LIGHT }[usize::from(n & 15)]),
            Self::Exact(r, g, b) => Color::rgb8(r, g, b),
        }
    }

    fn text(self, theme: &Theme) -> Color {
        match self {
            Self::Basic(0 | 8) => theme.mist,
            Self::Basic(7 | 15) => theme.foreground,
            Self::Basic(_) => self.color(theme),
            Self::Exact(..) => {
                let color = self.color(theme);
                let (l, c, h) = color.oklch();
                match theme.dark {
                    true if l < 0.62 => Color::from_oklch(0.62, c, h),
                    false if l > 0.58 => Color::from_oklch(0.58, c, h),
                    _ => color,
                }
            }
        }
    }
}

impl Look {
    fn after(self, codes: &str) -> Self {
        if codes.starts_with(['?', '<', '=', '>']) {
            return self;
        }
        let codes = codes.replace("::", ":");
        let codes: Vec<u16> = codes.split([';', ':']).map(|c| c.parse().unwrap_or(0)).collect();
        let mut look = self;
        let mut at = 0;
        while at < codes.len() {
            let basic = |from: u16| Some(Ink::Basic((codes[at] - from) as u8));
            match codes[at] {
                0 => look = Self::default(),
                1 => look.bold = true,
                2 => look.dim = true,
                3 => look.italic = true,
                4 => look.underline = true,
                7 => look.inverse = true,
                22 => (look.bold, look.dim) = (false, false),
                23 => look.italic = false,
                24 => look.underline = false,
                27 => look.inverse = false,
                30..=37 => look.ink = basic(30),
                39 => look.ink = None,
                40..=47 => look.back = basic(40),
                49 => look.back = None,
                90..=97 => look.ink = basic(82),
                100..=107 => look.back = basic(92),
                code @ (38 | 48) => {
                    let part = |i: usize| codes.get(at + i).map(|v| (*v).min(255) as u8);
                    let (ink, used) = match part(1) {
                        Some(5) => (part(2).map(Ink::indexed), 2),
                        Some(2) => (part(2).zip(part(3)).zip(part(4)).map(|((r, g), b)| Ink::Exact(r, g, b)), 4),
                        _ => (None, codes.len()),
                    };
                    if ink.is_some() {
                        *(if code == 38 { &mut look.ink } else { &mut look.back }) = ink;
                    }
                    at += used;
                }
                _ => {}
            }
            at += 1;
        }
        look
    }

    pub fn style(self, theme: &Theme) -> HighlightStyle {
        let (mut ink, mut back) = (
            self.ink.map(|ink| if self.back.is_some() { ink.color(theme) } else { ink.text(theme) }),
            self.back.map(|back| back.color(theme)),
        );
        if self.inverse {
            (ink, back) = (Some(back.unwrap_or(theme.card_surface)), Some(ink.unwrap_or(theme.foreground)));
        }
        if self.dim {
            ink = Some(ink.unwrap_or(theme.foreground).mix_oklab(60., back.unwrap_or(theme.card_surface)));
        }
        HighlightStyle {
            color: ink.map(Into::into),
            background_color: back.map(Into::into),
            font_weight: self.bold.then_some(FontWeight::BOLD),
            font_style: self.italic.then_some(FontStyle::Italic),
            underline: self.underline.then(|| UnderlineStyle { thickness: px(1.), ..Default::default() }),
            ..Default::default()
        }
    }
}

fn styled(raw: &str) -> (String, Looks) {
    let (mut text, mut looks) = (String::with_capacity(raw.len()), Looks::new());
    let (mut look, mut from, mut returned) = (Look::default(), 0, false);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                match chars.next() {
                    Some('[') => {
                        let mut codes = String::new();
                        while let Some(c) = chars.next_if(|c| (' '..='?').contains(c)) {
                            codes.push(c);
                        }
                        if chars.next_if(|c| ('@'..='~').contains(c)) == Some('m') {
                            let next = look.after(&codes);
                            if next != look {
                                if look != Look::default() && from < text.len() {
                                    looks.push((from..text.len(), look));
                                }
                                (look, from) = (next, text.len());
                            }
                        }
                    }
                    Some(']' | 'P' | '_' | '^' | 'X') => {
                        while let Some(c) = chars.next() {
                            if c == '\u{7}' {
                                break;
                            }
                            if c == '\u{1b}' {
                                chars.next_if_eq(&'\\');
                                break;
                            }
                        }
                    }
                    Some('(' | ')' | '*' | '+' | '#' | '%') => {
                        chars.next();
                    }
                    _ => {}
                }
                continue;
            }
            '\r' => {
                returned = true;
                continue;
            }
            c if c.is_control() && c != '\t' && c != '\n' => continue,
            _ => {}
        }
        if std::mem::take(&mut returned) {
            text.clear();
            looks.clear();
            from = 0;
        }
        match c {
            '\t' => text.push_str("    "),
            c => text.push(c),
        }
    }
    if look != Look::default() && from < text.len() {
        looks.push((from..text.len(), look));
    }
    (text, looks)
}

fn named(word: &str) -> Option<Severity> {
    Some(match word.to_ascii_lowercase().as_str() {
        "trace" | "trce" | "debug" | "dbug" | "dbg" | "verbose" => Severity::Debug,
        "info" | "information" | "notice" | "log" => Severity::Info,
        "warn" | "warning" | "wrn" => Severity::Warn,
        "error" | "err" | "eror" | "fatal" | "ftl" | "panic" | "critical" | "crit" | "emerg" | "alert" | "severe"
        | "fail" => Severity::Error,
        _ => return None,
    })
}

fn numbered(level: u64) -> Option<Severity> {
    Some(match level {
        0..10 => return None,
        10..30 => Severity::Debug,
        30..40 => Severity::Info,
        40..50 => Severity::Warn,
        _ => Severity::Error,
    })
}

fn severity(text: &str) -> Option<Severity> {
    if text.starts_with("Traceback (most recent call last)")
        || (text.starts_with("thread '") && text.contains("panicked at"))
    {
        return Some(Severity::Error);
    }
    for word in text.split_whitespace().take(24) {
        let level = ["level=", "lvl=", "severity="].iter().find_map(|key| word.strip_prefix(key));
        if let Some(found) = level.and_then(|level| named(level.trim_matches('"'))) {
            return Some(found);
        }
    }
    text.split_whitespace().take(8).find_map(|word| {
        let bare = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let marked = word.starts_with(['[', '<', '(']) || word.ends_with([':', ']']);
        let loud = bare.len() > 2 && bare.chars().all(|c| c.is_ascii_uppercase());
        named(bare).filter(|_| marked || loud)
    })
}

const MESSAGE: [&str; 4] = ["message", "msg", "event", "body"];
const LEVEL: [&str; 5] = ["level", "severity", "lvl", "log.level", "levelname"];
const TIME: [&str; 6] = ["time", "timestamp", "ts", "@timestamp", "datetime", "asctime"];

fn structured(raw: &str) -> Option<LogText> {
    let raw = raw.trim();
    if !raw.starts_with('{') || !raw.ends_with('}') {
        return None;
    }
    let line: Map<String, Value> = serde_json::from_str(raw).ok()?;
    let mut fields: Vec<(String, Value)> = Vec::new();
    for (key, value) in line {
        match value {
            Value::Object(inner) if key == "fields" => fields.extend(inner),
            value => fields.push((key, value)),
        }
    }
    let get = |key: &str| fields.iter().find(|(k, _)| k == key).map(|(_, value)| value);
    let (said, message) = MESSAGE.iter().find_map(|key| Some((*key, get(key)?.as_str()?)))?;
    let (mut text, mut looks) = styled(message);
    let (graded, level) = LEVEL
        .iter()
        .find_map(|key| {
            let found = match get(key)? {
                Value::String(name) => named(name),
                Value::Number(n) => n.as_u64().and_then(numbered),
                _ => None,
            };
            Some((*key, found?))
        })
        .unzip();
    let from = text.len();
    for (key, value) in &fields {
        if key == said || graded == Some(key.as_str()) || TIME.contains(&key.as_str()) {
            continue;
        }
        let value = match value {
            Value::Null => continue,
            Value::String(s) if !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control()) => s.clone(),
            value => value.to_string(),
        };
        text.push_str(&format!("  {key}={value}"));
    }
    if from < text.len() {
        looks.push((from..text.len(), Look { dim: true, ..Look::default() }));
    }
    Some(LogText { text, looks, severity: level })
}

impl LogText {
    pub fn new(raw: &str) -> Self {
        structured(raw).unwrap_or_else(|| {
            let (text, looks) = styled(raw);
            let severity = severity(&text);
            Self { text, looks, severity }
        })
    }

    /// Whether this carries on from the line before it, like the rest of a stack trace.
    pub fn continues(&self) -> bool {
        self.severity.is_none()
            && (self.text.starts_with([' ', '}', ')']) || self.text.starts_with("Caused by") || self.text.starts_with("at "))
    }
}

/// What to look for: every word has to be in a line, and none of the ones after a minus.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Terms {
    want: Vec<String>,
    hide: Vec<String>,
}

impl Terms {
    pub fn new(text: &str) -> Self {
        let mut terms = Self::default();
        for word in text.to_lowercase().split_whitespace() {
            match word.strip_prefix('-') {
                Some("") => {}
                Some(hide) => terms.hide.push(hide.to_owned()),
                None => terms.want.push(word.to_owned()),
            }
        }
        terms
    }

    pub fn is_empty(&self) -> bool {
        self.want.is_empty() && self.hide.is_empty()
    }

    pub fn allow(&self, text: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        let text = text.to_lowercase();
        self.want.iter().all(|word| text.contains(word)) && !self.hide.iter().any(|word| text.contains(word))
    }

    pub fn found(&self, text: &str) -> Vec<Range<usize>> {
        let lower = text.to_lowercase();
        if self.want.is_empty() || lower.len() != text.len() {
            return Vec::new();
        }
        let places = self.want.iter().flat_map(|word| lower.match_indices(word.as_str()));
        let mut found: Vec<Range<usize>> = places
            .map(|(at, word)| at..at + word.len())
            .filter(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
            .collect();
        found.sort_by_key(|r| (r.start, r.end));
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(ink: Ink) -> Look {
        Look { ink: Some(ink), ..Look::default() }
    }

    #[test]
    fn colours_become_looks_and_leave_the_text_clean() {
        let line = LogText::new("\u{1b}[2m12:00\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m ready");
        assert_eq!(line.text, "12:00  INFO ready");
        assert_eq!(line.severity, Some(Severity::Info));
        let dim = Look { dim: true, ..Look::default() };
        assert_eq!(line.looks, [(0..5, dim), (6..11, ink(Ink::Basic(2)))]);
    }

    #[test]
    fn reads_every_kind_of_colour() {
        let look = |codes: &str| Look::default().after(codes);
        assert_eq!(look("91"), ink(Ink::Basic(9)));
        assert_eq!(look("38;5;208"), ink(Ink::Exact(255, 135, 0)));
        assert_eq!(look("38;5;244"), ink(Ink::Exact(128, 128, 128)));
        assert_eq!(look("38;2;1;2;3"), ink(Ink::Exact(1, 2, 3)));
        assert_eq!(look("38:2::1:2:3"), ink(Ink::Exact(1, 2, 3)));
        assert_eq!(look("1;38;5;3;4"), Look { bold: true, underline: true, ..ink(Ink::Basic(3)) });
        assert_eq!(look("1;31;0"), Look::default());
        assert_eq!(look("1;31;"), Look::default());
        assert_eq!(look("38;5"), Look::default());
        assert_eq!(look("?25"), Look::default());
        assert_eq!(ink(Ink::Basic(1)).after(""), Look::default());
    }

    #[test]
    fn other_escapes_and_cut_ones_disappear() {
        assert_eq!(styled("\u{1b}[?25l\u{1b}[2Kdone\u{1b}]0;title\u{7}!\u{1b}(B").0, "done!");
        assert_eq!(styled("\u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{1b}\\").0, "link");
        assert_eq!(styled("cut \u{1b}[38;5").0, "cut ");
        assert_eq!(styled("cut \u{1b}").0, "cut ");
        assert_eq!(styled("a\tb\u{8}").0, "a    b");
        assert_eq!(styled("10%\r\u{1b}[31m100%\r").0, "100%");
    }

    #[test]
    fn json_lines_read_like_sentences() {
        let line = LogText::new(r#"{"level":"warn","ts":1,"msg":"slow query","ms":812,"note":"a b","table":"orders"}"#);
        assert_eq!(line.text, r#"slow query  ms=812  note="a b"  table=orders"#);
        assert_eq!(line.severity, Some(Severity::Warn));
        assert_eq!(LogText::new(r#"{"level":50,"msg":"no"}"#).severity, Some(Severity::Error));
        let nested = r#"{"level":"INFO","fields":{"message":"up","port":80},"target":"api"}"#;
        assert_eq!(LogText::new(nested).text, "up  port=80  target=api");
        assert_eq!(LogText::new(r#"{"count":3}"#).text, r#"{"count":3}"#);
        assert_eq!(LogText::new("{not json}").text, "{not json}");
    }

    #[test]
    fn finds_how_bad_a_line_is() {
        let of = |text: &str| LogText::new(text).severity;
        assert_eq!(of("2026-12-30 10:00:00 UTC [12] ERROR:  relation is missing"), Some(Severity::Error));
        assert_eq!(of("2026-12-30 10:00:00 UTC [12] LOG:  checkpoint starting"), Some(Severity::Info));
        assert_eq!(of("time=x level=warning msg=\"disk\""), Some(Severity::Warn));
        assert_eq!(of("[error] upstream timed out"), Some(Severity::Error));
        assert_eq!(of("thread 'main' panicked at src/main.rs:1:1:"), Some(Severity::Error));
        assert_eq!(of("finished with no error at all"), None);
        assert_eq!(of("GET /info 200"), None);
        assert!(LogText::new("    at handler (api.js:3:1)").continues());
        assert!(!LogText::new("listening on 8080").continues());
    }

    #[test]
    fn terms_find_and_hide() {
        let terms = Terms::new("GET -health");
        assert!(terms.allow("get /orders"));
        assert!(!terms.allow("GET /health"));
        assert!(!terms.allow("POST /orders"));
        assert_eq!(terms.found("GET /get"), [0..3, 5..8]);
        assert!(Terms::new(" - ").is_empty());
    }
}
