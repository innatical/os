#[cfg(target_os = "linux")]
pub mod channel;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    Restore { id: Option<u32> },
    Snap { id: Option<u32>, layout: Layout },
    Move,
    Resize { edges: String },
    Route { route: String },
    Input { rects: Vec<Area> },
    Keyboard { take: bool },
    KeyboardLayout { layout: String },
    Wallpaper { image: String },
    Chrome {
        panel: [f32; 4],
        border: [f32; 4],
        #[serde(default)]
        look: Option<Look>,
    },
    Frame,
    Installer { request: Value },
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct DockSpot {
    pub id: u32,
    pub area: Area,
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
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Windows { windows: Vec<WindowState>, focused: Option<u32> },
    State { max: bool },
    Route { route: String },
    Shortcut { name: String },
    Layer { name: String, id: u32 },
    Look(Look),
    Frame(FrameState),
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct FrameState {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub app: Option<String>,
    pub max: bool,
    pub focused: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Look {
    pub accent: String,
    pub dark: bool,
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
