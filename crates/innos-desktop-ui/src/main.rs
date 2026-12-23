#[cfg(unix)]
mod bridge;
#[cfg(target_os = "linux")]
mod host;
#[cfg(unix)]
mod live;
#[cfg(target_os = "macos")]
mod mac;
mod mock;
mod preview;

use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use ui::{Assets, GalleryPreview, Preview};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("innos_desktop_ui=info,warn")).init();
    std::panic::set_hook(Box::new(|info| log::error!("innos-desktop-ui panicked: {info}")));
    #[cfg(target_os = "linux")]
    if std::env::var_os("INNOS_DESKTOP_FD").is_some() && let Some(url) = std::env::args().nth(1) {
        if let Err(error) = host::run(url) {
            log::error!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(unix)]
    if std::env::var_os("INNOS_DESKTOP_FD").is_some() {
        if let Err(error) = live::run() {
            log::error!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("app") => mock::app(&args[1..]),
        Some("displays") => mock::run(&args[1..]),
        Some("terminal") => mock::terminal(&args[1..]),
        Some("gallery" | "mock") => design(args),
        server => preview::run(server.unwrap_or("http://localhost:8090").to_owned()),
    }
}

fn design(args: Vec<String>) {
    application().with_assets(Assets).run(move |cx: &mut App| {
        ui::init(
            cx,
            ui::prefs::Prefs::new(
                Default::default(),
                ui::prefs::Mode::Light,
                false,
                false,
                std::rc::Rc::new(|_: &str, _: Option<String>| {}),
            ),
        )
        .expect("fonts load");
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        if args.first().map(String::as_str) == Some("gallery") {
            let start = args.get(1).cloned();
            let dark = args.iter().any(|a| a == "dark");
            if let Some(accent) = args.iter().skip(2).find(|a| *a != "dark" && *a != "light") {
                ui::theme::set(ui::Theme::new(ui::Accent::named(accent), dark), cx);
            } else if dark {
                ui::theme::set(ui::Theme::new(ui::Accent::INNDIGO, true), cx);
            }
            cx.open_window(options, move |_, cx| cx.new(|cx| GalleryPreview::new(start.as_deref(), cx)))
                .detach_and_log_err(cx);
        } else {
            cx.open_window(options, |window, cx| cx.new(|cx| Preview::new(None, window, cx))).detach_and_log_err(cx);
        }
        cx.activate(true);
    });
}
