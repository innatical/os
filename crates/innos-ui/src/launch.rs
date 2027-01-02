use api::{Job, NativeApp, Service as Installed, StoreService};
use gpui::{App, SharedString};

use crate::{apps::store::update_for, data, dock::DockIcon, home::files::Kept, icon::Builtin, linux::{self, LinuxApp}, session::Session};

#[derive(Clone)]
pub enum Kind {
    Builtin(Builtin),
    Gallery,
    Installed(Installed),
    Native(NativeApp),
    Linux(LinuxApp),
    File(Kept),
}

#[derive(Clone)]
pub struct Launcher {
    pub key: SharedString,
    pub name: SharedString,
    pub icon: DockIcon,
    pub dim: bool,
    pub badge: usize,
    pub job: Option<Job>,
    pub kind: Kind,
}

pub enum Go {
    Window(SharedString),
    /// An app at a place in it, like a page of Settings.
    At { key: SharedString, route: String },
    Url(String),
    Launch(String),
    /// Opens with its default app, or in Files without one.
    File(Kept),
    /// Opens Files at a route like `reveal:~/notes.txt`.
    Files(String),
    Nothing,
}

pub fn admin(cx: &App) -> bool {
    data::query_ref::<data::Status>(cx)
        .and_then(|s| s.user)
        .is_none_or(|u| u.role == "admin")
}

/// Someone with no account of their own on the server, who only has what their roles give them.
pub fn limited(cx: &App) -> bool {
    data::query_ref::<data::Status>(cx)
        .and_then(|s| s.user)
        .is_some_and(|u| u.role == "limited")
}

fn reaches(cx: &App, allowed: impl Fn(&api::Reach) -> bool) -> bool {
    match data::query_ref::<data::Status>(cx).and_then(|s| s.reach) {
        Some(reach) => allowed(&reach),
        None => admin(cx),
    }
}

/// Whether they may do it everywhere in the cluster.
pub fn may(permission: &str, cx: &App) -> bool {
    reaches(cx, |reach| reach.may(permission))
}

pub fn may_in(permission: &str, project: Option<&str>, cx: &App) -> bool {
    reaches(cx, |reach| reach.may_in(permission, project))
}

pub fn may_somewhere(permission: &str, cx: &App) -> bool {
    reaches(cx, |reach| reach.may_somewhere(permission))
}

pub fn pro(cx: &App) -> bool {
    data::query_ref::<data::Edition>(cx).is_some_and(|e| e.edition != "home")
}

pub fn allowed(app: Builtin, cx: &App) -> bool {
    let shown = match app {
        Builtin::Settings | Builtin::Manual => true,
        Builtin::Files | Builtin::Secrets | Builtin::Terminal => !limited(cx),
        Builtin::System => may("see", cx),
        Builtin::Deploy => may_somewhere("see", cx),
        Builtin::Store => admin(cx),
    };
    shown
        && (pro(cx) || app != Builtin::Deploy)
        && (app != Builtin::Terminal || crate::term::host(cx).is_some())
}

pub fn builtins(cx: &App) -> Vec<Builtin> {
    Builtin::ALL.into_iter().filter(|b| allowed(*b, cx)).collect()
}

/// Keeps who's signed in, the edition and our own apps fresh for a process with no view to watch them from.
pub fn keep_builtins(cx: &mut App, changed: impl Fn(&mut App) + Clone + 'static) {
    let status = data::keep::<data::Status>(cx);
    let edition = data::keep::<data::Edition>(cx);
    data::keep::<data::Native>(cx);
    let also = changed.clone();
    cx.observe(&status, move |_, cx| also(cx)).detach();
    cx.observe(&edition, move |_, cx| changed(cx)).detach();
}

pub fn watch<V: 'static>(cx: &mut gpui::Context<V>) {
    data::watch::<data::Status, _>(cx);
    data::watch::<data::Edition, _>(cx);
    data::watch::<data::Apps, _>(cx);
    data::watch::<data::Native, _>(cx);
    data::watch::<data::Store, _>(cx);
    data::watch::<data::Jobs, _>(cx);
    data::watch::<data::Remote, _>(cx);
    data::watch::<data::Servers, _>(cx);
    data::watch::<data::Linux, _>(cx);
}

