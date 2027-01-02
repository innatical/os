use std::{path::PathBuf, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result, bail};
use gpui::App;
use ui::{
    prefs::{Mode, Prefs},
    term::{Events, Host, Link, PtyEvent, PtyLink},
};

use crate::fake::Fake;

pub const ACCENTS: [&str; 5] = ["inndigo", "ember", "moss", "plum", "graphite"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Screen {
    Home,
    SignIn,
    Setup,
    Lock,
    RecoveryKey,
    Unlock,
    UnlockKey,
    Installer,
}

impl Screen {
    pub fn desktop_only(self) -> bool {
        matches!(self, Screen::Lock | Screen::RecoveryKey | Screen::Unlock | Screen::UnlockKey | Screen::Installer)
    }
}

/// The accent an edition has until someone picks one.
pub fn default_accent(server: bool) -> &'static str {
    if server { "graphite" } else { "inndigo" }
}

/// The app in `manual#backups`.
pub fn app_of(name: &str) -> &str {
    name.split('#').next().unwrap_or(name)
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Click(f32, f32),
    RightClick(f32, f32),
    Drag((f32, f32), (f32, f32)),
    /// Scrolls down this far at a point.
    Scroll((f32, f32), f32),
    Press(String),
    Type(String),
    /// Lets this many seconds pass.
    Wait(u32),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Scene {
    pub sizes: Vec<(f32, f32)>,
    pub scale: f32,
    pub dark: bool,
    pub accent: String,
    pub vivid: bool,
    /// The path of an icon pack.
    pub icon_pack: Option<String>,
    pub server: bool,
    pub screen: Screen,
    pub online: bool,
    /// The store's apps that are installed, by name or ID, or the usual ones.
    pub installed: Option<Vec<String>>,
    /// Files with answers to use instead of the usual ones.
    pub data: Vec<String>,
    /// Whether an app is asking to use a folder.
    pub ask: bool,
    /// Whether an app is asking for the person's password.
    pub confirm: bool,
    /// Whether the person's innaticalID just added a phone.
    pub new_phone: bool,
    /// Whether a phone wants to read what's copied.
    pub phone_asks: bool,
    pub apps: Vec<(String, String)>,
    pub steps: Vec<Step>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            sizes: vec![(1280., 800.)],
            scale: 2.,
            dark: true,
            accent: String::new(),
            vivid: false,
            icon_pack: None,
            server: false,
            screen: Screen::Home,
            online: false,
            installed: None,
            data: Vec::new(),
            ask: false,
            confirm: false,
            new_phone: false,
            phone_asks: false,
            apps: Vec::new(),
            steps: Vec::new(),
        }
    }
}

