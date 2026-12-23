mod account_prompt;
mod apps;
mod backdrop;
mod bar;
mod clipboard;
mod clock;
pub mod control;
mod data;
mod desktop;
mod dock;
mod errors;
mod fa_icons {
    include!(concat!(env!("OUT_DIR"), "/icons.rs"));
}
mod glyphs;
mod home;
pub mod icon;
mod installer;
mod jobs;
mod launch;
pub mod linux;
mod lock;
mod palette;
mod place;
pub mod picker;
pub mod prefs;
mod preview;
pub mod session;
mod server_setup;
mod compositor;
mod greeter;
mod greeting;
mod signin;
mod standalone;
mod sync;
pub mod term;
pub mod theme;
mod wallpaper;
mod welcome;
mod wm;
mod zonemap;

pub mod flow {
    pub use crate::apps::settings::kit::slider;
    pub use crate::parts::{pills, problem};
    pub use crate::welcome::{card, page, page_below, steps, text_button};
}

use std::borrow::Cow;

use anyhow::Result;
use gpui::{App, AssetSource, SharedString};

pub use innui::{
    DISPLAY, FONT, MONO, apple, chart, color, context_menu, copy_shortcut, dialog, format, input, mdstyle, measure,
    menu, motion, parts, poll, select, set_apple, set_keys, shortcut, sticky, super_key, super_shortcut, widgets,
};
pub use bar::{Bar, BarState};
pub use clipboard::ClipItem;
pub use desktop::Desktop;
pub use dock::{
    Dock, DockDrag, DockEvent, DockIcon, DockState, DockWindow, SearchItem, file_icon, icon_element,
    image_from_data_url,
};
pub use icon::{Builtin, Icons};
pub use launch::{builtins, keep_builtins};
pub use apps::gallery::GalleryPreview;
pub use preview::Preview;
pub use session::Session;
pub use standalone::MockWindow;
pub use theme::{Accent, Theme, Wallpaper};
pub use wm::take_launch_origin;

const ASSETS: &[(&str, &[u8])] = &[
    (
        "icons/logo.svg",
        include_bytes!("../assets/icons/logo.svg"),
    ),
    (
        "icons/magnifying-glass.svg",
        include_bytes!("../assets/icons/magnifying-glass.svg"),
    ),
    (
        "icons/house.svg",
        include_bytes!("../assets/icons/house.svg"),
    ),
    (
        "icons/ring.svg",
        include_bytes!("../assets/icons/ring.svg"),
    ),
    (
        "icons/window-minimize.svg",
        include_bytes!("../assets/icons/window-minimize.svg"),
    ),
    (
        "icons/line-search.svg",
        include_bytes!("../assets/icons/line-search.svg"),
    ),
    (
        "icons/line-arrow-left.svg",
        include_bytes!("../assets/icons/line-arrow-left.svg"),
    ),
    (
        "icons/line-arrow-right.svg",
        include_bytes!("../assets/icons/line-arrow-right.svg"),
    ),
    (
        "icons/line-house.svg",
        include_bytes!("../assets/icons/line-house.svg"),
    ),
    (
        "icons/line-server.svg",
        include_bytes!("../assets/icons/line-server.svg"),
    ),
    (
        "icons/line-trash.svg",
        include_bytes!("../assets/icons/line-trash.svg"),
    ),
    (
        "icons/line-lock.svg",
        include_bytes!("../assets/icons/line-lock.svg"),
    ),
    (
        "icons/line-upload.svg",
        include_bytes!("../assets/icons/line-upload.svg"),
    ),
    (
        "icons/view-list.svg",
        include_bytes!("../assets/icons/view-list.svg"),
    ),
    (
        "icons/view-grid.svg",
        include_bytes!("../assets/icons/view-grid.svg"),
    ),
    (
        "icons/view-columns.svg",
        include_bytes!("../assets/icons/view-columns.svg"),
    ),
    (
        "icons/window-layout.svg",
        include_bytes!("../assets/icons/window-layout.svg"),
    ),
    (
        "icons/window-close.svg",
        include_bytes!("../assets/icons/window-close.svg"),
    ),
];

pub struct Assets;

const SOURCE: innui::Assets = innui::Assets { icons: fa_icons::FA, files: ASSETS };

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path.strip_prefix("icons/fa/line-") {
            Some(name) => SOURCE.load(&format!("icons/line-{name}")),
            None => SOURCE.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        SOURCE.list(path)
    }
}

pub fn init(cx: &mut App, prefs: prefs::Prefs) -> Result<()> {
    innui::init(cx)?;
    prefs::install(prefs, cx);
    cx.set_global(Icons::default());
    Ok(())
}
