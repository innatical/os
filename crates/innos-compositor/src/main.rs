mod apps;
mod appearance;
mod blur;
mod bridge;
mod clipboard;
mod confine;
mod confirm;
mod cursor;
mod drm;
mod frame;
mod grab;
mod handlers;
mod hdr;
mod inhibit;
mod innos;
mod lease;
mod links;
mod pacing;
mod input;
mod diskd;
mod companion;
mod picker;
mod pins;
mod pointer;
mod portal;
mod render;
mod settings;
mod state;
mod tearing;
mod tint;
mod ui;
mod winit;
mod wm;

use std::{
    error::Error,
    io,
    os::{
        fd::{AsRawFd, RawFd},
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
    // The session's apps run as the same user, so they mustn't be able to ptrace us or read our memory and fds.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let passed = innos::take_passed();
    diskd::use_passed(passed.diskd);

    let mut args = std::env::args().skip(1);
    let url = args.next().ok_or("usage: innos-desktop <url> [command...]")?;

    let mut event_loop = EventLoop::<State>::try_new()?;
    let display = Display::<State>::new()?;
    let (bridge, bridge_view) = UnixStream::pair()?;
    let (wayland, wayland_view) = UnixStream::pair()?;

    let mut state = State::new(&event_loop, display, bridge)?;
    links::publish(&state.apps);
    settings::init(&state);
    appearance::install();
    state.home = url.clone();
    let ui = state.display.insert_client(wayland, Arc::new(ClientState::default()))?;
    state.ui_client = Some(ui.id());
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        winit::init(&event_loop, &mut state)?;
    } else {
        drm::init(&event_loop, &mut state)?;
    }

    let _view = spawn_view(&url, wayland_view, bridge_view, &state.socket)?;
    start_native(&mut state);
    state.x11 = start_x11(&state.socket);
    appearance::start(&state.socket);
    portal::start(&mut state);
    companion::start(&mut state);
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

// Mesa's software Vulkan, for GPUs whose Vulkan driver crashes the desktop UI.
const VULKAN_ICDS: &str = "/usr/share/vulkan/icd.d";

pub(crate) fn start_native(state: &mut State) {
    let bundled = std::env::var_os("INNOS_DESKTOP_NATIVE").unwrap_or_else(|| "innos-desktop-ui".into());
    let candidates = ui::candidates(std::path::Path::new(ui::UPDATES), bundled);
    let program = ui::pick(&candidates, state.native_failures).as_os_str().to_owned();
    let path = program.clone();
    let started = (|| -> io::Result<Child> {
        let (bridge, bridge_native) = UnixStream::pair()?;
        let (wayland, wayland_native) = UnixStream::pair()?;
        let client = state.display.insert_client(wayland, Arc::new(ClientState::default()))?;
        state.attach_native(client.id(), bridge)?;
        let channel = innos::child_channel();
        let mut native = spawn_command(program, None, &wayland_native, &bridge_native, channel.as_ref());
        native.env("WAYLAND_DISPLAY", &state.socket).env_remove("DISPLAY");
        software_vulkan_if_needed(&mut native, state.native_failures >= 2);
        native.spawn()
    })();
    match started {
        Ok(child) => {
            tracing::info!(pid = child.id(), attempt = state.native_failures + 1, program = ?path, "started innos-desktop-ui");
            state.native_child = Some(child);
            state.native_runs += 1;
            let run = state.native_runs;
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs(15));
            let _ = state.handle.insert_source(timer, move |_, _, state| {
                let shown = ["bar", "dock"].iter().all(|name| state.layers.iter().any(|l| l.name == *name));
                if state.native_runs == run && state.native_child.is_some() && !shown {
                    tracing::warn!("innos-desktop-ui didn't show its dock and top bar in time; restarting it");
                    state.drop_native();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            });
        }
        Err(error) => tracing::warn!(%error, "couldn't start innos-desktop-ui, so there's no dock or top bar"),
    }
}

// What virtio-gpu draws can come back blank, so the desktop UI renders in software there.
fn virtual_gpu() -> bool {
    std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten().any(|entry| {
        entry.file_name().to_string_lossy().starts_with("renderD")
            && std::fs::read_link(entry.path().join("device/driver"))
                .is_ok_and(|driver| driver.file_name().is_some_and(|name| name == "virtio_gpu" || name == "virtio-pci"))
    })
}

fn crash_marker() -> Option<std::path::PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|dir| std::path::Path::new(&dir).join("innos-desktop-desktop-crashed"))
}

