use std::{
    ffi::CString,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use innos_nearby::{Link, tidy};
use tokio::io::AsyncWriteExt;

const MOST_NAME: usize = 200;
/// Room that's left on the disk for everything else.
const SPARE: u64 = 256 << 20;
const CHUNK: usize = 64 << 10;

static NEXT: AtomicU64 = AtomicU64::new(1);

/// How much of the files that are arriving now isn't on the disk yet, at most.
static ARRIVING: Mutex<u64> = Mutex::new(0);

/// Room on the disk that's held for a file while it arrives.
pub struct Room(u64);

impl Room {
    /// Nothing if it doesn't fit beside the other files that are arriving.
    pub fn hold(folder: &Path, size: u64) -> Option<Self> {
        let mut arriving = ARRIVING.lock().unwrap();
        let wanted = arriving.checked_add(size)?;
        if wanted.checked_add(SPARE)? > free(folder).ok()? {
            return None;
        }
        *arriving = wanted;
        Some(Self(size))
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        *ARRIVING.lock().unwrap() -= self.0;
    }
}

#[allow(clippy::unnecessary_cast)]
fn free(folder: &Path) -> io::Result<u64> {
    fs::create_dir_all(folder)?;
    let path = CString::new(folder.as_os_str().as_bytes())?;
    let mut found: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut found) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((found.f_bavail as u64).saturating_mul(found.f_frsize as u64))
}

/// Removes an unfinished file, whatever stopped it.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Saves the next `size` bytes from a phone, and answers with the name they got.
pub async fn receive(link: &mut Link, folder: &Path, name: &str, size: u64) -> io::Result<String> {
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let part = Part(folder.join(format!(".innos-{}-{number}.part", std::process::id())));
    let mut file = tokio::fs::File::create_new(&part.0).await?;
    let mut left = size;
    let mut buffer = vec![0; CHUNK];
    while left > 0 {
        let most = left.min(CHUNK as u64) as usize;
        let n = link.take(&mut buffer[..most]).await?;
        file.write_all(&buffer[..n]).await?;
        left -= n as u64;
    }
    file.sync_all().await?;
    place(&part.0, folder, &clean(name))
}

/// Gives a finished file its name, or the next free one like it.
fn place(part: &Path, folder: &Path, name: &str) -> io::Result<String> {
    let (stem, ending) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    for copy in 1..1000 {
        let name = if copy == 1 {
            name.to_owned()
        } else {
            format!("{stem} ({copy}){ending}")
        };
        match fs::hard_link(part, folder.join(&name)) {
            Ok(()) => return Ok(name),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// A phone names the file but doesn't get to say where it goes, or to hide it.
fn clean(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = tidy(name);
    let name = name.trim_start_matches('.').trim_start();
    if name.is_empty() {
        return "File".to_owned();
    }
    if name.len() <= MOST_NAME {
        return name.to_owned();
    }
    let ending = name.rfind('.').map_or("", |dot| &name[dot..]);
    let ending = if ending.len() <= 16 { ending } else { "" };
    let mut end = MOST_NAME - ending.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ending}", &name[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_in_the_folder() {
        for (given, kept) in [
            ("photo.jpg", "photo.jpg"),
            ("../../.bashrc", "bashrc"),
            ("/etc/passwd", "passwd"),
            ("C:\\x\\notes.txt", "notes.txt"),
            (".hidden", "hidden"),
            ("a\nb\0.txt", "ab.txt"),
            ("photo\u{202e}gpj.sh", "photogpj.sh"),
            ("..", "File"),
            ("folder/", "File"),
            ("", "File"),
        ] {
            assert_eq!(clean(given), kept, "{given:?}");
        }
        let long = clean(&format!("{}.heic", "é".repeat(300)));
        assert!(
            long.len() <= MOST_NAME && long.ends_with("é.heic"),
            "{long}"
        );
    }

    #[test]
    fn files_arriving_together_have_to_fit_together() {
        let folder = std::env::temp_dir();
        let most = free(&folder).unwrap() - SPARE;
        let held = Room::hold(&folder, most / 4 * 3).unwrap();
        assert!(Room::hold(&folder, most / 4 * 3).is_none());
        assert!(Room::hold(&folder, u64::MAX).is_none());
        drop(held);
        assert!(Room::hold(&folder, most / 4 * 3).is_some());
    }

    #[test]
    fn nothing_is_replaced() {
        let folder =
            std::env::temp_dir().join(format!("innos-companion-files-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let part = folder.join("part");
        fs::write(&part, "new").unwrap();
        fs::write(folder.join("a.tar"), "old").unwrap();
        let names: Vec<String> = (0..2)
            .map(|_| place(&part, &folder, "a.tar").unwrap())
            .collect();
        let old = fs::read_to_string(folder.join("a.tar")).unwrap();
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(names, ["a (2).tar", "a (3).tar"]);
        assert_eq!(old, "old");
    }
}
