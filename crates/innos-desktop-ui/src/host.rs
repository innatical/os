//! Draws the home screen, app windows and window headers natively, as the compositor's view.

use std::{
    cell::RefCell,
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    os::{fd::FromRawFd, unix::net::UnixStream},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use futures::{AsyncReadExt, channel::oneshot, future::BoxFuture};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, DEFAULT_WINDOW_SIZE, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions,
};
use gpui_platform::application;
use http_client::{AsyncBody, HttpClient, Response, Url, http::HeaderValue};
use innos_desktop_protocol::channel::Channel;
use serde_json::{Value, json};
use ui::{
    Assets, Desktop,
    session::{Session, View},
};

type Listener = (Option<u32>, Box<dyn Fn(Value)>);

struct Bridge {
    stream: Mutex<UnixStream>,
    seq: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
}

impl Bridge {
    fn from_env() -> Result<(Arc<Self>, async_channel::Receiver<Value>)> {
        let fd: i32 = std::env::var("INNOS_DESKTOP_FD")
            .context("INNOS_DESKTOP_FD must name the bridge socket")?
            .parse()
            .context("INNOS_DESKTOP_FD isn't a file descriptor")?;
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        let reader = stream.try_clone()?;
        let (send, receive) = async_channel::unbounded();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<Value>(&line) {
                    Ok(message) => {
                        if send.send_blocking(message).is_err() {
                            break;
                        }
                    }
                    Err(error) => log::warn!("bad bridge message: {error}"),
                }
            }
            log::error!("the compositor closed the bridge");
            std::process::exit(0);
        });
        let bridge = Self { stream: Mutex::new(stream), seq: AtomicU64::new(1), pending: Mutex::default() };
        Ok((Arc::new(bridge), receive))
    }

    fn request(&self, view: Option<u32>, body: Value) -> oneshot::Receiver<Result<Value, String>> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        self.pending.lock().unwrap().insert(seq, reply);
        let mut line = json!({ "seq": seq, "view": view, "body": body }).to_string().into_bytes();
        line.push(b'\n');
        if let Err(error) = self.stream.lock().unwrap().write_all(&line) {
            if let Some(reply) = self.pending.lock().unwrap().remove(&seq) {
                let _ = reply.send(Err(format!("the compositor is unreachable: {error}")));
            }
        }
        answer
    }

    fn answer(&self, message: &Value) -> bool {
        let Some(seq) = message.get("seq").and_then(Value::as_u64) else { return false };
        if let Some(reply) = self.pending.lock().unwrap().remove(&seq) {
            let result = match message.get("error") {
                Some(error) => Err(error.as_str().unwrap_or("the compositor said no").to_owned()),
                None => Ok(message.get("ok").cloned().unwrap_or(Value::Null)),
            };
            let _ = reply.send(result);
        }
        true
    }
}

/// Reaches innos through this process's own channel, a fresh connection per request.
pub(crate) struct ChannelHttp {
    pub(crate) channel: Arc<Channel>,
}

impl HttpClient for ChannelHttp {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(&self, request: http_client::Request<AsyncBody>) -> BoxFuture<'static, Result<Response<AsyncBody>>> {
        let channel = self.channel.clone();
        Box::pin(async move {
            let (parts, mut body) = request.into_parts();
            if parts.uri.host() != Some(HOST) {
                bail!("the desktop only talks to innos, not {}", parts.uri);
            }
            let (parts_method, parts_path) = (parts.method.clone(), parts.uri.path().to_owned());
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).await?;
            let (reply, answer) = oneshot::channel();
            std::thread::spawn(move || {
                let _ = reply.send(exchange(&channel, &parts, &bytes));
            });
            let (status, headers, body) = answer.await.context("innos didn't answer")??;
            if status >= 400 {
                log::warn!("{} {} -> {status}: {}", parts_method, parts_path, String::from_utf8_lossy(&body[..body.len().min(200)]));
            }
            let mut response = Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            Ok(response.body(AsyncBody::from(body))?)
        })
    }
}

