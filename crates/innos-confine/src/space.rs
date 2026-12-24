//! The computer as a confined program sees it: the system read-only, a home of its own, and nothing
//! of anyone else's.

use std::{
    ffi::CStr,
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

use innos_desktop_protocol::service::StoreService;

use crate::{
    door::Door,
    package, policy, portals,
    store::Program,
    sys::{self, check, said},
};

pub const PROGRAM: &str = "/run/innos/program";
const SPACES: &str = "/var/lib/innos/spaces";
const STAGE: &str = "/run/innos-confine";
const SYSTEM: [&str; 8] = [
    "/usr", "/etc", "/opt", "/bin", "/sbin", "/lib", "/lib64", "/sys",
];
pub const DEVICES: [&str; 6] = ["null", "zero", "full", "random", "urandom", "tty"];
pub const FOLDERS: [&str; 6] = [
    "Documents",
    "Downloads",
    "Desktop",
    "Pictures",
    "Music",
    "Videos",
];
const GROUPS: [&CStr; 2] = [c"video", c"render"];

pub struct Person {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub groups: Vec<libc::gid_t>,
}

impl Person {
    pub fn find(name: &str) -> io::Result<Self> {
        let entry = unsafe { libc::getpwnam(sys::c(name).as_ptr()) };
        if entry.is_null() {
            return Err(io::Error::other(format!("there's no user called {name}")));
        }
        let entry = unsafe { &*entry };
        if entry.pw_uid == 0 {
            return Err(io::Error::other("root's programs can't be confined"));
        }
        let home = unsafe { CStr::from_ptr(entry.pw_dir) }
            .to_string_lossy()
            .into_owned();
        let groups = GROUPS
            .iter()
            .filter_map(|g| unsafe { libc::getgrnam(g.as_ptr()).as_ref() })
            .map(|g| g.gr_gid)
            .collect();
        Ok(Self {
            name: name.to_owned(),
            uid: entry.pw_uid,
            gid: entry.pw_gid,
            home: home.into(),
            groups,
        })
    }

    /// Touches files with this person's own access, not root's.
    pub fn with_access<T>(&self, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let mut groups = vec![0; 256];
        let mut count = groups.len() as libc::c_int;
        let name = sys::c(&self.name);
        check(unsafe {
            libc::getgrouplist(name.as_ptr(), self.gid, groups.as_mut_ptr(), &mut count)
        })?;
        groups.truncate(count as usize);
        check(unsafe { libc::setgroups(groups.len() as _, groups.as_ptr()) })?;
        check(unsafe { libc::setegid(self.gid) })?;
        check(unsafe { libc::seteuid(self.uid) })?;
        let done = work();
        check(unsafe { libc::seteuid(0) })?;
        check(unsafe { libc::setegid(0) })?;
        check(unsafe { libc::setgroups(0, std::ptr::null()) })?;
        done
    }

    pub fn open(&self, path: &str) -> io::Result<File> {
        let mut options = File::options();
        options.read(true).custom_flags(libc::O_NONBLOCK);
        said(self.with_access(|| options.open(path)), path)
    }

    /// Opens a folder on a mount that shuts out everyone but this person, even root.
    fn reach(&self, path: &Path) -> io::Result<OwnedFd> {
        let path = sys::c(path);
        // The child shares this process's open files, so what it opens is open here too.
        let flags = (libc::CLONE_FILES | libc::SIGCHLD) as libc::c_long;
        let child = check(unsafe { libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0) } as i32)?;
        if child == 0 {
            unsafe {
                let (uid, gid) = (self.uid, self.gid);
                if libc::setresgid(gid, gid, gid) != 0 || libc::setresuid(uid, uid, uid) != 0 {
                    libc::_exit(0);
                }
                let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
                libc::_exit(libc::open(path.as_ptr(), flags).max(0));
            }
        }
        let mut status = 0;
        check(unsafe { libc::waitpid(child, &mut status, 0) })?;
        match libc::WEXITSTATUS(status) {
            0 => Err(io::ErrorKind::NotFound.into()),
            fd => Ok(unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) }),
        }
    }

    pub fn runtime(&self) -> PathBuf {
        format!("/run/user/{}", self.uid).into()
    }

    fn give(&self, path: &Path, mode: u32) -> io::Result<()> {
        std::os::unix::fs::lchown(path, Some(self.uid), Some(self.gid))?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
}

