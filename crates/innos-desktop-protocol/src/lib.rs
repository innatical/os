#[cfg(target_os = "linux")]
pub mod channel;
pub mod layout;
pub mod service;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct UiBuild {
    pub build: String,
    #[serde(default)]
    pub built: u64,
}

impl UiBuild {
    pub fn runs_on(&self, os: &str) -> bool {
        same_line(&self.build, os)
    }
}

/// A release's compatibility line, the `YY.WW` of `YY.WW.N`. Parts only work together on the same line.
pub fn line(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).splitn(3, '.');
    let year = parts.next()?.parse().ok()?;
    let week = parts.next()?.parse().ok()?;
    parts.next()?;
    Some((year, week))
}

pub fn same_line(a: &str, b: &str) -> bool {
    line(a).is_some_and(|a| line(b) == Some(a))
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    Max,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Default,
    Free,
}

impl Layout {
    pub fn loose(self) -> bool {
        matches!(self, Layout::Default | Layout::Free)
    }

    pub fn quarters(self) -> &'static [Layout] {
        use Layout::*;
        match self {
            Left => &[TopLeft, BottomLeft],
            Right => &[TopRight, BottomRight],
            TopLeft => &[TopLeft],
            TopRight => &[TopRight],
            BottomLeft => &[BottomLeft],
            BottomRight => &[BottomRight],
            Max | Default | Free => &[],
        }
    }

    pub fn up(self) -> Option<Layout> {
        use Layout::*;
        Some(match self {
            Left => TopLeft,
            Right => TopRight,
            BottomLeft => Left,
            BottomRight => Right,
            _ => return None,
        })
    }

    pub fn down(self) -> Option<Layout> {
        use Layout::*;
        Some(match self {
            Left => BottomLeft,
            Right => BottomRight,
            TopLeft => Left,
            TopRight => Right,
            _ => return None,
        })
    }

    pub fn side(self, right: bool) -> Layout {
        use Layout::*;
        match (self, right) {
            (TopLeft | TopRight, false) => TopLeft,
            (TopLeft | TopRight, true) => TopRight,
            (BottomLeft | BottomRight, false) => BottomLeft,
            (BottomLeft | BottomRight, true) => BottomRight,
            (_, false) => Left,
            (_, true) => Right,
        }
    }
}

/// How wide an app's window is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Width {
    pub usual: f32,
    /// Whether it never gets wider than `usual`, or half the screen if that's more.
    pub capped: bool,
}

impl Width {
    pub const DEFAULT: Width = Width { usual: 1152.0, capped: false };

    /// By the key the app opens with.
    pub fn of(key: &str) -> Width {
        let usual = match key.split('#').next().unwrap_or(key) {
            "settings" => return Width { usual: 860.0, capped: true },
            "terminal" => 900.0,
            "secrets" => 960.0,
            "files" | "manual" | "system" => 1000.0,
            _ => return Width::DEFAULT,
        };
        Width { usual, capped: false }
    }

