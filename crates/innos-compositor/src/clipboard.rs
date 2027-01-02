use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use innos_desktop_protocol::{Clip, ClipImage, Event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smithay::{
    reexports::calloop::channel::{Event as ChannelEvent, Sender, channel},
    wayland::selection::{
        SelectionSource, SelectionTarget,
        data_device::{request_data_device_client_selection, set_data_device_selection},
    },
};

use crate::state::State;

/// Every format a clip was offered in, with its bytes.
pub type Formats = Arc<Vec<(String, Arc<[u8]>)>>;

const TEXT: [&str; 6] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING", "TEXT", "text/uri-list"];
const IMAGES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
/// X11 bookkeeping targets that xwayland-satellite passes along, which aren't data.
const SKIP: [&str; 5] = ["TARGETS", "MULTIPLE", "TIMESTAMP", "SAVE_TARGETS", "DELETE"];
/// How password managers and KDE mark a copied secret, which mustn't be kept.
const SECRET: &str = "x-kde-passwordManagerHint";

const MOST_FORMATS: usize = 32;
const MOST_BYTES: usize = 64 << 20;
const MOST_CLIPS: usize = 100;
const MOST_KEPT_BYTES: usize = 256 << 20;
const PREVIEW_CHARS: usize = 4000;
const READ_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

struct Stored {
    id: u64,
    formats: Formats,
    text: Option<String>,
    image: Option<(ClipImage, usize)>,
    pinned: bool,
    copied: u64,
    app: Option<String>,
    hash: u64,
}

impl Stored {
    fn bytes(&self) -> usize {
        self.formats.iter().map(|(_, b)| b.len()).sum()
    }

    fn clip(&self) -> Clip {
        Clip {
            id: self.id,
            text: self.text.as_ref().map(|t| t.chars().take(PREVIEW_CHARS).collect()),
            image: self.image.map(|(i, _)| i),
            pinned: self.pinned,
            copied: self.copied,
            app: self.app.clone(),
        }
    }
}

struct Read {
    generation: u64,
    formats: Vec<(String, Vec<u8>)>,
    complete: bool,
    app: Option<String>,
}

pub struct Clipboard {
    clips: Vec<Stored>,
    next: u64,
    /// Counts what's been put on the clipboard, so a slow read of an older clip is dropped.
    generation: u64,
    reads: Sender<Read>,
    /// The text that's on the clipboard now, if it's text and not a secret.
    text: Option<String>,
}

impl Clipboard {
    pub fn new(handle: &smithay::reexports::calloop::LoopHandle<'static, State>) -> Self {
        let (reads, arrived) = channel();
        let inserted = handle.insert_source(arrived, |event, _, state: &mut State| {
            if let ChannelEvent::Msg(read) = event {
                state.clip_read(read);
                state.flush();
            }
        });
        if let Err(error) = inserted {
            tracing::warn!(%error, "the clipboard can't keep what's copied");
        }
        let mut clipboard = Self { clips: Vec::new(), next: 1, generation: 0, reads, text: None };
        clipboard.clips = load_pinned(&mut clipboard.next);
        clipboard
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn wait(fd: &OwnedFd, events: libc::c_short, deadline: Instant) -> bool {
    let left = deadline.saturating_duration_since(Instant::now());
    let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 };
    unsafe { libc::poll(&mut poll, 1, left.as_millis() as i32) > 0 }
}

/// Reads every format at once, since an app may write them in any order. Keeps the ones that finished.
fn read_all(pipes: Vec<(String, OwnedFd)>) -> (Vec<(String, Vec<u8>)>, bool) {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut open: Vec<(usize, OwnedFd)> = Vec::new();
    let mut formats: Vec<(String, Vec<u8>, bool)> = Vec::new();
    for (mime, fd) in pipes {
        open.push((formats.len(), fd));
        formats.push((mime, Vec::new(), false));
    }
    let mut total = 0;
    let mut buffer = vec![0u8; 64 << 10];
    while !open.is_empty() && total <= MOST_BYTES {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut polls: Vec<libc::pollfd> =
            open.iter().map(|(_, fd)| libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        if unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, left.as_millis() as i32) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let mut closed = Vec::new();
        for (slot, _) in polls.iter().enumerate().filter(|(_, p)| p.revents != 0) {
            let (index, fd) = &open[slot];
            let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            match n {
                0 => {
                    formats[*index].2 = true;
                    closed.push(slot);
                }
                n if n > 0 => {
                    total += n as usize;
                    formats[*index].1.extend_from_slice(&buffer[..n as usize]);
                }
                _ if matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN | libc::EINTR)) => {}
                _ => closed.push(slot),
            }
        }
        for slot in closed.into_iter().rev() {
            open.remove(slot);
        }
    }
    let complete = formats.iter().all(|(.., done)| *done);
    (formats.into_iter().filter(|(.., done)| *done).map(|(m, b, _)| (m, b)).collect(), complete)
}

