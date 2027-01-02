//! What Linux apps get from innaticalOS over the session bus: its file picker and accent through the
//! desktop portal, and `com.innatical.os` for what only innaticalOS has. The compositor starts it.

mod apps;
mod caller;
mod confirm;
mod display;
mod link;
mod settings;

use std::{path::PathBuf, sync::Arc};

use innos_desktop_protocol::{Pick, PickFilter, PickMode, Picked, PortalState};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use zbus::{
    Connection, DeserializeDict, ObjectPath, ObjectServer, OwnedObjectPath, SerializeDict, Type,
    connection, interface, object_server::SignalEmitter,
};

use crate::{confirm::Confirm, display::Display, link::Link, settings::Settings};

const NAME: &str = "org.freedesktop.impl.portal.desktop.innos";
const PATH: &str = "/org/freedesktop/portal/desktop";
const OS_NAME: &str = "com.innatical.os";
const OS_PATH: &str = "/com/innatical/os";
const SUCCESS: u32 = 0;
const CANCELLED: u32 = 1;
const FAILED: u32 = 2;
const GLOB: u32 = 0;
const MIME: u32 = 1;

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
struct Filter(String, Vec<(u32, String)>);

#[derive(DeserializeDict, Type, Debug, Default)]
#[zbus(signature = "dict")]
struct Options {
    accept_label: Option<String>,
    multiple: Option<bool>,
    directory: Option<bool>,
    filters: Option<Vec<Filter>>,
    current_filter: Option<Filter>,
    current_name: Option<String>,
    current_folder: Option<Vec<u8>>,
    current_file: Option<Vec<u8>>,
    files: Option<Vec<Vec<u8>>>,
}

#[derive(SerializeDict, Type, Debug, Default)]
#[zbus(signature = "dict")]
struct Results {
    uris: Option<Vec<String>>,
    current_filter: Option<Filter>,
}

fn bytes_path(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let path = String::from_utf8(bytes[..end].to_vec()).ok()?;
    (!path.is_empty()).then_some(path)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

/// Writes a path the way the picker reads it: inside the home folder, as `~/…`.
fn tilde(path: &str) -> String {
    let Some(home) = home() else {
        return path.to_owned();
    };
    let home = home.to_string_lossy().trim_end_matches('/').to_owned();
    match path.strip_prefix(&home) {
        Some("") => "~".to_owned(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_owned(),
    }
}

fn expand(path: &str) -> Option<String> {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Some(format!(
            "{}{rest}",
            home()?.to_string_lossy().trim_end_matches('/')
        )),
        _ => path.starts_with('/').then(|| path.to_owned()),
    }
}

fn uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn filters(given: &[Filter]) -> Vec<PickFilter> {
    given
        .iter()
        .map(|Filter(name, patterns)| PickFilter {
            name: name.clone(),
            globs: patterns
                .iter()
                .filter(|(k, _)| *k == GLOB)
                .map(|(_, p)| p.clone())
                .collect(),
            mimes: patterns
                .iter()
                .filter(|(k, _)| *k == MIME)
                .map(|(_, p)| p.clone())
                .collect(),
        })
        .collect()
}

fn split(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some(("", name)) => ("/".to_owned(), name.to_owned()),
        Some((folder, name)) => (folder.to_owned(), name.to_owned()),
        None => (String::new(), path.to_owned()),
    }
}

/// The request object the portal can close while the picker is open, which cancels it.
struct Request {
    cancel: Option<oneshot::Sender<()>>,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    async fn close(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

async fn run(
    link: &Link,
    server: &ObjectServer,
    handle: OwnedObjectPath,
    pick: Pick,
) -> Result<Option<Picked>, String> {
    let (cancel, cancelled) = oneshot::channel();
    let served = server
        .at(
            &handle,
            Request {
                cancel: Some(cancel),
            },
        )
        .await
        .is_ok();
    let answer = tokio::select! {
        answer = link.pick(pick) => answer,
        _ = cancelled => Ok(None),
    };
    if served {
        let _ = server.remove::<Request, _>(&handle).await;
    }
    answer
}

fn finish(
    answer: Result<Option<Picked>, String>,
    given: &[Filter],
    to_uris: impl Fn(Vec<String>) -> Vec<String>,
) -> (u32, Results) {
    match answer {
        Ok(Some(picked)) => {
            let uris = to_uris(picked.paths.iter().filter_map(|p| expand(p)).collect());
            if uris.is_empty() {
                return (FAILED, Results::default());
            }
            let current_filter = picked.filter.and_then(|i| given.get(i).cloned());
            (
                SUCCESS,
                Results {
                    uris: Some(uris),
                    current_filter,
                },
            )
        }
        Ok(None) => (CANCELLED, Results::default()),
        Err(error) => {
            tracing::warn!(%error, "the file picker failed");
            (FAILED, Results::default())
        }
    }
}

fn base(title: &str, options: &Options, mode: PickMode) -> (Pick, Vec<Filter>) {
    let given = options.filters.clone().unwrap_or_default();
    let filter = options
        .current_filter
        .as_ref()
        .and_then(|f| given.iter().position(|g| g == f));
    let mut pick_filters = filters(&given);
    let (filter, given) = match (&options.current_filter, filter) {
        (Some(current), None) => {
            pick_filters.insert(0, filters(std::slice::from_ref(current)).remove(0));
            let mut given = given;
            given.insert(0, current.clone());
            (Some(0), given)
        }
        (_, found) => (found, given),
    };
    let pick = Pick {
        id: 0,
        mode,
        multiple: false,
        title: (!title.is_empty()).then(|| title.to_owned()),
        accept_label: options.accept_label.clone().filter(|l| !l.is_empty()),
        filters: pick_filters,
        filter,
        name: None,
        folder: options
            .current_folder
            .as_deref()
            .and_then(bytes_path)
            .map(|f| tilde(&f)),
    };
    (pick, given)
}

struct FileChooser {
    link: Arc<Link>,
}

#[interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    async fn open_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        title: &str,
        options: Options,
    ) -> (u32, Results) {
        tracing::info!(app_id, "opening files");
        let mode = if options.directory == Some(true) {
            PickMode::Folder
        } else {
            PickMode::Open
        };
        let (mut pick, given) = base(title, &options, mode);
        pick.multiple = options.multiple == Some(true);
        let answer = run(&self.link, server, handle.into(), pick).await;
        finish(answer, &given, |paths| {
            paths.iter().map(|p| uri(p)).collect()
        })
    }

