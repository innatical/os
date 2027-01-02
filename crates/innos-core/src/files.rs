use std::{
    collections::VecDeque,
    fs::{self, Metadata},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use http_body_util::{BodyExt, channel::Channel};
use serde::{Deserialize, Serialize};
use sysinfo::Disks;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    runtime::Handle,
};
use tokio_util::io::ReaderStream;

use crate::error::{AppError, Result};

pub const HIDDEN: &str = ".innos-";
const PART: &str = ".innos-part-";
const KEEP_TRASH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const FOUND_LIMIT: usize = 200;
const SEARCH_VISITS: usize = 200_000;
const CHUNK: usize = 64 * 1024;
const SANDBOX: &str = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; \
                       style-src 'unsafe-inline'";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Folder,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub modified: i64,
    #[serde(rename = "type")]
    pub mime: String,
    /// A system file, which has to be confirmed before it opens.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

#[derive(Serialize)]
pub struct Found {
    pub path: String,
    #[serde(flatten)]
    pub entry: Entry,
}

#[derive(Serialize, Deserialize)]
pub struct Trashed {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: Kind,
    pub size: u64,
    pub deleted_at: i64,
}

#[derive(Serialize)]
pub struct Usage {
    pub used: u64,
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Replace {
    Never,
    ToTrash,
    Delete,
}

#[derive(Serialize)]
pub struct Disk {
    pub name: String,
    pub path: String,
    pub used: u64,
    pub total: u64,
}

#[derive(Serialize)]
pub struct Places {
    pub home: Option<String>,
    pub disks: Vec<Disk>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Look,
    Read,
    Write,
}

const DRIVES: [&str; 3] = ["/media", "/mnt", "/run/media"];

struct Fence {
    home: Option<PathBuf>,
}

impl Fence {
    fn allows(&self, real: &Path, access: Access) -> bool {
        let home = self.home.as_deref();
        if home.is_some_and(|home| real.starts_with(home)) || drive_place(real) {
            return true;
        }
        access == Access::Look
            && (home.is_some_and(|home| home.starts_with(real))
                || DRIVES
                    .iter()
                    .any(|base| real.starts_with(base) || Path::new(base).starts_with(real)))
    }
}

pub struct Root {
    path: PathBuf,
    fence: Option<Fence>,
}

impl std::ops::Deref for Root {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

#[derive(Clone)]
pub struct Files {
    root: Arc<Root>,
    trash: Arc<PathBuf>,
    owner: Option<(u32, u32)>,
}

pub fn invalid() -> AppError {
    AppError::Api(StatusCode::BAD_REQUEST, "invalid_path")
}

pub fn missing() -> AppError {
    AppError::Api(StatusCode::NOT_FOUND, "file_not_found")
}

pub fn exists() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "file_exists")
}

fn not_folder() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "not_a_folder")
}

fn is_folder() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "is_a_folder")
}

fn system_files() -> AppError {
    AppError::Api(StatusCode::FORBIDDEN, "system_files")
}

fn into_itself() -> AppError {
    AppError::Api(StatusCode::CONFLICT, "into_itself")
}

pub fn io_error(error: io::Error) -> AppError {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => missing(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty => exists(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            AppError::Api(StatusCode::INSUFFICIENT_STORAGE, "disk_full")
        }
        io::ErrorKind::IsADirectory => is_folder(),
        io::ErrorKind::PermissionDenied => {
            AppError::Api(StatusCode::FORBIDDEN, "permission_denied")
        }
        io::ErrorKind::FileTooLarge => AppError::Api(StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        _ => AppError::Io(error),
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0'])
        && !name.starts_with(HIDDEN)
}

pub fn junk(name: &str) -> bool {
    name == ".DS_Store" || name.starts_with("._")
}

pub fn parts(path: &str) -> Result<Vec<&str>> {
    if path.len() > 4096 {
        return Err(invalid());
    }
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().all(|p| valid_name(p)) {
        Ok(parts)
    } else {
        Err(invalid())
    }
}

fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn locate(root: &Root, path: &str, access: Access) -> Result<PathBuf> {
    let mut at = root.to_path_buf();
    at.extend(parts(path)?);
    inside(root, &at)?;
    fenced(root, &at, access)?;
    Ok(at)
}

fn fenced(root: &Root, at: &Path, access: Access) -> Result<()> {
    let Some(fence) = &root.fence else {
        return Ok(());
    };
    let real = match (access, at.parent(), at.file_name()) {
        (Access::Write, Some(parent), Some(name)) => resolved(parent)?.join(name),
        _ => resolved(at)?,
    };
    if fence.allows(&real, access) {
        Ok(())
    } else {
        Err(system_files())
    }
}

fn resolved(at: &Path) -> Result<PathBuf> {
    let mut probe = at;
    loop {
        match probe.canonicalize() {
            Ok(real) => return Ok(real.join(at.strip_prefix(probe).unwrap_or(Path::new("")))),
            Err(error) if absent(&error) => probe = probe.parent().ok_or_else(missing)?,
            Err(error) => return Err(io_error(error)),
        }
    }
}

fn inside(root: &Path, at: &Path) -> Result<()> {
    if root == Path::new("/") {
        return Ok(());
    }
    let mut probe = at;
    loop {
        match probe.canonicalize() {
            Ok(real) if real.starts_with(root) => return Ok(()),
            Ok(_) => return Err(missing()),
            Err(error) if absent(&error) => probe = probe.parent().ok_or_else(missing)?,
            Err(error) => return Err(io_error(error)),
        }
    }
}

fn follow(path: &Path) -> Result<Option<Metadata>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if absent(&error) => lookup(path),
        Err(error) => Err(error.into()),
    }
}

