use std::{
    ffi::CString,
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Command, Stdio},
};

use innos_desktop_protocol::{Argument, FromConfined};

use crate::{
    desktop::{Change, Desktop, Start, Wants},
    door::Door,
    filter,
    grants::{self, Asker, Changes, Grants, Records},
    identity::{self, Identity},
    network::{Network, Reach},
    policy,
    portals::{self, Record},
    space::{self, PROGRAM, Person},
    store,
    sys::{check, said},
};

const USAGE: &str =
    "usage: innos-confine --user <name> [--id <id>] [--ask <program>] <file> [arguments...]
       innos-confine --user <name> --desktop, with the desktop on standard input";

struct App {
    file: String,
    args: Vec<Argument>,
    opening: Option<String>,
    id: Option<String>,
    wayland: Option<String>,
    asker: Asker,
    desktop: Option<Desktop>,
}

pub fn main(args: Vec<String>) -> io::Result<u8> {
    let usage = || io::Error::other(USAGE);
    let mut args = args.into_iter().peekable();
    let (mut user, mut id, mut asker, mut desktop) = (None, None, Asker::Nobody, false);
    while let Some(option) = args.next_if(|a| a.starts_with("--")) {
        if option == "--desktop" {
            desktop = true;
            continue;
        }
        let value = args.next().ok_or_else(usage)?;
        match option.as_str() {
            "--user" => user = Some(value),
            "--id" => id = Some(value),
            "--ask" => asker = Asker::Program(value.into()),
            _ => return Err(usage()),
        }
    }
    let person = Person::find(&user.ok_or_else(usage)?)?;
    if !desktop {
        let app = App {
            file: args.next().ok_or_else(usage)?,
            args: args.map(Argument::Text).collect(),
            opening: None,
            id,
            wayland: std::env::var("WAYLAND_DISPLAY").ok(),
            asker,
            desktop: None,
        };
        return run(&person, app);
    }
    let mut desktop = Desktop::on_stdin()?;
    let ended = desktop.wants().and_then(|wants| match wants {
        Wants::Start(start) => open(&person, start, &desktop),
        Wants::Permissions(change) => permissions(&person, change, &desktop),
    });
    if let Err(error) = &ended {
        desktop.say(&FromConfined::Failed {
            error: error.to_string(),
        });
    }
    ended
}

fn permissions(person: &Person, change: Option<Change>, desktop: &Desktop) -> io::Result<u8> {
    let records = Records::of(Path::new(grants::ROOT), person.uid)?;
    match change {
        Some(Change::Decide(app, what, allow)) => records.decide(&app, &what, allow)?,
        Some(Change::Forget(app)) => records.forget(&app)?,
        None => {}
    }
    desktop.say(&FromConfined::Permissions {
        apps: records.list()?,
    });
    Ok(0)
}

fn open(person: &Person, start: Start, desktop: &Desktop) -> io::Result<u8> {
    let app = App {
        file: start.path,
        args: start.args,
        opening: start.opening,
        id: None,
        wayland: Some(start.wayland),
        asker: Asker::Desktop(desktop.another()?),
        desktop: Some(desktop.another()?),
    };
    run(person, app)
}

