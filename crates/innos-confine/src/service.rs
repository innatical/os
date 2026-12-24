//! Runs the program inside a store app that serves everyone on the computer, as a user that exists only for it.
//! See `docs/development/app-services.md`.

use std::{
    ffi::CString,
    fs::{self, File, Permissions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{DirBuilderExt, PermissionsExt, chown, symlink},
    },
    path::{Path, PathBuf},
};

use innos_desktop_protocol::{
    FromConfined, Publisher, StoreApp,
    service::{Power, ServiceState, StoreService},
};

use crate::{
    desktop::Desktop,
    filter,
    grants::{Answers, Records},
    network::{Network, Reach},
    run,
    space::{self, PROGRAM},
    store::{self, Program},
    sys::{self, check, said},
};

const SHARED: &str = "/run/innos-services";
const STAGE: &str = "/run/innos-confine";
const TUN: &str = "/dev/net/tun";
const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
const UNPACKED: &str = "/tmp/squashfs-root";
const NET_ADMIN: u32 = 12;
const LAST_CAPABILITY: &str = "/proc/sys/kernel/cap_last_cap";

pub fn label(app: &str) -> String {
    format!("innos.service.{app}")
}

/// What a service shares with its app. Only root can enter the outer folder, so other programs never see it.
pub fn shared(app: &str) -> io::Result<PathBuf> {
    let outer = Path::new(SHARED);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(outer)?;
    fs::set_permissions(outer, Permissions::from_mode(0o700))?;
    let folder = outer.join(app);
    match fs::create_dir(&folder) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => fs::set_permissions(&folder, Permissions::from_mode(0o755))?,
    }
    Ok(folder)
}

