use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, atomic::AtomicUsize},
    time::{Duration, Instant},
};

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::Response,
};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use innos::{
    error::{AppError, Result},
    roles::{Caller, Permission},
};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

use crate::{
    exec::{EOF, FIRST_WORD, Operator, PING, SILENT_FOR, say_goodbye},
    mesh::Io,
    node::Node,
};

const OPENS_IN: Duration = Duration::from_secs(crate::wake::WITHIN.as_secs() + 10);
/// A browser opens dozens of connections, and one line in the audit log says enough.
const SAME_VISIT: Duration = Duration::from_secs(10 * 60);
const CHUNK: usize = 32 * 1024;

static TURN: AtomicUsize = AtomicUsize::new(0);
static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

type Visit = (String, String, u16);

#[derive(Default)]
struct Seen(HashMap<Visit, Instant>);

impl Seen {
    fn is_new(&mut self, visit: Visit, now: Instant) -> bool {
        self.0.retain(|_, last| now.duration_since(*last) < SAME_VISIT);
        self.0.insert(visit, now).is_none()
    }
}

#[derive(Deserialize)]
struct Wanted {
    service: String,
    port: u16,
}

/// Carries one connection between someone's own computer and a service, wherever it runs.
pub async fn socket(
    State(state): State<Node>,
    Operator(who): Operator,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade.on_upgrade(async move |socket| {
        let (mut sink, mut stream) = socket.split();
        let code = match begin(&state, &who, &mut stream).await {
            Ok(service) => {
                if sink.send(Message::text(json!({ "open": true }).to_string())).await.is_ok() {
                    let _ = carry(service, &mut sink, &mut stream).await;
                }
                say_goodbye(&mut sink, &mut stream).await;
                return;
            }
            Err(AppError::Api(_, code)) => code,
            Err(error) => {
                tracing::debug!(%error, "opening a connection to a service");
                "port_unanswered"
            }
        };
        let _ = sink.send(Message::text(json!({ "error": code }).to_string())).await;
        say_goodbye(&mut sink, &mut stream).await;
    })
}

async fn begin(state: &Node, who: &Caller, stream: &mut SplitStream<WebSocket>) -> Result<Box<dyn Io>> {
    let invalid = || AppError::Api(StatusCode::BAD_REQUEST, "invalid_port");
    let Ok(Some(Ok(Message::Text(text)))) = timeout(FIRST_WORD, stream.next()).await else {
        return Err(invalid());
    };
    let Wanted { service, port } = serde_json::from_str(&text).map_err(|_| invalid())?;
    if port == 0 || !crate::services::valid_name(&service) {
        return Err(invalid());
    }
    crate::api::scope::require(state, who, Permission::Exec, &service).await?;
    let opened = timeout(OPENS_IN, crate::mesh::open(state, &service, port, &TURN, true)).await;
    let opened = opened.map_err(|_| AppError::internal(format!("{service} didn't answer in time")))??;
    let visit = (who.user.id.clone(), service.clone(), port);
    let new = SEEN.lock().unwrap().is_new(visit, Instant::now());
    if new {
        tracing::info!(person = who.user.username, service, port, "opened a connection to a service");
        let what = format!("port {port} of {service}");
        crate::audit::did(state.auth.store(), &who.user, "Forwarded a port", what).await;
    }
    Ok(opened)
}

async fn carry(
    service: Box<dyn Io>,
    sink: &mut SplitSink<WebSocket, Message>,
    stream: &mut SplitStream<WebSocket>,
) -> std::result::Result<(), ()> {
    let (mut output, mut input) = tokio::io::split(service);
    let down = async {
        let mut ping = tokio::time::interval(PING);
        let mut buffer = vec![0; CHUNK];
        loop {
            let message = tokio::select! {
                read = output.read(&mut buffer) => match read.map_err(drop)? {
                    0 => return sink.send(Message::text(EOF)).await.map_err(drop),
                    n => Message::Binary(buffer[..n].to_vec().into()),
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            sink.send(message).await.map_err(drop)?;
        }
    };
    let up = async {
        while let Ok(Some(Ok(message))) = timeout(SILENT_FOR, stream.next()).await {
            match message {
                Message::Binary(data) => input.write_all(&data).await.map_err(drop)?,
                Message::Text(text) if text.as_str() == EOF => {
                    return input.shutdown().await.map_err(drop);
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Err(())
    };
    tokio::try_join!(down, up).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_connections_are_one_visit() {
        let mut seen = Seen::default();
        let visit = |port| ("ada".to_owned(), "api".to_owned(), port);
        let start = Instant::now();
        assert!(seen.is_new(visit(80), start));
        assert!(!seen.is_new(visit(80), start + SAME_VISIT / 2));
        assert!(seen.is_new(visit(81), start + SAME_VISIT / 2));
        assert!(!seen.is_new(visit(80), start + SAME_VISIT));
        assert!(seen.is_new(visit(80), start + SAME_VISIT * 2));
        assert_eq!(seen.0.len(), 1);
    }
}