fn pair(text: &str, by: char) -> Option<(f32, f32)> {
    let (a, b) = text.split_once(by)?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn is_place(place: &str) -> bool {
    matches!(place, "default" | "max" | "left" | "right" | "top-left" | "top-right" | "bottom-left" | "bottom-right")
        || pair(place, 'x').is_some()
}

impl Scene {
    pub fn parse(args: &[String]) -> Result<(Self, Option<PathBuf>)> {
        let mut scene = Self { online: true, ..Self::default() };
        let mut out = None;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--size" | "--sizes" => {
                    let sizes = value()?;
                    scene.sizes = sizes
                        .split(',')
                        .map(|s| pair(s, 'x').filter(|(w, h)| *w >= 1. && *h >= 1.).with_context(|| format!("{s} isn't a size like 1280x800")))
                        .collect::<Result<_>>()?;
                }
                "--scale" => scene.scale = value()?.parse().ok().filter(|s| (0.5..=4.).contains(s)).context("--scale is from 0.5 to 4")?,
                "--light" => scene.dark = false,
                "--dark" => scene.dark = true,
                "--accent" => {
                    let name = value()?;
                    if !ACCENTS.contains(&name.as_str()) {
                        bail!("{name} isn't one of {}", ACCENTS.join(", "));
                    }
                    scene.accent = name.clone();
                }
                "--vivid" => scene.vivid = true,
                "--icon-pack" => scene.icon_pack = Some(value()?.clone()),
                "--server" => scene.server = true,
                "--offline" => scene.online = false,
                "--data" => scene.data.push(value()?.clone()),
                "--ask" => scene.ask = true,
                "--confirm" => scene.confirm = true,
                "--new-phone" => scene.new_phone = true,
                "--phone-asks" => scene.phone_asks = true,
                "--installed" => {
                    let apps = value()?.split(',').map(|app| app.trim().to_owned()).filter(|app| !app.is_empty() && app != "none");
                    scene.installed = Some(apps.collect());
                }
                "--screen" => {
                    scene.screen = match value()?.as_str() {
                        "home" => Screen::Home,
                        "sign-in" => Screen::SignIn,
                        "setup" => Screen::Setup,
                        "lock" => Screen::Lock,
                        "recovery-key" => Screen::RecoveryKey,
                        "unlock" => Screen::Unlock,
                        "unlock-key" => Screen::UnlockKey,
                        "installer" => Screen::Installer,
                        other => bail!("{other} isn't home, sign-in, setup, lock, recovery-key, unlock, unlock-key or installer"),
                    }
                }
                "--click" | "--right-click" => {
                    let at = value()?;
                    let (x, y) = pair(at, ',').with_context(|| format!("{at} isn't a point like 200,120"))?;
                    scene.steps.push(if arg == "--click" { Step::Click(x, y) } else { Step::RightClick(x, y) });
                }
                "--drag" => {
                    let path = value()?;
                    let ends = path.split_once(':').and_then(|(from, to)| pair(from, ',').zip(pair(to, ',')));
                    let (from, to) = ends.with_context(|| format!("{path} isn't two points like 200,120:640,400"))?;
                    scene.steps.push(Step::Drag(from, to));
                }
                "--scroll" => {
                    let text = value()?;
                    let parts = text.split_once(':').and_then(|(at, by)| pair(at, ',').zip(by.parse().ok()));
                    let (at, by) = parts.with_context(|| format!("{text} isn't a point and a distance like 200,120:400"))?;
                    scene.steps.push(Step::Scroll(at, by));
                }
                "--press" => scene.steps.push(Step::Press(value()?.clone())),
                "--type" => scene.steps.push(Step::Type(value()?.clone())),
                "--wait" => {
                    let text = value()?;
                    scene.steps.push(Step::Wait(text.parse().ok().with_context(|| format!("{text} isn't a number of seconds"))?));
                }
                flag if flag.starts_with("--") => bail!("there's no {flag}"),
                path if path.ends_with(".png") => out = Some(path.into()),
                app => scene.apps.push(app_at(app)?),
            }
        }
        if scene.server && scene.screen.desktop_only() {
            bail!("only a desktop has that screen");
        }
        if scene.server && scene.installed.is_some() {
            bail!("only a desktop has the store's apps installed");
        }
        if scene.ask && (scene.server || scene.screen != Screen::Home) {
            bail!("apps only ask on a desktop's home screen");
        }
        Ok((scene, out))
    }

    /// The `just desktop shot` command that makes this picture.
    pub fn command(&self) -> String {
        let mut words = vec!["just desktop shot".to_owned()];
        let sizes: Vec<_> = self.sizes.iter().map(|(w, h)| format!("{w}x{h}")).collect();
        words.push(format!("--size {}", sizes.join(",")));
        if !self.dark {
            words.push("--light".into());
        }
        if !self.accent.is_empty() {
            words.push(format!("--accent {}", self.accent));
        }
        if self.vivid {
            words.push("--vivid".into());
        }
        if let Some(pack) = &self.icon_pack {
            words.push(format!("--icon-pack {pack}"));
        }
        if self.server {
            words.push("--server".into());
        }
        match self.screen {
            Screen::Home => {}
            Screen::SignIn => words.push("--screen sign-in".into()),
            Screen::Setup => words.push("--screen setup".into()),
            Screen::Lock => words.push("--screen lock".into()),
            Screen::RecoveryKey => words.push("--screen recovery-key".into()),
            Screen::Unlock => words.push("--screen unlock".into()),
            Screen::UnlockKey => words.push("--screen unlock-key".into()),
            Screen::Installer => words.push("--screen installer".into()),
        }
        words.extend(self.data.iter().map(|file| format!("--data {file}")));
        if self.ask {
            words.push("--ask".into());
        }
        if self.confirm {
            words.push("--confirm".into());
        }
        if self.new_phone {
            words.push("--new-phone".into());
        }
        if self.phone_asks {
            words.push("--phone-asks".into());
        }
        if !self.online {
            words.push("--offline".into());
        }
        if let Some(apps) = self.installed.as_ref().filter(|_| !self.server) {
            let apps = if apps.is_empty() { "none".to_owned() } else { apps.join(",") };
            words.push(if apps.contains(' ') { format!("--installed '{apps}'") } else { format!("--installed {apps}") });
        }
        words.extend(self.apps.iter().map(|(key, place)| {
            let app = if place == "default" { key.clone() } else { format!("{key}@{place}") };
            if key.contains('#') { format!("'{app}'") } else { app }
        }));
        words.push("desktop.png".into());
        words.join(" ")
    }
}