pub(crate) const HOST: &str = "desktop";
const HOP_BY_HOP: [&str; 5] = ["connection", "keep-alive", "transfer-encoding", "host", "content-length"];

fn exchange(
    channel: &Channel,
    parts: &http_client::http::request::Parts,
    body: &[u8],
) -> Result<(u16, Vec<(String, String)>, Vec<u8>)> {
    let mut stream = channel.connect()?;
    let target = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let mut head = format!("{} {target} HTTP/1.0\r\nHost: {HOST}\r\n", parts.method);
    for (name, value) in &parts.headers {
        if HOP_BY_HOP.contains(&name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    let end = reply.windows(4).position(|w| w == b"\r\n\r\n").context("innos sent no header")?;
    let text = String::from_utf8_lossy(&reply[..end]).into_owned();
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .context("innos sent a bad status line")?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .filter(|(name, _)| !HOP_BY_HOP.contains(&name.to_ascii_lowercase().as_str()))
        .collect();
    Ok((status, headers, reply.split_off(end + 4)))
}

fn prefs_path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("innos").join("desktop.json"))
}

/// Keeps apps' converted icons with the person's other caches. The sign-in screen has nobody to keep them for.
pub(crate) fn keep_icons(cx: &mut App) {
    if std::env::var_os("INNOS_DESKTOP_GREETER").is_some() {
        return;
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    if let Some(cache) = cache {
        cx.global_mut::<ui::Icons>().keep_in(&cache.join("innos").join("icons"));
    }
}

fn read_prefs() -> HashMap<String, String> {
    prefs_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_pref(key: &str, value: Option<String>) {
    let Some(path) = prefs_path() else { return };
    let mut prefs = read_prefs();
    match value {
        Some(value) => prefs.insert(key.to_owned(), value),
        None => prefs.remove(key),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_vec(&prefs) {
        let _ = std::fs::write(path, text);
    }
}

fn view_of(url: &str) -> View {
    View::from_query(url.split_once('?').map_or("", |(_, query)| query))
}

fn window_options() -> WindowOptions {
    WindowOptions {
        // Otherwise gpui opens it full screen or maximized when the window in front is.
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: Default::default(), size: DEFAULT_WINDOW_SIZE })),
        titlebar: None,
        app_id: Some("innos".into()),
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    }
}

struct Host {
    windows: HashMap<u32, AnyWindowHandle>,
}

fn open(view: View, id: Option<u32>, cx: &mut App) -> gpui::Task<Result<gpui::WindowHandle<Desktop>>> {
    cx.open_window(window_options(), move |window, cx| {
        cx.new(|cx| Desktop::with_view(view, id, |_| {}, window, cx))
    })
}

fn use_keys(keys: &Value, cx: &mut App) {
    let Ok(keys) = serde_json::from_value::<innos_desktop_protocol::Keys>(keys.clone()) else { return };
    ui::set_keys(keys.primary == innos_desktop_protocol::Primary::Super, keys.apple_keyboard);
    cx.refresh_windows();
}

