use std::{
    ffi::CString,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

pub fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

pub fn c(path: impl AsRef<Path>) -> CString {
    CString::new(path.as_ref().as_os_str().as_bytes()).expect("paths have no NUL")
}

pub fn said<T>(result: io::Result<T>, what: impl std::fmt::Display) -> io::Result<T> {
    result.map_err(|e| io::Error::new(e.kind(), format!("{what}: {e}")))
}

pub fn mount(
    source: impl AsRef<Path>,
    target: impl AsRef<Path>,
    kind: &str,
    flags: libc::c_ulong,
    data: &str,
) -> io::Result<()> {
    let (from, to, kind, data) = (c(source), c(&target), c(kind), c(data));
    let done = unsafe {
        libc::mount(
            from.as_ptr(),
            to.as_ptr(),
            kind.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    };
    said(
        check(done),
        format_args!("mounting {}", target.as_ref().display()),
    )
    .map(drop)
}

/// A copy of what's mounted at `path` that isn't attached anywhere yet.
pub fn detached(path: impl AsRef<Path>, readonly: bool) -> io::Result<OwnedFd> {
    detached_at(libc::AT_FDCWD, path.as_ref(), readonly)
}

/// With an empty `path`, copies what `from` is open on.
pub fn detached_at(from: RawFd, path: &Path, readonly: bool) -> io::Result<OwnedFd> {
    let name = c(path);
    let flags = libc::OPEN_TREE_CLONE
        | libc::OPEN_TREE_CLOEXEC
        | (libc::AT_RECURSIVE | libc::AT_SYMLINK_NOFOLLOW | libc::AT_EMPTY_PATH) as libc::c_uint;
    let fd = unsafe { libc::syscall(libc::SYS_open_tree, from, name.as_ptr(), flags) };
    said(check(fd as i32), format_args!("opening {}", path.display()))?;
    let tree = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    let mut attributes: libc::mount_attr = unsafe { std::mem::zeroed() };
    attributes.attr_set = libc::MOUNT_ATTR_NOSUID | libc::MOUNT_ATTR_NODEV;
    if readonly {
        attributes.attr_set |= libc::MOUNT_ATTR_RDONLY;
    }
    attributes.propagation = libc::MS_PRIVATE;
    let done = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | libc::AT_RECURSIVE,
            &attributes,
            size_of::<libc::mount_attr>(),
        )
    };
    said(
        check(done as i32),
        format_args!("restricting {}", path.display()),
    )?;
    Ok(tree)
}

pub fn attach(tree: &OwnedFd, at: &OwnedFd) -> io::Result<()> {
    let done = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            c"".as_ptr(),
            at.as_raw_fd(),
            c"".as_ptr(),
            libc::MOVE_MOUNT_F_EMPTY_PATH | libc::MOVE_MOUNT_T_EMPTY_PATH,
        )
    };
    check(done as i32).map(drop)
}

pub fn detach(at: &Path, flags: libc::c_int) -> io::Result<()> {
    check(unsafe { libc::umount2(c(at).as_ptr(), flags | libc::UMOUNT_NOFOLLOW) }).map(drop)
}

/// Opens a folder without following a link in its place.
pub fn folder(path: impl AsRef<Path>) -> io::Result<OwnedFd> {
    let name = c(&path);
    let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = said(
        check(unsafe { libc::open(name.as_ptr(), flags) }),
        format_args!("opening {}", path.as_ref().display()),
    )?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