// After the desktop crashes once in a login, it draws in software from then on.
fn spawn_view(url: &str, wayland: UnixStream, bridge: UnixStream, display: &std::ffi::OsStr) -> io::Result<Child> {
    let bundled = std::env::var_os("INNOS_DESKTOP_VIEW").unwrap_or_else(|| "innos-desktop-ui".into());
    let program = ui::candidates(std::path::Path::new(ui::UPDATES), bundled).swap_remove(0).into_os_string();
    let crashed = crash_marker().is_some_and(|marker| marker.exists());
    let channel = innos::child_channel();
    let mut command = spawn_command(program, Some(url), &wayland, &bridge, channel.as_ref());
    // WAYLAND_SOCKET is what connects it to us; GPUI only picks Wayland when WAYLAND_DISPLAY is set.
    command.env("WAYLAND_DISPLAY", display).env_remove("DISPLAY");
    software_vulkan_if_needed(&mut command, crashed);
    let child = command.spawn()?;
    VIEW_PID.store(child.id(), std::sync::atomic::Ordering::Relaxed);
    Ok(child)
}

static VIEW_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

// Only a crash counts: a view stopped along with the session isn't a reason to give up on it.
pub(crate) fn view_failed() {
    let pid = VIEW_PID.load(std::sync::atomic::Ordering::Relaxed);
    let crashed = (0..20).find_map(|_| {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let found = unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
        let status = unsafe { info.si_status() };
        if found == 0 && unsafe { info.si_pid() } == pid as i32 {
            return Some(match info.si_code {
                libc::CLD_EXITED => status != 0,
                _ => ![libc::SIGTERM, libc::SIGKILL, libc::SIGINT, libc::SIGHUP].contains(&status),
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        None
    });
    if crashed == Some(true)
        && let Some(marker) = crash_marker()
    {
        tracing::error!("the desktop crashed; it draws in software from now on in this login");
        let _ = std::fs::write(marker, b"");
    }
}

fn software_vulkan_if_needed(command: &mut Command, failing: bool) {
    let forced = std::env::var_os("INNOS_DESKTOP_GPU").is_some();
    if !failing && (forced || !virtual_gpu()) {
        return;
    }
    let software = std::fs::read_dir(VULKAN_ICDS)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("lvp_icd")));
    if let Some(icd) = software {
        tracing::warn!(icd = %icd.display(), "drawing natively on software Vulkan");
        command.env("VK_ICD_FILENAMES", &icd).env("VK_DRIVER_FILES", &icd).env("WGPU_BACKEND", "vulkan");
    }
}

fn spawn_command(
    program: std::ffi::OsString,
    arg: Option<&str>,
    wayland: &UnixStream,
    bridge: &UnixStream,
    channel: Option<&std::os::fd::OwnedFd>,
) -> Command {
    let fds = [wayland.as_raw_fd(), bridge.as_raw_fd(), channel.map_or(-1, |c| c.as_raw_fd())];
    let mut command = Command::new(program);
    command.args(arg);
    command
        .env("WAYLAND_SOCKET", fds[0].to_string())
        .env("INNOS_DESKTOP_FD", fds[1].to_string());
    if channel.is_some() {
        command.env(innos_desktop_protocol::channel::ENV, fds[2].to_string());
    }
    keep_open(&mut command, fds);
    command
}

pub(crate) fn keep_open<const N: usize>(command: &mut Command, fds: [RawFd; N]) {
    unsafe {
        command.pre_exec(move || {
            for fd in fds.into_iter().filter(|fd| *fd >= 0) {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}
