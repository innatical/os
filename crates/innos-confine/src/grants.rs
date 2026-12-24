//! What a person has allowed each app, kept by the app's identity where apps can't write.

use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    process::Command,
};

use innos_desktop_protocol::{AppPermissions, Publisher, StoreApp, service::Power};
use serde::{Deserialize, Serialize};

use crate::{
    desktop::Desktop,
    identity::Identity,
    network, policy, space,
    sys::{self, check},
};

pub const ROOT: &str = "/var/lib/innos/permissions";

pub type Answers = BTreeMap<String, bool>;

pub enum Asker {
    Nobody,
    Program(PathBuf),
    Desktop(Desktop),
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    #[serde(default)]
    name: String,
    #[serde(default)]
    publisher: Option<Publisher>,
    #[serde(default)]
    answers: Answers,
    /// The powers this person didn't want the app's service to have.
    #[serde(default)]
    refused_service: Vec<Power>,
}

/// Each person's own records, one for every app they've opened.
pub struct Records {
    folder: PathBuf,
    uid: u32,
}

/// An app's name without its version and the like, which is what stays the same in the next one.
fn stem(name: &str) -> String {
    const NOISE: [&str; 9] = [
        "appimage", "linux", "x86", "amd64", "aarch64", "arm64", "x64", "latest", "stable",
    ];
    let name = name.to_lowercase();
    let words = name.split(|c: char| !c.is_alphanumeric());
    let kept = words.filter(|word| {
        let number = word.strip_prefix('v').unwrap_or(word);
        !word.is_empty()
            && !number.starts_with(|c: char| c.is_ascii_digit())
            && !NOISE.contains(word)
    });
    kept.collect::<Vec<_>>().join(" ")
}

impl Records {
    pub fn of(root: &Path, uid: u32) -> io::Result<Self> {
        let folder = root.join(uid.to_string());
        fs::create_dir_all(&folder)?;
        Ok(Self { folder, uid })
    }

    fn path(&self, id: &str) -> PathBuf {
        self.folder.join(format!("{id}.json"))
    }