    /// The widest it can be on a screen this wide, with windows `gap` apart.
    pub fn most(self, screen: f32, gap: f32) -> f32 {
        if self.capped { self.usual.max((screen - gap * 3.0) / 2.0) } else { f32::INFINITY }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Windows,
    Apps,
    System,
    Launch { id: String },
    Open {
        key: String,
        url: String,
        #[serde(default)]
        route: Option<String>,
        #[serde(default)]
        state: Option<Saved>,
        /// Where the icon it's opened from is, so its window can grow out of it.
        #[serde(default)]
        from: Option<Area>,
    },
    OpenLayer { name: String },
    /// From an app window: it has drawn what it should open with, so it can be shown.
    Ready,
    /// Where each window's button in the dock is, which minimizing windows shrink into.
    DockSpots { spots: Vec<DockSpot> },
    Focus {
        id: Option<u32>,
        /// Where what brought it forward is, so a minimized window can grow back out of it.
        #[serde(default)]
        from: Option<Area>,
    },
    Close { id: Option<u32> },
    Minimize { id: Option<u32> },
    Maximize { id: Option<u32> },
    Fullscreen { id: Option<u32> },
    Restore { id: Option<u32> },
    Snap { id: Option<u32>, layout: Layout },
    Move,
    Resize { edges: String },
    Route { route: String },
    Input { rects: Vec<Area> },
    Keyboard { take: bool },
    KeyboardLayout { layout: String },
    Wallpaper { image: String },
    /// From the dock or top bar: switch between light and dark, which the home view saves.
    Appearance { dark: bool },
    /// From a layer: blur what's under these parts of it from the next frame it draws.
    Backdrops { backdrops: Vec<Backdrop> },
    /// Hides every window and gives the home view all input until the person's password is given.
    Lock,
    /// From the home view: answers once innos has checked the password, unlocking if it was right.
    Unlock { password: String },
    Chrome {
        panel: [f32; 4],
        border: [f32; 4],
        #[serde(default)]
        look: Option<Look>,
    },
    Frame,
    Installer { request: Value },
    Brightness,
    SetBrightness {
        level: f32,
    },
    Sound,
    SetSound {
        #[serde(default)]
        volume: Option<f32>,
        #[serde(default)]
        muted: Option<bool>,
        #[serde(default)]
        output: Option<u32>,
        #[serde(default)]
        input_volume: Option<f32>,
        #[serde(default)]
        input_muted: Option<bool>,
        #[serde(default)]
        input: Option<u32>,
    },
    Displays,
    SetDisplay {
        name: String,
        #[serde(default)]
        mode: Option<DisplayMode>,
        #[serde(default)]
        scale: Option<f64>,
        #[serde(default)]
        hdr: Option<bool>,
        /// How bright ordinary content is while HDR is on, in nits.
        #[serde(default)]
        sdr_white: Option<u32>,
    },
    /// Places every display at once; positions are logical and the primary ends up at the origin.
    SetLayout {
        primary: String,
        screens: Vec<Placement>,
    },
    /// Outlines a display for a moment so it can be told apart from the others.
    HighlightDisplay {
        name: String,
        color: [f32; 4],
    },
    Pointer,
    SetPointer {
        #[serde(default)]
        speed: Option<f64>,
        #[serde(default)]
        natural: Option<bool>,
        #[serde(default)]
        tap: Option<bool>,
    },
    DefaultApps,
    SetDefaultApp { kind: String, id: String },
    /// Answers with a list of [`AppPermissions`], as do the two after it.
    Permissions,
    /// Without a yes or a no, the app asks again.
    SetPermission {
        app: String,
        what: String,
        #[serde(default)]
        allow: Option<bool>,
    },
    ForgetApp { app: String },
    EndApp { app: String },
    Keys,
    SetKeys {
        #[serde(default)]
        primary: Option<Primary>,
        #[serde(default)]
        clipboard_history: Option<bool>,
    },
    /// Answers with the clipboard's history, newest first. It also arrives as [`Event::Clipboard`] whenever it changes.
    Clipboard,
    /// Puts an earlier clip back on the clipboard.
    ClipboardUse { id: u64 },
    ClipboardPin { id: u64, pinned: bool },
    ClipboardRemove { id: u64 },
    /// Forgets every clip that isn't pinned.
    ClipboardClear,
    /// Answers with a clip's image as a data URL.
    ClipboardImage { id: u64 },
    /// Opens the file picker. Answers with a [`Picked`], or null if it was cancelled.
    PickFiles(Pick),
    /// From a permission window: what the person said.
    Permit { id: u64, allow: bool },
    /// From a permission window: how tall it has to be for what's in it.
    Fit { id: u64, height: i32 },
    /// Has the person give their password in a window of the desktop's own, for the app called `app`. Answers
    /// whether they did, and never with the password.
    Confirm { app: String, reason: String },
    /// Asks whether a store app's service may run, which takes an administrator's password in the same window.
    /// Answers whether it does now. `more` is whether it was allowed fewer powers before.
    AllowService {
        app: String,
        #[serde(default)]
        more: bool,
    },
    /// From that window: the password, which fails if it's wrong, or nothing if they cancelled. `username` is the
    /// administrator's account when it isn't the person's own.
    Confirmed {
        id: u64,
        #[serde(default)]
        username: Option<String>,
        password: Option<String>,
    },
    /// From a picker window: what was chosen, or nothing if it was cancelled.
    Picked {
        id: u64,
        #[serde(default)]
        paths: Option<Vec<String>>,
        #[serde(default)]
        filter: Option<usize>,
    },
    /// Answers with what's kept in the dock. It also arrives as [`Event::Pins`] whenever it changes.
    Pins,
    /// Keeps something in the dock at `at`, or moves it there if it's already kept. Without `at`,
    /// something new goes at the end and something kept stays where it is.
    AddPin {
        pin: Pin,
        #[serde(default)]
        at: Option<usize>,
    },
    RemovePin { pin: Pin },
    /// From a window whose files or apps were dragged and let go of: keeps them in the dock if the pointer
    /// is over it. Answers with a [`Dropped`], leaving the home screen to keep what's let go of there.
    DropOnDock {
        #[serde(default)]
        paths: Vec<String>,
        /// The keys of apps, as in [`Pin::App`].
        #[serde(default)]
        apps: Vec<String>,
    },
    /// Opens a file or folder with its default app. Answers false when there isn't one.
    OpenFile { path: String },
    /// Answers with the paired [`Phones`]. They also arrive as [`Event::Phones`] whenever they change.
    Phones,
    /// Starts showing a code to pair a phone with, or stops. Starting asks for the person's password first, and
    /// answers false if they didn't give it.
    PairPhone { on: bool },
    ForgetPhone { id: String },
    /// Lets a phone read what's copied, or stops it.
    AllowPhone { id: String, reads: bool },
    /// Ends the sign-in of a phone with this [`Phone::key`] to the person's innaticalID.
    SignOutPhone { key: String },
    /// Notes that the person knows about a phone that was [`Phone::new`] or [`Phone::asking`], without deciding anything.
    SeenPhone { id: String },
}

/// Where dragged files were let go of.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum Dropped {
    Dock,
    /// At this point of the home screen.
    Home { x: f32, y: f32 },
    Elsewhere,
}

