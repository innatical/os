use std::{
    ffi::CString,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Command, Stdio},
};

use innos_desktop_protocol::{Argument, FromConfined, Publisher, StoreApp};

use crate::{
    again::{self, Place},
    desktop::{Change, Desktop, Source, Start, Wants},
    door::Door,
    filter,
    grants::{self, Asker, Changes, Grants, Records},
    identity::{self, Identity},
    network::{Network, Reach},
    policy,
    portals::{self, Record},
    service,
    space::{self, PROGRAM, Person},
    store,
    sys::{check, said},
};

const USAGE: &str =
    "usage: innos-confine --user <name> [--id <id>] [--ask <program>] <file> [arguments...]
       innos-confine --user <name> --desktop, with the desktop on standard input
       innos-confine --add <file> <sha256> [<program inside the package>]
       innos-confine --service <app>";

struct App {
    source: Source,
    args: Vec<Argument>,
    opening: Option<String>,
    id: Option<String>,
    wayland: Option<String>,
    asker: Asker,
    desktop: Option<Desktop>,
}

pub fn main(args: Vec<String>) -> io::Result<u8> {
    let usage = || io::Error::other(USAGE);
    if let [add, file, sha256] = args.as_slice()
        && add == "--add"
    {
        store::add(File::open(file)?, Path::new(store::ROOT), Some(sha256))?;
        return Ok(0);
    }
    if let [add, file, sha256, program] = args.as_slice()
        && add == "--add"
    {
        store::add_package(File::open(file)?, Path::new(store::ROOT), sha256, program)?;
        return Ok(0);
    }
    if let [service, app] = args.as_slice()
        && service == "--service"
    {
        return service::main(app);
    }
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
            source: Source::File(args.next().ok_or_else(usage)?),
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
        source: start.source,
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
    let records = Records::of(Path::new(grants::ROOT), person.uid)?;
    let programs = Path::new(store::ROOT);
    let (mut with_service, mut starts) = (None, PROGRAM.to_owned());
    let (program, name, identity) = match app.source {
        Source::Store(id) => {
            let app = StoreApp::read(Path::new(StoreApp::FOLDER), &id)?;
            with_service = app.service.is_some().then(|| app.clone());
            let identity = Identity {
                id: format!("store-{id}"),
                publisher: Some(Publisher {
                    name: app.publisher,
                    vouched: true,
                }),
            };
            let program = store::open(&app.sha256, programs)?;
            if program.package {
                let inside = app.program;
                starts = inside.ok_or_else(|| io::Error::other("what starts it isn't recorded"))?;
            }
            (program, app.name, identity)
        }
        Source::File(file) => {
            let program = store::add(person.open(&file)?, programs, None)?;
            let name = Path::new(&file).file_name().unwrap_or_default();
            let name = name.to_string_lossy().into_owned();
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
            (program, name, identity)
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
    let args: Vec<String> = app.args.into_iter().map(|a| a.fill(&opening)).collect();
    let mut place = None;
    if let Some(desktop) = &app.desktop {
        place = again::place(person.uid, &id, &args)?;
        if place.is_none() {
            desktop.say(&FromConfined::Started { app: id, publisher });
            desktop.hang_up();
            return Ok(0);
        }
    }
    let shared = match &with_service {
        Some(store_app) => {
            if let Some(desktop) = &app.desktop {
                service::ask(store_app, &records, &id, &mut desktop.another()?)?;
            }
            Some(service::shared(&store_app.id)?)
        }
        None => None,
    };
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
        let doors = space::enter(
            person,
            &id,
            &program,
            &temporary,
            &instance(),
            wayland,
            shared.as_deref(),
        )?;
        let (first, init) = start(person, &id, &starts, args, wayland, &network, log, &answers)?;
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
            place: place.as_ref(),
            init,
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

pub fn load(policy: &str) -> io::Result<()> {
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

pub fn wait_for(fds: &[(i32, libc::c_short)]) -> io::Result<Vec<bool>> {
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
    place: Option<&'a Place>,
    init: UnixStream,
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

/// The first process of a new process list, which can't see or signal any other. It also starts the app
/// again with whatever arrives on the connection to it.
fn start(
    person: &Person,
    id: &str,
    program: &str,
    args: Vec<String>,
    wayland: Option<&str>,
    network: &Network,
    log: Option<OwnedFd>,
    mut outside: &UnixStream,
) -> io::Result<(libc::pid_t, UnixStream)> {
    let argv = command(program, args)?;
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
        // Each start unpacks to the same place, so the first to end would take it from the others.
        "NO_CLEANUP=1".to_owned(),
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
    let (init_ours, init_theirs) = UnixStream::pair()?;
    check(unsafe { libc::unshare(libc::CLONE_NEWPID) })?;
    let first = check(unsafe { libc::fork() })?;
    if first != 0 {
        writeln!(outside, "{first}")?;
        outside.read_exact(&mut [0])?;
        (&go).write_all(&[1])?;
        return Ok((first, init_ours));
    }
    drop((go, init_ours));
    let ran = wait
        .read_exact(&mut [0])
        .and_then(|()| network.join())
        .and_then(|()| init(person, id, program, argv, &environment, log, init_theirs));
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
    program: &str,
    argv: Vec<CString>,
    environment: &[CString],
    log: Option<OwnedFd>,
    again: UnixStream,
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
    check(unsafe { libc::dup2(again.as_raw_fd(), 3) })?;
    std::mem::forget(again);
    check(unsafe { libc::syscall(libc::SYS_close_range, 4, u32::MAX, 0) } as i32)?;
    let mut again = BufReader::new(unsafe { UnixStream::from_raw_fd(3) });
    let mut ended: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe { libc::sigemptyset(&mut ended) };
    unsafe { libc::sigaddset(&mut ended, libc::SIGCHLD) };
    check(unsafe { libc::sigprocmask(libc::SIG_BLOCK, &ended, std::ptr::null_mut()) })?;
    let flags = libc::SFD_CLOEXEC | libc::SFD_NONBLOCK;
    let news = check(unsafe { libc::signalfd(-1, &ended, flags) })?;
    let mut news = File::from(unsafe { OwnedFd::from_raw_fd(news) });
    let start = |argv: &[CString]| {
        let app = check(unsafe { libc::fork() })?;
        if app == 0 {
            unsafe { libc::sigprocmask(libc::SIG_UNBLOCK, &ended, std::ptr::null_mut()) };
            let error = become_app(person, id, argv, environment).unwrap_err();
            eprintln!("innos-confine: starting the program: {error}");
            unsafe { libc::_exit(126) }
        }
        io::Result::Ok(app)
    };
    let first = start(&argv)?;
    let (mut apps, mut code) = (vec![first], 0);
    while !apps.is_empty() {
        let ready = wait_for(&[
            (news.as_raw_fd(), libc::POLLIN),
            (again.get_ref().as_raw_fd(), libc::POLLIN),
        ])?;
        while ready[1] {
            let mut line = String::new();
            if again.read_line(&mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            apps.push(start(&command(program, serde_json::from_str(&line)?)?)?);
            if again.buffer().is_empty() {
                break;
            }
        }
        if ready[0] {
            let _ = news.read(&mut [0; 4096]);
        }
        let mut status = 0;
        while let gone @ 1.. = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } {
            apps.retain(|&app| app != gone);
            if gone == first {
                code = if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    128 + libc::WTERMSIG(status)
                };
            }
        }
    }
    Ok(code)
}

fn command(program: &str, args: Vec<String>) -> io::Result<Vec<CString>> {
    let args = [program.to_owned()].into_iter().chain(args);
    Ok(args.map(CString::new).collect::<Result<_, _>>()?)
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
    fds.extend(
        allowed
            .place
            .map(|p| (p.listener.as_raw_fd(), libc::POLLIN)),
    );
    fds.push((allowed.network.fd(), libc::POLLIN));
    loop {
        let ready = wait_for(&fds)?;
        if ready[doors + 1] {
            allowed.update();
        }
        for at in (0..doors).filter(|&at| ready[at]) {
            allowed.answer(at, &app_fd, answers);
        }
        if let (Some(place), Some(true)) = (allowed.place, ready.get(doors + 3))
            && let Err(error) = again::pass_on(&place.listener, &allowed.init)
        {
            eprintln!("innos-confine: opening the app again: {error}");
        }
        let unlimited = ready.last() == Some(&true);
        if unlimited {
            eprintln!("innos-confine: the app's network rules are gone, so it has to close");
        }
        let signed_out = unlimited || allowed.desktop.is_some() && ready[doors + 2];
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