fn pseudo(path: &Path) -> bool {
    matches!(path.to_str(), Some("/proc" | "/sys" | "/dev" | "/run"))
}

pub fn adopt(path: &Path, like: &Path, folder: bool) {
    let Ok(owner) = fs::metadata(like) else {
        return;
    };
    let _ = std::os::unix::fs::lchown(path, Some(owner.uid()), Some(owner.gid()));
    let mode = if folder { 0o755 } else { 0o644 };
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

fn adopt_tree(path: &Path, like: &Path) {
    let Ok(owner) = fs::metadata(like) else {
        return;
    };
    let mut queue = VecDeque::from([path.to_path_buf()]);
    while let Some(at) = queue.pop_front() {
        let _ = std::os::unix::fs::lchown(&at, Some(owner.uid()), Some(owner.gid()));
        if fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir())
            && let Ok(read) = fs::read_dir(&at)
        {
            queue.extend(read.flatten().map(|e| e.path()));
        }
    }
}

fn lookup(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn joined(parts: &[&str]) -> String {
    parts.join("/")
}

pub fn split_last<'a>(parts: &'a [&'a str]) -> Result<(&'a [&'a str], &'a str)> {
    match parts.split_last() {
        Some((last, parent)) => Ok((parent, last)),
        None => Err(invalid()),
    }
}

fn seconds(time: io::Result<SystemTime>) -> i64 {
    time.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn now() -> i64 {
    seconds(Ok(SystemTime::now()))
}

pub fn mime(name: &str) -> String {
    if name.to_ascii_lowercase().ends_with(".ts") {
        return "text/typescript".into();
    }
    mime_guess::from_path(name)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_owned()
}

fn describe(name: String, meta: &Metadata) -> Entry {
    let folder = meta.is_dir();
    Entry {
        mime: if folder { String::new() } else { mime(&name) },
        name,
        kind: if folder { Kind::Folder } else { Kind::File },
        size: if folder { 0 } else { meta.len() },
        modified: seconds(meta.modified()),
        locked: false,
    }
}

fn locked(root: &Root, at: &Path) -> bool {
    let access = if at.is_dir() { Access::Look } else { Access::Read };
    root.fence.is_some() && fenced(root, at, access).is_err()
}

pub fn parent_folder(root: &Root, parent: &[&str], name: &str) -> Result<PathBuf> {
    let dir = locate(root, &joined(parent), Access::Look)?;
    fenced(root, &dir.join(name), Access::Write)?;
    match follow(&dir)? {
        Some(meta) if meta.is_dir() => Ok(dir),
        Some(_) => Err(not_folder()),
        None => Err(missing()),
    }
}

fn remove_any(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn walk_size(path: &Path) -> u64 {
    let mut total = 0;
    let mut queue = VecDeque::from([path.to_path_buf()]);
    let mut visits = 0;
    while let Some(at) = queue.pop_front() {
        visits += 1;
        if visits > SEARCH_VISITS {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&at) else {
            continue;
        };
        if meta.is_dir() && !pseudo(&at) {
            if let Ok(read) = fs::read_dir(&at) {
                queue.extend(read.flatten().map(|e| e.path()));
            }
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    total
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_dir() {
        fs::create_dir(to)?;
        fs::set_permissions(to, meta.permissions())?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().is_none_or(|n| n.starts_with(HIDDEN)) {
                continue;
            }
            copy_tree(&entry.path(), &to.join(name))?;
        }
    } else if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
    } else if meta.is_file() {
        fs::copy(from, to)?;
        if let Ok(modified) = meta.modified() {
            let _ = fs::File::options()
                .write(true)
                .open(to)
                .and_then(|f| f.set_modified(modified));
        }
    }
    Ok(())
}

fn relocate(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            if let Err(error) = copy_tree(from, to) {
                let _ = remove_any(to);
                return Err(error);
            }
            remove_any(from)
        }
        done => done,
    }
}

fn part_name() -> String {
    format!("{PART}{}", uuid::Uuid::new_v4().simple())
}

fn available(at: &Path) -> Option<Usage> {
    let at = at.canonicalize().unwrap_or_else(|_| at.to_path_buf());
    let disks = Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| at.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| Usage {
            used: d.total_space().saturating_sub(d.available_space()),
            total: d.total_space(),
            free: d.available_space(),
        })
}

fn unique(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_owned();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    (2..)
        .map(|n| format!("{stem} {n}{ext}"))
        .find(|candidate| !dir.join(candidate).exists())
        .unwrap_or_else(|| name.to_owned())
}

fn trash_id(id: &str) -> Result<&str> {
    let ok = id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit());
    if ok { Ok(id) } else { Err(missing()) }
}

fn drive_place(at: &Path) -> bool {
    let depth = |base: &str| {
        at.strip_prefix(base)
            .map_or(0, |rest| rest.components().count())
    };
    depth("/media") >= 1 || depth("/mnt") >= 1 || depth("/run/media") >= 2
}