/// Something kept in the dock. Paths are absolute, or start with `~/` for the person's home.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pin {
    /// An app by the key it opens with: a built-in app's key, or `linux/` and a Linux app's id.
    App { key: String },
    File {
        path: String,
        /// Filled in by the compositor; `inode/directory` for a folder.
        #[serde(default)]
        mime: String,
    },
}

impl Pin {
    pub const FOLDER: &str = "inode/directory";

    pub fn same(&self, other: &Pin) -> bool {
        match (self, other) {
            (Pin::App { key: a }, Pin::App { key: b }) => a == b,
            (Pin::File { path: a, .. }, Pin::File { path: b, .. }) => a == b,
            _ => false,
        }
    }

    pub fn folder(&self) -> bool {
        matches!(self, Pin::File { mime, .. } if mime == Self::FOLDER)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum PickMode {
    #[default]
    Open,
    Save,
    Folder,
}

/// What a file picker should offer. Paths are absolute, or start with `~/` for the person's home.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Pick {
    /// Set by the compositor, so the picker window can say which request it answers.
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub mode: PickMode,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub accept_label: Option<String>,
    #[serde(default)]
    pub filters: Vec<PickFilter>,
    #[serde(default)]
    pub filter: Option<usize>,
    /// The name a save starts with.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct PickFilter {
    pub name: String,
    #[serde(default)]
    pub globs: Vec<String>,
    #[serde(default)]
    pub mimes: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Picked {
    pub paths: Vec<String>,
    #[serde(default)]
    pub filter: Option<usize>,
}

/// All that `innos-portal` can ask the compositor for.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PortalRequest {
    /// Opens the file picker. Answers with a [`Picked`], or null if it was cancelled.
    PickFiles(Pick),
    /// Asks for the person's password for the app with this ID, if it's known which one it is. Answers whether
    /// they gave it.
    Confirm { app: Option<String>, reason: String },
    /// Closes the window that the request numbered `request` opened.
    Cancel { request: u64 },
    /// Opens a link in a confined app, by ID.
    OpenLink { app: String, link: String },
}

/// All that `innos-companion` can ask the compositor for, on behalf of a paired phone or to keep its own list.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompanionRequest {
    /// Has innos keep this, to get it back in [`CompanionEvent::Start`]. It holds the computer's key.
    Save { saved: Value },
    /// What Settings shows.
    Phones(Phones),
    Lock,
    /// Puts text on the clipboard, unless the screen is locked.
    Copy { text: String },
    /// Answers with the text that was copied last, or null if that wasn't text or was a password.
    Copied,
    /// Adds this computer to the person's innaticalID. Answers with an [`AccountPhones`], or null if they
    /// aren't signed in to one.
    Account {
        key: String,
        name: String,
        /// Whether to ask innatical again, rather than use an answer from the last hour.
        now: bool,
    },
}

