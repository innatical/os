use std::{collections::HashSet, path::Path};

use gpui::{TestAppContext, VisualTestContext};
use http_client::{FakeHttpClient, Response};

use super::*;
use crate::session::{Session, View};

const EDITIONS: [(Edition, &str); 2] = [(Edition::Desktop, "desktop"), (Edition::Server, "server")];

fn collect(blocks: &[Block], links: &mut Vec<String>, headings: &mut Vec<String>) {
    let mut add = |rich: &Rich| links.extend(rich.links.iter().map(|(_, url)| url.clone()));
    for block in blocks {
        match block {
            Block::Heading { text, slug, .. } => {
                add(text);
                headings.push(slug.clone());
            }
            Block::Paragraph(text) => add(text),
            Block::Table { head, rows } => head.iter().chain(rows.iter().flatten()).for_each(&mut add),
            Block::List { items, .. } => {
                let (mut inner, mut slugs) = (Vec::new(), Vec::new());
                items.iter().for_each(|i| collect(i, &mut inner, &mut slugs));
                inner.into_iter().for_each(|url| {
                    add(&Rich { links: vec![(0..0, url)], ..Default::default() });
                });
            }
            Block::Code(_) | Block::Picture { .. } => {}
        }
    }
}

fn parts(page: &Page) -> (Vec<String>, Vec<String>) {
    let (mut links, mut headings) = (Vec::new(), Vec::new());
    collect(&text::read(page.source).blocks, &mut links, &mut headings);
    (links, headings)
}

#[test]
fn every_page_is_in_the_contents() {
    for (edition, folder) in EDITIONS {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/manual").join(folder);
        let files: HashSet<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|f| f.ends_with(".md"))
            .collect();
        let listed: Vec<String> = edition.pages().map(|p| format!("{}.md", p.slug)).collect();
        assert_eq!(listed.len(), files.len(), "{folder}");
        assert_eq!(listed.into_iter().collect::<HashSet<_>>(), files);
        let names: HashSet<_> = edition.pages().map(|p| p.name).collect();
        assert_eq!(names.len(), files.len(), "sidebar names double as element ids");
    }
}

#[test]
fn every_page_reads_and_every_link_leads_somewhere() {
    for (edition, folder) in EDITIONS {
        for page in edition.pages() {
            let at = format!("{folder}/{}.md", page.slug);
            assert!(!text::read(page.source).title.is_empty(), "{at} has no title");
            assert!(!page.source.replace("</kbd>", "").contains("</"), "{at} has HTML, which the app can't show");
            for link in parts(page).0 {
                if link.contains("://") {
                    continue;
                }
                let (file, heading) = link.split_once('#').unwrap_or((&link, ""));
                let slug = if file.is_empty() { page.slug } else { file.strip_suffix(".md").unwrap_or(file) };
                let target = edition.page(slug).unwrap_or_else(|| panic!("{at} links to {link}"));
                assert!(heading.is_empty() || parts(target).1.iter().any(|h| h == heading), "{at} links to {link}");
            }
        }
    }
}

#[test]
fn reads_markdown() {
    let read = text::read("# Title\n\nSome **bold** and `code` with [a link](b.md).\n\n1. One\n2. Two\n   - In two\n\n| A | B |\n| - | - |\n| 1 | `2` |\n");
    assert_eq!(read.title, "Title");
    let Block::Paragraph(p) = &read.blocks[0] else { panic!() };
    assert_eq!(p.text, "Some bold and code with a link.");
    assert_eq!(p.links, [(24..30, "b.md".to_owned())]);
    assert_eq!(&p.text[p.spans[1].0.clone()], "code");
    let Block::List { first: Some(1), items } = &read.blocks[1] else { panic!() };
    assert_eq!(items[1].len(), 2);
    let Block::Table { head, rows } = &read.blocks[2] else { panic!() };
    assert_eq!((head.len(), rows.len()), (2, 1));
}

