mod account_prompt;
mod app_icon;
mod apps;
mod backdrop;
mod bar;
mod clipboard;
mod clock;
mod confirm;
pub mod control;
mod data;
mod desktop;
mod dock;
mod errors;
mod finder;
pub mod glass;
mod glyphs;
mod home;
pub mod icon;
pub mod icon_pack;
pub mod icon_set;
mod installer;
mod jobs;
mod launch;
pub mod linux;
mod lock;
mod loose;
mod new_key;
mod palette;
mod place;
pub mod picker;
mod picture;
pub mod prefs;
mod preview;
mod regions;
pub mod session;
mod screen;
mod server_setup;
mod compositor;
mod greeter;
mod greeting;
mod signin;
mod standalone;
mod sync;
pub mod term;
pub mod theme;
mod typing;
mod wallpaper;
mod welcome;
mod wm;
mod zonemap;

pub mod flow {
    pub use crate::apps::settings::kit::slider;
    pub use crate::confirm::TypedName;
    pub use crate::parts::{pills, problem};
    pub use crate::welcome::{card, page, page_below, steps, text_button};
}

use std::borrow::Cow;

use anyhow::Result;
use gpui::{App, AssetSource, SharedString};

pub use innui::{
    DISPLAY, FONT, MONO, apple, chart, color, context_menu, copy_shortcut, dialog, format, input, mdstyle, measure,
    menu, motion, parts, poll, select, set_apple, set_keys, shortcut, sticky, super_key, super_shortcut,
};

/// innui's widgets, with icons that follow the person's icon pack.
pub mod widgets {
    use gpui::{Div, ElementId, ParentElement, Stateful, Styled, px};
    pub use innui::widgets::*;

    pub use crate::icon_set::{icon, icon_at};

    pub fn icon_button(id: impl Into<ElementId>, glyph: &str, theme: &innui::Theme) -> Stateful<Div> {
        button(id, "", Variant::Ghost, Size::Default, theme)
            .w(px(36.))
            .px_0()
            .child(icon(glyph).size(px(14.)).text_color(theme.foreground))
    }
}

pub use bar::{Bar, BarState};
pub use clipboard::ClipItem;
pub use desktop::Desktop;
pub use dock::{
    Dock, DockDrag, DockEvent, DockIcon, DockState, DockWindow, SearchItem, dock_buttons, file_icon, file_name,
    icon_element, image_from_data_url, keep_pin, store_icon,
};
pub use icon::{Builtin, Icons};
pub use launch::{builtins, keep_builtins};
pub use apps::gallery::{GalleryPreview, hide as hide_gallery};
pub use data::reset as forget_data;
pub use preview::Preview;
pub use session::Session;
pub use standalone::MockWindow;
pub use theme::{Accent, Theme, Wallpaper};
pub use wm::take_launch_origin;

/// Where windows go, for something that places them itself.
pub mod place_windows {
    pub use crate::wm::{COMPACT, DOCK, GAP, Layout, MIN, RADIUS, TOP, clamp, frame_for, zone_at};
}

const ASSETS: &[(&str, &[u8])] = &[
    (
        "icons/logo.svg",
        include_bytes!("../assets/icons/logo.svg"),
    ),
    (
        "icons/ring.svg",
        include_bytes!("../assets/icons/ring.svg"),
    ),
];

pub struct Assets;

const SOURCE: innui::Assets = innui::Assets { icons: &[], files: ASSETS };

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match icon_set::load(path) {
            Some(svg) => Ok(Some(Cow::Owned(svg))),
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