impl Files {
    pub fn new(root: PathBuf, trash: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&root)?;
        fs::create_dir_all(&trash)?;
        Ok(Self {
            root: Arc::new(Root {
                path: root.canonicalize()?,
                fence: None,
            }),
            trash: Arc::new(trash.canonicalize()?),
            owner: None,
        })
    }

    pub async fn scoped(home: PathBuf, uid: u32, gid: u32) -> Result<Self> {
        let owner = Some((uid, gid));
        tokio::task::spawn_blocking(move || {
            let _person = person::enter(owner)?;
            let root = home.canonicalize().map_err(io_error)?;
            let trash = root.join(format!("{HIDDEN}trash"));
            if let Err(error) = fs::create_dir(&trash)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(io_error(error));
            }
            let trash = trash.canonicalize().map_err(io_error)?;
            if trash.parent() != Some(root.as_path()) {
                return Err(missing());
            }
            Ok(Self {
                root: Arc::new(Root {
                    path: root,
                    fence: None,
                }),
                trash: Arc::new(trash),
                owner,
            })
        })
        .await
        .map_err(AppError::internal)?
    }

    /// For looking through someone's home as them, without the trash folder that [`Self::scoped`] makes.
    pub fn looking(home: PathBuf, uid: u32, gid: u32) -> Self {
        Self {
            trash: Arc::new(home.join(format!("{HIDDEN}trash"))),
            root: Arc::new(Root { path: home, fence: None }),
            owner: Some((uid, gid)),
        }
    }

    pub fn whole_machine(&self) -> bool {
        self.owner.is_none()
    }

    pub fn fenced(&self, home: Option<PathBuf>) -> Self {
        if !self.whole_machine() || self.root.path != Path::new("/") {
            return self.clone();
        }
        let home = home
            .and_then(|home| home.canonicalize().ok())
            .filter(|home| home != Path::new("/"));
        Self {
            root: Arc::new(Root {
                path: self.root.path.clone(),
                fence: Some(Fence { home }),
            }),
            ..self.clone()
        }
    }

    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Root, &Path) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (root, trash, owner) = (self.root.clone(), self.trash.clone(), self.owner);
        tokio::task::spawn_blocking(move || {
            let _person = person::enter(owner)?;
            work(&root, &trash)
        })
        .await
        .map_err(AppError::internal)?
    }

    pub async fn places(&self, home: Option<PathBuf>) -> Result<Places> {
        let machine = self.whole_machine();
        self.run(move |root, trash| {
            let data = trash.parent().unwrap_or(trash);
            let relative = |path: &Path| -> Option<String> {
                let rest = path.strip_prefix(&root.path).ok()?.to_str()?.to_owned();
                parts(&rest).ok()?;
                Some(rest)
            };
            let home = home
                .and_then(|path| path.canonicalize().ok())
                .and_then(|path| relative(&path));
            let mut disks: Vec<Disk> = Disks::new_with_refreshed_list()
                .iter()
                .filter(|_| machine)
                .filter(|d| {
                    let at = d.mount_point();
                    at != root.path
                        && at.is_dir()
                        && !at.starts_with(data)
                        && (d.is_removable() || drive_place(at))
                })
                .filter_map(|d| {
                    let path = relative(d.mount_point())?;
                    Some(Disk {
                        name: path.rsplit('/').next().unwrap_or(&path).to_owned(),
                        path,
                        used: d.total_space().saturating_sub(d.available_space()),
                        total: d.total_space(),
                    })
                })
                .collect();
            disks.sort_by(|a, b| a.path.cmp(&b.path));
            disks.dedup_by(|a, b| a.path == b.path);
            Ok(Places { home, disks })
        })
        .await
    }

    pub async fn stat(&self, path: String) -> Result<Option<Entry>> {
        self.run(move |root, _| {
            let parts = parts(&path)?;
            let at = locate(root, &path, Access::Look)?;
            let name = parts.last().map_or_else(String::new, |n| (*n).to_owned());
            Ok(follow(&at)?.map(|meta| describe(name, &meta)))
        })
        .await
    }

    pub async fn list(&self, path: String) -> Result<Vec<Entry>> {
        self.run(move |root, _| {
            let dir = locate(root, &path, Access::Look)?;
            match follow(&dir)? {
                Some(meta) if meta.is_dir() => {}
                Some(_) => return Err(not_folder()),
                None => return Err(missing()),
            }
            let mut entries = Vec::new();
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.starts_with(HIDDEN) {
                    continue;
                }
                let Ok(meta) = fs::metadata(entry.path()).or_else(|_| entry.metadata()) else {
                    continue;
                };
                entries.push(Entry {
                    locked: locked(root, &entry.path()),
                    ..describe(name, &meta)
                });
            }
            crate::watch::interest(&dir);
            Ok(entries)
        })
        .await
    }

    pub async fn create_folder(&self, path: String) -> Result<()> {
        self.run(move |root, _| {
            let parts = parts(&path)?;
            let (parent, name) = split_last(&parts)?;
            let dir = parent_folder(root, parent, name)?;
            fs::create_dir(dir.join(name)).map_err(io_error)?;
            adopt(&dir.join(name), &dir, true);
            Ok(())
        })
        .await
    }

    fn make_room(
        root: &Root,
        trash: &Path,
        dst: &Path,
        to: &str,
        replace: Replace,
    ) -> Result<bool> {
        if lookup(dst)?.is_none() {
            return Ok(false);
        }
        match replace {
            Replace::Never => Err(exists()),
            Replace::ToTrash => Self::trash_sync(root, trash, to).map(|()| true),
            Replace::Delete => remove_any(dst).map_err(io_error).map(|()| true),
        }
    }

    pub async fn move_to(&self, from: String, to: String, replace: Replace) -> Result<bool> {
        self.run(move |root, trash| {
            let (fp, tp) = (parts(&from)?, parts(&to)?);
            if fp.is_empty() || tp.is_empty() {
                return Err(invalid());
            }
            if fp == tp {
                return Ok(true);
            }
            if tp.starts_with(&fp) {
                return Err(into_itself());
            }
            let src = locate(root, &from, Access::Write)?;
            lookup(&src)?.ok_or_else(missing)?;
            let (parent, name) = split_last(&tp)?;
            let dst = parent_folder(root, parent, name)?.join(name);
            let replaced = Self::make_room(root, trash, &dst, &to, replace)?;
            relocate(&src, &dst).map_err(io_error)?;
            Ok(replaced)
        })
        .await
    }

    pub async fn copy_to(&self, from: String, to: String, replace: Replace) -> Result<bool> {
        self.run(move |root, trash| {
            let (fp, tp) = (parts(&from)?, parts(&to)?);
            if fp.is_empty() || tp.is_empty() {
                return Err(invalid());
            }
            if tp.starts_with(&fp) {
                return Err(if fp == tp { exists() } else { into_itself() });
            }
            let src = locate(root, &from, Access::Read)?;
            lookup(&src)?.ok_or_else(missing)?;
            let (parent, name) = split_last(&tp)?;
            let dir = parent_folder(root, parent, name)?;
            let part = dir.join(part_name());
            if let Err(error) = copy_tree(&src, &part) {
                let _ = remove_any(&part);
                return Err(io_error(error));
            }
            let dst = dir.join(name);
            adopt_tree(&part, &dir);
            let replaced = match Self::make_room(root, trash, &dst, &to, replace) {
                Ok(replaced) => replaced,
                Err(error) => {
                    let _ = remove_any(&part);
                    return Err(error);
                }
            };
            fs::rename(&part, &dst).map_err(io_error)?;
            Ok(replaced)
        })
        .await
    }

    fn trash_sync(root: &Root, trash: &Path, path: &str) -> Result<()> {
        let parts = parts(path)?;
        let (_, name) = split_last(&parts)?;
        let src = locate(root, path, Access::Write)?;
        let meta = lookup(&src)?.ok_or_else(missing)?;
        if junk(name) {
            return remove_any(&src).map_err(io_error);
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = trash.join(&id);
        fs::create_dir_all(&dir)?;
        let size = if meta.is_dir() {
            walk_size(&src)
        } else {
            meta.len()
        };
        if let Err(error) = relocate(&src, &dir.join("item")) {
            let _ = fs::remove_dir_all(&dir);
            return Err(io_error(error));
        }
        let info = Trashed {
            id: String::new(),
            name: name.to_owned(),
            path: joined(&parts),
            kind: if meta.is_dir() {
                Kind::Folder
            } else {
                Kind::File
            },
            size,
            deleted_at: now(),
        };
        let json = serde_json::to_vec(&info).map_err(AppError::internal)?;
        fs::write(dir.join("info.json"), json)?;
        Ok(())
    }

    pub async fn trash(&self, path: String) -> Result<()> {
        self.run(move |root, trash| Self::trash_sync(root, trash, &path))
            .await
    }

    pub async fn trashed(&self) -> Result<Vec<Trashed>> {
        self.run(|_, trash| {
            let mut items = Vec::new();
            for entry in fs::read_dir(trash)? {
                let entry = entry?;
                let Ok(id) = entry.file_name().into_string() else {
                    continue;
                };
                let Ok(info) = fs::read(entry.path().join("info.json")) else {
                    continue;
                };
                if let Ok(mut item) = serde_json::from_slice::<Trashed>(&info) {
                    item.id = id;
                    items.push(item);
                }
            }
            items.sort_by_key(|item| std::cmp::Reverse(item.deleted_at));
            Ok(items)
        })
        .await
    }

    pub async fn restore(&self, id: String) -> Result<String> {
        self.run(move |root, trash| {
            let dir = trash.join(trash_id(&id)?);
            let info = fs::read(dir.join("info.json")).map_err(io_error)?;
            let info: Trashed = serde_json::from_slice(&info).map_err(AppError::internal)?;
            let parts = parts(&info.path)?;
            let (parent, name) = split_last(&parts)?;
            let folder = locate(root, &joined(parent), Access::Look)?;
            fenced(root, &folder.join(name), Access::Write)?;
            fs::create_dir_all(&folder).map_err(io_error)?;
            let name = unique(&folder, name);
            relocate(&dir.join("item"), &folder.join(&name)).map_err(io_error)?;
            fs::remove_dir_all(&dir)?;
            let mut restored: Vec<&str> = parent.to_vec();
            restored.push(&name);
            Ok(joined(&restored))
        })
        .await
    }

    pub async fn delete_trashed(&self, id: String) -> Result<()> {
        self.run(move |_, trash| {
            let dir = trash.join(trash_id(&id)?);
            fs::remove_dir_all(dir).map_err(io_error)
        })
        .await
    }

    pub async fn empty_trash(&self, older_than: Option<Duration>) -> Result<()> {
        self.run(move |_, trash| {
            let cutoff = older_than.map(|age| now() - i64::try_from(age.as_secs()).unwrap_or(0));
            for entry in fs::read_dir(trash)? {
                let entry = entry?;
                if let Some(cutoff) = cutoff {
                    let info = fs::read(entry.path().join("info.json"))
                        .ok()
                        .and_then(|data| serde_json::from_slice::<Trashed>(&data).ok());
                    if info.is_some_and(|info| info.deleted_at > cutoff) {
                        continue;
                    }
                }
                fs::remove_dir_all(entry.path())?;
            }
            Ok(())
        })
        .await
    }

    pub async fn keep_trash_tidy(self) {
        let mut daily = tokio::time::interval(Duration::from_secs(24 * 60 * 60));
        loop {
            daily.tick().await;
            if let Err(error) = self.empty_trash(Some(KEEP_TRASH)).await {
                tracing::warn!(%error, "emptying old items from the trash");
            }
        }
    }

    pub async fn search(&self, path: String, query: String) -> Result<Vec<Found>> {
        self.run(move |root, _| {
            let needle = query.trim().to_lowercase();
            if needle.is_empty() {
                return Ok(Vec::new());
            }
            let start: Vec<String> = parts(&path)?.iter().map(|p| (*p).to_owned()).collect();
            let mut queue = VecDeque::from([start]);
            let mut found = Vec::new();
            let mut visits = 0;
            while let Some(at) = queue.pop_front() {
                let dir = locate(root, &at.join("/"), Access::Look)?;
                let Ok(read) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in read.flatten() {
                    visits += 1;
                    if visits > SEARCH_VISITS || found.len() >= FOUND_LIMIT {
                        return Ok(found);
                    }
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    if name.starts_with(HIDDEN) || junk(&name) {
                        continue;
                    }
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    let Ok(meta) = fs::metadata(entry.path()).or_else(|_| entry.metadata()) else {
                        continue;
                    };
                    if let Some(fence) = &root.fence
                        && !fence.allows(&entry.path(), Access::Look)
                    {
                        continue;
                    }
                    let mut child: Vec<String> = at.clone();
                    child.push(name.clone());
                    if name.to_lowercase().contains(&needle) {
                        found.push(Found {
                            path: child.join("/"),
                            entry: describe(name, &meta),
                        });
                    }
                    if meta.is_dir() && !kind.is_symlink() && !pseudo(&entry.path()) {
                        queue.push_back(child);
                    }
                }
            }
            Ok(found)
        })
        .await
    }

    pub fn path_of(&self, at: &Path) -> Option<String> {
        let rest = at.canonicalize().ok()?;
        let rest = rest.strip_prefix(&self.root.path).ok()?;
        let parts = rest
            .components()
            .map(|part| part.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()?;
        Some(parts.join("/"))
    }

    pub async fn read(&self, path: String, limit: u64) -> Result<Vec<u8>> {
        self.run(move |root, _| {
            let at = locate(root, &path, Access::Look)?;
            match follow(&at)? {
                Some(meta) if meta.is_dir() => return Err(is_folder()),
                Some(meta) if meta.len() > limit => {
                    return Err(AppError::Api(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
                }
                Some(_) => {}
                None => return Err(missing()),
            }
            let mut bytes = Vec::new();
            fs::File::open(&at)
                .map_err(io_error)?
                .take(limit + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                return Err(AppError::Api(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
            }
            Ok(bytes)
        })
        .await
    }

    /// Reads a file along with its tag, or just the tag when it's one of `known`.
    pub async fn read_tagged(
        &self,
        path: String,
        limit: u64,
        known: Option<String>,
    ) -> Result<(String, Option<Vec<u8>>)> {
        self.run(move |root, _| {
            let at = locate(root, &path, Access::Read)?;
            let mut file = fs::File::open(&at).map_err(io_error)?;
            let meta = file.metadata().map_err(io_error)?;
            if meta.is_dir() {
                return Err(is_folder());
            }
            if meta.len() > limit {
                return Err(AppError::Api(StatusCode::PAYLOAD_TOO_LARGE, "too_large"));
            }
            let tag = etag(meta.len(), seconds(meta.modified()));
            if known.is_some_and(|tags| tags.split(',').any(|t| t.trim() == tag)) {
                return Ok((tag, None));
            }
            let mut bytes = Vec::new();
            io::Read::by_ref(&mut file).take(limit).read_to_end(&mut bytes)?;
            Ok((tag, Some(bytes)))
        })
        .await
    }

    pub async fn write(
        &self,
        path: String,
        contents: Vec<u8>,
        unchanged_since: Option<i64>,
    ) -> Result<i64> {
        self.run(move |root, _| {
            let parts = parts(&path)?;
            let (parent, name) = split_last(&parts)?;
            let dir = parent_folder(root, parent, name)?;
            let dst = dir.join(name);
            let existing = follow(&dst)?;
            if existing.as_ref().is_some_and(Metadata::is_dir) {
                return Err(is_folder());
            }
            if let Some(since) = unchanged_since
                && existing
                    .as_ref()
                    .is_none_or(|old| seconds(old.modified()) != since)
            {
                return Err(AppError::Api(StatusCode::CONFLICT, "file_changed"));
            }
            let part = dir.join(part_name());
            let written = (|| {
                let mut file = fs::File::create(&part)?;
                file.write_all(&contents)?;
                file.sync_all()
            })();
            if let Err(error) = written {
                let _ = fs::remove_file(&part);
                return Err(io_error(error));
            }
            match &existing {
                Some(old) => {
                    let _ = std::os::unix::fs::lchown(&part, Some(old.uid()), Some(old.gid()));
                    let _ = fs::set_permissions(&part, old.permissions());
                }
                None => adopt(&part, &dir, false),
            }
            fs::rename(&part, &dst).map_err(|error| {
                let _ = fs::remove_file(&part);
                io_error(error)
            })?;
            Ok(seconds(fs::metadata(&dst).and_then(|m| m.modified())))
        })
        .await
    }

    pub async fn usage(&self, path: String) -> Result<Option<Usage>> {
        self.run(move |root, _| Ok(available(&locate(root, &path, Access::Look)?)))
            .await
    }

    pub async fn upload(
        &self,
        path: String,
        body: Body,
        replace: Replace,
        length: Option<u64>,
    ) -> Result<bool> {
        let (dst, part, file) = self
            .run(move |root, _| {
                let parts = parts(&path)?;
                let (parent, name) = split_last(&parts)?;
                let dir = parent_folder(root, parent, name)?;
                let dst = dir.join(name);
                match lookup(&dst)? {
                    Some(meta) if meta.is_dir() => return Err(is_folder()),
                    Some(_) if replace == Replace::Never => return Err(exists()),
                    _ => {}
                }
                if let (Some(length), Some(usage)) = (length, available(&dir))
                    && length > usage.free
                {
                    return Err(AppError::Api(StatusCode::INSUFFICIENT_STORAGE, "disk_full"));
                }
                let part = dir.join(part_name());
                let file = fs::File::create(&part).map_err(io_error)?;
                Ok((dst, part, file))
            })
            .await?;
        let mut file = File::from_std(file);
        let written = async {
            let mut body = body;
            while let Some(frame) = body.frame().await {
                let frame = frame
                    .map_err(|_| AppError::Api(StatusCode::BAD_REQUEST, "upload_interrupted"))?;
                if let Ok(data) = frame.into_data() {
                    file.write_all(&data).await.map_err(io_error)?;
                }
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok::<_, AppError>(())
        }
        .await;
        drop(file);
        let moved = part.clone();
        let finished = match written {
            Ok(()) => {
                self.run(move |_, _| -> Result<bool> {
                    let part = moved;
                    let existing = follow(&dst)?;
                    if existing.is_some() && replace == Replace::Never {
                        return Err(exists());
                    }
                    match &existing {
                        Some(old) => {
                            let _ =
                                std::os::unix::fs::lchown(&part, Some(old.uid()), Some(old.gid()));
                            let _ = fs::set_permissions(&part, old.permissions());
                        }
                        None => adopt(&part, dst.parent().unwrap_or(&dst), false),
                    }
                    fs::rename(&part, &dst).map_err(io_error)?;
                    Ok(existing.is_none())
                })
                .await
            }
            Err(error) => Err(error),
        };
        if finished.is_err() {
            let _ = self.run(move |_, _| Ok(fs::remove_file(&part))).await;
        }
        finished
    }

    pub async fn respond(&self, path: String, headers: &HeaderMap, head: bool) -> Result<Response> {
        self.respond_as(path, headers, head, false).await
    }

    pub async fn respond_as(
        &self,
        path: String,
        headers: &HeaderMap,
        head: bool,
        download: bool,
    ) -> Result<Response> {
        let (file, meta, name) = self
            .run(move |root, _| {
                let parts = parts(&path)?;
                let name = (*parts.last().ok_or_else(is_folder)?).to_owned();
                let at = locate(root, &path, Access::Read)?;
                let file = fs::File::open(&at).map_err(io_error)?;
                let meta = file.metadata().map_err(io_error)?;
                if meta.is_dir() {
                    return Err(is_folder());
                }
                Ok((file, meta, name))
            })
            .await?;
        let size = meta.len();
        let etag = etag(size, seconds(meta.modified()));
        let text = |name| {
            headers
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
        };
        let mut out = HeaderMap::new();
        let mut put = |name, value: String| {
            if let Ok(value) = HeaderValue::from_str(&value) {
                out.insert(name, value);
            }
        };
        put(header::ETAG, etag.clone());
        put(header::LAST_MODIFIED, http_date(seconds(meta.modified())));
        put(header::CACHE_CONTROL, "private, no-cache".into());
        if text(header::IF_NONE_MATCH)
            .is_some_and(|tags| tags.split(',').any(|t| t.trim() == etag || t.trim() == "*"))
        {
            return Ok((StatusCode::NOT_MODIFIED, out).into_response());
        }
        let kind = mime(&name);
        let inline = !download && shows_inline(&kind);
        put(header::CONTENT_DISPOSITION, disposition(inline, &name));
        if kind != "application/pdf" {
            put(header::CONTENT_SECURITY_POLICY, SANDBOX.into());
        }
        put(header::CONTENT_TYPE, kind);
        put(header::ACCEPT_RANGES, "bytes".into());
        let fresh = text(header::IF_RANGE).is_none_or(|tag| tag == etag);
        let range = text(header::RANGE)
            .filter(|_| fresh)
            .map(|r| range(r, size));
        let (status, start, length) = match range {
            None => (StatusCode::OK, 0, size),
            Some(Some((start, end))) => {
                put(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
                (StatusCode::PARTIAL_CONTENT, start, end - start + 1)
            }
            Some(None) => {
                put(header::CONTENT_RANGE, format!("bytes */{size}"));
                return Ok((StatusCode::RANGE_NOT_SATISFIABLE, out).into_response());
            }
        };
        put(header::CONTENT_LENGTH, length.to_string());
        if head {
            return Ok((status, out).into_response());
        }
        let mut file = File::from_std(file);
        file.seek(io::SeekFrom::Start(start)).await?;
        let stream = ReaderStream::with_capacity(file.take(length), CHUNK);
        Ok((status, out, Body::from_stream(stream)).into_response())
    }

    pub async fn archive(&self, paths: Vec<String>) -> Result<(String, Body)> {
        let picked = self
            .run(move |root, _| {
                let mut picked = Vec::new();
                for path in &paths {
                    let parts = parts(path)?;
                    let (_, name) = split_last(&parts)?;
                    let at = locate(root, path, Access::Read)?;
                    lookup(&at)?.ok_or_else(missing)?;
                    picked.push((name.to_owned(), at));
                }
                if picked.is_empty() {
                    return Err(invalid());
                }
                Ok(picked)
            })
            .await?;
        let name = match picked.as_slice() {
            [(name, _)] => format!("{name}.tar"),
            _ => "Files.tar".to_owned(),
        };
        let (sender, body) = Channel::<Bytes, io::Error>::new(4);
        let handle = Handle::current();
        let owner = self.owner;
        tokio::task::spawn_blocking(move || {
            let Ok(_person) = person::enter(owner) else {
                sender.abort(io::Error::from(io::ErrorKind::PermissionDenied));
                return;
            };
            let mut pipe = Pipe {
                sender: Some(sender),
                handle,
                buffer: Vec::with_capacity(CHUNK),
            };
            let result = (|| {
                let mut tar = tar::Builder::new(&mut pipe);
                tar.follow_symlinks(false);
                for (name, at) in &picked {
                    add_to_tar(&mut tar, Path::new(name), at)?;
                }
                tar.finish()
            })()
            .and_then(|()| pipe.flush());
            if let (Err(error), Some(sender)) = (result, pipe.sender.take()) {
                sender.abort(error);
            }
        });
        Ok((name, Body::new(body)))
    }
}

fn add_to_tar<W: Write>(tar: &mut tar::Builder<W>, name: &Path, at: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(at)?;
    if meta.is_dir() {
        tar.append_dir(name, at)?;
        let mut children: Vec<_> = fs::read_dir(at)?.flatten().collect();
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            let Ok(file_name) = child.file_name().into_string() else {
                continue;
            };
            if file_name.starts_with(HIDDEN) || junk(&file_name) {
                continue;
            }
            add_to_tar(tar, &name.join(&file_name), &child.path())?;
        }
    } else if meta.is_file() {
        tar.append_path_with_name(at, name)?;
    }
    Ok(())
}

struct Pipe {
    sender: Option<http_body_util::channel::Sender<Bytes, io::Error>>,
    handle: Handle,
    buffer: Vec<u8>,
}

impl Pipe {
    fn send(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(
            &mut self.buffer,
            Vec::with_capacity(CHUNK),
        ));
        let sender = self.sender.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        self.handle
            .block_on(sender.send_data(chunk))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

impl Write for Pipe {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() >= CHUNK {
            self.send()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()
    }
}

pub fn etag(size: u64, modified: i64) -> String {
    format!("\"{size:x}-{modified:x}\"")
}

fn shows_inline(kind: &str) -> bool {
    (kind.starts_with("image/") && kind != "image/svg+xml")
        || kind.starts_with("audio/")
        || kind.starts_with("video/")
        || kind == "application/pdf"
        || kind == "text/plain"
}

pub fn disposition(inline: bool, name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let kind = if inline { "inline" } else { "attachment" };
    format!(
        "{kind}; filename=\"{plain}\"; filename*=UTF-8''{}",
        encode(name, false)
    )
}

pub fn encode(text: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || (keep_slash && byte == b'/');
        if keep {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn decode(text: &str, plus_is_space: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = text.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

pub fn query_values(query: &str, key: &str) -> Option<Vec<String>> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
        .filter(|(name, _)| *name == key)
        .map(|(_, value)| decode(value, true))
        .collect()
}

fn range(spec: &str, size: u64) -> Option<(u64, u64)> {
    let spec = spec.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || size == 0 {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        let last: u64 = end.parse().ok()?;
        if last == 0 {
            return None;
        }
        return Some((size.saturating_sub(last), size - 1));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>().ok()?.min(size - 1)
    };
    (start <= end).then_some((start, end))
}

fn civil(seconds: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let weekday = (days + 4).rem_euclid(7) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (
        (rest / 3600) as u32,
        (rest % 3600 / 60) as u32,
        (rest % 60) as u32,
    );
    (year, month, day, hour, minute, second, weekday)
}

pub fn http_date(seconds: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day, hour, minute, second, weekday) = civil(seconds);
    format!(
        "{}, {day:02} {} {year} {hour:02}:{minute:02}:{second:02} GMT",
        DAYS[weekday as usize],
        MONTHS[month as usize - 1]
    )
}

pub fn iso_date(seconds: i64) -> String {
    let (year, month, day, hour, minute, second, _) = civil(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

mod person {
    use std::io;

    use crate::error::Result;

    pub struct Guard(#[cfg(target_os = "linux")] Option<(u32, u32, Vec<libc::gid_t>)>);

    fn refused() -> crate::error::AppError {
        crate::error::AppError::Io(io::Error::from(io::ErrorKind::PermissionDenied))
    }

    #[cfg(target_os = "linux")]
    pub fn enter(owner: Option<(u32, u32)>) -> Result<Guard> {
        let Some((uid, gid)) = owner else {
            return Ok(Guard(None));
        };
        // SAFETY: these calls only change the calling thread's filesystem credentials.
        unsafe {
            if uid == libc::geteuid() && gid == libc::getegid() {
                return Ok(Guard(None));
            }
            let count = libc::getgroups(0, std::ptr::null_mut());
            let mut groups = vec![0; usize::try_from(count).map_err(|_| refused())?];
            let count = libc::getgroups(count, groups.as_mut_ptr());
            groups.truncate(usize::try_from(count).map_err(|_| refused())?);
            if libc::syscall(libc::SYS_setgroups, 1usize, [gid].as_ptr()) != 0 {
                return Err(refused());
            }
            let old_gid = libc::setfsgid(gid) as u32;
            let old_uid = libc::setfsuid(uid) as u32;
            let guard = Guard(Some((old_uid, old_gid, groups)));
            if libc::setfsuid(u32::MAX) as u32 != uid || libc::setfsgid(u32::MAX) as u32 != gid {
                return Err(refused());
            }
            Ok(guard)
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn enter(owner: Option<(u32, u32)>) -> Result<Guard> {
        // SAFETY: geteuid and getegid only read the process credentials.
        let me = unsafe { (libc::geteuid(), libc::getegid()) };
        match owner {
            Some(owner) if owner != me => Err(refused()),
            _ => Ok(Guard()),
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some((uid, gid, groups)) = self.0.take() {
                // SAFETY: restores the credentials this thread had before `enter`.
                unsafe {
                    libc::setfsuid(uid);
                    libc::setfsgid(gid);
                    libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_scoped_drive_acts_as_its_person() {
        // SAFETY: geteuid only reads the process credentials.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let dir = std::env::temp_dir().join(format!("innos-as-{}", uuid::Uuid::new_v4().simple()));
        let home = dir.join("ada");
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::chown(&home, Some(4242), Some(4242)).unwrap();
        fs::write(home.join("root-only"), "secret").unwrap();
        fs::set_permissions(home.join("root-only"), fs::Permissions::from_mode(0o600)).unwrap();
        let files = Files::scoped(home.clone(), 4242, 4242).await.unwrap();
        let refused = files
            .respond("root-only".into(), &HeaderMap::new(), false)
            .await
            .unwrap_err();
        assert!(matches!(
            refused,
            AppError::Api(StatusCode::FORBIDDEN, "permission_denied")
        ));
        files.create_folder("docs".into()).await.unwrap();
        let meta = fs::metadata(home.join("docs")).unwrap();
        assert_eq!((meta.uid(), meta.gid()), (4242, 4242));
        assert_eq!(fs::metadata(home.join(".innos-trash")).unwrap().uid(), 4242);
        let whole = Files::new(dir.clone(), dir.join(".trash")).unwrap();
        assert!(
            whole
                .respond("ada/root-only".into(), &HeaderMap::new(), false)
                .await
                .is_ok()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn only_drive_locations_count_as_disks() {
        for at in [
            "/mnt/usb",
            "/media/backup",
            "/media/adam/Photos",
            "/run/media/adam/Photos",
        ] {
            assert!(drive_place(Path::new(at)), "{at}");
        }
        for at in [
            "/home",
            "/var/lib/innos-accounts",
            "/mnt",
            "/media",
            "/run/media/adam",
            "/srv",
        ] {
            assert!(!drive_place(Path::new(at)), "{at}");
        }
    }

    #[tokio::test]
    async fn admins_confirm_before_touching_system_files() {
        let dir =
            std::env::temp_dir().join(format!("innos-fence-{}", uuid::Uuid::new_v4().simple()));
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink("/etc", home.join("etc")).unwrap();
        let whole = Files::new("/".into(), dir.join("trash")).unwrap();
        let fenced = whole.fenced(Some(home.clone()));
        let home = home.canonicalize().unwrap();
        let mine = home.strip_prefix("/").unwrap().to_str().unwrap().to_owned();
        let refused = |result: Result<()>| {
            assert!(matches!(result, Err(AppError::Api(_, "system_files"))));
        };

        fenced
            .create_folder(format!("{mine}/Photos"))
            .await
            .unwrap();
        fenced.list(mine.clone()).await.unwrap();
        let locked = |entries: Vec<Entry>, name: &str| entries.iter().find(|e| e.name == name).unwrap().locked;
        assert!(locked(fenced.list(String::new()).await.unwrap(), "etc"));
        assert!(!locked(whole.list(String::new()).await.unwrap(), "etc"));
        assert!(locked(fenced.list(mine.clone()).await.unwrap(), "etc"));
        assert!(!locked(fenced.list(mine.clone()).await.unwrap(), "Photos"));
        refused(fenced.list("etc".into()).await.map(drop));
        refused(fenced.stat("etc/hosts".into()).await.map(drop));
        refused(fenced.create_folder("innos-fence-test".into()).await);
        refused(
            fenced
                .create_folder(format!("{mine}/etc/innos-fence-test"))
                .await,
        );
        refused(
            fenced
                .copy_to("etc/hosts".into(), format!("{mine}/hosts"), Replace::Never)
                .await
                .map(drop),
        );
        refused(
            fenced
                .respond(format!("{mine}/etc/hosts"), &HeaderMap::new(), true)
                .await
                .map(drop),
        );
        let found = fenced.search(String::new(), "hosts".into()).await.unwrap();
        assert!(found.iter().all(|f| f.path.starts_with(&mine)));

        whole.stat("etc/hosts".into()).await.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_paths_that_leave_the_folder() {
        for bad in [
            "..",
            "a/../b",
            "a/./b",
            ".innos-trash",
            "a/.innos-part-x",
            "a\0b",
        ] {
            assert!(parts(bad).is_err(), "{bad}");
        }
        assert_eq!(parts("/Photos//2024/").unwrap(), ["Photos", "2024"]);
        assert!(parts("").unwrap().is_empty());
    }

    #[test]
    fn reads_byte_ranges() {
        assert_eq!(range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(range("bytes=0-5000", 1000), Some((0, 999)));
        assert_eq!(range("bytes=1000-", 1000), None);
        assert_eq!(range("bytes=0-1,5-6", 1000), None);
    }

    #[test]
    fn writes_dates_for_http_and_webdav() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_796_299_200), "Thu, 03 Dec 2026 12:00:00 GMT");
        assert_eq!(iso_date(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn encodes_names_both_ways() {
        let name = "Résumé 2024 #1.pdf";
        assert_eq!(decode(&encode(name, false), false).unwrap(), name);
        assert_eq!(encode("a b/c", true), "a%20b/c");
        assert_eq!(
            query_values("path=a+b&x=1&path=c%2Fd", "path").unwrap(),
            ["a b", "c/d"]
        );
    }
}