pub fn home_of(uid: u32, id: &str) -> PathBuf {
    Path::new(SPACES).join(uid.to_string()).join(id)
}

/// The app's own home, which outlives it. The app can write there, so nothing in it is trusted.
fn own_home(person: &Person, id: &str) -> io::Result<OwnedFd> {
    let folder = home_of(person.uid, id);
    fs::create_dir_all(&folder)?;
    fs::set_permissions(SPACES, fs::Permissions::from_mode(0o700))?;
    if folder.metadata()?.uid() != person.uid {
        person.give(&folder, 0o700)?;
    }
    sys::detached(&folder, false)
}

/// Somewhere on disk for the app's temporary files, since AppImages unpack hundreds of megabytes there.
/// Only root can enter the outer folder, and it goes when the app does.
pub fn temporary() -> io::Result<PathBuf> {
    let folder = PathBuf::from(format!("/var/tmp/innos-app-{}", std::process::id()));
    if let Err(error) = fs::remove_dir_all(&folder)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    fs::DirBuilder::new().mode(0o700).create(&folder)?;
    fs::create_dir(folder.join("tmp"))?;
    fs::set_permissions(folder.join("tmp"), fs::Permissions::from_mode(0o1777))?;
    Ok(folder)
}

pub fn put(tree: &OwnedFd, at: &Path) -> io::Result<()> {
    said(
        sys::attach(tree, &spot(at)?),
        format_args!("placing {}", at.display()),
    )
}

fn spot(at: &Path) -> io::Result<OwnedFd> {
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = check(unsafe { libc::open(sys::c(at).as_ptr(), flags) })?;
    Ok(unsafe { std::os::fd::FromRawFd::from_raw_fd(fd) })
}

/// The system, with a package's own files among it.
pub fn bring_system(root: &Path, program: &Program) -> io::Result<()> {
    for path in SYSTEM {
        let theirs = program.package && program.path.join(&path[1..]).is_dir();
        if !theirs {
            bring(root, Path::new(path), true)?;
        }
    }
    if program.package {
        package::lay_over(&program.path, root)?;
    }
    Ok(())
}

pub fn bring(root: &Path, path: &Path, readonly: bool) -> io::Result<()> {
    let Ok(found) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    let at = root.join(path.strip_prefix("/").expect("absolute"));
    if let Some(parent) = at.parent() {
        fs::create_dir_all(parent)?;
    }
    if found.is_symlink() {
        return symlink(fs::read_link(path)?, at);
    }
    if found.is_dir() {
        fs::create_dir_all(&at)?
    } else {
        drop(fs::File::create(&at)?)
    }
    put(&sys::detached(path, readonly)?, &at)
}

