//! Works out which app is on the other end of a D-Bus call from its process, never from what it says.

use std::{
    fs::OpenOptions,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Component, Path},
};

use zbus::{Connection, fdo::DBusProxy, names::BusName};

const SYSTEM: &str = "/var/lib/flatpak";
const REMOTES: [&str; 1] = ["flathub"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// `vouched` is whether it's installed for everyone from a remote we trust, so the ID is really its own.
    Flatpak {
        id: String,
        vouched: bool,
    },
    /// An app that `innos-confine` runs. The kernel keeps its label, so the ID is its own.
    Confined {
        id: String,
    },
    Unknown,
}

impl Caller {
    /// Its ID, unless another program could have claimed it.
    pub fn id(self) -> Option<String> {
        match self {
            Self::Flatpak { id, vouched: true } | Self::Confined { id } => Some(id),
            _ => None,
        }
    }
}

const CONFINED: &str = "innos.app.";

/// Reads an AppArmor label, like `innos.app.<id> (enforce)`. What an app starts in a sandbox of its own can
/// have more after `//`.
fn from_label(label: &[u8]) -> Option<Caller> {
    let label = std::str::from_utf8(label).ok()?.trim_end_matches('\0');
    let name = label.strip_suffix(" (enforce)").unwrap_or(label);
    let id = name.strip_prefix(CONFINED)?.split("//").next()?;
    (!id.is_empty()).then(|| Caller::Confined { id: id.to_owned() })
}

pub async fn identify(connection: &Connection, sender: BusName<'_>) -> zbus::Result<Caller> {
    let credentials = DBusProxy::new(connection)
        .await?
        .get_connection_credentials(sender)
        .await?;
    let label = credentials.linux_security_label();
    if let Some(confined) = label.and_then(|label| from_label(label)) {
        return Ok(confined);
    }
    let Some(pid) = credentials.process_id() else {
        return Ok(Caller::Unknown);
    };
    let process = match credentials.process_fd() {
        Some(fd) => fd.as_fd().try_clone_to_owned().ok(),
        None => pidfd(pid),
    };
    Ok(process.map_or(Caller::Unknown, |process| {
        of_process(pid, &process, Path::new(SYSTEM))
    }))
}

fn pidfd(pid: u32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn alive(process: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: process.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut poll, 1, 0) == 0 }
}

fn of_process(pid: u32, process: &OwnedFd, system: &Path) -> Caller {
    let mut info = String::new();
    let read = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(format!("/proc/{pid}/root/.flatpak-info"))
        .and_then(|file| file.take(1 << 20).read_to_string(&mut info));
    // A process that's still running kept its number, so what was read is its own.
    if read.is_err() || !alive(process) {
        return Caller::Unknown;
    }
    from_info(&info, system)
}

fn from_info(info: &str, system: &Path) -> Caller {
    let Some(id) = value(info, "Application", "name").filter(|id| valid(id)) else {
        return Caller::Unknown;
    };
    let vouched = value(info, "Instance", "original-app-path").is_none()
        && value(info, "Instance", "app-path")
            .and_then(|path| origin(Path::new(path), id, system))
            .is_some_and(|origin| REMOTES.contains(&origin.as_str()));
    Caller::Flatpak {
        id: id.to_owned(),
        vouched,
    }
}

fn valid(id: &str) -> bool {
    id.len() <= 255
        && id.split('.').count() >= 3
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

fn value<'a>(info: &'a str, group: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in info.lines() {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name == group;
        } else if inside
            && let Some((name, value)) = line.split_once('=')
            && name == key
        {
            return Some(value);
        }
    }
    None
}

