//! Apps that come as a Debian package. Only their files are used: nothing here runs a package's install
//! scripts, and files for anywhere but `/usr` and `/opt` are left out.

use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

use tar::{Archive, EntryType};

use crate::sys;

pub const TOPS: [&str; 2] = ["usr", "opt"];
const LARGEST: u64 = 8 << 30;
const MOST: usize = 200_000;

fn bad(what: &str, path: &Path) -> io::Error {
    io::Error::other(format!("the package has {what}: {}", path.display()))
}

/// A path as it is under the folder it's unpacked to, or nothing if it's for somewhere that isn't used.
fn inside(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir | Component::RootDir => {}
            Component::Normal(name) => clean.push(name),
            _ => return Err(bad("a path that leads out of it", path)),
        }
    }
    Ok(TOPS.iter().any(|top| clean.starts_with(top)).then_some(clean))
}

/// Unpacks as nobody up to the plain list of files, so only that has to be read as root.
pub fn unpack(package: &Path, to: &Path) -> io::Result<()> {
    let mut files = Command::new("setpriv")
        .args(["--reuid=65534", "--regid=65534", "--clear-groups"])
        .args(["--no-new-privs", "--inh-caps=-all"])
        .args(["dpkg-deb", "--fsys-tarfile", "-"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(File::open(package)?)
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = files.stdout.take().expect("piped");
    let placed = place(&mut out, to).and_then(|()| io::copy(&mut out, &mut io::sink()));
    drop(out);
    let ended = files.wait()?;
    placed?;
    if !ended.success() {
        return Err(io::Error::other("that isn't a package that can be unpacked"));
    }
    Ok(())
}

fn place(files: impl Read, to: &Path) -> io::Result<()> {
    folder(to)?;
    let (mut left, mut folders) = (LARGEST, HashSet::from([to.to_owned()]));
    for (count, entry) in Archive::new(files).entries()?.enumerate() {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(clean) = inside(&path)? else {
            continue;
        };
        left = left
            .checked_sub(entry.size())
            .filter(|_| count < MOST)
            .ok_or_else(|| io::Error::other("the package is too big"))?;
        let at = to.join(&clean);
        let is_folder = entry.header().entry_type() == EntryType::Directory;
        let parent = if is_folder { &at } else { at.parent().expect("under it") };
        folders_to(to, parent, &mut folders)?;
        match entry.header().entry_type() {
            EntryType::Directory => {}
            EntryType::Regular | EntryType::Continuous => {
                // Without the bits that would run it as someone else.
                let runs = entry.header().mode()? & 0o111 != 0;
                let mode = if runs { 0o755 } else { 0o644 };
                let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&at)?;
                io::copy(&mut entry, &mut out)?;
                out.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            EntryType::Symlink => {
                let target = entry.link_name()?.ok_or_else(|| bad("a link to nothing", &path))?;
                symlink(target, &at)?;
            }
            EntryType::Link => {
                let target = entry.link_name()?.ok_or_else(|| bad("a link to nothing", &path))?;
                let target = inside(&target)?.ok_or_else(|| bad("a link that leads out of it", &path))?;
                let target = to.join(target);
                let known = target.parent().is_some_and(|p| folders.contains(p));
                if !known || !fs::symlink_metadata(&target)?.is_file() {
                    return Err(bad("a link to something else than a file", &path));
                }
                fs::hard_link(target, &at)?;
            }
            _ => return Err(bad("something that isn't a file", &path)),
        }
    }
    Ok(())
}

fn folder(at: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o755).create(at)?;
    fs::set_permissions(at, fs::Permissions::from_mode(0o755))
}

/// Only goes through folders made here, never through a link the package put there.
fn folders_to(root: &Path, at: &Path, made: &mut HashSet<PathBuf>) -> io::Result<()> {
    if made.contains(at) {
        return Ok(());
    }
    let parent = at.parent().filter(|p| p.starts_with(root)).ok_or_else(|| bad("a bad path", at))?;
    folders_to(root, parent, made)?;
    folder(at)?;
    made.insert(at.to_owned());
    Ok(())
}

/// Whether the package has this program, given as where it is on the computer.
pub fn has(files: &Path, program: &str) -> bool {
    let runs = |m: fs::Metadata| m.is_file() && m.permissions().mode() & 0o111 != 0;
    inside(Path::new(program))
        .ok()
        .flatten()
        .is_some_and(|p| fs::symlink_metadata(files.join(p)).is_ok_and(runs))
}

/// Shows the app its own files among the system's, which win where both have one.
pub fn lay_over(files: &Path, root: &Path) -> io::Result<()> {
    for top in TOPS {
        let theirs = files.join(top);
        if !theirs.is_dir() {
            continue;
        }
        let at = root.join(top);
        fs::create_dir_all(&at)?;
        let system = Path::new("/").join(top);
        let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_RDONLY;
        if system.is_dir() {
            let layers = format!("lowerdir={}:{}", system.display(), theirs.display());
            sys::mount("overlay", &at, "overlay", flags, &layers)?;
        } else {
            crate::space::put(&sys::detached(&theirs, true)?, &at)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::{Builder, Header};

    fn header(kind: EntryType, name: &str, mode: u32, size: u64) -> Header {
        let mut header = Header::new_gnu();
        header.set_entry_type(kind);
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(mode);
        header.set_size(size);
        header.set_cksum();
        header
    }

    fn unpacked(test: &str, make: impl Fn(&mut Builder<Vec<u8>>)) -> (io::Result<()>, PathBuf) {
        let mut package = Builder::new(Vec::new());
        make(&mut package);
        let to = std::env::temp_dir().join(format!("innos-package-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&to);
        (place(&package.into_inner().unwrap()[..], &to), to)
    }

    fn file(package: &mut Builder<Vec<u8>>, name: &str, mode: u32) {
        package.append(&header(EntryType::Regular, name, mode, 2), &b"hi"[..]).unwrap();
    }

    fn link(package: &mut Builder<Vec<u8>>, kind: EntryType, name: &str, to: &str) {
        let mut header = header(kind, name, 0o777, 0);
        header.set_link_name_literal(to).unwrap();
        header.set_cksum();
        package.append(&header, &b""[..]).unwrap();
    }

    #[test]
    fn a_packages_files_are_plain() {
        let (done, to) = unpacked("plain", |p| {
            file(p, "./usr/lib/acme/acme", 0o4755);
            file(p, "./usr/share/acme.txt", 0o600);
            file(p, "./etc/cron.d/acme", 0o644);
            link(p, EntryType::Symlink, "./usr/bin/acme", "../lib/acme/acme");
            link(p, EntryType::Link, "./usr/bin/acme2", "./usr/lib/acme/acme");
        });
        done.unwrap();
        let mode = |path: &str| fs::metadata(to.join(path)).unwrap().permissions().mode() & 0o7777;
        assert_eq!((mode("usr/lib/acme/acme"), mode("usr/share/acme.txt"), mode("usr")), (0o755, 0o644, 0o755));
        assert!(!to.join("etc").exists());
        assert!(has(&to, "/usr/lib/acme/acme"));
        for program in ["/usr/share/acme.txt", "/usr/lib/other", "/usr/../usr/lib/acme/acme", "/etc/cron.d/acme"] {
            assert!(!has(&to, program), "{program}");
        }
        fs::remove_dir_all(to).unwrap();
    }

    #[test]
    fn nothing_lands_outside_it() {
        let tries: [&dyn Fn(&mut Builder<Vec<u8>>); 6] = [
            &|p| file(p, "usr/../../evil", 0o644),
            &|p| {
                link(p, EntryType::Symlink, "usr/evil", "/tmp");
                file(p, "usr/evil/file", 0o644);
            },
            &|p| {
                link(p, EntryType::Symlink, "usr/evil", "/etc/passwd");
                file(p, "usr/evil", 0o644);
            },
            &|p| link(p, EntryType::Link, "usr/evil", "../../etc/passwd"),
            &|p| {
                link(p, EntryType::Symlink, "usr/out", "/etc");
                link(p, EntryType::Link, "usr/evil", "usr/out/passwd");
            },
            &|p| p.append(&header(EntryType::Char, "usr/null", 0o666, 0), &b""[..]).unwrap(),
        ];
        for (at, make) in tries.iter().enumerate() {
            let (done, to) = unpacked(&format!("bad{at}"), make);
            assert!(done.is_err(), "{at}");
            let _ = fs::remove_dir_all(to);
        }
    }
}
