//! Linux apps from the store: what's installed or installing, how they look, and acting on them.

use std::collections::HashMap;

use api::LinuxBusy;
use gpui::{AnyElement, App, Global, IntoElement, ParentElement, SharedString, Styled, Window, div, px};
use serde::Deserialize;
use serde_json::json;

use crate::{
    color::Color,
    data, dialog,
    dock::DockIcon,
    jobs::spinner,
    menu::{Item, item},
    session::Session,
    compositor,
    widgets::icon,
};

pub const KEY: &str = "linux/";

#[derive(Deserialize, Clone)]
struct Entry {
    id: String,
    name: String,
    icon: Option<String>,
}

/// The compositor's desktop entries, for installed apps' names and icons, fetched again whenever
/// the installed apps change.
#[derive(Default)]
struct Entries {
    by_id: HashMap<String, Entry>,
    for_installed: Option<Vec<String>>,
}

impl Global for Entries {}

/// The icons the store has drawn or picked a background for, by app.
#[derive(Default, PartialEq)]
struct Drawn(HashMap<String, DockIcon>);

impl Global for Drawn {}

/// The store's icon for an app, if it has drawn one or picked a background for it.
pub fn drawn(id: &str, cx: &App) -> Option<DockIcon> {
    cx.try_global::<Drawn>()?.0.get(id).cloned()
}

#[derive(Clone, Debug, PartialEq)]
pub struct LinuxApp {
    pub id: String,
    pub name: SharedString,
    pub icon: DockIcon,
    pub busy: Option<LinuxBusy>,
}

impl LinuxApp {
    pub fn key(&self) -> SharedString {
        format!("{KEY}{}", self.id).into()
    }
}

/// Every app installed from Flathub or on its way, in the order they were installed.
pub fn apps(cx: &mut App) -> Vec<LinuxApp> {
    if !compositor::present(cx) {
        return Vec::new();
    }
    let Some(status) = data::query_ref::<data::Linux>(cx) else { return Vec::new() };
    let installed: Vec<String> = status.installed.iter().map(|i| i.id.clone()).collect();
    fetch_entries(&installed, cx);
    let entries = cx.try_global::<Entries>();
    let drawn = cx.try_global::<Drawn>();
    let icon = |id: &str, name: &str, url: Option<&str>| {
        crate::icon_set::app(id).or_else(|| drawn.and_then(|d| d.0.get(id)).cloned()).unwrap_or_else(|| DockIcon::App {
            name: name.to_owned().into(),
            image: entries
                .and_then(|e| e.by_id.get(id))
                .and_then(|e| e.icon.clone())
                .or_else(|| url.map(str::to_owned))
                .map(Into::into),
            glyph: false,
            hue: None,
        })
    };
    let mut out: Vec<LinuxApp> = status
        .installed
        .iter()
        .map(|app| {
            let name = entries.and_then(|e| e.by_id.get(&app.id)).map_or(app.name.clone(), |e| e.name.clone());
            LinuxApp {
                id: app.id.clone(),
                icon: icon(&app.id, &name, None),
                name: name.into(),
                busy: status.busy.iter().find(|b| b.id == app.id).cloned(),
            }
        })
        .collect();
    for busy in status.busy.iter().filter(|b| b.action == "install" && !installed.contains(&b.id)) {
        let name = busy.name.clone().unwrap_or_else(|| busy.id.rsplit('.').next().unwrap_or(&busy.id).to_owned());
        out.push(LinuxApp {
            id: busy.id.clone(),
            icon: icon(&busy.id, &name, busy.icon.as_deref()),
            name: name.into(),
            busy: Some(busy.clone()),
        });
    }
    out
}

fn fetch_entries(installed: &[String], cx: &mut App) {
    let current = cx.try_global::<Entries>().and_then(|e| e.for_installed.as_deref());
    if current == Some(installed) {
        return;
    }
    let mut entries = cx.try_global::<Entries>().map(|e| e.by_id.clone()).unwrap_or_default();
    cx.set_global(Entries { by_id: std::mem::take(&mut entries), for_installed: Some(installed.to_vec()) });
    let request = compositor::request(json!({ "type": "apps" }), cx);
    cx.spawn(async move |cx| {
        let Ok(value) = request.await else { return };
        let Ok(found) = serde_json::from_value::<Vec<Entry>>(value) else { return };
        cx.update(|cx| {
            let by_id = found
                .into_iter()
                .map(|mut e| {
                    e.icon = e.icon.filter(|i| i.starts_with("data:image/"));
                    (e.id.clone(), e)
                })
                .collect();
            cx.global_mut::<Entries>().by_id = by_id;
            cx.refresh_windows();
        });
    })
    .detach();
}

#[derive(Clone, Copy)]
pub enum Act {
    Pause,
    Resume,
    Cancel,
    Uninstall,
    Retry,
}