pub fn run(url: String) -> Result<()> {
    // The session's apps run as the same user, so they mustn't be able to ptrace us or read our memory and fds.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let channel = match Channel::from_env() {
        Some(channel) => Arc::new(channel.context("couldn't use the channel to innos")?),
        None => bail!("the compositor gave no channel to innos"),
    };
    let (bridge, inbox) = Bridge::from_env()?;
    let listeners: Rc<RefCell<Vec<Listener>>> = Rc::default();
    let http: Arc<dyn HttpClient> = Arc::new(ChannelHttp { channel });
    let host = Rc::new(RefCell::new(Host { windows: HashMap::new() }));
    application().with_http_client(http.clone()).with_assets(Assets).run(move |cx: &mut App| {
        let saved = if std::env::var_os("INNOS_DESKTOP_GREETER").is_some() { HashMap::new() } else { read_prefs() };
        let mode = saved
            .get(ui::prefs::MODE_KEY)
            .and_then(|m| ui::prefs::Mode::named(m))
            .unwrap_or(ui::prefs::Mode::Dark);
        let look = saved
            .get(ui::prefs::LOOK_KEY)
            .and_then(|l| serde_json::from_str(l).ok())
            .unwrap_or_default();
        let prefs = ui::prefs::Prefs::new(look, mode, mode != ui::prefs::Mode::Light, true, Rc::new(save_pref))
            .with_sidebar(saved.get(ui::prefs::SIDEBAR_KEY).map(String::as_str))
            .with_deploy(saved.get(ui::prefs::DEPLOY_KEY).map(String::as_str));
        match ui::init(cx, prefs) {
            Ok(()) => keep_icons(cx),
            Err(error) => log::error!("fonts didn't load: {error}"),
        }
        ui::set_keys(true, false);
        let keys = bridge.request(None, json!({ "type": "keys" }));
        cx.spawn(async move |cx| {
            if let Ok(Ok(keys)) = keys.await {
                cx.update(|cx| use_keys(&keys, cx));
            }
        })
        .detach();
        let api = api::Api::new(&format!("http://{HOST}"), http.clone());
        let requests = bridge.clone();
        let subscribe = listeners.clone();
        let compositor: ui::session::CompositorRequest = Rc::new(move |view, body| {
            let answer = requests.request(view, body);
            Box::pin(async move { answer.await.unwrap_or_else(|_| Err("the compositor went away".into())) })
        });
        let (files, picks) = (api.clone(), compositor.clone());
        let person = std::env::var_os("INNOS_DESKTOP_GREETER").is_none()
            && unsafe { libc::getuid() } != 0
            && std::env::var("USER").is_ok_and(|user| user != "innos");
        if person {
            cx.set_global(ui::term::local());
        }
        cx.set_global(Session {
            api,
            host: "localhost".into(),
            reauth: None,
            pick_file: Some(Rc::new(move |accept, multiple| {
                Box::pin(ui::picker::pick_bytes(files.clone(), picks.clone(), accept, multiple))
            })),
            reload: None,
            compositor: Some(compositor),
            compositor_on: Some(Rc::new(move |view, listener| subscribe.borrow_mut().push((view, listener)))),
            drops: None,
            view: View::Desktop,
        });
        log::info!("opening the home screen for {url}");
        let home = open(view_of(&url), None, cx);
        let (bridge, listeners, host) = (bridge.clone(), listeners.clone(), host.clone());
        cx.spawn(async move |cx| {
            if let Err(error) = home.await {
                log::error!("couldn't open the home screen: {error:#}");
                std::process::exit(1);
            }
            log::info!("home screen open");
            while let Ok(message) = inbox.recv().await {
                if bridge.answer(&message) {
                    continue;
                }
                if let Some(event) = message.get("event") {
                    if event.get("type").and_then(Value::as_str) == Some("keys") {
                        cx.update(|cx| use_keys(event, cx));
                        continue;
                    }
                    let view = message.get("view").and_then(Value::as_u64).map(|v| v as u32);
                    for (wanted, listener) in listeners.borrow().iter() {
                        if *wanted == view {
                            listener(event.clone());
                        }
                    }
                    continue;
                }
                let Some(command) = message.get("command") else { continue };
                let id = command.get("id").and_then(Value::as_u64).map(|id| id as u32);
                match (command.get("type").and_then(Value::as_str), id) {
                    (Some("open"), Some(id)) => {
                        let url = command.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
                        match cx.update(|cx| open(view_of(&url), Some(id), cx)).await {
                            Ok(handle) => {
                                host.borrow_mut().windows.insert(id, handle.into());
                            }
                            Err(error) => log::error!("couldn't open window {id}: {error:#}"),
                        }
                    }
                    (Some("close"), Some(id)) => {
                        listeners.borrow_mut().retain(|(view, _)| *view != Some(id));
                        if let Some(handle) = host.borrow_mut().windows.remove(&id) {
                            let _ = cx.update_window(handle, |_, window, _| window.remove_window());
                        }
                    }
                    _ => log::warn!("unknown command from the compositor: {command}"),
                }
            }
        })
        .detach();
    });
    Ok(())
}
