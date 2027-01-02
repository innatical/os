use std::{collections::HashMap, rc::Rc};

use api::LookPrefs;
use gpui::App;
use serde::{Deserialize, Serialize};

use crate::{
    session::Session,
    theme::{Accent, IconPack, Theme, Wallpaper},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    System,
    Light,
    Dark,
}

impl Mode {
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

pub type Store = Rc<dyn Fn(&str, Option<String>)>;

pub const LOOK_KEY: &str = "innos-desktop-look";
pub const MODE_KEY: &str = "inn-ui-theme";
pub const SIDEBAR_KEY: &str = "innos-sidebar-widths";
pub const WALLPAPER_KEY: &str = "innos-wallpaper";

pub const DEPLOY_KEY: &str = "innos-deploy-sidebar";

/// How Deploy shows a project's services.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeployList {
    /// Whether they're in a list instead of on a map.
    pub list: bool,
}

pub struct Prefs {
    pub deploy: DeployList,
    pub look: LookPrefs,
    pub mode: Mode,
    pub system_dark: bool,
    pub on_desktop: bool,
    pub sidebars: HashMap<String, f32>,
    default_accent: &'static str,
    onboarding: Option<Theme>,
    store: Store,
}

impl gpui::Global for Prefs {}

impl Prefs {
    pub fn new(look: LookPrefs, mode: Mode, system_dark: bool, on_desktop: bool, store: Store) -> Self {
        Self {
            deploy: DeployList::default(),
            look,
            mode,
            system_dark,
            on_desktop,
            sidebars: HashMap::new(),
            default_accent: "inndigo",
            onboarding: None,
            store,
        }
    }

    pub fn with_default_accent(mut self, name: &'static str) -> Self {
        self.default_accent = name;
        self
    }

    pub fn with_sidebar(mut self, saved: Option<&str>) -> Self {
        self.sidebars = saved.and_then(|w| serde_json::from_str(w).ok()).unwrap_or_default();
        self
    }

    pub fn with_deploy(mut self, saved: Option<&str>) -> Self {
        self.deploy = saved.and_then(|list| serde_json::from_str(list).ok()).unwrap_or_default();
        self
    }

    pub fn dark(&self) -> bool {
        match self.mode {
            Mode::Dark => true,
            Mode::Light => false,
            Mode::System => self.system_dark,
        }
    }

    pub fn theme(&self) -> Theme {
        if let Some(theme) = self.onboarding {
            return theme;
        }
        self.look_theme(&self.look, self.dark())
    }

    pub fn person_theme(&self, look: &LookPrefs) -> Theme {
        let dark = match look.mode.as_deref().and_then(Mode::named) {
            Some(Mode::Light) => false,
            Some(Mode::System) => self.system_dark,
            Some(Mode::Dark) | None => true,
        };
        self.look_theme(look, dark)
    }

    pub fn accent_name<'a>(&self, look: &'a LookPrefs) -> &'a str {
        if look.accent.is_empty() { self.default_accent } else { &look.accent }
    }

    /// Whether someone chose the accent themselves. The welcome saves the default one for everybody.
    pub fn picked_accent(&self) -> bool {
        let look = &self.look;
        !look.match_wallpaper && !look.accent.is_empty() && look.accent != self.default_accent
    }

    fn look_theme(&self, look: &LookPrefs, dark: bool) -> Theme {
        Theme::new(Accent::named(self.accent_name(look)), dark)
            .with_wallpaper(Wallpaper::named(&look.wallpaper))
            .with_icons(IconPack::named(&look.icons))
    }

    fn first_theme(&self) -> Theme {
        Theme::new(Accent::named(self.default_accent), true)
    }
}

pub fn install(prefs: Prefs, cx: &mut App) {
    crate::format::set_clock24(prefs.look.clock24);
    let theme = prefs.theme();
    cx.set_global(prefs);
    crate::theme::set(theme, cx);
}

/// Picks up what [`remember_wallpaper`] kept.
pub fn recall_wallpaper(text: Option<&str>, cx: &mut App) {
    if let Some(text) = text {
        crate::palette::recall(text, cx);
    }
}

/// Keeps a tiny copy of someone's own wallpaper in the browser, for the moment before it loads. `None` forgets it.
pub(crate) fn remember_wallpaper(text: Option<String>, cx: &App) {
    if cfg!(target_family = "wasm")
        && let Some(prefs) = cx.try_global::<Prefs>()
    {
        (prefs.store)(WALLPAPER_KEY, text);
    }
}