fn run(person: &Person, app: App) -> io::Result<u8> {
    let program = store::add(person.open(&app.file)?, Path::new(store::ROOT))?;
    let name = Path::new(&app.file).file_name().unwrap_or_default();
    let name = name.to_string_lossy();
    let records = Records::of(Path::new(grants::ROOT), person.uid)?;
    let identity = match app.id {
        Some(id) => Identity {
            id,
            publisher: None,
        },
        None => {
            let mut desktop = app.desktop.as_ref().map(Desktop::another).transpose()?;
            identity::of(&program, &name, &records, desktop.as_mut())?
        }
    };
    let (id, publisher) = (identity.id.clone(), identity.publisher.clone());
    if !policy::valid_id(&id) {
        return Err(io::Error::other("that isn't an app ID"));
    }
    let opening = match &app.opening {
        Some(file) => portals::share(person, &policy::portal_id(&id), file)?,
        None => String::new(),
    };
    let args = app.args.into_iter().map(|a| a.fill(&opening)).collect();
    let services = policy::services(Path::new("/usr/share/dbus-1/services"));
    load(&policy::text(&id, &services))?;
    let changes = Changes::follow(&records, &id)?;
    let grants = Grants::load(records, identity, &name, app.asker)?;
    // The app goes in its own session below, so only this group passes shut doors.
    if unsafe { libc::getpgrp() } != unsafe { libc::getpid() } {
        check(unsafe { libc::setpgid(0, 0) })?;
    }
    let log = match app.desktop {
        Some(_) => Some(journal(&policy::label(&id))?),
        None => None,
    };
    let reach = Reach::from(&grants.answers);
    let network = Network::new(reach)?;
    // Asking and tidying up have to happen outside the space, so their process starts before there is one.
    let temporary = space::temporary()?;
    let (outside, answers) = outside(person, grants, &network, &temporary)?;
    let ended = (|| {
        let wayland = app.wayland.as_deref();
        let doors = space::enter(person, &id, &program.path, &temporary, &instance(), wayland)?;
        let first = start(person, &id, args, wayland, &network, log, &answers)?;
        if let Some(desktop) = &app.desktop {
            desktop.say(&FromConfined::Started {
                app: id.clone(),
                publisher,
            });
        }
        let allowed = Allowed {
            doors,
            network: &network,
            reach,
            changes,
            desktop: app.desktop.as_ref(),
        };
        watch(first, allowed, &answers)
    })();
    drop(answers);
    if let (Ok(_), Some(desktop)) = (&ended, &app.desktop) {
        desktop.hang_up();
    }
    check(unsafe { libc::waitpid(outside, std::ptr::null_mut(), 0) })?;
    ended
}

/// Where a desktop app's output goes, since it has no terminal.
fn journal(label: &str) -> io::Result<OwnedFd> {
    let mut cat = said(
        Command::new("systemd-cat")
            .args(["--identifier", label, "cat"])
            .stdin(Stdio::piped())
            .spawn(),
        "systemd-cat",
    )?;
    Ok(cat.stdin.take().expect("piped").into())
}

fn load(policy: &str) -> io::Result<()> {
    let mut parser = Command::new("apparmor_parser")
        .args(["--replace", "--skip-cache"])
        .stdin(Stdio::piped())
        .spawn()?;
    parser
        .stdin
        .take()
        .expect("piped")
        .write_all(policy.as_bytes())?;
    if !parser.wait()?.success() {
        return Err(io::Error::other(
            "the kernel wouldn't take the app's policy",
        ));
    }
    Ok(())
}

fn instance() -> String {
    format!("innos-app-{}", std::process::id())
}

/// Hears the app's first process, then what the app wants to use, a line each.
fn outside(
    person: &Person,
    mut grants: Grants,
    network: &Network,
    temporary: &Path,
) -> io::Result<(libc::pid_t, UnixStream)> {
    let (ours, theirs) = UnixStream::pair()?;
    let instance = instance();
    let child = check(unsafe { libc::fork() })?;
    if child == 0 {
        drop(ours);
        let mut reader = BufReader::new(&theirs);
        let mut name = String::new();
        let record = reader
            .read_line(&mut name)
            .and_then(|_| name.trim_end().parse().map_err(io::Error::other))
            .and_then(|first| Record::new(person, &instance, first))
            .inspect_err(|e| eprintln!("innos-confine: portals won't know the app: {e}"))
            .ok();
        let _ = (&theirs).write_all(&[1]);
        name.clear();
        while reader.read_line(&mut name).is_ok_and(|n| n > 0) {
            let answer = u8::from(grants.allows(name.trim_end()));
            if (&theirs).write_all(&[answer]).is_err() {
                break;
            }
            name.clear();
        }
        if let Some(record) = record {
            record.close(person);
        }
        network.close();
        if let Err(error) = std::fs::remove_dir_all(temporary) {
            eprintln!("innos-confine: clearing temporary files: {error}");
        }
        std::process::exit(0);
    }
    Ok((child, ours))
}

fn wait_for(fds: &[(i32, libc::c_short)]) -> io::Result<Vec<bool>> {
    let mut polls: Vec<libc::pollfd> = fds
        .iter()
        .map(|&(fd, events)| libc::pollfd {
            fd,
            events,
            revents: 0,
        })
        .collect();
    check(unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as _, -1) })?;
    Ok(polls.iter().map(|p| p.revents != 0).collect())
}

