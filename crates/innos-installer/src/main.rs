#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod chrome;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
mod computer;
#[cfg(target_os = "linux")]
mod desktop;
mod drives;
#[cfg(windows)]
mod elevate;
mod image;
mod iso;
mod job;
mod update;
mod write;

use std::rc::Rc;

use gpui::{
    point, prelude::*, px, size, App, AppContext, Bounds, Size, TitlebarOptions, WindowAppearance,
    WindowBounds, WindowOptions,
};
use gpui_platform::application;
use ui::{
    prefs::{Mode, Prefs},
    Assets,
};

fn main() {
    #[cfg(target_os = "linux")]
    if computer::is_helper() {
        computer::serve();
        return;
    }
    #[cfg(windows)]
    if !elevate::elevated() {
        elevate::relaunch();
        return;
    }
    #[cfg(windows)]
    update::tidy();
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("innos_installer=info,warn"),
    )
    .init();
    #[cfg(target_os = "linux")]
    desktop::register();
    application().with_assets(Assets).run(|cx: &mut App| {
        let dark = matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        ui::init(
            cx,
            Prefs::new(
                Default::default(),
                Mode::System,
                dark,
                false,
                Rc::new(|_: &str, _: Option<String>| {}),
            ),
        )
        .expect("fonts load");
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(Size {
                    width: px(560.),
                    height: px(620.),
                }),
                titlebar: Some(TitlebarOptions {
                    title: Some("innaticalOS".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(24.), px(20.))),
                }),
                app_id: Some("innos-installer".into()),
                ..Default::default()
            },
            |_, cx| cx.new(app::Setup::new),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