#[test]
fn finds_things() {
    let index: Vec<Passage> = Edition::Server.pages().flat_map(|p| text::passages(p.slug, p.source)).collect();
    assert_eq!(text::search(&index, "backups")[0].0.page, "backups");
    assert!(text::search(&index, "wal_level").iter().any(|(p, _)| p.page == "moving-postgres"));
    assert!(text::search(&index, "zzzz").is_empty());
    assert!(text::search(&index, "  ").is_empty());
    let (_, excerpt) = &text::search(&index, "wal_level")[0];
    assert!(excerpt.contains("wal_level"), "{excerpt}");
}

fn open<'a>(server: bool, route: &'static str, cx: &'a mut TestAppContext) -> (Entity<Manual>, &'a mut VisualTestContext) {
    let http = FakeHttpClient::create(move |request| {
        let status = request.uri().path().ends_with("/status");
        let body = if status { format!(r#"{{"mode":"local","server":{server}}}"#) } else { "{}".into() };
        async move { Ok(Response::builder().status(if status { 200 } else { 404 }).body(body.into())?) }
    });
    cx.update(|cx| {
        let prefs = crate::prefs::Prefs::new(Default::default(), crate::prefs::Mode::Light, false, false, Rc::new(|_, _| {}));
        crate::init(cx, prefs).unwrap();
        cx.set_global(Session {
            api: api::Api::new("http://test.example", http),
            host: "test.example".into(),
            reauth: None,
            pick_file: None,
            reload: None,
            compositor: None,
            compositor_on: None,
            drops: None,
            view: View::Desktop,
        });
    });
    let (manual, cx) = cx.add_window_view(move |_, cx| Manual::new(route, cx));
    cx.run_until_parked();
    (manual, cx)
}

#[gpui::test]
fn draws_every_page_and_follows_links(cx: &mut TestAppContext) {
    let (manual, cx) = open(true, "backups", cx);
    assert_eq!(manual.read_with(cx, |m, _| m.page), "backups");
    for page in Edition::Server.pages() {
        manual.update(cx, |m, cx| m.go(page, None, cx));
        cx.run_until_parked();
    }
    manual.update(cx, |m, cx| m.follow("welcome.md", cx));
    cx.run_until_parked();
    assert_eq!(manual.read_with(cx, |m, _| m.page), "welcome");
    manual.update(cx, |m, cx| m.follow("nowhere.md", cx));
    assert_eq!(manual.read_with(cx, |m, _| m.page), "welcome");
}

#[gpui::test]
fn search_opens_the_best_match(cx: &mut TestAppContext) {
    let (manual, cx) = open(true, "", cx);
    manual.update(cx, |m, cx| m.search.update(cx, |s, cx| s.set_value("wal_level", cx)));
    cx.run_until_parked();
    manual.update_in(cx, |m, window, cx| m.open_result(0, window, cx));
    assert_eq!(manual.read_with(cx, |m, _| m.page), "moving-postgres");
}

#[gpui::test]
fn a_desktop_gets_its_own_manual(cx: &mut TestAppContext) {
    let (manual, cx) = open(false, "shortcuts", cx);
    assert_eq!(manual.read_with(cx, |m, _| m.page), "shortcuts");
    assert_eq!(manual.read_with(cx, |m, _| m.shown.as_ref().map(|(e, ..)| *e)), Some(Edition::Desktop));
    for page in Edition::Desktop.pages() {
        manual.update(cx, |m, cx| m.go(page, None, cx));
        cx.run_until_parked();
    }
    manual.update(cx, |m, cx| m.follow("backups.md", cx));
    assert_eq!(manual.read_with(cx, |m, _| m.page), "help");
}

#[test]
fn every_picture_is_used_and_opens() {
    let mut used = HashSet::new();
    for (edition, folder) in EDITIONS {
        for page in edition.pages() {
            for block in text::read(page.source).blocks {
                let Block::Picture { file, about } = block else { continue };
                assert!(pictures::get(&file).is_some(), "{folder}/{}.md shows {file}, which isn't in pictures.rs", page.slug);
                assert!(!about.is_empty(), "{file} needs a description for people who can't see it");
                used.insert(file);
            }
        }
    }
    let listed: HashSet<String> = pictures::files().map(|(name, _)| (*name).to_owned()).collect();
    assert_eq!(used, listed);
}
