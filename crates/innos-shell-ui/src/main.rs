#[cfg(unix)]
mod bridge;
#[cfg(target_os = "linux")]
mod host;
#[cfg(unix)]
mod live;

use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use ui::{Assets, Preview};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("innos_shell_ui=info,warn")).init();
    std::panic::set_hook(Box::new(|info| log::error!("innos-shell-ui panicked: {info}")));
    #[cfg(target_os = "linux")]
    if std::env::var_os("INNOS_SHELL_FD").is_some() && let Some(url) = std::env::args().nth(1) {
        if let Err(error) = host::run(url) {
            log::error!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(unix)]
    if std::env::var_os("INNOS_SHELL_FD").is_some() {
        if let Err(error) = live::run() {
            log::error!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    preview();
}

fn preview() {
    application().with_assets(Assets).run(|cx: &mut App| {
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
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| Preview::new(None, window, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