fn write_all(fd: OwnedFd, bytes: Arc<[u8]>) {
    let deadline = Instant::now() + WRITE_TIMEOUT;
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut written = 0;
    while written < bytes.len() {
        let rest = &bytes[written..];
        let n = unsafe { libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
        if n > 0 {
            written += n as usize;
            continue;
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::EAGAIN) if wait(&fd, libc::POLLOUT, deadline) => {}
            _ => return,
        }
    }
}

fn hash_of(text: &Option<String>, image: Option<(ClipImage, usize)>, formats: &[(String, Vec<u8>)]) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    if let Some((_, index)) = image {
        formats[index].1.hash(&mut hasher);
    }
    hasher.finish()
}

fn text_of(formats: &[(String, Vec<u8>)]) -> Option<String> {
    TEXT.iter().find_map(|mime| {
        let (_, bytes) = formats.iter().find(|(m, b)| m == mime && !b.is_empty())?;
        let text = String::from_utf8_lossy(bytes).into_owned();
        (!text.trim().is_empty()).then_some(text)
    })
}

fn image_of(formats: &[(String, Vec<u8>)]) -> Option<(ClipImage, usize)> {
    IMAGES.iter().find_map(|mime| {
        let index = formats.iter().position(|(m, b)| m == mime && !b.is_empty())?;
        let reader = image::ImageReader::new(std::io::Cursor::new(&formats[index].1)).with_guessed_format().ok()?;
        let (width, height) = reader.into_dimensions().ok()?;
        Some((ClipImage { width, height }, index))
    })
}

impl State {
    /// An app put something on the clipboard: copy it all, so it outlives the app and joins the history.
    pub fn clip_offered(&mut self, ty: SelectionTarget, source: Option<SelectionSource>) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        self.clipboard.generation += 1;
        self.clipboard.text = None;
        let Some(source) = source else { return };
        let mut mimes = source.mime_types();
        if mimes.iter().any(|m| m == SECRET) {
            return;
        }
        mimes.retain(|m| !SKIP.contains(&m.as_str()));
        mimes.dedup();
        mimes.truncate(MOST_FORMATS);
        if mimes.is_empty() {
            return;
        }
        let generation = self.clipboard.generation;
        let app = self.focused_key();
        // The seat only learns of the new source once this returns.
        self.handle.insert_idle(move |state| state.clip_read_from_app(generation, mimes, app));
    }

    fn clip_read_from_app(&mut self, generation: u64, mimes: Vec<String>, app: Option<String>) {
        if generation != self.clipboard.generation {
            return;
        }
        let mut pipes = Vec::new();
        for mime in mimes {
            let Ok((read, write)) = pipe() else { return };
            if request_data_device_client_selection(&self.seat, mime.clone(), write).is_ok() {
                pipes.push((mime, read));
            }
        }
        if pipes.is_empty() {
            return;
        }
        let reads = self.clipboard.reads.clone();
        std::thread::spawn(move || {
            let (formats, complete) = read_all(pipes);
            let _ = reads.send(Read { generation, formats, complete, app });
        });
    }

    fn clip_read(&mut self, read: Read) {
        if read.generation != self.clipboard.generation {
            return;
        }
        let Read { formats, complete, app, .. } = read;
        let text = text_of(&formats);
        let image = image_of(&formats);
        let hash = hash_of(&text, image, &formats);
        self.clipboard.text = text.clone();
        let formats: Formats = Arc::new(formats.into_iter().map(|(m, b)| (m, Arc::from(b))).collect());
        if complete {
            let mimes = formats.iter().map(|(m, _)| m.clone()).collect();
            set_data_device_selection(&self.display, &self.seat, mimes, formats.clone());
        }
        if !self.settings.config.keys.clipboard_history || (text.is_none() && image.is_none()) {
            return;
        }
        let pinned = match self.clipboard.clips.iter().position(|c| c.hash == hash) {
            Some(index) => self.clipboard.clips.remove(index).pinned,
            None => false,
        };
        let id = self.clipboard.next;
        self.clipboard.next += 1;
        self.clipboard.clips.insert(0, Stored { id, formats, text, image, pinned, copied: now(), app, hash });
        self.trim_clips();
        if pinned {
            save_pinned(&self.clipboard.clips);
        }
        self.clips_changed();
    }

    /// Copies text that didn't come from an app.
    pub fn copy_text(&mut self, text: String) {
        self.clipboard.generation += 1;
        let formats = TEXT[..5].iter().map(|mime| ((*mime).to_owned(), text.clone().into_bytes())).collect();
        self.clip_read(Read { generation: self.clipboard.generation, formats, complete: true, app: None });
    }

    pub fn copied_text(&self) -> Option<&str> {
        self.clipboard.text.as_deref()
    }

    fn trim_clips(&mut self) {
        let clips = &mut self.clipboard.clips;
        let mut kept = 0;
        let mut bytes = 0;
        clips.retain(|clip| {
            if clip.pinned {
                return true;
            }
            kept += 1;
            bytes += clip.bytes();
            kept <= MOST_CLIPS && (kept == 1 || bytes <= MOST_KEPT_BYTES)
        });
    }

    fn clips_changed(&mut self) {
        let clips = self.clips();
        if let Some(native) = self.native_bridge.as_mut() {
            native.event(&Event::Clipboard { clips });
        }
    }

    pub fn clips(&self) -> Vec<Clip> {
        self.clipboard.clips.iter().map(Stored::clip).collect()
    }

    /// Forgets the history, keeping pinned clips unless `pinned` is set too.
    pub fn forget_clips(&mut self, pinned: bool) {
        let before = self.clipboard.clips.len();
        self.clipboard.clips.retain(|c| c.pinned && !pinned);
        if pinned {
            save_pinned(&self.clipboard.clips);
        }
        if self.clipboard.clips.len() != before {
            self.clips_changed();
        }
    }

    fn clip_index(&self, id: u64) -> Result<usize, String> {
        self.clipboard.clips.iter().position(|c| c.id == id).ok_or_else(|| "that's no longer in the clipboard's history".into())
    }

    pub fn clipboard_request(&mut self, request: innos_desktop_protocol::Request) -> Result<Value, String> {
        use innos_desktop_protocol::Request;
        match request {
            Request::Clipboard => return serde_json::to_value(self.clips()).map_err(|e| e.to_string()),
            Request::ClipboardUse { id } => {
                let index = self.clip_index(id)?;
                let mut clip = self.clipboard.clips.remove(index);
                clip.copied = now();
                let mimes = clip.formats.iter().map(|(m, _)| m.clone()).collect();
                self.clipboard.generation += 1;
                self.clipboard.text = clip.text.clone();
                set_data_device_selection(&self.display, &self.seat, mimes, clip.formats.clone());
                self.clipboard.clips.insert(0, clip);
            }
            Request::ClipboardPin { id, pinned } => {
                let index = self.clip_index(id)?;
                self.clipboard.clips[index].pinned = pinned;
                save_pinned(&self.clipboard.clips);
            }
            Request::ClipboardRemove { id } => {
                let index = self.clip_index(id)?;
                if self.clipboard.clips.remove(index).pinned {
                    save_pinned(&self.clipboard.clips);
                }
            }
            Request::ClipboardClear => {
                self.forget_clips(false);
                return Ok(Value::Null);
            }
            Request::ClipboardImage { id } => {
                let clip = &self.clipboard.clips[self.clip_index(id)?];
                let (_, index) = clip.image.ok_or("that clip isn't an image")?;
                let (mime, bytes) = &clip.formats[index];
                return Ok(Value::String(format!("data:{mime};base64,{}", BASE64_STANDARD.encode(bytes))));
            }
            _ => return Err("that isn't a clipboard request".into()),
        }
        self.clips_changed();
        Ok(Value::Null)
    }

    /// An app is pasting what the compositor holds.
    pub fn clip_wanted(&mut self, mime: String, fd: OwnedFd, formats: &Formats) {
        let Some((_, bytes)) = formats.iter().find(|(m, _)| *m == mime) else { return };
        let bytes = bytes.clone();
        std::thread::spawn(move || write_all(fd, bytes));
    }
}