    async fn save_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        title: &str,
        options: Options,
    ) -> (u32, Results) {
        tracing::info!(app_id, "saving a file");
        let (mut pick, given) = base(title, &options, PickMode::Save);
        pick.name = options.current_name.clone().filter(|n| !n.is_empty());
        if let Some(file) = options.current_file.as_deref().and_then(bytes_path) {
            let (folder, name) = split(&file);
            pick.folder = Some(tilde(&folder));
            pick.name = Some(name);
        }
        let answer = run(&self.link, server, handle.into(), pick).await;
        finish(answer, &given, |paths| {
            paths.iter().take(1).map(|p| uri(p)).collect()
        })
    }

    async fn save_files(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: ObjectPath<'_>,
        app_id: &str,
        _parent_window: &str,
        title: &str,
        options: Options,
    ) -> (u32, Results) {
        tracing::info!(app_id, "saving files into a folder");
        let names: Vec<String> = options
            .files
            .iter()
            .flatten()
            .filter_map(|f| bytes_path(f))
            .collect();
        let (mut pick, _) = base(title, &options, PickMode::Folder);
        pick.filters.clear();
        pick.filter = None;
        let answer = run(&self.link, server, handle.into(), pick).await;
        finish(answer, &[], |folders| {
            let Some(folder) = folders.first() else {
                return Vec::new();
            };
            let folder = folder.trim_end_matches('/');
            names
                .iter()
                .map(|name| uri(&format!("{folder}/{}", split(name).1)))
                .collect()
        })
    }

    #[zbus(property)]
    async fn version(&self) -> u32 {
        4
    }
}

/// Tells apps what changed, from whatever they could have read when it was served.
async fn follow(
    connection: &Connection,
    mut state: watch::Receiver<PortalState>,
) -> zbus::Result<()> {
    let portal = SignalEmitter::new(connection, PATH)?;
    let os = SignalEmitter::new(connection, OS_PATH)?;
    let mut before = PortalState::default();
    loop {
        let now = state.borrow_and_update().clone();
        settings::changed(&portal, &before, &now).await?;
        display::changed(connection, &os, &before, &now).await?;
        before = now;
        if state.changed().await.is_err() {
            return Ok(());
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [open, app, link] = args.as_slice()
        && open == "open"
    {
        return Ok(apps::open(app, link).await?);
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    // The session's apps run as the same user, so they mustn't be able to take the connection over.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let (link, desktop) = Link::new(link::passed()?)?;
    let mut state = link.state();
    let desktop = tokio::spawn(desktop);
    // Apps shouldn't see the names before there's something true to tell them.
    if state.changed().await.is_err() {
        return Ok(());
    }
    let connection = connection::Builder::session()
        .serve_at(PATH, FileChooser { link: link.clone() })
        .serve_at(PATH, Settings::new(state.clone()))
        .serve_at(OS_PATH, Display::new(state.clone()))
        .serve_at(OS_PATH, Confirm::new(link.clone()))
        .serve_at(apps::PATH, apps::Apps { link })
        .name(NAME)
        .name(OS_NAME)
        .build()
        .await?;
    tracing::info!("serving {NAME} and {OS_NAME}");
    tokio::select! {
        ended = desktop => ended?,
        told = follow(&connection, state) => told?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_round_trip_through_home() {
        unsafe { std::env::set_var("HOME", "/home/sam") };
        assert_eq!(tilde("/home/sam/Pictures"), "~/Pictures");
        assert_eq!(tilde("/home/sam"), "~");
        assert_eq!(tilde("/home/samuel"), "/home/samuel");
        assert_eq!(
            expand("~/Pictures/a b.png").as_deref(),
            Some("/home/sam/Pictures/a b.png")
        );
        assert_eq!(expand("/mnt/x").as_deref(), Some("/mnt/x"));
        assert_eq!(expand("relative"), None);
    }

    #[test]
    fn uris_escape_names() {
        assert_eq!(uri("/home/sam/a b#1.png"), "file:///home/sam/a%20b%231.png");
    }

    #[test]
    fn filters_split_globs_from_types() {
        let given = [Filter(
            "Images".into(),
            vec![(GLOB, "*.png".into()), (MIME, "image/jpeg".into())],
        )];
        let out = filters(&given);
        assert_eq!(out[0].globs, ["*.png"]);
        assert_eq!(out[0].mimes, ["image/jpeg"]);
    }

    #[test]
    fn nul_terminated_paths() {
        assert_eq!(bytes_path(b"/home/sam\0").as_deref(), Some("/home/sam"));
        assert_eq!(bytes_path(b"\0"), None);
    }
}
