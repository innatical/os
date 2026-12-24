use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Style {
    pub strong: bool,
    pub emphasis: bool,
    pub code: bool,
    pub link: bool,
    pub key: bool,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Rich {
    pub text: String,
    pub spans: Vec<(Range<usize>, Style)>,
    pub links: Vec<(Range<usize>, String)>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Block {
    Heading { large: bool, text: Rich, slug: String },
    Paragraph(Rich),
    List { first: Option<u64>, items: Vec<Vec<Block>> },
    Code(String),
    Picture { file: String, about: String },
    Table { head: Vec<Rich>, rows: Vec<Vec<Rich>> },
}

pub struct Document {
    pub title: String,
    pub blocks: Vec<Block>,
}

#[derive(Default)]
struct Reader {
    rich: Rich,
    style: Style,
    link: Option<(usize, String)>,
    picture: Option<String>,
    levels: Vec<Vec<Block>>,
    lists: Vec<(Option<u64>, Vec<Vec<Block>>)>,
    code: Option<String>,
    row: Vec<Rich>,
    head: Vec<Rich>,
    rows: Vec<Vec<Rich>>,
}

impl Reader {
    fn write(&mut self, text: &str) {
        let start = self.rich.text.len();
        self.rich.text.push_str(text);
        if self.style != Style::default() {
            self.rich.spans.push((start..self.rich.text.len(), self.style));
        }
    }

    fn add(&mut self, block: Block) {
        self.levels.last_mut().expect("the page is always open").push(block);
    }

    fn paragraph(&mut self) {
        let rich = std::mem::take(&mut self.rich);
        if !rich.text.trim().is_empty() {
            self.add(Block::Paragraph(rich));
        }
    }
}

pub fn slug(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

pub fn read(source: &str) -> Document {
    let mut title = String::new();
    let mut reader = Reader { levels: vec![Vec::new()], ..Default::default() };
    for event in Parser::new_ext(source, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Strong) => reader.style.strong = true,
            Event::End(TagEnd::Strong) => reader.style.strong = false,
            Event::Start(Tag::Emphasis) => reader.style.emphasis = true,
            Event::End(TagEnd::Emphasis) => reader.style.emphasis = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                reader.style.link = true;
                reader.link = Some((reader.rich.text.len(), dest_url.to_string()));
            }
            Event::End(TagEnd::Link) => {
                reader.style.link = false;
                if let Some((start, url)) = reader.link.take() {
                    reader.rich.links.push((start..reader.rich.text.len(), url));
                }
            }
            Event::InlineHtml(tag) if matches!(&*tag, "<kbd>" | "</kbd>") => reader.style.key = &*tag == "<kbd>",
            Event::Start(Tag::Image { dest_url, .. }) => reader.picture = Some(dest_url.to_string()),
            Event::End(TagEnd::Image) => {
                let about = std::mem::take(&mut reader.rich).text;
                if let Some(url) = reader.picture.take() {
                    let file = url.rsplit('/').next().unwrap_or_default().to_owned();
                    reader.add(Block::Picture { file, about });
                }
            }
            Event::Start(Tag::CodeBlock(_)) => reader.code = Some(String::new()),
            Event::End(TagEnd::CodeBlock) => {
                let code = reader.code.take().unwrap_or_default();
                reader.add(Block::Code(code.trim_end().to_owned()));
            }
            Event::Text(text) => match &mut reader.code {
                Some(code) => code.push_str(&text),
                None => reader.write(&text),
            },
            Event::Code(text) => {
                reader.style.code = true;
                reader.write(&text);
                reader.style.code = false;
            }
            Event::SoftBreak => reader.write(" "),
            Event::HardBreak => reader.write("\n"),
            Event::End(TagEnd::Heading(level)) => {
                let text = std::mem::take(&mut reader.rich);
                if level == HeadingLevel::H1 {
                    title = text.text;
                } else {
                    let slug = slug(&text.text);
                    reader.add(Block::Heading { large: level == HeadingLevel::H2, text, slug });
                }
            }
            Event::End(TagEnd::Paragraph) => reader.paragraph(),
            Event::Start(Tag::List(first)) => {
                reader.paragraph();
                reader.lists.push((first, Vec::new()));
            }
            Event::Start(Tag::Item) => reader.levels.push(Vec::new()),
            Event::End(TagEnd::Item) => {
                reader.paragraph();
                let item = reader.levels.pop().unwrap_or_default();
                if let Some((_, items)) = reader.lists.last_mut() {
                    items.push(item);
                }
            }
            Event::End(TagEnd::List(_)) => {
                if let Some((first, items)) = reader.lists.pop() {
                    reader.add(Block::List { first, items });
                }
            }
            Event::End(TagEnd::TableCell) => {
                let cell = std::mem::take(&mut reader.rich);
                reader.row.push(cell);
            }
            Event::End(TagEnd::TableHead) => reader.head = std::mem::take(&mut reader.row),
            Event::End(TagEnd::TableRow) => {
                let row = std::mem::take(&mut reader.row);
                reader.rows.push(row);
            }
            Event::End(TagEnd::Table) => {
                let (head, rows) = (std::mem::take(&mut reader.head), std::mem::take(&mut reader.rows));
                reader.add(Block::Table { head, rows });
            }
            _ => {}
        }
    }
    Document { title, blocks: reader.levels.pop().unwrap_or_default() }
}

