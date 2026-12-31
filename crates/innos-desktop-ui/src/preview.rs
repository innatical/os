use std::{collections::HashMap, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use futures::{AsyncReadExt, channel::oneshot, future::BoxFuture};
use gpui::{App, AppContext, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;
use http_client::{AsyncBody, HttpClient, Response, Url, http::HeaderValue};
use ui::{
    Assets, Desktop,
    session::{Session, View},
};

const TOKEN: &str = "token";

struct Http {
    agent: ureq::Agent,
}

impl HttpClient for Http {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(&self, request: http_client::Request<AsyncBody>) -> BoxFuture<'static, Result<Response<AsyncBody>>> {
        let agent = self.agent.clone();
        Box::pin(async move {
            let (parts, mut body) = request.into_parts();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).await?;
            let request = http_client::http::Request::from_parts(parts, bytes);
            let (reply, answer) = oneshot::channel();
            std::thread::spawn(move || {
                let _ = reply.send(exchange(&agent, request));
            });
            answer.await.context("the request thread died")?
        })
    }
}

fn exchange(agent: &ureq::Agent, request: http_client::http::Request<Vec<u8>>) -> Result<Response<AsyncBody>> {
    let mut reply = agent.run(request)?;
    let mut response = Response::builder().status(reply.status().as_u16());
    for (name, value) in reply.headers() {
        if !["content-length", "content-encoding", "transfer-encoding"].contains(&name.as_str()) {
            response = response.header(name.as_str(), value.as_bytes());
        }
    }
    let body = reply.body_mut().with_config().limit(u64::MAX).read_to_vec()?;
    Ok(response.body(AsyncBody::from(body))?)
}

fn saved_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/innos/preview.json"))
}

fn read_saved() -> HashMap<String, String> {
    saved_path()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(key: &str, value: Option<String>) {
    let Some(path) = saved_path() else { return };
    let mut saved = read_saved();
    match value {
        Some(value) => saved.insert(key.to_owned(), value),
        None => saved.remove(key),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_vec(&saved) {
        let _ = std::fs::write(path, text);
    }
}

pub fn http() -> Arc<dyn HttpClient> {
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(5)))
        .build()
        .into();
    Arc::new(Http { agent })
}

fn token_key(server: &str) -> String {
    format!("{TOKEN}:{server}")
}

pub fn setup(server: &str, cx: &mut App) {
    let saved = read_saved();
    let mode = saved
        .get(ui::prefs::MODE_KEY)
        .and_then(|m| ui::prefs::Mode::named(m))
        .unwrap_or(ui::prefs::Mode::Dark);
    let look = saved
        .get(ui::prefs::LOOK_KEY)
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or_default();
    let prefs = ui::prefs::Prefs::new(look, mode, mode != ui::prefs::Mode::Light, true, Rc::new(save))
        .with_sidebar(saved.get(ui::prefs::SIDEBAR_KEY).map(String::as_str))
        .with_deploy(saved.get(ui::prefs::DEPLOY_KEY).map(String::as_str));
    ui::init(cx, prefs).expect("fonts load");
    let api = api::Api::new(server, http());
    let mac = std::env::var("INNOS_MAC_TOKEN").ok();
    if mac.is_some() {
        cx.set_global(ui::session::ThisMac);
    }
    api.set_token(mac.or_else(|| saved.get(&token_key(server)).cloned()));
    cx.set_global(ui::term::local());
    cx.set_global(Session {
        api,
        host: Url::parse(server)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| "localhost".into())
            .into(),
        reauth: None,
        pick_file: None,
        reload: None,
        compositor: None,
        compositor_on: None,
        drops: None,
        view: View::Desktop,
    });
}

pub fn run(server: String) {
    let token_key = token_key(&server);
    application().with_http_client(http()).with_assets(Assets).run(move |cx: &mut App| {
        setup(&server, cx);
        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        let token_key = token_key.clone();
        cx.open_window(options, move |window, cx| {
            cx.new(|cx| Desktop::new(move |token| save(&token_key, token), window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
