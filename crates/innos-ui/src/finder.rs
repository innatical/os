//! What the dock's search shows for what's typed. Everything but files and what apps added is already here, so it
//! shows at once.

use gpui::{App, SharedString};
use innos_desktop_protocol::Pin;

use crate::{
    apps::{manual, settings},
    data,
    dock::{DockIcon, SearchItem, file_icon, native_icon},
    icon::Builtin,
};

const APPS: usize = 6;
const PAGES: usize = 4;
const ACTIONS: usize = 3;
const FILES: usize = 8;
const ARTICLES: usize = 3;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Group {
    /// What was chosen for the same thing before.
    Top,
    Apps,
    Settings,
    /// What an app added, by the app's name.
    In(SharedString),
    Files,
    Manual,
}

impl Group {
    pub fn name(&self) -> SharedString {
        match self {
            Self::Top => "Top result".into(),
            Self::Apps => "Apps".into(),
            Self::Settings => "Settings".into(),
            Self::In(app) => app.clone(),
            Self::Files => "Files".into(),
            Self::Manual => "Manual".into(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    App(SearchItem),
    /// A place in an app, by the key the app opens with.
    Place { key: SharedString, route: String },
    File { path: String, mime: String },
}

#[derive(Clone, Debug)]
pub struct Hit {
    /// What it's remembered by when it's chosen.
    pub key: SharedString,
    pub group: Group,
    pub title: SharedString,
    pub detail: Option<SharedString>,
    pub icon: DockIcon,
    pub target: Target,
}

/// How well a name fits, from 0 for the same to 4 for somewhere inside it. `typed` is in lowercase.
fn rank(name: &str, typed: &str) -> Option<u8> {
    let name = name.to_lowercase();
    if name == typed {
        return Some(0);
    }
    if name.starts_with(typed) {
        return Some(1);
    }
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if typed.split_whitespace().all(|t| words.iter().any(|w| w.starts_with(t))) {
        return Some(2);
    }
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if typed.chars().count() >= 2 && initials.starts_with(typed) {
        return Some(3);
    }
    (typed.chars().count() >= 3 && name.contains(typed)).then_some(4)
}

/// As [`rank`], after every name for something else it's known by.
fn rank_any(name: &str, others: &[&str], typed: &str) -> Option<u8> {
    let long = typed.chars().count() >= 3;
    rank(name, typed).or_else(|| (long && others.iter().any(|o| o.starts_with(typed))).then_some(5))
}

fn best<T>(all: impl Iterator<Item = (Option<u8>, T)>, most: usize) -> Vec<T> {
    let mut found: Vec<(u8, T)> = all.filter_map(|(rank, it)| Some((rank?, it))).collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().take(most).map(|(_, it)| it).collect()
}

fn also_called(key: &str) -> &'static [&'static str] {
    match key {
        "files" => &["folders", "documents", "explorer", "finder"],
        "store" => &["store", "install", "software", "uninstall"],
        "system" => &["memory", "processor", "cpu", "processes", "task manager", "monitor", "network"],
        "deploy" => &["services", "projects", "databases", "containers"],
        "secrets" => &["passwords", "logins", "keychain", "keyring"],
        "terminal" => &["shell", "console", "command line"],
        "settings" => &["preferences", "options", "control panel"],
        "manual" => &["help", "guide", "documentation"],
        _ => &[],
    }
}

fn apps(items: &[SearchItem], typed: &str, cx: &App) -> Vec<Hit> {
    let native = data::query_ref::<data::Native>(cx).unwrap_or_default();
    let more = native.iter().filter_map(|app| {
        let key: SharedString = format!("app/{}", app.id).into();
        (!items.iter().any(|i| i.key == key)).then(|| SearchItem {
            key,
            name: app.name.clone().into(),
            icon: native_icon(app),
            linux: None,
        })
    });
    let mut hits: Vec<Hit> = best(
        items.iter().cloned().chain(more).map(|i| (rank_any(&i.name, also_called(&i.key), typed), i)),
        APPS,
    )
    .into_iter()
    .map(|item| Hit {
        key: item.key.clone(),
        group: Group::Apps,
        title: item.name.clone(),
        detail: None,
        icon: item.icon.clone(),
        target: Target::App(item),
    })
    .collect();
    let actions = native.iter().flat_map(|app| app.actions.iter().map(move |action| (app, action)));
    hits.extend(
        best(actions.map(|(app, action)| (rank(&action.title, typed), (app, action))), ACTIONS).into_iter().map(
            |(app, action)| Hit {
                key: format!("app/{}#{}", app.id, action.route).into(),
                group: Group::Apps,
                title: action.title.clone().into(),
                detail: Some(app.name.clone().into()),
                icon: native_icon(app),
                target: Target::Place { key: format!("app/{}", app.id).into(), route: action.route.clone() },
            },
        ),
    );
    hits
}

fn pages(typed: &str, cx: &App) -> Vec<Hit> {
    best(settings::pages(cx).into_iter().map(|(name, others)| (rank_any(name, others, typed), name)), PAGES)
        .into_iter()
        .map(|name| Hit {
            key: format!("settings#{name}").into(),
            group: Group::Settings,
            title: name.into(),
            detail: None,
            icon: DockIcon::Builtin(Builtin::Settings),
            target: Target::Place { key: Builtin::Settings.key().into(), route: name.to_owned() },
        })
        .collect()
}

fn articles(typed: &str, cx: &App) -> Vec<Hit> {
    if typed.chars().count() < 3 {
        return Vec::new();
    }
    manual::find(typed, ARTICLES, cx)
        .into_iter()
        .map(|(title, excerpt, route)| Hit {
            key: format!("manual#{route}").into(),
            group: Group::Manual,
            title: title.into(),
            detail: Some(excerpt.into()).filter(|e: &SharedString| !e.is_empty()),
            icon: DockIcon::Builtin(Builtin::Manual),
            target: Target::Place { key: Builtin::Manual.key().into(), route },
        })
        .collect()
}

fn file(found: &api::FoundFile) -> Hit {
    let mime = if found.folder { Pin::FOLDER } else { &found.mime };
    let inside = found.path.rsplit_once('/').map_or("~", |(folder, _)| folder);
    let inside = inside.strip_prefix("~/").unwrap_or("Home").to_owned();
    Hit {
        key: format!("file/{}", found.path).into(),
        group: Group::Files,
        title: found.name.clone().into(),
        detail: Some(inside.into()),
        icon: file_icon(&found.path, mime),
        target: Target::File { path: found.path.clone(), mime: mime.to_owned() },
    }
}

fn inside(found: &[api::FoundItem], cx: &App) -> Vec<Hit> {
    let native = data::query_ref::<data::Native>(cx).unwrap_or_default();
    let hits = found.iter().filter_map(|item| {
        let app = native.iter().find(|app| app.id == item.app)?;
        let key: SharedString = format!("app/{}", app.id).into();
        Some(Hit {
            key: format!("{key}#{}", item.route).into(),
            group: Group::In(app.name.clone().into()),
            title: item.title.clone().into(),
            detail: item.detail.clone().map(Into::into),
            icon: native_icon(app),
            target: Target::Place { key, route: item.route.clone() },
        })
    });
    hits.collect()
}

fn has_words(text: &str, typed: &str) -> bool {
    let text = text.to_lowercase();
    typed.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

/// Leaves what was found for something typed earlier that still fits, to keep showing until the rest comes.
pub fn keep_fitting(found: &mut api::SearchAnswer, typed: &str) {
    let typed = typed.trim();
    found.files.retain(|file| !typed.is_empty() && has_words(&file.name, typed));
    found.items.retain(|item| {
        !typed.is_empty()
            && (has_words(&item.title, typed) || item.detail.as_ref().is_some_and(|detail| has_words(detail, typed)))
    });
}

pub fn find(items: &[SearchItem], found: &api::SearchAnswer, picks: &[api::Pick], typed: &str, cx: &App) -> Vec<Hit> {
    let typed = typed.trim().to_lowercase();
    if typed.is_empty() {
        return Vec::new();
    }
    let mut hits = apps(items, &typed, cx);
    hits.extend(pages(&typed, cx));
    hits.extend(inside(&found.items, cx));
    hits.extend(found.files.iter().take(FILES).map(file));
    hits.extend(articles(&typed, cx));
    bring_up(&mut hits, picks, &typed);
    hits
}

/// Puts what was chosen for this before first, or else for something it's the start of.
fn bring_up(hits: &mut Vec<Hit>, picks: &[api::Pick], typed: &str) {
    let same = picks.iter().filter(|p| p.query == typed);
    let longer = picks.iter().filter(|p| p.query != typed && p.query.starts_with(typed));
    let Some(at) = same.chain(longer).find_map(|p| hits.iter().position(|h| *h.key == *p.key)) else { return };
    let mut top = hits.remove(at);
    if top.group == Group::Settings {
        top.detail = Some(Group::Settings.name());
    }
    top.group = Group::Top;
    hits.insert(0, top);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(key: &str) -> Hit {
        Hit {
            key: key.to_owned().into(),
            group: Group::Apps,
            title: key.to_owned().into(),
            detail: None,
            icon: DockIcon::Letter("a".into()),
            target: Target::Place { key: key.to_owned().into(), route: "/".into() },
        }
    }

    #[test]
    fn closer_names_come_first() {
        assert_eq!(rank("Files", "files"), Some(0));
        assert_eq!(rank("Files", "fi"), Some(1));
        assert_eq!(rank("Visual Studio Code", "code"), Some(2));
        assert_eq!(rank("Visual Studio Code", "code vis"), Some(2));
        assert_eq!(rank("Visual Studio Code", "vsc"), Some(3));
        assert_eq!(rank("LibreOffice", "office"), Some(4));
        assert_eq!(rank("Displays", "pl"), None);
        assert_eq!(rank("Files", "x"), None);
        assert_eq!(rank_any("Secrets", also_called("secrets"), "passw"), Some(5));
        assert_eq!(rank_any("Secrets", also_called("secrets"), "pa"), None);
    }

    #[test]
    fn what_was_chosen_before_comes_first() {
        let pick = |query: &str, key: &str| api::Pick { query: query.into(), key: key.into() };
        let picks = [pick("term", "gone"), pick("term", "b"), pick("te", "c")];
        let order = |typed: &str| {
            let mut hits = vec![hit("a"), hit("b"), hit("c")];
            bring_up(&mut hits, &picks, typed);
            (hits[0].group.clone(), hits.iter().map(|h| h.key.to_string()).collect::<String>())
        };
        assert_eq!(order("term"), (Group::Top, "bac".into()));
        assert_eq!(order("te"), (Group::Top, "cab".into()));
        assert_eq!(order("t"), (Group::Top, "bac".into()));
        assert_eq!(order("terms"), (Group::Apps, "abc".into()));
    }

    #[test]
    fn old_results_stay_only_while_they_fit() {
        let all = api::SearchAnswer {
            ready: true,
            files: vec![api::FoundFile {
                path: "~/Trip Plan.txt".into(),
                name: "Trip Plan.txt".into(),
                folder: false,
                mime: String::new(),
            }],
            items: vec![api::FoundItem {
                app: "notes".into(),
                title: "Ideas".into(),
                detail: Some("Plan the trip".into()),
                route: "/note/Ideas.md".into(),
            }],
        };
        let left = |typed: &str| {
            let mut found = all.clone();
            keep_fitting(&mut found, typed);
            (found.files.len(), found.items.len())
        };
        assert_eq!(left("plan tr"), (1, 1));
        assert_eq!(left("idea"), (0, 1));
        assert_eq!(left("plans"), (0, 0));
        assert_eq!(left(" "), (0, 0));
    }
}
