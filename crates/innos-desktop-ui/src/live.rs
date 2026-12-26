//! Draws the dock, top bar and control center, each in a window the compositor lays over the others.

use std::rc::Rc;

use anyhow::Result;
use gpui::{App, Bounds, WindowBackgroundAppearance, WindowDecorations, WindowOptions, prelude::*};
use gpui_platform::application;
use innos_desktop_ui::layers::Layers;
use ui::Assets;

use crate::bridge::Bridge;

fn layer_window(name: &str) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds { origin: Default::default(), size: gpui::DEFAULT_WINDOW_SIZE })),
        titlebar: None,
        focus: false,
        app_id: Some(format!("innos-{name}")),
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    }
}

pub fn run() -> Result<()> {
    let (bridge, inbox) = Bridge::from_env()?;
    let bridge = Rc::new(bridge);
    #[cfg(target_os = "linux")]
    let http = innos_http();
    #[cfg(not(target_os = "linux"))]
    let http: Option<std::sync::Arc<dyn http_client::HttpClient>> = None;
    let mut app = application().with_assets(Assets);
    if let Some(http) = http.clone() {
        app = app.with_http_client(http);
    }
    app.run(move |cx: &mut App| {
        ui::set_keys(true, false);
        let dark = std::env::var("INNOS_THEME").map_or(true, |t| t != "light");
        let mode = if dark { ui::prefs::Mode::Dark } else { ui::prefs::Mode::Light };
        let prefs = ui::prefs::Prefs::new(Default::default(), mode, dark, true, Rc::new(|_: &str, _: Option<String>| {}));
        if let Err(error) = ui::init(cx, prefs) {
            log::error!("fonts didn't load: {error}");
        }
        #[cfg(target_os = "linux")]
        if cx.has_global::<ui::Icons>() {
            crate::host::keep_icons(cx);
        }
        let sender = bridge.clone();
        let layers = Layers::new(Rc::new(move |view, request| sender.send(view, request)), dark, false, cx);
        #[cfg(target_os = "linux")]
        if let Some(http) = http.clone() {
            set_session(http, bridge.clone(), cx);
            layers.follow_installs(cx);
        }

        let (bar, dock, control) = (layers.bar.clone(), layers.dock.clone(), layers.control.clone());
        cx.open_window(layer_window("bar"), move |_, _| bar).detach_and_log_err(cx);
        cx.open_window(layer_window("dock"), move |_, _| dock).detach_and_log_err(cx);
        cx.open_window(layer_window("control"), move |_, _| control).detach_and_log_err(cx);
        cx.spawn(async move |cx| {
            while let Ok(message) = inbox.recv().await {
                cx.update(|cx| layers.receive(message, cx));
            }
        })
        .detach();
    });
    Ok(())
}

#[cfg(target_os = "linux")]
fn innos_http() -> Option<std::sync::Arc<dyn http_client::HttpClient>> {
    match innos_desktop_protocol::channel::Channel::from_env()? {
        Ok(channel) => Some(std::sync::Arc::new(crate::host::ChannelHttp { channel: std::sync::Arc::new(channel) })),
        Err(error) => {
            log::warn!("couldn't use the channel to innos, so installs won't show in the dock: {error}");
            None
        }
    }
}

#[cfg(target_os = "linux")]
fn set_session(http: std::sync::Arc<dyn http_client::HttpClient>, bridge: Rc<Bridge>, cx: &mut App) {
    cx.set_global(ui::Session {
        api: api::Api::new(&format!("http://{}", crate::host::HOST), http),
        host: "localhost".into(),
        reauth: None,
        pick_file: None,
        reload: None,
        compositor: Some(Rc::new(move |view, body| {
            if let Ok(request) = serde_json::from_value(body) {
                bridge.send(view, request);
            }
            Box::pin(async { Ok(serde_json::Value::Null) })
        })),
        compositor_on: None,
        drops: None,
        view: ui::session::View::Desktop,
    });
}