/// What the app reaches, which follows what the person decides while it runs.
struct Allowed<'a> {
    doors: Vec<Door>,
    network: &'a Network,
    reach: Reach,
    changes: Changes,
    desktop: Option<&'a Desktop>,
}

impl Allowed<'_> {
    fn update(&mut self) {
        let answers = match self.changes.answers() {
            Ok(answers) => answers,
            Err(error) => return eprintln!("innos-confine: reading what's allowed: {error}"),
        };
        let refused = |d: &&mut Door| d.is_open() && answers.get(&d.name) != Some(&true);
        for door in self.doors.iter_mut().filter(refused) {
            match (door.shut(), self.desktop) {
                (Ok(false), Some(desktop)) => desktop.say(&FromConfined::Kept {
                    what: door.name.clone(),
                }),
                (Ok(_), _) => {}
                (Err(error), _) => eprintln!("innos-confine: closing {}: {error}", door.name),
            }
        }
        let reach = Reach::from(&answers);
        if reach != self.reach {
            match self.network.change(reach) {
                Ok(()) => self.reach = reach,
                Err(error) => eprintln!("innos-confine: {error}"),
            }
        }
    }

    /// Something in the app is waiting at a door. Others can still be shut meanwhile.
    fn answer(&mut self, at: usize, app: &OwnedFd, answers: &UnixStream) {
        let mut door = self.doors.remove(at);
        if let Err(error) = door.answer(|name| self.ask(answers, app, name)) {
            eprintln!("innos-confine: {}: {error}", door.name);
        }
        self.doors.insert(at, door);
        self.update();
    }

    /// Nobody is asked any longer once the app has gone.
    fn ask(&mut self, mut answers: &UnixStream, app: &OwnedFd, name: &str) -> bool {
        if writeln!(answers, "{name}").is_err() {
            return false;
        }
        loop {
            let ready = wait_for(&[
                (answers.as_raw_fd(), libc::POLLIN),
                (app.as_raw_fd(), libc::POLLIN),
                (self.changes.fd(), libc::POLLIN),
            ]);
            let mut answer = [0];
            match ready.as_deref() {
                Ok([true, ..]) => return answers.read_exact(&mut answer).is_ok() && answer == [1],
                Ok([_, false, true]) => self.update(),
                _ => return false,
            }
        }
    }
}

/// The first process of a new process list, which can't see or signal any other.
fn start(
    person: &Person,
    id: &str,
    args: Vec<String>,
    wayland: Option<&str>,
    network: &Network,
    log: Option<OwnedFd>,
    mut outside: &UnixStream,
) -> io::Result<libc::pid_t> {
    let mut argv = vec![CString::new(PROGRAM)?];
    for arg in args {
        argv.push(CString::new(arg)?);
    }
    let runtime = person.runtime();
    let mut environment = vec![
        format!("HOME={}", person.home.display()),
        format!("USER={}", person.name),
        format!("LOGNAME={}", person.name),
        format!("XDG_RUNTIME_DIR={}", runtime.display()),
        format!(
            "DBUS_SESSION_BUS_ADDRESS=unix:path={}/bus",
            runtime.display()
        ),
        "PATH=/usr/local/bin:/usr/bin:/bin".to_owned(),
        "XDG_SESSION_TYPE=wayland".to_owned(),
        "XDG_CURRENT_DESKTOP=innos".to_owned(),
        "ELECTRON_OZONE_PLATFORM_HINT=auto".to_owned(),
        // AppImages usually mount themselves, which needs more than an app gets.
        "APPIMAGE_EXTRACT_AND_RUN=1".to_owned(),
    ];
    if let Ok(language) = std::env::var("LANG") {
        environment.push(format!("LANG={language}"));
    }
    if let Some(wayland) = wayland {
        environment.push(format!("WAYLAND_DISPLAY={wayland}"));
    }
    let environment: Vec<CString> = environment
        .into_iter()
        .map(CString::new)
        .collect::<Result<_, _>>()?;
    let (go, mut wait) = UnixStream::pair()?;
    check(unsafe { libc::unshare(libc::CLONE_NEWPID) })?;
    let first = check(unsafe { libc::fork() })?;
    if first != 0 {
        writeln!(outside, "{first}")?;
        outside.read_exact(&mut [0])?;
        (&go).write_all(&[1])?;
        return Ok(first);
    }
    drop(go);
    let ran = wait
        .read_exact(&mut [0])
        .and_then(|()| network.join())
        .and_then(|()| init(person, id, &argv, &environment, log));
    let failed = match ran {
        Ok(code) => code,
        Err(error) => {
            eprintln!("innos-confine: {error}");
            125
        }
    };
    unsafe { libc::_exit(failed) }
}

