mod deploy;
pub(crate) mod gallery;
pub(crate) mod files;
mod manual;
pub(crate) mod native;
pub(crate) mod passwords;
mod permission;
mod secrets;
mod service;
pub(crate) mod settings;
pub(crate) mod sidebar;
mod stats;
#[cfg(feature = "terminal")]
mod terminal;
pub(crate) mod store;

use gpui::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, Styled, Window, div,
};

use crate::{dock::DockIcon, icon::Builtin, theme::Theme, wm::Opened};

pub use stats::Stats;

struct Pending {
    name: &'static str,
}

impl Render for Pending {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        div().text_color(theme.mist).child(format!(
            "{} is moving over from the old desktop.",
            self.name
        ))
    }
}

pub fn receive_files(view: &AnyView, picked: crate::session::Picked, cx: &mut App) -> bool {
    files::receive(view, picked, cx)
}

pub fn open(key: &str, window: &mut Window, cx: &mut App) -> Option<Opened> {
    if let Some(rest) = key.strip_prefix("app/") {
        let (id, route) = rest.split_once('#').unwrap_or((rest, "/"));
        let app = crate::data::query_ref::<crate::data::Native>(cx)?
            .into_iter()
            .find(|a| a.id == id)?;
        let icon = DockIcon::App {
            name: app.name.clone().into(),
            image: app.icon.clone().map(Into::into),
            glyph: app.icon_style == "glyph",
            hue: app.hue.clone().map(Into::into),
        };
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
        let (view, chrome) = permission::open(serde_json::from_str(asked).ok()?, cx);
        return Some(Opened {
            title: "Allow this?".into(),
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
    if matches!(app, Builtin::Store | Builtin::Manual) {
        let (view, search) =
            if app == Builtin::Store { store::open(cx) } else { manual::open(route, cx) };
        return Some(Opened {
            title: app.name().into(),
            icon: DockIcon::Builtin(app),
            view,
            chrome: None,
            tools: Some(search),
        });
    }
    let view: AnyView = match app {
        Builtin::System => cx.new(Stats::new).into(),
        Builtin::Settings => cx.new(settings::Settings::new).into(),
        Builtin::Secrets => cx.new(secrets::Secrets::new).into(),
        Builtin::Deploy => cx.new(deploy::Deploy::new).into(),
        Builtin::Store | Builtin::Terminal | Builtin::Manual => return None,
        other => cx.new(|_| Pending { name: other.name() }).into(),
    };
    Some(Opened {
        title: app.name().into(),
        icon: DockIcon::Builtin(app),
        view,
        chrome: None,
        tools: None,
    })
}