pub fn launchers(cx: &mut App) -> Vec<Launcher> {
    let apps = data::query_ref::<data::Apps>(cx).unwrap_or_default();
    let native = data::query_ref::<data::Native>(cx).unwrap_or_default();
    let store = data::query_ref::<data::Store>(cx)
        .map(|s| s.services)
        .unwrap_or_default();
    let jobs = data::query_ref::<data::Jobs>(cx).unwrap_or_default();
    let updates = store
        .iter()
        .filter(|s| {
            apps.iter()
                .find(|a| a.name == s.id)
                .is_some_and(|a| update_for(&s.versions, a.version.as_deref()).is_some())
        })
        .count();
    let mut out: Vec<Launcher> = Builtin::ALL
        .into_iter()
        .filter(|b| allowed(*b, cx))
        .map(|b| Launcher {
            key: b.key().into(),
            name: b.name().into(),
            icon: DockIcon::Builtin(b),
            dim: false,
            badge: if b == Builtin::Store { updates } else { 0 },
            job: None,
            kind: Kind::Builtin(b),
        })
        .collect();
    if crate::apps::gallery::enabled() && admin(cx) {
        out.push(Launcher {
            key: crate::apps::gallery::KEY.into(),
            name: crate::apps::gallery::NAME.into(),
            icon: crate::apps::gallery::dock_icon(),
            dim: false,
            badge: 0,
            job: None,
            kind: Kind::Gallery,
        });
    }
    for app in native {
        out.push(Launcher {
            key: format!("app/{}", app.id).into(),
            name: app.name.clone().into(),
            icon: crate::dock::native_icon(&app),
            dim: false,
            badge: 0,
            job: None,
            kind: Kind::Native(app),
        });
    }
    let opens = !limited(cx);
    for app in apps.into_iter().filter(|a| opens && a.on_home()) {
        let job = jobs.iter().find(|j| j.name == app.name && !j.done).cloned();
        let listed = store.iter().find(|s| s.id == app.name);
        let up = app.status == "running" || app.status == "partial";
        let has_page =
            listed.is_some_and(|l| l.web_port.is_some() || l.compose.contains("{{port}}"));
        if app.port.is_none() && (up || !has_page) && job.is_none() {
            continue;
        }
        let (name, icon) = look(&app.name, listed);
        out.push(Launcher {
            key: format!("installed/{}", app.name).into(),
            name,
            icon,
            dim: !up,
            badge: 0,
            job,
            kind: Kind::Installed(app),
        });
    }
    for app in linux::apps(cx) {
        out.push(Launcher {
            key: app.key(),
            name: app.name.clone(),
            icon: app.icon.clone(),
            dim: false,
            badge: 0,
            job: None,
            kind: Kind::Linux(app),
        });
    }
    out
}

pub fn look(name: &str, listed: Option<&StoreService>) -> (SharedString, DockIcon) {
    let name: SharedString = listed.map_or(name, |l| &l.name).to_owned().into();
    let icon = DockIcon::App {
        name: name.clone(),
        image: listed.map(|l| l.icon.clone().into()),
        glyph: listed.is_some_and(|l| l.icon_style.as_deref() == Some("glyph")),
        hue: listed.and_then(|l| l.hue.clone()).map(Into::into),
    };
    (name, icon)
}

pub fn installed_look(name: &str, cx: &App) -> (SharedString, DockIcon) {
    let store = data::query_ref::<data::Store>(cx)
        .map(|s| s.services)
        .unwrap_or_default();
    look(name, store.iter().find(|s| s.id == name))
}

pub fn target(launcher: &Launcher, cx: &App) -> Go {
    match &launcher.kind {
        Kind::Builtin(b) => Go::Window(b.key().into()),
        Kind::Gallery => Go::Window(crate::apps::gallery::KEY.into()),
        Kind::Native(app) => Go::Window(format!("app/{}", app.id).into()),
        Kind::Linux(app) if app.busy.is_some() => Go::Nothing,
        Kind::Linux(app) => Go::Launch(app.id.clone()),
        Kind::File(file) => Go::File(file.clone()),
        Kind::Installed(app) => {
            let admin = admin(cx);
            if launcher.job.is_some() {
                return if admin {
                    Go::Window(Builtin::Store.key().into())
                } else {
                    Go::Nothing
                };
            }
            let up = app.status == "running" || app.status == "partial";
            let url = app_url(app, cx);
            match (up, app.port, url) {
                (true, Some(_), Some(url)) => Go::Url(url),
                _ if admin => Go::Window(Builtin::Settings.key().into()),
                _ => Go::Nothing,
            }
        }
    }
}

/// Where a deployed service's page opens, while it's running and has one.
pub fn deployed_url(name: &str, cx: &App) -> Option<String> {
    let apps = data::query_ref::<data::Apps>(cx)?;
    let app = apps.iter().find(|a| a.name == name && a.up() && a.port.is_some() && !a.background)?;
    app_url(app, cx)
}

pub fn app_url(app: &Installed, cx: &App) -> Option<String> {
    let cloud = data::query_ref::<data::Status>(cx).is_some_and(|s| s.cloud);
    if cloud {
        let address = data::query_ref::<data::Remote>(cx)
            .and_then(|r| r.link)
            .map(|l| l.address)?;
        return Some(format!("https://{}.{address}", app.name));
    }
    let servers = data::query_ref::<data::Servers>(cx).unwrap_or_default();
    let host = servers
        .iter()
        .find(|s| Some(&s.id) == app.server.as_ref() && !s.me)
        .and_then(|s| s.host.clone())
        .unwrap_or_else(|| cx.global::<Session>().host.to_string());
    app.port.map(|port| format!("http://{host}:{port}"))
}
