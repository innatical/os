use std::{convert::Infallible, io, pin::pin, time::Duration};

use axum::{
    body::Body,
    http::{HeaderValue, Request, header},
};
use futures_util::{SinkExt, Stream, StreamExt, future::BoxFuture};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::time::timeout;
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{
        Error, Message,
        handshake::client::generate_key,
        protocol::WebSocketConfig,
    },
};

use super::Handler;

const PIPE: usize = 256 * 1024;
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const GOODBYE: Duration = Duration::from_secs(2);
const LAST: u8 = 1;
const TEXT: u8 = 2;

pub enum Sent {
    Notice(Value),
    Part(Bytes),
}

fn parts(kind: u8, message: &[u8], size: usize) -> Vec<Bytes> {
    let count = message.len().div_ceil(size - 1).max(1);
    let mut chunks = message.chunks(size - 1);
    (1..=count)
        .map(|at| {
            let chunk = chunks.next().unwrap_or_default();
            let mut part = Vec::with_capacity(chunk.len() + 1);
            part.push(kind | if at == count { LAST } else { 0 });
            part.extend_from_slice(chunk);
            part.into()
        })
        .collect()
}

/// Opens a WebSocket through the same handler as every other request, so it's checked the same way.
pub async fn run(
    handler: Handler,
    request: Request<Body>,
    incoming: impl Stream<Item = io::Result<Bytes>>,
    size: usize,
    send: impl Fn(Sent) -> BoxFuture<'static, bool>,
) {
    let (near, far) = tokio::io::duplex(PIPE);
    let service = service_fn(move |request: Request<Incoming>| {
        let reply = handler(request.map(Body::new));
        async move { Ok::<_, Infallible>(reply.await) }
    });
    tokio::spawn(async move {
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(far), service)
            .with_upgrades()
            .await;
    });

    let (mut head, _) = request.into_parts();
    let path = head.uri.path_and_query().map_or("/", |path| path.as_str());
    let Ok(uri) = format!("ws://direct{path}").parse() else {
        send(Sent::Notice(json!({ "refused": 400 }))).await;
        return;
    };
    head.uri = uri;
    let key = generate_key();
    for (name, value) in [
        (header::HOST, "direct"),
        (header::CONNECTION, "upgrade"),
        (header::UPGRADE, "websocket"),
        (header::SEC_WEBSOCKET_VERSION, "13"),
        (header::SEC_WEBSOCKET_KEY, key.as_str()),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            head.headers.insert(name, value);
        }
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let request = Request::from_parts(head, ());
    let (socket, reply) = match client_async_with_config(request, near, Some(config)).await {
        Ok(opened) => opened,
        Err(error) => {
            let status = match error {
                Error::Http(reply) => reply.status().as_u16(),
                _ => 502,
            };
            send(Sent::Notice(json!({ "refused": status }))).await;
            return;
        }
    };
    let protocol = reply
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !send(Sent::Notice(json!({ "opened": protocol }))).await {
        return;
    }

    let (mut out, mut messages) = socket.split();
    let up = async {
        let mut incoming = pin!(incoming);
        let mut message = Vec::new();
        while let Some(Ok(part)) = incoming.next().await {
            let Some((kind, part)) = part.split_first() else {
                break;
            };
            if message.len() + part.len() > MAX_MESSAGE {
                break;
            }
            message.extend_from_slice(part);
            if kind & LAST == 0 {
                continue;
            }
            let whole = std::mem::take(&mut message);
            let whole = if kind & TEXT == 0 {
                Message::Binary(whole.into())
            } else {
                match String::from_utf8(whole) {
                    Ok(text) => Message::Text(text.into()),
                    Err(_) => break,
                }
            };
            if out.send(whole).await.is_err() {
                return;
            }
        }
        let _ = timeout(GOODBYE, out.close()).await;
        tokio::time::sleep(GOODBYE).await;
    };
    let down = async {
        let mut closed = json!({ "code": 1006, "reason": "" });
        while let Some(Ok(message)) = messages.next().await {
            let (kind, message) = match message {
                Message::Text(text) => (TEXT, Bytes::from(text)),
                Message::Binary(bytes) => (0, bytes),
                Message::Close(frame) => {
                    closed = frame.map_or_else(
                        || json!({ "code": 1005, "reason": "" }),
                        |f| json!({ "code": u16::from(f.code), "reason": f.reason.as_str() }),
                    );
                    continue;
                }
                _ => continue,
            };
            for part in parts(kind, &message, size) {
                if !send(Sent::Part(part)).await {
                    return;
                }
            }
        }
        send(Sent::Notice(json!({ "closed": closed }))).await;
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::ws::{WebSocket, WebSocketUpgrade},
        http::{StatusCode, Uri},
        response::IntoResponse,
        routing::any,
    };
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use tower::ServiceExt;

    async fn echo(mut socket: WebSocket) {
        while let Some(Ok(message)) = socket.recv().await {
            if socket.send(message).await.is_err() {
                return;
            }
        }
    }

    fn opened(path: &str) -> (mpsc::UnboundedSender<Bytes>, mpsc::UnboundedReceiver<Sent>) {
        let service = Router::new().fallback(any(async |uri: Uri, upgrade: WebSocketUpgrade| {
            if uri.path() != "/echo" {
                return StatusCode::NOT_FOUND.into_response();
            }
            upgrade.protocols(["binary"]).on_upgrade(echo)
        }));
        let handler: Handler = Arc::new(move |request| {
            let reply = service.clone().oneshot(request);
            Box::pin(async move { reply.await.unwrap() })
        });
        let request = Request::builder()
            .uri(path)
            .header("sec-websocket-protocol", "binary")
            .body(Body::empty())
            .unwrap();
        let (up, incoming) = mpsc::unbounded_channel();
        let (down, sent) = mpsc::unbounded_channel();
        let incoming = futures_util::stream::unfold(incoming, async |mut incoming| {
            Some((Ok(incoming.recv().await?), incoming))
        });
        let send = move |message| {
            let sent = down.send(message).is_ok();
            Box::pin(async move { sent }) as BoxFuture<'static, bool>
        };
        tokio::spawn(run(handler, request, incoming, 4, send));
        (up, sent)
    }

    async fn notice(sent: &mut mpsc::UnboundedReceiver<Sent>) -> Value {
        match sent.recv().await {
            Some(Sent::Notice(notice)) => notice,
            Some(Sent::Part(part)) => panic!("{part:?}"),
            None => Value::Null,
        }
    }

    #[tokio::test]
    async fn carries_messages_both_ways_and_says_goodbye() {
        let (up, mut sent) = opened("/echo");
        assert_eq!(notice(&mut sent).await, json!({ "opened": "binary" }));
        for message in [&[TEXT, b'h', b'e', b'l'][..], &[TEXT | LAST, b'l', b'o'], &[LAST, 0, 255]] {
            up.send(Bytes::copy_from_slice(message)).unwrap();
        }
        for part in [&[TEXT, b'h', b'e', b'l'][..], &[TEXT | LAST, b'l', b'o'], &[LAST, 0, 255]] {
            let Some(Sent::Part(found)) = sent.recv().await else {
                panic!("expected a part");
            };
            assert_eq!(found, part);
        }
        drop(up);
        assert!(notice(&mut sent).await["closed"].is_object());
    }

    #[tokio::test]
    async fn says_when_a_service_refuses() {
        let (_up, mut sent) = opened("/elsewhere");
        assert_eq!(notice(&mut sent).await, json!({ "refused": 404 }));
    }

    #[test]
    fn splits_messages_and_marks_the_last_part() {
        let split = |message: &[u8]| parts(TEXT, message, 4);
        assert_eq!(split(b""), [&[TEXT | LAST][..]]);
        assert_eq!(split(b"abc"), [&[TEXT | LAST, b'a', b'b', b'c'][..]]);
        assert_eq!(
            split(b"abcd"),
            [&[TEXT, b'a', b'b', b'c'][..], &[TEXT | LAST, b'd'][..]]
        );
    }
}
