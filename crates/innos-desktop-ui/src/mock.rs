use std::{cell::RefCell, rc::Rc};

use gpui::{
    App, AppContext, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds, WindowOptions, actions,
    prelude::*, px, size,
};
use gpui_platform::application;
use innos_desktop_protocol::{Display, DisplayMode, Placement, layout::settle};
use serde::Deserialize;
use serde_json::Value;
use ui::{
    Assets, Builtin, MockWindow,
    session::{Session, View},
};

actions!(innos, [Quit, CloseWindow, Minimize]);

fn mode(width: u32, height: u32, refresh: u32) -> DisplayMode {
    DisplayMode { width, height, refresh: refresh * 1000 }
}

#[allow(clippy::too_many_arguments)]
fn display(name: &str, make: Option<&str>, model: Option<&str>, current: DisplayMode, scale: f64, modes: Vec<DisplayMode>, builtin: bool, hdr: Option<bool>) -> Display {
    Display {
        name: name.into(),
        make: make.map(Into::into),
        model: model.map(Into::into),
        width: current.width,
        height: current.height,
        refresh: current.refresh,
        scale,
        modes,
        builtin,
        hdr,
        sdr_white: 203,
        x: 0,
        y: 0,
        primary: false,
    }
}

fn screens(count: usize) -> Vec<Display> {
    let dell = display(
        "DP-1",
        Some("Dell"),
        Some("U2720Q"),
        mode(3840, 2160, 60),
        1.5,
        vec![mode(3840, 2160, 60), mode(3840, 2160, 30), mode(2560, 1440, 60), mode(1920, 1080, 60)],
        false,
        None,
    );
    let lg = display(
        "HDMI-A-1",
        Some("LG"),
        Some("27GL850"),
        mode(2560, 1440, 144),
        1.0,
        vec![mode(2560, 1440, 144), mode(2560, 1440, 120), mode(2560, 1440, 60), mode(1920, 1080, 60)],
        false,
        Some(false),
    );
    let laptop = display(
        "eDP-1",
        Some("BOE"),
        None,
        mode(2256, 1504, 60),
        1.5,
        vec![mode(2256, 1504, 60), mode(1920, 1280, 60)],
        true,
        None,
    );
    let (mut all, wanted) = match count {
        1 => (vec![laptop], vec![(0, 0)]),
        2 => (vec![dell, laptop], vec![(0, 0), (528, 1440)]),
        _ => (vec![dell, lg, laptop], vec![(0, 0), (2560, -120), (528, 1440)]),
    };
    place(&mut all, &wanted);
    all
}

fn logical(d: &Display) -> (i32, i32) {
    ((d.width as f64 / d.scale).round() as i32, (d.height as f64 / d.scale).round() as i32)
}

fn place(all: &mut [Display], wanted: &[(i32, i32)]) {
    let sizes: Vec<(i32, i32)> = all.iter().map(logical).collect();
    for (i, (d, at)) in all.iter_mut().zip(settle(&sizes, wanted)).enumerate() {
        (d.x, d.y) = at;
        d.primary = i == 0;
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Ask {
    Displays,
    SetDisplay {
        name: String,
        #[serde(default)]
        mode: Option<DisplayMode>,
        #[serde(default)]
        scale: Option<f64>,
        #[serde(default)]
        hdr: Option<bool>,
        #[serde(default)]
        sdr_white: Option<u32>,
    },
    SetLayout {
        primary: String,
        screens: Vec<Placement>,
    },
}

fn answer(all: &mut Vec<Display>, body: Value) -> Result<Value, String> {
    let ask: Ask = serde_json::from_value(body.clone()).map_err(|_| format!("The mock doesn't answer {}.", body["type"]))?;
    match ask {
        Ask::Displays => {}
        Ask::SetDisplay { name, mode, scale, hdr, sdr_white } => {
            let d = all.iter_mut().find(|d| d.name == name).ok_or("no such display")?;
            if let Some(m) = mode {
                (d.width, d.height, d.refresh) = (m.width, m.height, m.refresh);
            }
            d.scale = scale.unwrap_or(d.scale);
            d.hdr = d.hdr.map(|on| hdr.unwrap_or(on));
            d.sdr_white = sdr_white.unwrap_or(d.sdr_white);
            let wanted: Vec<(i32, i32)> = all.iter().map(|d| (d.x, d.y)).collect();
            place(all, &wanted);
        }
        Ask::SetLayout { primary, screens } => {
            for p in &screens {
                if let Some(d) = all.iter_mut().find(|d| d.name == p.name) {
                    (d.x, d.y) = (p.x, p.y);
                }
            }
            all.sort_by_key(|d| d.name != primary);
            let wanted: Vec<(i32, i32)> = all.iter().map(|d| (d.x, d.y)).collect();
            place(all, &wanted);
        }
    }
    serde_json::to_value(&*all).map_err(|e| e.to_string())
}

fn act(body: Value, cx: &mut App) {
    cx.defer(move |cx| {
        let Some(window) = cx.windows().first().copied() else { return };
        let _ = window.update(cx, |_, window, _cx| match body["type"].as_str().unwrap_or_default() {
            "close" => window.remove_window(),
            "minimize" => window.minimize_window(),
            "fullscreen" => window.toggle_fullscreen(),
            _ if window.is_fullscreen() => window.toggle_fullscreen(),
            #[cfg(target_os = "macos")]
            "snap" => crate::mac::snap(body["layout"].as_str().unwrap_or_default(), window, _cx),
            #[cfg(target_os = "macos")]
            "maximize" => crate::mac::snap("max", window, _cx),
            #[cfg(target_os = "macos")]
            "restore" => crate::mac::snap("restore", window, _cx),
            _ => {}
        });
    });
}

fn builtin(route: &str) -> Option<Builtin> {
    let key = route.split('#').next();
    Builtin::ALL.into_iter().find(|b| Some(b.key()) == key)
}

fn open(key: &'static str, section: Option<&'static str>, cx: &mut App) {
    let name = builtin(key).map_or(key, Builtin::name);
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &CloseWindow, cx| cx.quit());
    cx.on_action(|_: &Minimize, cx| {
        act(serde_json::json!({ "type": "minimize" }), cx);
    });
    cx.set_menus([
        Menu::new(name).items([MenuItem::action(format!("Quit {name}"), Quit)]),
        Menu::new("Window").items([MenuItem::action("Minimize", Minimize), MenuItem::action("Close", CloseWindow)]),
    ]);
    cx.on_window_closed(|cx, _| cx.quit()).detach();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1100.), px(760.)), cx))),
        window_min_size: Some(size(px(480.), px(360.))),
        titlebar: Some(TitlebarOptions {
            title: Some(name.into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: None,
        }),
        app_owns_titlebar_drag: true,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        #[cfg(target_os = "macos")]
        window.set_native_titlebar_visibility(false);
        cx.new(|cx| MockWindow::new(key, section, Rc::new(act), window, cx))
    })
    .detach_and_log_err(cx);
    cx.activate(true);
}

