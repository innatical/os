mod deploy;
pub(crate) mod gallery;
pub(crate) mod files;
pub(crate) mod manual;
pub(crate) mod native;
pub(crate) mod passwords;
mod permission;
mod secrets;
pub(crate) mod settings;
pub(crate) mod sidebar;
mod stats;
#[cfg(feature = "terminal")]
mod terminal;
pub(crate) mod store;
mod vault;

use gpui::{AnyView, App, AppContext, Window};

use crate::{dock::DockIcon, icon::Builtin, wm::Opened};

pub fn receive_files(view: &AnyView, picked: crate::session::Picked, cx: &mut App) -> bool {
    files::receive(view, picked, cx)
}

/// Takes an app that's already open to a place in it.
pub fn show(view: &AnyView, route: &str, cx: &mut App) {
    if let Ok(settings) = view.clone().downcast::<settings::Settings>() {
        settings.update(cx, |settings, cx| settings.show(route, cx));
    } else if let Ok(manual) = view.clone().downcast::<manual::Manual>() {
        manual.update(cx, |manual, cx| manual.show(route, cx));
    } else if let Ok(app) = view.clone().downcast::<native::NativeWindow>() {
        app.update(cx, |app, cx| app.show(route, cx));
    } else {
        files::show(view, route, cx);
    }
}

pub fn open(key: &str, window: &mut Window, cx: &mut App) -> Option<Opened> {
    if let Some(rest) = key.strip_prefix("app/") {
        let (id, route) = rest.split_once('#').unwrap_or((rest, "/"));
        let app = crate::data::query_ref::<crate::data::Native>(cx)?
            .into_iter()
            .find(|a| a.id == id)?;
        let icon = crate::dock::native_icon(&app);
        let title = app.name.clone().into();
        let route = route.to_owned();
        let (view, tools) = native::open(app, route, cx);
        return Some(Opened {
            title,
            icon,
            view,
            chrome: None,
            tools: Some(tools),
        });
    }
    if let Some(pick) = key.strip_prefix("picker#") {
        let pick: crate::picker::Pick = serde_json::from_str(pick).ok()?;
        let title = pick.title().into();
        let (view, chrome) = files::open_picker(pick, cx);
        return Some(Opened {
            title,
            icon: DockIcon::Builtin(Builtin::Files),
            view,
            chrome: Some(chrome),
            tools: None,
        });
    }
    if let Some(asked) = key.strip_prefix("permission#") {
        let asked: innos_desktop_protocol::Permission = serde_json::from_str(asked).ok()?;
        let title = match asked.about {
            innos_desktop_protocol::Question::Password { .. } => "Enter your password",
            _ => "Allow this?",
        };
        let (view, chrome) = permission::open(asked, cx);
        return Some(Opened {
            title: title.into(),
            icon: DockIcon::Builtin(Builtin::Files),
            view,
            chrome: Some(chrome),
            tools: None,
        });
    }
    if key == gallery::KEY && gallery::enabled() {
        return Some(Opened {
            title: gallery::NAME.into(),
            icon: gallery::dock_icon(),
            view: cx.new(gallery::Gallery::new).into(),
            chrome: None,
            tools: None,
        });
    }
    let (key, route) = key.split_once('#').unwrap_or((key, ""));
    let app = Builtin::ALL.into_iter().find(|b| b.key() == key)?;
    if app == Builtin::Files {
        let route = Some(route).filter(|r| !r.is_empty());
        let (view, chrome) = files::open(crate::compositor::view_of(window, cx), route, cx);
        return Some(Opened {
            title: app.name().into(),
            icon: DockIcon::Builtin(app),
            view,
            chrome: Some(chrome),
            tools: None,
        });
    }
    #[cfg(feature = "terminal")]
    if app == Builtin::Terminal {
        let (view, chrome) = terminal::open(cx);
        return Some(Opened {
            title: app.name().into(),
            icon: DockIcon::Builtin(app),
            view,
            chrome: Some(chrome),
            tools: None,
        });
    }
    let (view, tools) = match app {
        Builtin::System => stats::open(cx),
        Builtin::Settings => settings::open(crate::compositor::view_of(window, cx), route, cx),
        Builtin::Store => store::open(cx),
        Builtin::Deploy => deploy::open(cx),
        Builtin::Secrets => secrets::open(cx),
        Builtin::Manual => manual::open(crate::compositor::view_of(window, cx), route, cx),
        Builtin::Files | Builtin::Terminal => return None,
    };
    Some(Opened {
        title: app.name().into(),
        icon: DockIcon::Builtin(app),
        view,
        chrome: None,
        tools: Some(tools),
    })
}