#[derive(Serialize, Deserialize)]
struct SavedClip {
    formats: Vec<(String, String)>,
    copied: u64,
    #[serde(default)]
    app: Option<String>,
}

fn pinned_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("innos/pinned-clips.json"))
}

fn save_pinned(clips: &[Stored]) {
    let Some(path) = pinned_path() else { return };
    let saved: Vec<SavedClip> = clips
        .iter()
        .filter(|c| c.pinned)
        .map(|c| SavedClip {
            formats: c.formats.iter().map(|(m, b)| (m.clone(), BASE64_STANDARD.encode(b))).collect(),
            copied: c.copied,
            app: c.app.clone(),
        })
        .collect();
    let text = serde_json::to_vec(&saved).expect("clips serialize");
    if let Err(error) = crate::settings::write_atomically(&path, &text) {
        tracing::warn!(%error, "couldn't save pinned clips");
    } else {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

fn load_pinned(next: &mut u64) -> Vec<Stored> {
    let Some(text) = pinned_path().and_then(|p| std::fs::read(p).ok()) else { return Vec::new() };
    let saved: Vec<SavedClip> = serde_json::from_slice(&text).unwrap_or_default();
    saved
        .into_iter()
        .filter_map(|clip| {
            let formats: Vec<(String, Vec<u8>)> =
                clip.formats.into_iter().filter_map(|(m, b)| Some((m, BASE64_STANDARD.decode(b).ok()?))).collect();
            let text = text_of(&formats);
            let image = image_of(&formats);
            if text.is_none() && image.is_none() {
                return None;
            }
            let hash = hash_of(&text, image, &formats);
            let id = *next;
            *next += 1;
            Some(Stored {
                id,
                formats: Arc::new(formats.into_iter().map(|(m, b)| (m, Arc::from(b))).collect()),
                text,
                image,
                pinned: true,
                copied: clip.copied,
                app: clip.app,
                hash,
            })
        })
        .collect()
}