fn apply(cx: &mut App) {
    let theme = cx.global::<Prefs>().theme();
    if *cx.global::<Theme>() != theme {
        crate::theme::set(theme, cx);
        cx.refresh_windows();
    }
}

pub fn adopt_look(look: LookPrefs, cx: &mut App) {
    let prefs = cx.global_mut::<Prefs>();
    if let Ok(text) = serde_json::to_string(&look) {
        (prefs.store)(LOOK_KEY, Some(text));
    }
    let redraw = prefs.look.clock24 != look.clock24 || prefs.look.greeting != look.greeting || prefs.look.favorites != look.favorites;
    crate::format::set_clock24(look.clock24);
    if let Some(mode) = look.mode.as_deref().and_then(Mode::named) {
        prefs.mode = mode;
        (prefs.store)(MODE_KEY, Some(mode.name().into()));
    }
    let pack = look.icon_pack.clone();
    let own = look.wallpaper == "custom";
    prefs.look = look;
    if !own {
        remember_wallpaper(None, cx);
    }
    apply(cx);
    crate::icon_pack::show(pack, cx);
    if redraw {
        cx.refresh_windows();
    }
}

pub fn set_look(change: impl FnOnce(&mut LookPrefs), cx: &mut App) {
    let mut look = cx.global::<Prefs>().look.clone();
    change(&mut look);
    adopt_look(look.clone(), cx);
    if let Some(session) = cx.try_global::<Session>() {
        let api = session.api.clone();
        cx.background_executor()
            .spawn(async move {
                let _ = api.save_look(&look).await;
            })
            .detach();
    }
}

pub fn set_sidebar(app: &str, width: f32, save: bool, cx: &mut App) {
    if !cx.has_global::<Prefs>() {
        return;
    }
    let prefs = cx.global_mut::<Prefs>();
    prefs.sidebars.insert(app.to_owned(), width);
    if save && let Ok(text) = serde_json::to_string(&prefs.sidebars) {
        (prefs.store)(SIDEBAR_KEY, Some(text));
    }
}

pub fn set_deploy(change: impl FnOnce(&mut DeployList), cx: &mut App) {
    if !cx.has_global::<Prefs>() {
        return;
    }
    let prefs = cx.global_mut::<Prefs>();
    change(&mut prefs.deploy);
    if let Ok(text) = serde_json::to_string(&prefs.deploy) {
        (prefs.store)(DEPLOY_KEY, Some(text));
    }
}

/// Changes which edition's accent is used until someone picks one, for the demo.
pub fn set_default_accent(name: &'static str, cx: &mut App) {
    cx.global_mut::<Prefs>().default_accent = name;
    apply(cx);
}

pub fn set_onboarding(on: bool, cx: &mut App) {
    let prefs = cx.global_mut::<Prefs>();
    prefs.onboarding = on.then(|| prefs.first_theme());
    apply(cx);
}

pub fn preview_onboarding(theme: Theme, cx: &mut App) {
    cx.global_mut::<Prefs>().onboarding = Some(theme);
    apply(cx);
}

pub fn set_mode(mode: Mode, cx: &mut App) {
    let prefs = cx.global_mut::<Prefs>();
    prefs.mode = mode;
    (prefs.store)(MODE_KEY, Some(mode.name().into()));
    set_look(|look| look.mode = Some(mode.name().into()), cx);
}

pub fn preview_person(look: Option<&LookPrefs>, cx: &mut App) {
    let prefs = cx.global::<Prefs>();
    let theme = look.map_or_else(|| prefs.first_theme(), |look| prefs.person_theme(look));
    preview_onboarding(theme, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_chosen_accent_counts_as_picked() {
        let picked = |accent: &str, match_wallpaper| {
            let look = LookPrefs { accent: accent.into(), match_wallpaper, ..Default::default() };
            Prefs::new(look, Mode::Dark, true, true, Rc::new(|_, _| {})).picked_accent()
        };
        assert!(!picked("", false));
        assert!(!picked("inndigo", false));
        assert!(!picked("#c86432", true));
        assert!(picked("moss", false));
        assert!(picked("#c86432", false));
    }

    #[test]
    fn a_picked_accent_beats_the_default() {
        let accent = |picked: &str, default| {
            let look = LookPrefs { accent: picked.into(), ..Default::default() };
            let prefs = Prefs::new(look, Mode::Dark, true, false, Rc::new(|_, _| {}));
            prefs.with_default_accent(default).theme().accent
        };
        assert_eq!(accent("", "inndigo"), Accent::INNDIGO);
        assert_eq!(accent("", "graphite"), Accent::GRAPHITE);
        assert_eq!(accent("inndigo", "graphite"), Accent::INNDIGO);
    }
}
