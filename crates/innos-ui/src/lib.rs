mod account_prompt;
mod apps;
mod backdrop;
mod bar;
mod chart;
mod clipboard;
mod clock;
pub mod control;
pub mod context_menu;
pub mod color;
mod data;
mod desktop;
mod dialog;
mod dock;
mod errors;
mod fa_icons;
pub mod format;
mod glyphs;
mod home;
pub mod icon;
mod input;
mod installer;
mod jobs;
mod launch;
pub mod linux;
mod mdstyle;
mod measure;
mod lock;
mod menu;
mod motion;
mod parts;
mod palette;
mod place;
pub mod picker;
pub mod prefs;
pub mod poll;
mod preview;
mod select;
pub mod session;
mod server_setup;
mod shell;
mod greeter;
mod greeting;
mod signin;
mod standalone;
mod sticky;
pub mod theme;
mod wallpaper;
mod welcome;
pub mod widgets;
mod wm;
mod zonemap;

pub mod flow {
    pub use crate::apps::settings::kit::slider;
    pub use crate::parts::{pills, problem};
    pub use crate::welcome::{card, page, page_below, steps, text_button};
}

use std::{
    borrow::Cow,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::Result;
use gpui::{App, AssetSource, SharedString};

pub use bar::{Bar, BarState};
pub use clipboard::ClipItem;
pub use desktop::Desktop;
pub use dock::{
    Dock, DockEvent, DockIcon, DockState, DockWindow, SearchItem, icon_element, image_from_data_url,
};
pub use icon::{Builtin, Icons};
pub use launch::{builtins, keep_builtins};
pub use apps::gallery::GalleryPreview;
pub use preview::Preview;
pub use session::Session;
pub use theme::{Accent, Theme, Wallpaper};
pub use wm::take_launch_origin;

pub const FONT: &str = "Inter";
pub const DISPLAY: &str = "Allo";
pub const MONO: &str = "IBM Plex Mono";

static APPLE: AtomicBool = AtomicBool::new(cfg!(target_os = "macos"));

static SUPER_COPY: AtomicBool = AtomicBool::new(false);
static APPLE_KEYBOARD: AtomicBool = AtomicBool::new(false);

pub fn set_apple(apple: bool) {
    APPLE.store(apple, Ordering::Relaxed);
}

pub fn apple() -> bool {
    APPLE.load(Ordering::Relaxed)
}

/// What the shell's compositor said: whether Super+A, C, V and X select all, copy, paste and cut,
/// and whether an Apple keyboard, whose Super key says ⌘, is plugged in.
pub fn set_keys(super_copy: bool, apple_keyboard: bool) {
    SUPER_COPY.store(super_copy, Ordering::Relaxed);
    APPLE_KEYBOARD.store(apple_keyboard, Ordering::Relaxed);
}

/// What the Super key is called: ⌘ on Apple keyboards, Super elsewhere.
pub fn super_key() -> &'static str {
    if apple() || APPLE_KEYBOARD.load(Ordering::Relaxed) { "⌘" } else { "Super" }
}

/// How a shortcut is written, like ⌘K or Ctrl K.
pub fn shortcut(keys: &str) -> String {
    if apple() { format!("⌘{}", keys.replace(' ', "")) } else { format!("Ctrl {keys}") }
}

/// How a shortcut held with Super is written, like ⌘ Space or Super Space.
pub fn super_shortcut(key: &str) -> String {
    format!("{} {key}", super_key())
}

/// How select all, copy, paste and cut are written, like ⌘C, Super+C or Ctrl+C for `"C"`.
pub fn copy_shortcut(key: &str) -> String {
    match (apple() || SUPER_COPY.load(Ordering::Relaxed), super_key()) {
        (true, "⌘") => format!("⌘{key}"),
        (true, name) => format!("{name}+{key}"),
        (false, _) => format!("Ctrl+{key}"),
    }
}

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
        "icons/seam.svg",
        include_bytes!("../assets/icons/seam.svg"),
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
        "icons/window-layout.svg",
        include_bytes!("../assets/icons/window-layout.svg"),
    ),
    (
        "icons/window-close.svg",
        include_bytes!("../assets/icons/window-close.svg"),
    ),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(name) = path
            .strip_prefix("icons/fa/")
            .and_then(|p| p.strip_suffix(".svg"))
        {
            return Ok(fa_icons::FA
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, svg)| Cow::Borrowed(svg.as_bytes())));
        }
        Ok(ASSETS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

pub fn init(cx: &mut App, prefs: prefs::Prefs) -> Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Medium.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/Inter-SemiBold.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/Allo-ExtraBold.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/Allo-Medium.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf").as_slice()),
    ])?;
    prefs::install(prefs, cx);
    input::bind(cx);
    cx.set_global(Icons::default());
    Ok(())
}