pub fn act(app: &LinuxApp, act: Act, cx: &mut App) {
    let api = cx.global::<Session>().api.clone();
    let id = app.id.clone();
    let busy = app.busy.clone();
    cx.spawn(async move |cx| {
        let result = match act {
            Act::Pause => api.pause_linux(&id).await,
            Act::Resume => api.resume_linux(&id).await,
            Act::Cancel => api.cancel_linux(&id).await,
            Act::Uninstall => api.remove_linux(&id).await,
            Act::Retry => {
                let _ = api.dismiss_linux(&id).await;
                let busy = busy.unwrap_or_default();
                api.install_linux(&id, busy.name.as_deref(), busy.icon.as_deref(), busy.download).await
            }
        };
        let _ = result;
        cx.update(data::refresh::<data::Linux>);
    })
    .detach();
}

/// Asks again what's installed, for something that changed it without this interface.
pub fn refresh(cx: &mut App) {
    data::refresh::<data::Linux>(cx);
}

pub fn launch(id: &str, cx: &App) {
    compositor::send(json!({ "type": "launch", "id": id }), cx);
}

/// What goes over an app's icon while it installs or uninstalls: how far along it is, or that it's
/// paused or went wrong.
pub fn overlay(app: &LinuxApp, size: f32) -> Option<AnyElement> {
    let busy = app.busy.as_ref()?;
    let centre: AnyElement = if busy.error.is_some() {
        icon("triangle-exclamation").size(px(size * 0.32)).text_color(Color::WHITE).into_any_element()
    } else if busy.paused {
        icon("pause").size(px(size * 0.32)).text_color(Color::WHITE).into_any_element()
    } else {
        spinner(SharedString::from(format!("install-{}", app.id)), size * 0.36, Color::WHITE).into_any_element()
    };
    let bar = (busy.action == "install" && busy.error.is_none()).then(|| {
        let done = busy.progress.unwrap_or(0.0).clamp(0.0, 1.0);
        div()
            .absolute()
            .left(px(size * 0.16))
            .right(px(size * 0.16))
            .bottom(px(size * 0.14))
            .h(px((size * 0.06).max(3.0)))
            .rounded_full()
            .bg(Color::WHITE.alpha(0.3))
            .child(div().h_full().w(gpui::relative(done)).rounded_full().bg(Color::WHITE))
    });
    Some(
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(size * 0.3))
            .bg(Color::BLACK.alpha(0.5))
            .child(centre)
            .children(bar)
            .into_any_element(),
    )
}

pub fn ask_uninstall(app: LinuxApp, _: &mut Window, cx: &mut App) {
    dialog::confirm(
        format!("Uninstall {}?", app.name),
        "Your documents stay.",
        "Uninstall",
        move |_, cx| act(&app, Act::Uninstall, cx),
        cx,
    );
}

/// What right-clicking an app offers while it's installing, after it failed, or once it's installed.
pub fn menu(app: &LinuxApp, uninstall: impl Fn(LinuxApp, &mut Window, &mut App) + 'static) -> Vec<Item> {
    let entry = |label: &'static str, act: Act, app: &LinuxApp| {
        let app = app.clone();
        item(label, move |_, cx| self::act(&app, act, cx))
    };
    match &app.busy {
        Some(busy) if busy.error.is_some() && busy.action == "install" => {
            vec![entry("Try again", Act::Retry, app), entry("Stop installing", Act::Cancel, app)]
        }
        Some(busy) if busy.action == "install" && busy.paused => {
            vec![entry("Resume", Act::Resume, app), entry("Stop installing", Act::Cancel, app)]
        }
        Some(busy) if busy.action == "install" => {
            vec![entry("Pause", Act::Pause, app), entry("Stop installing", Act::Cancel, app)]
        }
        Some(_) => Vec::new(),
        None => {
            let (id, app) = (app.id.clone(), app.clone());
            let uninstall = item("Uninstall…", move |window, cx| uninstall(app.clone(), window, cx)).destructive();
            vec![item("Open", move |_, cx| launch(&id, cx)), Item::Separator, uninstall]
        }
    }
}

/// Keeps what's installed and installing fresh in a process with no view to watch it from, calling
/// `changed` each time it moves on.
pub fn keep(cx: &mut App, changed: impl Fn(&mut App) + 'static) {
    let changed = std::rc::Rc::new(changed);
    let query = data::keep::<data::Linux>(cx);
    let on_status = changed.clone();
    cx.observe(&query, move |_, cx| on_status(cx)).detach();
    let store = data::keep::<data::Store>(cx);
    cx.observe(&store, move |store, cx| {
        let Some(store) = &store.read(cx).data else { return };
        let icons = store
            .linux
            .iter()
            .filter_map(|app| {
                let icon = match (&app.art, &app.background) {
                    (Some(art), _) => DockIcon::Drawn { tile: art.tile.clone().into(), glyph: art.glyph.clone().into() },
                    (None, Some(background)) => DockIcon::Backed {
                        image: app.icon.clone()?.into(),
                        background: background.clone().map(Into::into),
                    },
                    (None, None) => return None,
                };
                Some((app.id.clone(), icon))
            })
            .collect();
        let icons = Drawn(icons);
        if cx.try_global::<Drawn>() != Some(&icons) {
            cx.set_global(icons);
            changed(cx);
        }
    })
    .detach();
}
