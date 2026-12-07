mod apps;
mod bridge;
mod cursor;
mod drm;
mod frame;
mod grab;
mod handlers;
mod input;
mod installer;
mod render;
mod state;
mod winit;
mod wm;

use std::{
    error::Error,
    io,
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command},
    sync::Arc,
};

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
use tracing_subscriber::EnvFilter;

use crate::state::{ClientState, State};

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    // logind sessions hand out CAP_WAKE_ALARM as ambient, and bubblewrap refuses to sandbox apps that inherit it.
    unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0) };

    let mut args = std::env::args().skip(1);
    let url = args.next().ok_or("usage: innos-shell <url> [command...]")?;

    let mut event_loop = EventLoop::<State>::try_new()?;
    let display = Display::<State>::new()?;
    let (bridge, bridge_view) = UnixStream::pair()?;
    let (wayland, wayland_view) = UnixStream::pair()?;

    let mut state = State::new(&event_loop, display, bridge)?;
    state.home = url.clone();
    let shell = state.display.insert_client(wayland, Arc::new(ClientState::default()))?;
    state.shell_client = Some(shell.id());
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        winit::init(&event_loop, &mut state)?;
    } else {
        drm::init(&event_loop, &mut state)?;
    }

    let _view = spawn_view(&url, wayland_view, bridge_view)?;
    let _native = {
        let program = std::env::var_os("INNOS_SHELL_NATIVE").unwrap_or_else(|| "innatical-shell".into());
        let (bridge, bridge_native) = UnixStream::pair()?;
        let (wayland, wayland_native) = UnixStream::pair()?;
        let client = state.display.insert_client(wayland, Arc::new(ClientState::default()))?;
        state.attach_native(client.id(), bridge)?;
        let mut native = spawn_command(program, None, &wayland_native, &bridge_native);
        native.env("WAYLAND_DISPLAY", &state.socket).env_remove("DISPLAY");
        native
            .spawn()
            .inspect_err(|error| tracing::warn!(%error, "no innatical-shell, so there's no dock or top bar"))
            .ok()
    };
    state.x11 = start_x11(&state.socket);
    for command in args {
        Command::new(command).env("WAYLAND_DISPLAY", &state.socket).spawn()?;
    }
    tracing::info!(socket = ?state.socket, "running");

    event_loop.run(None, &mut state, State::flush)?;
    Ok(())
}

fn start_x11(wayland: &std::ffi::OsStr) -> Option<String> {
    let number = (0..32).find(|n| !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() && !std::path::Path::new(&format!("/tmp/.X{n}-lock")).exists())?;
    let name = format!(":{number}");
    match Command::new("xwayland-satellite").arg(&name).env("WAYLAND_DISPLAY", wayland).env_remove("DISPLAY").spawn() {
        Ok(child) => {
            std::mem::forget(child);
            tracing::info!(x11 = %name, "X11 apps run through xwayland-satellite");
            Some(name)
        }
        Err(error) => {
            tracing::info!(%error, "no xwayland-satellite, so X11 apps won't open");
            None
        }
    }
}

fn spawn_view(url: &str, wayland: UnixStream, bridge: UnixStream) -> io::Result<Child> {
    let program = std::env::var_os("INNOS_SHELL_VIEW").unwrap_or_else(|| "innos-shell-view".into());
    spawn_command(program, Some(url), &wayland, &bridge).spawn()
}

fn spawn_command(program: std::ffi::OsString, arg: Option<&str>, wayland: &UnixStream, bridge: &UnixStream) -> Command {
    let fds = [wayland.as_raw_fd(), bridge.as_raw_fd()];
    let mut command = Command::new(program);
    command.args(arg);
    command
        .env("WAYLAND_SOCKET", fds[0].to_string())
        .env("INNOS_SHELL_FD", fds[1].to_string());
    unsafe {
        command.pre_exec(move || {
            for fd in fds {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command
}
