//! Serves a test page for direct connections: cargo run --release --example direct -- video.mp4

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use aws_lc_rs::digest;
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use hyper::body::Bytes;
use innos_server::direct::{self, Direct, Handler};
use serde_json::json;
use tokio::net::{TcpListener, UdpSocket};
use tower::ServiceExt;

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>Direct connections</title>
<h1>Direct: <span id="state">connecting</span></h1>
<p><button id="download" onclick="window.open('/api/saved/200000000')">Download 200 MB</button>
<button id="slow" onclick="window.open('/api/drip/330')">Download for 5½ minutes</button></p>
<video id="video" controls muted playsinline width="640"></video>
<script>
addEventListener("innos-direct", ({ detail }) => {
    document.getElementById("state").textContent = detail ? "connected" : "lost";
});
</script>
<script src="/_innos/direct.js"></script>"#;

static RELAYED: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
struct Direction(&'static str);

struct App {
    direct: Arc<Direct>,
    video: Bytes,
}

type Shared = State<Arc<App>>;

fn ranged(headers: &HeaderMap, data: &Bytes, kind: &str) -> Response {
    let size = data.len();
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'));
    let common = [
        ("content-type", kind),
        ("accept-ranges", "bytes"),
        ("etag", "\"one\""),
    ];
    let Some((from, to)) = range else {
        return (common, data.clone()).into_response();
    };
    let from: usize = from.parse().unwrap_or(0);
    let to = to.parse().unwrap_or(size - 1).min(size - 1);
    if from > to {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    let part = [("content-range", format!("bytes {from}-{to}/{size}"))];
    let data = data.slice(from..=to);
    (StatusCode::PARTIAL_CONTENT, common, part, data).into_response()
}

async fn zeros(Path(size): Path<usize>, headers: HeaderMap) -> Response {
    ranged(&headers, &Bytes::from(vec![0; size]), "application/octet-stream")
}

const SAVED: [(&str, &str); 1] = [("content-disposition", "attachment; filename=\"zeros.bin\"")];

async fn saved(size: Path<usize>, headers: HeaderMap) -> Response {
    (SAVED, zeros(size, headers).await).into_response()
}

async fn drip(Path(seconds): Path<usize>) -> Response {
    let chunks = futures_util::stream::iter(0..seconds * 10).then(async |_| {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok::<_, std::io::Error>(Bytes::from(vec![0; 10_000]))
    });
    (SAVED, Body::from_stream(chunks)).into_response()
}

async fn video(State(app): Shared, headers: HeaderMap) -> Response {
    ranged(&headers, &app.video, "video/mp4")
}

async fn upload(body: Body) -> Response {
    let mut digest = digest::Context::new(&digest::SHA256);
    let mut size = 0;
    let mut body = body.into_data_stream();
    while let Some(Ok(chunk)) = body.next().await {
        digest.update(&chunk);
        size += chunk.len();
    }
    let hash: String = digest
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Json(json!({ "size": size, "sha256": hash })).into_response()
}

fn api(app: &Arc<App>, over: &'static str) -> Router {
    Router::new()
        .route("/api/zeros/{size}", get(zeros))
        .route("/api/saved/{size}", get(saved))
        .route("/api/drip/{seconds}", get(drip))
        .route("/api/video.mp4", get(video))
        .route("/api/upload", post(upload))
        .route("/api/nothing", post(async || StatusCode::NO_CONTENT))
        .route(
            "/api/slow",
            get(async || {
                tokio::time::sleep(Duration::from_secs(2)).await;
                "slow"
            }),
        )
        .with_state(app.clone())
        .layer(axum::middleware::from_fn(
            async |Extension(over): Extension<Direction>, request: Request, next: axum::middleware::Next| {
                if over.0 == "relay" {
                    RELAYED.fetch_add(1, Ordering::Relaxed);
                }
                let mut response = next.run(request).await;
                response
                    .headers_mut()
                    .insert("x-over", over.0.parse().unwrap());
                response
            },
        ))
        .layer(Extension(Direction(over)))
}

async fn offer(State(app): Shared, offer: String) -> Response {
    let direct = api(&app, "direct");
    let handler: Handler = Arc::new(move |request| {
        let direct = direct.clone();
        Box::pin(async move { direct.oneshot(request).await.unwrap() })
    });
    let stun = app.direct.stun.as_deref().unwrap();
    match app.direct.answer(stun, &offer, handler).await {
        Ok(answer) => answer.into_response(),
        Err(error) => error.into_response(),
    }
}

async fn stun(socket: UdpSocket) {
    let mut buffer = [0; 512];
    while let Ok((count, SocketAddr::V4(from))) = socket.recv_from(&mut buffer).await {
        if count < 20 || buffer[..2] != [0, 1] {
            continue;
        }
        let mut reply = vec![1, 1, 0, 12];
        reply.extend(&buffer[4..20]);
        reply.extend([0, 0x20, 0, 8, 0, 1]);
        let port = from.port().to_be_bytes();
        reply.extend(port.iter().zip(&buffer[4..6]).map(|(a, b)| a ^ b));
        let ip = from.ip().octets();
        reply.extend(ip.iter().zip(&buffer[4..8]).map(|(a, b)| a ^ b));
        let _ = socket.send_to(&reply, from).await;
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let video = std::env::args().nth(1).map(PathBuf::from);
    let outward = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    outward.connect("192.0.2.1:9").await.unwrap();
    let ip = outward.local_addr().unwrap().ip();
    let socket = UdpSocket::bind((ip, 0)).await.unwrap();
    let at = socket.local_addr().unwrap().to_string();
    tokio::spawn(stun(socket));
    let at = std::env::var("STUN").unwrap_or(at);
    let app = Arc::new(App {
        direct: Direct::new(Some(at.clone()), None),
        video: video.map_or_else(Bytes::new, |path| std::fs::read(path).unwrap().into()),
    });
    let script = |body: &'static str| {
        get(async move || {
            let headers = [
                ("content-type", "text/javascript"),
                ("service-worker-allowed", "/"),
            ];
            (headers, body)
        })
    };
    let pages = Router::new()
        .route("/", get(async || Html(PAGE)))
        .route("/relayed", get(async || RELAYED.load(Ordering::Relaxed).to_string()))
        .route(direct::SCRIPT, script(direct::SCRIPT_BODY))
        .route(direct::WORKER, script(direct::WORKER_BODY))
        .route(
            direct::OFFER,
            get(async move || Json(json!({ "stun": at }))).post(offer),
        )
        .with_state(app.clone())
        .merge(api(&app, "relay"));
    let port = std::env::var("PORT").map_or(4190, |port| port.parse().unwrap());
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    println!("http://localhost:{port}");
    axum::serve(listener, pages).await.unwrap();
}