fn app_at(text: &str) -> Result<(String, String)> {
    let (app, place) = match text.rsplit_once('@') {
        Some((app, place)) if is_place(place) => (app, place),
        Some((_, place)) if !text.contains('#') => bail!("{place} isn't a place like left, or a size like 560x700"),
        _ => (text, "default"),
    };
    let key = app_of(app);
    if !key.starts_with("app/") && !ui::Builtin::ALL.iter().any(|b| b.key() == key) {
        bail!("there's no app called {key}");
    }
    Ok((app.to_owned(), place.to_owned()))
}

pub fn setup(scene: &Scene, fake: &Arc<Fake>, cx: &mut App) -> Result<()> {
    ui::hide_gallery();
    let look = fake.look();
    let mode = if scene.dark { Mode::Dark } else { Mode::Light };
    let prefs = Prefs::new(look, mode, scene.dark, !scene.server, Rc::new(|_, _| {}));
    ui::init(cx, prefs.with_default_accent(default_accent(scene.server)))?;
    cx.set_http_client(fake.clone());
    cx.set_global(Host::Local(Rc::new(shell)));
    Ok(())
}

const PROMPT: &str = "\x1b[34msam@studio\x1b[0m:\x1b[36m~\x1b[0m$ ";

struct Shell(Events);

impl PtyLink for Shell {
    fn write(&self, data: &[u8]) {
        let mut out = Vec::new();
        for byte in data {
            match byte {
                b'\r' => out.extend(format!("\r\n{PROMPT}").bytes()),
                0x7f => out.extend(b"\x08 \x08"),
                byte => out.push(*byte),
            }
        }
        let _ = self.0.unbounded_send(PtyEvent::Output(out));
    }

    fn resize(&self, _: u16, _: u16) {}

    fn close(&self) {}
}

/// A shell that only repeats what's typed, so nothing runs on this computer.
fn shell(_: u16, _: u16, events: Events) -> Result<Link, String> {
    let text = format!(
        "{PROMPT}ls\r\n\x1b[34mDocuments  Downloads  Music  Pictures  Projects  Videos\x1b[0m  Packing list.txt\r\n\
         {PROMPT}uname -sm\r\nLinux x86_64\r\n{PROMPT}"
    );
    let _ = events.unbounded_send(PtyEvent::Process("bash".into()));
    let _ = events.unbounded_send(PtyEvent::Output(text.into_bytes()));
    Ok(Rc::new(Shell(events)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<(Scene, Option<PathBuf>)> {
        Scene::parse(&text.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn the_command_makes_the_same_scene() {
        let text = "--size 1160x760,620x900 --light --accent moss --vivid --icon-pack pack.json --data a.json --data b.json --ask --confirm --new-phone --phone-asks --offline --installed firefox,org.blender.Blender files@left secrets@560x700 terminal shot.png";
        let (scene, out) = parse(text).unwrap();
        assert_eq!(out, Some("shot.png".into()));
        assert_eq!(scene.apps[1], ("secrets".into(), "560x700".into()));
        for scene in [scene, parse("--server").unwrap().0, parse("--installed none").unwrap().0] {
            let again = scene.command();
            assert_eq!(parse(again.strip_prefix("just desktop shot ").unwrap()).unwrap().0, scene);
        }
    }

    #[test]
    fn mistakes_are_caught() {
        for wrong in ["--size big", "--accent pink", "files@middle", "notepad", "--nope", "--click", "--drag 200,120","--server --screen lock", "--server --ask","--server --installed firefox"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
        assert_eq!(parse("files#folder:~/a@b").unwrap().0.apps[0].1, "default");
    }
}