/// The folder itself stays, because an open app has it mounted.
fn empty(folder: &Path) -> io::Result<()> {
    for file in fs::read_dir(folder)? {
        let file = file?;
        if file.file_type()?.is_dir() {
            fs::remove_dir_all(file.path())?;
        } else {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
}

/// Asks whether an app's service may run, if nobody has said yet or it needs more than it did.
pub fn ask(app: &StoreApp, records: &Records, id: &str, desktop: &mut Desktop) -> io::Result<()> {
    let Some(service) = app.service.as_ref().filter(|s| s.sound()) else {
        return Ok(());
    };
    let state = ServiceState::read(Path::new(ServiceState::FOLDER), &app.id)?;
    let settled = state.as_ref().is_some_and(|s| !s.on || s.covers(service));
    if settled || records.refused_service(id, &service.powers)? {
        return Ok(());
    }
    let refused = desktop.service(&FromConfined::Service {
        app: app.id.clone(),
        publisher: Publisher {
            name: app.publisher.clone(),
            vouched: true,
        },
        powers: service.powers.clone(),
        more: state.is_some(),
    });
    if refused {
        records.refuse_service(id, app, &service.powers)?;
    }
    Ok(())
}

fn policy(app: &str, service: &StoreService) -> String {
    let label = label(app);
    let (shared, data) = (StoreService::SHARED, StoreService::DATA);
    let network = if service.powers.contains(&Power::Network) {
        format!(
            r#"  capability net_admin,
  {TUN} rw,
  {SYSTEM_BUS} rw,
  dbus send bus=system path=/org/freedesktop/DBus interface=org.freedesktop.DBus peer=(name=org.freedesktop.DBus),
  dbus send bus=system path=/org/freedesktop/resolve1{{,/**}} peer=(name=org.freedesktop.resolve1),
  dbus receive bus=system path=/org/freedesktop/resolve1{{,/**}} peer=(label=unconfined),
"#
        )
    } else {
        String::new()
    };
    format!(
        r#"abi <abi/5.0>,
include <tunables/global>

profile "{label}" flags=(attach_disconnected) {{
  / r,
  /{{usr,bin,sbin,lib,lib64,opt}}/** mrix,
  /{{usr,bin,sbin,lib,lib64,opt,etc,sys,run,var}}/ r,
  /etc/** r,
  /sys/** r,
  /run/systemd/resolve/** r,
  /run/innos/ r,
  {PROGRAM} mrix,
  {shared}/ r,
  {shared}/** rwlk,
  /var/lib/ r,
  {data}/ r,
  {data}/** mrwlkix,
  /tmp/ r,
  /tmp/** mrwlkix,

  /proc/ r,
  /proc/** r,
  owner /proc/@{{pid}}/{{comm,oom_score_adj,coredump_filter}} w,
  owner /proc/@{{pid}}/task/@{{tid}}/comm w,
  deny /proc/**/attr/** w,

  /dev/ r,
  /dev/{{null,zero,full,tty}} rw,
  /dev/{{random,urandom}} r,

  network inet stream,
  network inet dgram,
  network inet6 stream,
  network inet6 dgram,
  network netlink raw,
  unix peer=(label="{label}"),
  unix peer=(label="innos.app.store-{app}"),
  unix (create, bind, listen, getattr, setattr, getopt, setopt, shutdown),

  signal peer="{label}",
  signal receive peer=unconfined,
  ptrace peer="{label}",
  ptrace readby peer=unconfined,
{network}}}
"#
    )
}

/// Runs until the service ends. Not being allowed any more isn't a failure, so nothing starts it again.
pub fn main(app: &str) -> io::Result<u8> {
    let record = StoreApp::read(Path::new(StoreApp::FOLDER), app)?;
    let state = ServiceState::read(Path::new(ServiceState::FOLDER), app)?;
    let (Some(service), Some(state)) = (record.service, state) else {
        eprintln!("innos-confine: that app has no service that was allowed");
        return Ok(0);
    };
    if !state.lets(&service) {
        eprintln!("innos-confine: that service isn't allowed to run like this");
        return Ok(0);
    }
    let program = store::open(&record.sha256, Path::new(store::ROOT))?;
    // Stopping the unit tells the service itself to end, and what's left here tidies up after it.
    block_ending()?;
    run::load(&policy(app, &service))?;
    let shared = shared(app)?;
    empty(&shared)?;
    chown(&shared, Some(state.uid), Some(state.uid))?;
    let data = Path::new(ServiceState::FOLDER).join(app).join("data");
    fs::create_dir_all(&data)?;
    chown(&data, Some(state.uid), Some(state.uid))?;
    fs::set_permissions(&data, Permissions::from_mode(0o700))?;
    let temporary = temporary(app)?;
    let network = Network::new(Reach::from(&Answers::new()))?;
    let ended = (|| {
        let child = check(unsafe { libc::fork() })?;
        if child == 0 {
            let code = inside(app, &service, state.uid, &program, [&shared, &data, &temporary], &network)
                .unwrap_or_else(|error| {
                    eprintln!("innos-confine: {error}");
                    125
                });
            unsafe { libc::_exit(code) }
        }
        follow(child, &network)
    })();
    network.close();
    let _ = fs::remove_dir_all(&temporary);
    let _ = empty(&shared);
    ended
}

fn block_ending() -> io::Result<()> {
    unsafe {
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGTERM);
        check(libc::sigprocmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut())).map(drop)
    }
}

fn unblock() -> io::Result<()> {
    unsafe {
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        check(libc::sigprocmask(libc::SIG_SETMASK, &signals, std::ptr::null_mut())).map(drop)
    }
}

fn temporary(app: &str) -> io::Result<PathBuf> {
    let folder = PathBuf::from(format!("/var/tmp/innos-service-{app}"));
    if let Err(error) = fs::remove_dir_all(&folder)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    fs::DirBuilder::new().mode(0o700).create(&folder)?;
    let inner = folder.join("tmp");
    fs::create_dir(&inner)?;
    fs::set_permissions(&inner, Permissions::from_mode(0o1777))?;
    Ok(folder)
}

fn follow(child: libc::pid_t, network: &Network) -> io::Result<u8> {
    let fd = check(unsafe { libc::syscall(libc::SYS_pidfd_open, child, 0) } as i32)?;
    let ended = unsafe { OwnedFd::from_raw_fd(fd) };
    loop {
        let ready = run::wait_for(&[
            (ended.as_raw_fd(), libc::POLLIN),
            (network.fd(), libc::POLLIN),
        ])?;
        if ready[1] && !ready[0] {
            eprintln!("innos-confine: the service's network rules are gone, so it has to stop");
            check(unsafe { libc::kill(child, libc::SIGKILL) })?;
        }
        if ready[0] || ready[1] {
            return wait(child).map(|code| code as u8);
        }
    }
}

fn wait(child: libc::pid_t) -> io::Result<i32> {
    let mut status = 0;
    check(unsafe { libc::waitpid(child, &mut status, 0) })?;
    Ok(if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    })
}

fn inside(
    app: &str,
    service: &StoreService,
    uid: u32,
    program: &Program,
    [shared, data, temporary]: [&Path; 3],
    network: &Network,
) -> io::Result<i32> {
    check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) })?;
    enter(service, program, shared, data, temporary)?;
    check(unsafe { libc::unshare(libc::CLONE_NEWPID) })?;
    let first = check(unsafe { libc::fork() })?;
    if first != 0 {
        return wait(first);
    }
    let ran = (|| {
        check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) })?;
        check(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) })?;
        network.join()?;
        let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
        check(unsafe { libc::umount2(c"/proc".as_ptr(), libc::MNT_DETACH) })?;
        sys::mount("proc", "/proc", "proc", flags, "")?;
        if !program.package {
            let quiet = File::options().write(true).open("/dev/null")?;
            let unpack = [PROGRAM.to_owned(), "--appimage-extract".to_owned()];
            // Unpacking reads what the developer made, so it's done as the service too.
            let unpacked = become_and_wait(app, uid, false, &unpack, Some(&quiet))?;
            if unpacked != 0 {
                return Err(io::Error::other("the app couldn't be unpacked"));
            }
        }
        let files = if program.package { "" } else { UNPACKED };
        let mut argv = vec![format!("{files}/{}", service.program)];
        argv.extend(service.args.iter().cloned());
        let network = service.powers.contains(&Power::Network);
        become_and_wait(app, uid, network, &argv, None)
    })();
    let code = ran.unwrap_or_else(|error: io::Error| {
        eprintln!("innos-confine: {error}");
        125
    });
    unsafe { libc::_exit(code) }
}

fn become_and_wait(app: &str, uid: u32, network: bool, argv: &[String], output: Option<&File>) -> io::Result<i32> {
    let child = check(unsafe { libc::fork() })?;
    if child == 0 {
        let error = become_service(app, uid, network, argv, output).unwrap_err();
        eprintln!("innos-confine: starting the service: {error}");
        unsafe { libc::_exit(126) }
    }
    loop {
        let mut status = 0;
        // As the first process here, this also hears about ones whose parents have gone.
        if check(unsafe { libc::wait(&mut status) })? == child {
            return Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                128 + libc::WTERMSIG(status)
            });
        }
    }
}

/// The computer as the service sees it: the system read-only, its own data, and nobody's home.
fn enter(service: &StoreService, program: &Program, shared: &Path, data: &Path, temporary: &Path) -> io::Result<()> {
    check(unsafe { libc::unshare(libc::CLONE_NEWNS | libc::CLONE_NEWIPC) })?;
    sys::mount("none", "/", "", libc::MS_REC | libc::MS_PRIVATE, "")?;
    fs::create_dir_all(STAGE)?;
    let root = Path::new(STAGE);
    let plain = libc::MS_NOSUID | libc::MS_NODEV;
    sys::mount("innos", root, "tmpfs", plain, "mode=0755")?;
    space::bring_system(root, program)?;
    space::bring(root, Path::new("/run/systemd/resolve"), true)?;
    let inside = |path: &str| root.join(&path[1..]);
    fs::create_dir_all(inside("/run/innos"))?;
    if !program.package {
        File::create(inside(PROGRAM))?;
        space::put(&sys::detached(&program.path, true)?, &inside(PROGRAM))?;
    }
    for path in ["/tmp", "/var", "/dev", "/proc", StoreService::SHARED, StoreService::DATA] {
        fs::create_dir_all(inside(path))?;
    }
    space::put(&sys::detached(shared, false)?, &inside(StoreService::SHARED))?;
    space::put(&sys::detached(data, false)?, &inside(StoreService::DATA))?;
    space::put(&sys::detached(temporary.join("tmp"), false)?, &inside("/tmp"))?;
    symlink("/tmp", inside("/var/tmp"))?;
    symlink("/run", inside("/var/run"))?;
    sys::mount("innos", inside("/dev"), "tmpfs", plain, "mode=0755")?;
    for device in space::DEVICES {
        space::bring_device(root, &format!("/dev/{device}"))?;
    }
    for (name, to) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        symlink(to, inside("/dev").join(name))?;
    }
    if service.powers.contains(&Power::Network) {
        fs::create_dir(inside("/dev/net"))?;
        space::bring_device(root, TUN)?;
        space::bring(root, Path::new(SYSTEM_BUS), false)?;
    }
    std::env::set_current_dir(root)?;
    check(unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) } as i32)?;
    check(unsafe { libc::umount2(c".".as_ptr(), libc::MNT_DETACH) })?;
    std::env::set_current_dir("/tmp")?;
    sys::mount("proc", "/proc", "proc", plain | libc::MS_NOEXEC, "")
}

#[repr(C)]
struct CapabilityHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Capabilities {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// Stops being root for good. What's left can't be more than `network` names, whatever the service runs later.
fn drop_root(uid: u32, network: bool) -> io::Result<()> {
    let last: u32 = fs::read_to_string(LAST_CAPABILITY)?.trim().parse().map_err(io::Error::other)?;
    for capability in (0..=last).filter(|&c| !(network && c == NET_ADMIN)) {
        check(unsafe { libc::prctl(libc::PR_CAPBSET_DROP, capability, 0, 0, 0) })?;
    }
    check(unsafe { libc::setgroups(0, std::ptr::null()) })?;
    check(unsafe { libc::setresgid(uid, uid, uid) })?;
    check(unsafe { libc::prctl(libc::PR_SET_KEEPCAPS, 1, 0, 0, 0) })?;
    check(unsafe { libc::setresuid(uid, uid, uid) })?;
    let kept = if network { 1 << NET_ADMIN } else { 0 };
    let sets = [
        Capabilities {
            effective: kept,
            permitted: kept,
            inheritable: kept,
        },
        Capabilities::default(),
    ];
    let header = CapabilityHeader {
        version: 0x2008_0522,
        pid: 0,
    };
    check(unsafe { libc::syscall(libc::SYS_capset, &header, sets.as_ptr()) } as i32)?;
    if network {
        let raise = libc::PR_CAP_AMBIENT_RAISE;
        check(unsafe { libc::prctl(libc::PR_CAP_AMBIENT, raise, NET_ADMIN, 0, 0) })?;
    }
    check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }).map(drop)
}

fn become_service(
    app: &str,
    uid: u32,
    network: bool,
    argv: &[String],
    output: Option<&File>,
) -> io::Result<std::convert::Infallible> {
    unblock()?;
    check(unsafe { libc::setsid() })?;
    if let Some(output) = output {
        check(unsafe { libc::dup2(output.as_raw_fd(), 1) })?;
    }
    drop_root(uid, network)?;
    // The app connects to sockets made here as another user. Nobody else can get to them.
    unsafe { libc::umask(0) };
    said(
        fs::write("/proc/thread-self/attr/apparmor/exec", format!("exec {}", label(app))),
        "taking on the service's label",
    )?;
    check(unsafe { libc::syscall(libc::SYS_close_range, 3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) } as i32)?;
    filter::apply()?;
    let data = StoreService::DATA;
    let environment = [
        format!("HOME={data}"),
        format!("STATE_DIRECTORY={data}"),
        format!("INNOS_SERVICE={}", StoreService::SHARED),
        format!("APPDIR={UNPACKED}"),
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned(),
        "TMPDIR=/tmp".to_owned(),
    ];
    let text = |list: &[String]| list.iter().map(|s| CString::new(s.as_str())).collect::<Result<Vec<_>, _>>();
    let (argv, environment) = (text(argv)?, text(&environment)?);
    let pointers = |list: &[CString]| list.iter().map(|s| s.as_ptr()).chain([std::ptr::null()]).collect::<Vec<_>>();
    unsafe { libc::execve(argv[0].as_ptr(), pointers(&argv).as_ptr(), pointers(&environment).as_ptr()) };
    Err(io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_network_service_gets_what_changes_the_network() {
        let service = |powers: &[Power]| StoreService {
            program: "a".into(),
            args: Vec::new(),
            powers: powers.into(),
        };
        let plain = policy("com.acme.notes", &service(&[Power::Background]));
        assert!(plain.contains("profile \"innos.service.com.acme.notes\" "));
        for power in ["capability", TUN, "bus=system"] {
            assert!(!plain.contains(power), "{power}");
        }
        let network = policy("com.acme.notes", &service(&[Power::Background, Power::Network]));
        assert!(network.contains("capability net_admin,"));
        assert_eq!(network.matches("capability").count(), 1);
    }
}