    fn read(&self, id: &str) -> io::Result<Option<Saved>> {
        match fs::read(self.path(id)) {
            Ok(saved) => Ok(Some(serde_json::from_slice(&saved)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Held while a record changes, so two changes at once both count.
    fn lock(&self) -> io::Result<File> {
        let folder = File::open(&self.folder)?;
        folder.lock()?;
        Ok(folder)
    }

    fn write(&self, id: &str, saved: &Saved) -> io::Result<()> {
        let new = self.folder.join(format!("{id}.new"));
        fs::write(&new, serde_json::to_vec_pretty(saved)?)?;
        fs::rename(new, self.path(id))
    }

    /// Whether this person has never opened the app.
    pub fn is_new(&self, id: &str) -> io::Result<bool> {
        Ok(!self.path(id).try_exists()? && !space::home_of(self.uid, id).try_exists()?)
    }

    pub fn has_publisher(&self, name: &str) -> io::Result<bool> {
        let theirs = |p: &Publisher| p.vouched && p.name.eq_ignore_ascii_case(name);
        Ok(self
            .list()?
            .iter()
            .any(|a| a.publisher.as_ref().is_some_and(theirs)))
    }

    /// The last opened app that a new one could be another version of. One with a publisher never is, since its
    /// next version would have the same ID.
    pub fn similar(&self, name: &str) -> io::Result<Option<AppPermissions>> {
        let stem_of_new = stem(name);
        let alike = self.list()?.into_iter().filter(|a| {
            a.id.starts_with("x-") && !stem_of_new.is_empty() && stem(&a.name) == stem_of_new
        });
        let used = |a: &AppPermissions| self.path(&a.id).metadata().and_then(|m| m.modified()).ok();
        Ok(alike.max_by_key(used))
    }

    /// Gives a new app everything that was another's: its own files, and what it's allowed.
    pub fn hand_over(&self, from: &str, to: &str) -> io::Result<()> {
        let _held = self.lock()?;
        match fs::rename(space::home_of(self.uid, from), space::home_of(self.uid, to)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        match fs::rename(self.path(from), self.path(to)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn opened(&self, id: &str, name: &str, publisher: Option<&Publisher>) -> io::Result<Answers> {
        let _held = self.lock()?;
        let saved = self.read(id)?;
        let is_new = saved.is_none();
        let mut saved = saved.unwrap_or_default();
        if is_new || saved.name != name || saved.publisher.as_ref() != publisher {
            saved.name = name.to_owned();
            saved.publisher = publisher.cloned();
            self.write(id, &saved)?;
        }
        Ok(saved.answers)
    }

    pub fn decide(&self, id: &str, what: &str, allow: Option<bool>) -> io::Result<()> {
        let known = space::FOLDERS
            .iter()
            .chain(&[network::COMPUTER, network::NEARBY]);
        if !policy::valid_id(id) || !known.into_iter().any(|k| *k == what) {
            return Err(io::Error::other(
                "that isn't something an app can be allowed",
            ));
        }
        let _held = self.lock()?;
        let mut saved = self
            .read(id)?
            .ok_or_else(|| io::Error::other("that app hasn't been opened"))?;
        match allow {
            Some(allow) => saved.answers.insert(what.to_owned(), allow),
            None => saved.answers.remove(what),
        };
        self.write(id, &saved)
    }

    pub fn refused_service(&self, id: &str, powers: &[Power]) -> io::Result<bool> {
        let saved = self.read(id)?.unwrap_or_default();
        Ok(!powers.is_empty() && powers.iter().all(|p| saved.refused_service.contains(p)))
    }

    /// The service is still off for everyone, but this person isn't asked again unless it wants more.
    pub fn refuse_service(&self, id: &str, app: &StoreApp, powers: &[Power]) -> io::Result<()> {
        let publisher = Publisher {
            name: app.publisher.clone(),
            vouched: true,
        };
        self.opened(id, &app.name, Some(&publisher))?;
        let _held = self.lock()?;
        let mut saved = self.read(id)?.unwrap_or_default();
        saved.refused_service = powers.to_vec();
        self.write(id, &saved)
    }

    pub fn forget(&self, id: &str) -> io::Result<()> {
        if !policy::valid_id(id) {
            return Err(io::Error::other("that isn't an app ID"));
        }
        let _held = self.lock()?;
        match fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn list(&self) -> io::Result<Vec<AppPermissions>> {
        let mut apps = Vec::new();
        for file in fs::read_dir(&self.folder)? {
            let file = file?.file_name();
            let Some(id) = file.to_str().and_then(|n| n.strip_suffix(".json")) else {
                continue;
            };
            match self.read(id) {
                Ok(Some(saved)) => apps.push(AppPermissions {
                    id: id.to_owned(),
                    name: saved.name,
                    publisher: saved.publisher,
                    answers: saved.answers,
                    running: false,
                    kept: Vec::new(),
                }),
                Ok(None) => {}
                Err(error) => eprintln!("innos-confine: {id}: {error}"),
            }
        }
        apps.sort_by_key(|a| (a.name.to_lowercase(), a.id.clone()));
        Ok(apps)
    }
}

pub struct Grants {
    records: Records,
    id: String,
    name: String,
    publisher: Option<Publisher>,
    asker: Asker,
    pub answers: Answers,
}

impl Grants {
    pub fn load(records: Records, app: Identity, name: &str, asker: Asker) -> io::Result<Self> {
        let Identity { id, publisher } = app;
        let answers = records.opened(&id, name, publisher.as_ref())?;
        Ok(Self {
            records,
            id,
            publisher,
            name: name.to_owned(),
            asker,
            answers,
        })
    }

    /// Without anyone to ask, the answer is no, and isn't remembered.
    pub fn allows(&mut self, what: &str) -> bool {
        // It may have been answered since, in Settings or where the same app is open twice.
        if let Ok(saved) = self.records.read(&self.id) {
            self.answers = saved.unwrap_or_default().answers;
        }
        if let Some(&answer) = self.answers.get(what) {
            return answer;
        }
        let answer = match &mut self.asker {
            Asker::Nobody => None,
            Asker::Program(asker) => Command::new(asker)
                .args([&self.id, what])
                .status()
                .ok()
                .map(|asked| asked.success()),
            Asker::Desktop(desktop) => desktop.ask(what),
        };
        let Some(answer) = answer else {
            return false;
        };
        // The app may have been forgotten while it runs.
        let kept = self
            .records
            .opened(&self.id, &self.name, self.publisher.as_ref());
        if let Err(error) = kept.and_then(|_| self.records.decide(&self.id, what, Some(answer))) {
            eprintln!("innos-confine: couldn't save the answer: {error}");
            return false;
        }
        answer
    }
}

/// Follows one app's record from inside its space, where the record can't be reached by name.
pub struct Changes {
    news: File,
    folder: File,
    file: CString,
}

impl Changes {
    pub fn follow(records: &Records, id: &str) -> io::Result<Self> {
        let flags = libc::IN_CLOEXEC | libc::IN_NONBLOCK;
        let news = check(unsafe { libc::inotify_init1(flags) })?;
        let news = unsafe { File::from_raw_fd(news) };
        let folder = sys::c(&records.folder);
        let events = libc::IN_MOVED_TO | libc::IN_DELETE;
        check(unsafe { libc::inotify_add_watch(news.as_raw_fd(), folder.as_ptr(), events) })?;
        Ok(Self {
            news,
            folder: File::open(&records.folder)?,
            file: CString::new(format!("{id}.json"))?,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.news.as_raw_fd()
    }

    pub fn answers(&mut self) -> io::Result<Answers> {
        let mut heard = [0; 4096];
        while self.news.read(&mut heard).is_ok_and(|n| n > 0) {}
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        let fd = unsafe { libc::openat(self.folder.as_raw_fd(), self.file.as_ptr(), flags) };
        match check(fd) {
            Ok(fd) => {
                let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
                let saved: Saved = serde_json::from_reader(file)?;
                Ok(saved.answers)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Answers::new()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_things_can_be_decided_for_apps_that_were_opened() {
        let root = std::env::temp_dir().join(format!("innos-records-{}", std::process::id()));
        let records = Records::of(&root, 1000).unwrap();
        assert!(records.decide("x-1", "Documents", Some(true)).is_err());
        records.opened("x-1", "Acme.AppImage", None).unwrap();
        assert!(records.decide("x-1", "Everything", Some(true)).is_err());
        assert!(records.decide("../x-1", "Documents", Some(true)).is_err());
        records.decide("x-1", "Documents", Some(true)).unwrap();
        records.decide("x-1", "Music", Some(false)).unwrap();
        records.decide("x-1", "Music", None).unwrap();
        let apps = records.list().unwrap();
        assert_eq!(apps[0].name, "Acme.AppImage");
        assert_eq!(
            apps[0].answers,
            Answers::from([("Documents".to_owned(), true)])
        );
        records.forget("x-1").unwrap();
        assert!(records.list().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn versions_of_an_app_are_alike() {
        for name in [
            "drawio-arm64-33.0.6.AppImage",
            "drawio-x86_64-v34.AppImage",
            "Drawio (1).AppImage",
        ] {
            assert_eq!(stem(name), "drawio", "{name}");
        }
        assert_eq!(stem("Acme_Editor-2.0-beta.AppImage"), "acme editor beta");
        assert_eq!(stem("7.AppImage"), "");
    }

    #[test]
    fn a_new_version_takes_over_what_the_old_one_was_allowed() {
        let root = std::env::temp_dir().join(format!("innos-versions-{}", std::process::id()));
        let records = Records::of(&root, 4_000_000).unwrap();
        records.opened("x-1", "Acme-1.0.AppImage", None).unwrap();
        records.decide("x-1", "Music", Some(true)).unwrap();
        let ours = Publisher {
            name: "acme.com".into(),
            vouched: true,
        };
        records
            .opened("web-com.acme.Editor", "Acme-1.1.AppImage", Some(&ours))
            .unwrap();
        assert_eq!(
            records.similar("Acme-2.0.AppImage").unwrap().unwrap().id,
            "x-1"
        );
        assert!(records.similar("Other-2.0.AppImage").unwrap().is_none());
        assert!(records.has_publisher("acme.com").unwrap());
        assert!(records.is_new("x-2").unwrap());
        records.hand_over("x-1", "x-2").unwrap();
        assert!(records.is_new("x-1").unwrap());
        let answers = records.opened("x-2", "Acme-2.0.AppImage", None).unwrap();
        assert_eq!(answers.get("Music"), Some(&true));
        fs::remove_dir_all(root).unwrap();
    }
}