/// The phones signed in to the same innaticalID as this computer.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct AccountPhones {
    pub phones: Vec<AccountPhone>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct AccountPhone {
    pub key: String,
    pub name: String,
}

/// What the compositor tells `innos-companion`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompanionEvent {
    Start {
        #[serde(default)]
        saved: Option<Value>,
    },
    Locked { locked: bool },
    Pair { on: bool },
    Forget { id: String },
    Seen { id: String },
    Allow { id: String, reads: bool },
}

/// The phones paired with this computer.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Phones {
    pub phones: Vec<Phone>,
    /// What the QR code says while a phone can be paired.
    #[serde(default)]
    pub code: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Phone {
    pub id: String,
    pub name: String,
    pub connected: bool,
    /// Whether it was added by the person's innaticalID, and they haven't been told yet.
    #[serde(default)]
    pub new: bool,
    #[serde(default)]
    pub key: String,
    /// Whether it's signed in to the person's innaticalID, however it was paired.
    #[serde(default)]
    pub account: bool,
    /// Whether it can read what's copied. Nothing until the person decided.
    #[serde(default)]
    pub reads: Option<bool>,
    /// Whether it tried to read what's copied and waits for the person to decide.
    #[serde(default)]
    pub asking: bool,
    /// When it last read what was copied, in seconds.
    #[serde(default)]
    pub read_at: Option<i64>,
}

/// One of an app's arguments. A file the person opened may be somewhere else for a confined app, so its
/// place is kept until that's known.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Argument {
    Text(String),
    File,
    FileUri,
}

impl Argument {
    pub fn fill(self, file: &str) -> String {
        match self {
            Self::Text(text) => text,
            Self::File => file.to_owned(),
            Self::FileUri => file_uri(file),
        }
    }
}

fn file_uri(path: &str) -> String {
    let mut uri = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// What the desktop tells `innos-confine`, a line of JSON each.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToConfined {
    /// The first message. `wayland` names the socket the app's windows come through. `opening` is a file
    /// the person opened with the app, which gets that one file.
    Start {
        path: String,
        args: Vec<Argument>,
        opening: Option<String>,
        wayland: String,
    },
    /// Starts an app from the store, which its record in [`StoreApp::FOLDER`] vouches for.
    StartStore {
        app: String,
        args: Vec<Argument>,
        opening: Option<String>,
        wayland: String,
    },
    /// Instead of starting something, answers with what each of the person's apps may do. The next two do too,
    /// after their change.
    Permissions,
    /// Without a yes or a no, the app asks again.
    Decide { app: String, what: String, allow: Option<bool> },
    Forget { app: String },
    /// Answers the last [`FromConfined::Ask`]. Without a yes or a no, it's refused but asked again next time.
    Answer { allow: Option<bool> },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromConfined {
    Started { app: String, publisher: Option<Publisher> },
    /// Before it starts: is this another version of the app called `name`?
    Same { name: String },
    Permissions { apps: Vec<AppPermissions> },
    /// The app has something open in a folder it was just refused, which it keeps until it ends.
    Kept { what: String },
    /// The app is paused until this is answered. `what` is one of the person's folders, like `Documents`.
    Ask { what: String },
    Failed { error: String },
    /// Before it starts: may the app's service run? innos takes the yes itself, with an administrator's password,
    /// and the answer here only says the question is over.
    Service { app: String, publisher: Publisher, powers: Vec<service::Power>, more: bool },
}

/// An app the store downloaded from its developer, for everyone on this computer. Only root can write these.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct StoreApp {
    pub id: String,
    pub name: String,
    pub version: String,
    /// Which of the sealed programs runs.
    pub sha256: String,
    /// Where it was downloaded from, like `acme.com` or `github.com/acme/editor`.
    pub publisher: String,
    #[serde(default)]
    pub icon: Option<String>,
    /// What its windows call themselves, when that isn't `id`.
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub mime: Vec<String>,
    #[serde(default)]
    pub service: Option<service::StoreService>,
    /// What starts it, like `/usr/lib/acme/acme`. Only for a Debian package.
    #[serde(default)]
    pub program: Option<String>,
}