/// Stays as root to look after the app's processes, and ends when the app does.
fn init(
    person: &Person,
    id: &str,
    argv: &[CString],
    environment: &[CString],
    log: Option<OwnedFd>,
) -> io::Result<i32> {
    check(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) })?;
    check(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) })?;
    check(unsafe { libc::setsid() })?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    check(unsafe { libc::umount2(c"/proc".as_ptr(), libc::MNT_DETACH) })?;
    crate::sys::mount("proc", "/proc", "proc", flags, "")?;
    if let Some(log) = log {
        for at in [1, 2] {
            check(unsafe { libc::dup2(log.as_raw_fd(), at) })?;
        }
        std::mem::forget(log);
    }
    // A folder can't be told apart from one in use while this process has it open too.
    check(unsafe { libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) } as i32)?;
    let app = check(unsafe { libc::fork() })?;
    if app == 0 {
        let error = become_app(person, id, argv, environment).unwrap_err();
        eprintln!("innos-confine: starting the program: {error}");
        unsafe { libc::_exit(126) }
    }
    loop {
        let mut status = 0;
        let gone = check(unsafe { libc::wait(&mut status) })?;
        if gone == app {
            return Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                128 + libc::WTERMSIG(status)
            });
        }
    }
}

fn become_app(
    person: &Person,
    id: &str,
    argv: &[CString],
    environment: &[CString],
) -> io::Result<std::convert::Infallible> {
    let pointers = |list: &[CString]| {
        list.iter()
            .map(|s| s.as_ptr())
            .chain([std::ptr::null()])
            .collect::<Vec<_>>()
    };
    check(unsafe { libc::setsid() })?;
    check(unsafe { libc::setgroups(person.groups.len() as _, person.groups.as_ptr()) })?;
    check(unsafe { libc::setresgid(person.gid, person.gid, person.gid) })?;
    check(unsafe { libc::setresuid(person.uid, person.uid, person.uid) })?;
    check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })?;
    unsafe { libc::umask(0o022) };
    let home = CString::new(person.home.to_string_lossy().as_bytes())?;
    check(unsafe { libc::chdir(home.as_ptr()) })?;
    said(
        std::fs::write(
            "/proc/thread-self/attr/apparmor/exec",
            format!("exec {}", policy::label(id)),
        ),
        "taking on the app's label",
    )?;
    check(unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } as i32)?;
    filter::apply()?;
    unsafe {
        libc::execve(
            argv[0].as_ptr(),
            pointers(argv).as_ptr(),
            pointers(environment).as_ptr(),
        )
    };
    Err(io::Error::last_os_error())
}

fn watch(app: libc::pid_t, mut allowed: Allowed, answers: &UnixStream) -> io::Result<u8> {
    let fd = check(unsafe { libc::syscall(libc::SYS_pidfd_open, app, 0) } as i32)?;
    let app_fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let doors = allowed.doors.len();
    let mut fds: Vec<_> = allowed
        .doors
        .iter()
        .map(|d| (d.fd(), libc::POLLIN))
        .collect();
    fds.push((app_fd.as_raw_fd(), libc::POLLIN));
    fds.push((allowed.changes.fd(), libc::POLLIN));
    fds.extend(allowed.desktop.map(|d| (d.fd(), libc::POLLRDHUP)));
    loop {
        let ready = wait_for(&fds)?;
        if ready[doors + 1] {
            allowed.update();
        }
        for at in (0..doors).filter(|&at| ready[at]) {
            allowed.answer(at, &app_fd, answers);
        }
        let signed_out = ready.get(doors + 2) == Some(&true);
        if signed_out {
            check(unsafe { libc::kill(app, libc::SIGKILL) })?;
        }
        if signed_out || ready[doors] {
            let mut status = 0;
            check(unsafe { libc::waitpid(app, &mut status, 0) })?;
            return Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status) as u8
            } else {
                137
            });
        }
    }
}