fn plain(block: &Block, out: &mut String) {
    let mut line = |text: &str| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(text);
    };
    match block {
        Block::Heading { text, .. } | Block::Paragraph(text) => line(&text.text),
        Block::Code(code) => code.split_whitespace().for_each(line),
        Block::Picture { .. } => {}
        Block::List { items, .. } => items.iter().flatten().for_each(|b| plain(b, out)),
        Block::Table { head, rows } => head.iter().chain(rows.iter().flatten()).for_each(|c| line(&c.text)),
    }
}

pub struct Passage {
    pub page: &'static str,
    pub title: String,
    pub heading: Option<(String, String)>,
    pub text: String,
}

pub fn passages(page: &'static str, source: &str) -> Vec<Passage> {
    let document = read(source);
    let part = |heading| Passage { page, title: document.title.clone(), heading, text: String::new() };
    let mut out = vec![part(None)];
    for block in &document.blocks {
        match block {
            Block::Heading { text, slug, .. } => out.push(part(Some((text.text.clone(), slug.clone())))),
            block => plain(block, &mut out.last_mut().expect("the page's opening").text),
        }
    }
    out
}

pub fn search<'a>(passages: &'a [Passage], query: &str) -> Vec<(&'a Passage, String)> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let all_in = |text: &str| words.iter().all(|w| text.contains(w));
    let mut found: Vec<(u8, &Passage)> = passages
        .iter()
        .filter_map(|p| {
            let title = p.title.to_lowercase();
            let heading = p.heading.as_ref().map(|(name, _)| name.to_lowercase()).unwrap_or_default();
            let rank = match () {
                _ if p.heading.is_none() && all_in(&title) => 0,
                _ if p.heading.is_some() && all_in(&heading) => 1,
                _ if p.heading.is_some() && all_in(&format!("{title} {heading}")) && !all_in(&title) => 2,
                _ if all_in(&format!("{heading} {}", p.text.to_lowercase())) => 3,
                _ => return None,
            };
            Some((rank, p))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().take(12).map(|(_, p)| (p, excerpt(&p.text, words[0]))).collect()
}

fn excerpt(text: &str, word: &str) -> String {
    const BEFORE: usize = 24;
    const LENGTH: usize = 90;
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let word: Vec<char> = word.chars().collect();
    let at = lower.windows(word.len()).position(|w| w == word).unwrap_or(0);
    let mut start = at.saturating_sub(BEFORE);
    while start > 0 && start < at && chars[start - 1] != ' ' {
        start += 1;
    }
    let end = (start + LENGTH).min(chars.len());
    let mut out: String = chars[start..end].iter().collect();
    if start > 0 {
        out.insert(0, '…');
    }
    if end < chars.len() {
        out.push('…');
    }
    out
}