impl StoreApp {
    /// Whether a package's program is somewhere packages' files are used from.
    pub fn valid_program(program: &str) -> bool {
        let plain = |part: &str| !part.is_empty() && part != "." && part != ".." && !part.chars().any(char::is_control);
        program.len() <= 200
            && ["/usr/", "/opt/"].iter().any(|top| program.strip_prefix(top).is_some_and(|rest| rest.split('/').all(plain)))
    }

    pub const FOLDER: &str = "/var/lib/innos-apps";

    pub fn valid_id(id: &str) -> bool {
        id.len() <= 150
            && id.split('.').count() >= 3
            && id.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    }

    pub fn read(folder: &std::path::Path, id: &str) -> std::io::Result<Self> {
        if !Self::valid_id(id) {
            return Err(std::io::Error::other("that isn't an app's ID"));
        }
        let app: Self = serde_json::from_slice(&std::fs::read(folder.join(format!("{id}.json")))?)?;
        if app.id != id {
            return Err(std::io::Error::other("that app's record is another's"));
        }
        Ok(app)
    }

    pub fn list(folder: &std::path::Path) -> Vec<Self> {
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
        files
            .filter_map(|file| Self::read(folder, file.file_name().to_str()?.strip_suffix(".json")?).ok())
            .collect()
    }
}

/// Who an app says made it, like `acme.com` or `github.com/acme/editor`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Publisher {
    pub name: String,
    /// Whether they say the same.
    pub vouched: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct AppPermissions {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub publisher: Option<Publisher>,
    pub answers: std::collections::BTreeMap<String, bool>,
    #[serde(default)]
    pub running: bool,
    /// Refused folders that it still has something open in.
    #[serde(default)]
    pub kept: Vec<String>,
}

/// What a permission window asks, in its route.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Permission {
    pub id: u64,
    pub app: String,
    #[serde(default)]
    pub publisher: Option<Publisher>,
    pub about: Question,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    Folder(String),
    /// Whether it's another version of the app with this name.
    Same(String),
    /// Whether a store app's service may run with these powers. `more` when it was allowed fewer before.
    Service { app: String, powers: Vec<service::Power>, more: bool },
    /// The person's password. `own` is whether innaticalOS wrote the reason, and not an app.
    Password { reason: String, own: bool },
}

/// What `innos-portal` tells apps about the desktop. It arrives as an event at the start and whenever it changes.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct PortalState {
    /// Nothing until the desktop UI has started.
    pub look: Option<Look>,
    /// Whether any display has HDR on.
    pub hdr: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