/// The remote a system-wide app came from, which its `deploy` file starts with.
fn origin(files: &Path, id: &str, system: &Path) -> Option<String> {
    let inside = files.strip_prefix(system.join("app").join(id)).ok()?;
    let parts: Vec<Component> = inside.components().collect();
    let expected = parts.len() == 4
        && parts
            .iter()
            .all(|part| matches!(part, Component::Normal(_)))
        && inside.ends_with("files");
    if !expected {
        return None;
    }
    let deploy = std::fs::read(files.with_file_name("deploy")).ok()?;
    let end = deploy.iter().position(|&b| b == 0)?;
    String::from_utf8(deploy[..end].to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "org.example.Acme";

    fn system(origin: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("innos-caller-{}-{origin}", std::process::id()));
        let commit = root.join("app").join(ID).join("x86_64/stable/abc");
        std::fs::create_dir_all(&commit).unwrap();
        std::fs::write(commit.join("deploy"), format!("{origin}\0abc\0")).unwrap();
        root
    }

    fn info(id: &str, path: &str, more: &str) -> String {
        format!("[Application]\nname={id}\n\n[Instance]\napp-path={path}\n{more}")
    }

    fn vouched(info: &str, system: &Path) -> Option<bool> {
        match from_info(info, system) {
            Caller::Flatpak { vouched, .. } => Some(vouched),
            _ => None,
        }
    }

    #[test]
    fn a_confined_app_is_known_by_its_label() {
        let id = |label: &str| from_label(label.as_bytes()).and_then(Caller::id);
        assert_eq!(id("innos.app.x-12 (enforce)\0").as_deref(), Some("x-12"));
        assert_eq!(
            id("innos.app.org.example.Acme").as_deref(),
            Some("org.example.Acme")
        );
        assert_eq!(id("unconfined\0"), None);
        assert_eq!(id("innos.app."), None);
        let claimed = Caller::Flatpak {
            id: ID.into(),
            vouched: false,
        };
        assert_eq!(claimed.id(), None);
    }

    #[test]
    fn vouches_only_for_system_apps_from_trusted_remotes() {
        let good = system("flathub");
        let bad = system("elsewhere");
        let path = |root: &Path| format!("{}/app/{ID}/x86_64/stable/abc/files", root.display());
        assert_eq!(vouched(&info(ID, &path(&good), ""), &good), Some(true));
        assert_eq!(vouched(&info(ID, &path(&bad), ""), &bad), Some(false));
        assert_eq!(
            vouched(
                &info(ID, "/home/sam/.local/share/flatpak/app/x/files", ""),
                &good
            ),
            Some(false)
        );
        assert_eq!(
            vouched(&info("org.example.Other", &path(&good), ""), &good),
            Some(false)
        );
        let swapped = info(ID, &path(&good), "original-app-path=/elsewhere\n");
        assert_eq!(vouched(&swapped, &good), Some(false));
        let climbing = format!("{}/app/{ID}/../{ID}/files", good.display());
        assert_eq!(vouched(&info(ID, &climbing, ""), &good), Some(false));
        std::fs::remove_dir_all(good).unwrap();
        std::fs::remove_dir_all(bad).unwrap();
    }

    #[test]
    fn needs_an_app_id() {
        let system = Path::new(SYSTEM);
        assert_eq!(from_info("", system), Caller::Unknown);
        assert_eq!(
            from_info("[Runtime]\nname=org.example.Acme\n", system),
            Caller::Unknown
        );
        assert_eq!(
            from_info("[Application]\nname=../../etc\n", system),
            Caller::Unknown
        );
    }

    #[test]
    fn a_program_outside_a_sandbox_is_unknown() {
        let pid = std::process::id();
        let process = pidfd(pid).unwrap();
        assert_eq!(
            of_process(pid, &process, Path::new(SYSTEM)),
            Caller::Unknown
        );
    }

    /// Prints who `INNOS_CALLER`, a name on the session bus, is: `cargo test -p innos-portal who -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs a session bus"]
    async fn who() {
        let connection = Connection::session().await.unwrap();
        let name = std::env::var("INNOS_CALLER").unwrap();
        println!(
            "{:?}",
            identify(&connection, name.try_into().unwrap()).await
        );
    }
}
