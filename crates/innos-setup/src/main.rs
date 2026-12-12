#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
#[cfg_attr(not(windows), allow(dead_code))]
mod computer;
mod drives;
mod image;
mod iso;
mod job;
mod write;

use std::rc::Rc;

use gpui::{
    App, AppContext, Bounds, Size, TitlebarOptions, WindowAppearance, WindowBounds, WindowOptions, point, prelude::*, px, size,
};
use gpui_platform::application;
use ui::{
    Assets,
    prefs::{Mode, Prefs},
};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("innos_setup=info,warn")).init();
    application().with_assets(Assets).run(|cx: &mut App| {
        let dark = matches!(cx.window_appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark);
        ui::init(cx, Prefs::new(Default::default(), Mode::System, dark, false, Rc::new(|_: &str, _: Option<String>| {})))
            .expect("fonts load");
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(Size { width: px(560.), height: px(620.) }),
                titlebar: Some(TitlebarOptions {
                    title: Some("innatical OS".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(24.), px(20.))),
                }),
                app_id: Some("innos-setup".into()),
                ..Default::default()
            },
            |_, cx| cx.new(app::Setup::new),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