/// Builds the space around this process, and gives back the doors to the person's own folders.
pub fn enter(
    person: &Person,
    id: &str,
    program: &Program,
    temporary: &Path,
    instance: &str,
    wayland: Option<&str>,
    shared: Option<&Path>,
) -> io::Result<Vec<Door>> {
    check(unsafe { libc::unshare(libc::CLONE_NEWNS | libc::CLONE_NEWIPC) })?;
    sys::mount("none", "/", "", libc::MS_REC | libc::MS_PRIVATE, "")?;
    fs::create_dir_all(STAGE)?;
    let root = Path::new(STAGE);
    let plain = libc::MS_NOSUID | libc::MS_NODEV;
    sys::mount("innos", root, "tmpfs", plain, "mode=0755")?;
    bring_system(root, program)?;
    bring(root, Path::new("/run/systemd/resolve"), true)?;

    if !program.package {
        let program_at = root.join(&PROGRAM[1..]);
        fs::create_dir_all(program_at.parent().expect("a folder"))?;
        fs::File::create(&program_at)?;
        put(&sys::detached(&program.path, true)?, &program_at)?;
    }

    if let Some(shared) = shared {
        let at = root.join(&StoreService::SHARED[1..]);
        fs::create_dir_all(&at)?;
        put(&sys::detached(shared, true)?, &at)?;
    }
    for path in ["tmp", "var", "dev", "proc"] {
        fs::create_dir_all(root.join(path))?;
    }
    put(
        &sys::detached(temporary.join("tmp"), false)?,
        &root.join("tmp"),
    )?;
    symlink("/tmp", root.join("var/tmp"))?;
    sys::mount("innos", root.join("dev"), "tmpfs", plain, "mode=0755")?;
    for device in DEVICES {
        bring_device(root, &format!("/dev/{device}"))?;
    }
    if Path::new("/dev/dri").exists() {
        bring_device(root, "/dev/dri")?;
    }
    for path in ["dev/shm", "dev/pts"] {
        fs::create_dir(root.join(path))?;
    }
    sys::mount("innos", root.join("dev/shm"), "tmpfs", plain, "mode=1777")?;
    sys::mount(
        "devpts",
        root.join("dev/pts"),
        "devpts",
        libc::MS_NOSUID | libc::MS_NOEXEC,
        "newinstance,ptmxmode=0666,mode=0620",
    )?;
    symlink("pts/ptmx", root.join("dev/ptmx"))?;
    for (name, to) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        symlink(to, root.join("dev").join(name))?;
    }

    let runtime = person.runtime();
    let runtime_at = root.join(runtime.strip_prefix("/").expect("absolute"));
    fs::create_dir_all(&runtime_at)?;
    sys::mount("innos", &runtime_at, "tmpfs", plain, "mode=0700")?;
    person.give(&runtime_at, 0o700)?;
    for socket in ["bus", "pipewire-0"].into_iter().chain(wayland) {
        bring(root, &runtime.join(socket), false)?;
    }

    let portal_id = policy::portal_id(id);
    fs::write(
        root.join(".flatpak-info"),
        portals::info(&portal_id, instance),
    )?;
    let picked = runtime.join("doc/by-app").join(&portal_id);
    match person.reach(&picked) {
        Ok(folder) => {
            let at = runtime_at.join("doc");
            fs::create_dir(&at)?;
            let tree = sys::detached_at(folder.as_raw_fd(), Path::new(""), false)?;
            put(&tree, &at)?;
        }
        Err(error) => eprintln!("innos-confine: files the person picks can't be opened: {error}"),
    }

    let mut behind = Vec::new();
    for name in FOLDERS {
        let real = person.home.join(name);
        if fs::symlink_metadata(&real).is_ok_and(|m| m.is_dir() && m.uid() == person.uid) {
            behind.push((name, sys::detached(&real, false)?));
        }
    }
    let home_at = root.join(person.home.strip_prefix("/").expect("absolute"));
    fs::create_dir_all(&home_at)?;
    put(&own_home(person, id)?, &home_at)?;

    std::env::set_current_dir(root)?;
    check(unsafe { libc::syscall(libc::SYS_pivot_root, c".".as_ptr(), c".".as_ptr()) } as i32)?;
    check(unsafe { libc::umount2(c".".as_ptr(), libc::MNT_DETACH) })?;
    std::env::set_current_dir("/")?;
    // The doors are named by where this process's own files are, which needs a /proc of the old kind first.
    sys::mount("proc", "/proc", "proc", plain | libc::MS_NOEXEC, "")?;

    let mut doors = Vec::new();
    for (name, tree) in behind {
        let at = person.home.join(name);
        if let Err(error) = fs::create_dir(&at)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        doors.push(Door::hang(name, &at, tree)?);
    }
    Ok(doors)
}

pub fn bring_device(root: &Path, path: &str) -> io::Result<()> {
    let at = root.join(&path[1..]);
    if Path::new(path).is_dir() {
        fs::create_dir(&at)?
    } else {
        drop(fs::File::create(&at)?)
    }
    sys::mount(path, at, "", libc::MS_BIND | libc::MS_REC, "")
}