pub fn app(args: &[String]) {
    let name = args.first().map_or("", String::as_str);
    if name == "terminal" {
        return terminal(args);
    }
    if name == "displays" {
        return run(args);
    }
    if builtin(name).is_none() {
        let keys: Vec<_> = Builtin::ALL.into_iter().map(Builtin::key).collect();
        eprintln!("which app? displays, {}", keys.join(", "));
        std::process::exit(2);
    }
    let route: &'static str = name.to_owned().leak();
    let server = args.get(1).cloned().or_else(|| std::env::var("INNOS_MAC_SERVER").ok()).unwrap_or_else(|| "http://localhost:8090".into());
    application().with_http_client(crate::preview::http()).with_assets(Assets).run(move |cx: &mut App| {
        crate::preview::setup(&server, cx);
        open(route, None, cx);
    });
}

pub fn run(args: &[String]) {
    let count = args.iter().find_map(|a| a.parse::<usize>().ok()).unwrap_or(3).clamp(1, 3);
    let dark = args.iter().any(|a| a == "dark");
    application().with_assets(Assets).run(move |cx: &mut App| {
        let mode = if dark { ui::prefs::Mode::Dark } else { ui::prefs::Mode::Light };
        ui::init(cx, ui::prefs::Prefs::new(Default::default(), mode, dark, true, Rc::new(|_: &str, _: Option<String>| {})))
            .expect("fonts load");
        let all = Rc::new(RefCell::new(screens(count)));
        cx.set_global(Session {
            api: api::Api::new("http://127.0.0.1:9", crate::preview::http()),
            host: "localhost".into(),
            reauth: None,
            pick_file: None,
            reload: None,
            compositor: Some(Rc::new(move |_, body| {
                let reply = answer(&mut all.borrow_mut(), body);
                Box::pin(async move { reply })
            })),
            compositor_on: None,
            drops: None,
            view: View::Desktop,
        });
        open("settings", Some("Displays"), cx);
    });
}

pub fn terminal(args: &[String]) {
    let dark = args.iter().any(|a| a == "dark");
    application().with_assets(Assets).run(move |cx: &mut App| {
        let mode = if dark { ui::prefs::Mode::Dark } else { ui::prefs::Mode::Light };
        ui::init(cx, ui::prefs::Prefs::new(Default::default(), mode, dark, true, Rc::new(|_: &str, _: Option<String>| {})))
            .expect("fonts load");
        cx.set_global(ui::term::local());
        cx.set_global(Session {
            api: api::Api::new("http://127.0.0.1:9", crate::preview::http()),
            host: "localhost".into(),
            reauth: None,
            pick_file: None,
            reload: None,
            compositor: None,
            compositor_on: None,
            drops: None,
            view: View::Desktop,
        });
        open("terminal", None, cx);
    });
}
