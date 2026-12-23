//! Watches the folders people have open, so changes made outside innos reach their views too.

#[cfg(target_os = "linux")]
pub use linux::interest;

#[cfg(not(target_os = "linux"))]
pub fn interest(_: &std::path::Path) {}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        collections::HashMap,
        ffi::CString,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
        sync::{LazyLock, Mutex},
        time::{Duration, Instant},
    };

    const KEEP: Duration = Duration::from_secs(180);
    const MOST: usize = 4096;
    const QUIET: Duration = Duration::from_millis(150);
    const MASK: u32 = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_CLOSE_WRITE
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;

    struct Watcher {
        fd: i32,
        watched: Mutex<HashMap<PathBuf, (i32, Instant)>>,
    }

    static WATCHER: LazyLock<Option<Watcher>> = LazyLock::new(|| {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "can't watch folders for changes");
            return None;
        }
        let started = std::thread::Builder::new().name("innos-watch".into()).spawn(move || follow(fd));
        if let Err(error) = started {
            tracing::warn!(%error, "can't watch folders for changes");
            unsafe { libc::close(fd) };
            return None;
        }
        Some(Watcher { fd, watched: Mutex::default() })
    });

    /// Notes that someone is looking at `dir`, so its changes are reported for a few minutes.
    pub fn interest(dir: &Path) {
        let Some(watcher) = WATCHER.as_ref() else { return };
        let mut watched = watcher.watched.lock().unwrap();
        if let Some((_, seen)) = watched.get_mut(dir) {
            *seen = Instant::now();
            return;
        }
        let stale: Vec<PathBuf> = watched
            .iter()
            .filter(|(_, (_, seen))| seen.elapsed() > KEEP)
            .map(|(path, _)| path.clone())
            .collect();
        for path in stale {
            if let Some((wd, _)) = watched.remove(&path) {
                unsafe { libc::inotify_rm_watch(watcher.fd, wd) };
            }
        }
        if watched.len() >= MOST
            && let Some(oldest) = watched.iter().min_by_key(|(_, (_, seen))| *seen).map(|(p, _)| p.clone())
            && let Some((wd, _)) = watched.remove(&oldest)
        {
            unsafe { libc::inotify_rm_watch(watcher.fd, wd) };
        }
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else { return };
        let wd = unsafe { libc::inotify_add_watch(watcher.fd, path.as_ptr(), MASK) };
        if wd >= 0 {
            watched.insert(dir.to_path_buf(), (wd, Instant::now()));
        }
    }

    fn follow(fd: i32) {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut poll, 1, -1) } < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            std::thread::sleep(QUIET);
            let mut changed = false;
            loop {
                let n = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
                if n <= 0 {
                    break;
                }
                changed |= gone_or_changed(&buffer[..n as usize]);
            }
            if changed {
                crate::changes::emit(&["files"]);
            }
        }
    }

    fn gone_or_changed(events: &[u8]) -> bool {
        let size = std::mem::size_of::<libc::inotify_event>();
        let mut at = 0;
        let mut changed = false;
        while at + size <= events.len() {
            let event: libc::inotify_event = unsafe { std::ptr::read_unaligned(events[at..].as_ptr().cast()) };
            changed |= event.mask & libc::IN_IGNORED == 0;
            at += size + event.len as usize;
        }
        changed
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::Duration;

    #[tokio::test]
    async fn changes_on_disk_reach_people_looking() {
        let dir = std::env::temp_dir().join(format!("innos-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = crate::changes::hub();
        let start = hub.since(None, None, Duration::ZERO).await;
        super::interest(&dir);
        std::fs::write(dir.join("note.txt"), "hello").unwrap();
        let batch = hub.since(Some(&start.epoch), Some(start.seq), Duration::from_secs(5)).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(batch.areas.contains(&"files".to_owned()), "{batch:?}");
    }
}