pub struct Brightness {
    pub available: bool,
    pub level: f32,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Sound {
    pub available: bool,
    pub volume: f32,
    pub muted: bool,
    pub outputs: Vec<SoundDevice>,
    pub input: Option<SoundLevel>,
    pub inputs: Vec<SoundDevice>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct SoundDevice {
    pub id: u32,
    pub name: String,
    pub default: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct SoundLevel {
    pub volume: f32,
    pub muted: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    /// In millihertz.
    pub refresh: u32,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Display {
    pub name: String,
    pub make: Option<String>,
    pub model: Option<String>,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
    pub scale: f64,
    pub modes: Vec<DisplayMode>,
    pub builtin: bool,
    /// Whether HDR is on, or none when the display can't show it.
    #[serde(default)]
    pub hdr: Option<bool>,
    #[serde(default)]
    pub sdr_white: u32,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Placement {
    pub name: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct PointerSettings {
    pub speed: f64,
    pub natural: bool,
    pub tap: bool,
    pub touchpad: bool,
}

/// Which key selects all, copies, pastes and cuts with A, C, V and X. Apps get Ctrl either way; other shortcuts always use Ctrl.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum Primary {
    /// The Command or Windows key.
    #[default]
    Super,
    Ctrl,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Keys {
    pub primary: Primary,
    pub clipboard_history: bool,
    /// Whether an Apple keyboard is plugged in, whose Super key is labelled ⌘.
    #[serde(default)]
    pub apple_keyboard: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Clip {
    pub id: u64,
    /// Up to the first few thousand characters of its text.
    pub text: Option<String>,
    pub image: Option<ClipImage>,
    pub pinned: bool,
    /// Milliseconds since the Unix epoch.
    pub copied: u64,
    /// The app it was copied from, when known.
    pub app: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct ClipImage {
    pub width: u32,
    pub height: u32,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct DefaultApp {
    pub kind: String,
    pub current: Option<String>,
    pub choices: Vec<AppChoice>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct AppChoice {
    pub id: String,
    pub name: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct DockSpot {
    pub id: u32,
    pub area: Area,
}

/// Blurs what's behind part of a layer, looking the same as GPUI's own blur with these numbers. It
/// weakens to nothing over the last `fade_right` pixels before its right edge.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Backdrop {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    pub blur: f32,
    pub saturate: f32,
    pub fade_right: f32,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
pub struct Saved {
    pub layout: Layout,
    pub float: Layout,
    #[serde(default)]
    pub rect: Option<Area>,
    #[serde(default)]
    pub back: Option<Layout>,
    #[serde(default)]
    pub minimized: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Info {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub decorated: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WindowState {
    pub id: u32,
    pub key: String,
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub decorated: bool,
    pub view: bool,
    pub app: Option<String>,
    pub route: Option<String>,
    pub layout: Layout,
    pub float: Layout,
    pub rect: Option<Area>,
    pub back: Option<Layout>,
    pub minimized: bool,
    pub frame: Option<Area>,
    #[serde(default)]
    pub fullscreen: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Windows { windows: Vec<WindowState>, focused: Option<u32> },
    State {
        max: bool,
        /// Drawn edge to edge with square corners, like when it's full screen or the screen is small.
        #[serde(default)]
        square: bool,
        #[serde(default)]
        fullscreen: bool,
    },
    Route { route: String },
    Shortcut { name: String },
    Layer { name: String, id: u32 },
    Look(Look),
    Frame(FrameState),
    Clipboard { clips: Vec<Clip> },
    Keys(Keys),
    Locked { locked: bool },
    Appearance { dark: bool },
    Pins { pins: Vec<Pin> },
    Phones(Phones),
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct FrameState {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub app: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub max: bool,
    #[serde(default)]
    pub square: bool,
    #[serde(default)]
    pub fullscreen: bool,
    pub focused: bool,
    /// Belongs to another window, like a dialog, so it can only be closed.
    #[serde(default)]
    pub child: bool,
    /// The app's own background as sRGB, from 0 to 1, which the frame is filled with.
    #[serde(default)]
    pub tint: Option<[f32; 3]>,
}

/// Whether text over an sRGB color reads better dark than white.
pub fn dark_ink(color: [f32; 3]) -> bool {
    let [r, g, b] = color.map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
    0.2126 * r + 0.7152 * g + 0.0722 * b > 0.27
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Look {
    pub accent: String,
    pub dark: bool,
    /// The accent as sRGB, from 0 to 1.
    #[serde(default)]
    pub color: Option<[f32; 3]>,
    #[serde(default)]
    pub icons: IconLook,
}

/// How the person has icons drawn.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct IconLook {
    /// The app icons' style, by name.
    #[serde(default)]
    pub style: String,
    #[serde(default)]
    pub pack: Option<IconPackFile>,
}

/// An icon pack in the person's files, on another server of their cluster if there's a `server`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct IconPackFile {
    #[serde(default)]
    pub server: Option<String>,
    pub path: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Envelope {
    pub seq: u64,
    #[serde(default)]
    pub view: Option<u32>,
    pub body: Value,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(untagged)]
pub enum Outgoing {
    Ok { seq: u64, ok: Value },
    Error { seq: u64, error: String },
    ViewEvent { event: Event, view: u32 },
    Event { event: Event },
    Command { command: Value },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ink_stands_out() {
        assert!(dark_ink([1.0, 1.0, 1.0]));
        assert!(dark_ink([1.0, 0.8, 0.2]));
        assert!(!dark_ink([0.12, 0.12, 0.12]));
        assert!(!dark_ink([0.345, 0.396, 0.949]));
    }

    #[test]
    fn matches_on_year_and_week() {
        assert_eq!(line("26.52.3"), Some((26, 52)));
        assert_eq!(line("v26.52.0-beta.1"), Some((26, 52)));
        assert!(same_line("26.52.0", "26.52.7-beta.2"));
        assert!(!same_line("26.52.0", "26.53.0"));
        assert!(!same_line("26.52", "26.52.0"));
        assert!(!same_line("dev", "dev"));
    }
}
