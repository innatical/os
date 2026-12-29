use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{HeaderName, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{FutureExt, StreamExt, future::select_all};
use hyper::body::Bytes;
use serde::Deserialize;
use serde_json::{Value, json};
use str0m::{
    Event, IceConnectionState, Input, Output, Rtc,
    channel::{ChannelData, ChannelId},
    net::{Protocol, Receive},
};
use tokio::{
    net::UdpSocket,
    sync::{Notify, mpsc},
    task::JoinHandle,
    time::sleep_until,
};

use super::{
    Handler,
    socket::{self, Sent},
};

const CONTROL: &str = "control";
const MESSAGE: usize = 64 * 1024;
/// How far either side may send past what the other has read.
const WINDOW: u64 = 4 * 1024 * 1024;
const GRANT: u64 = 512 * 1024;
const MAX_CHANNELS: usize = 256;
const MAX_HEAD: usize = 64 * 1024;
const QUEUED: usize = 8;
const PACKETS: usize = 64;
const SETUP: Duration = Duration::from_secs(30);
const LOST: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Head {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: bool,
    #[serde(default)]
    socket: bool,
}

enum Out {
    Text(Value),
    Data(Bytes),
    Close,
}

struct Upload {
    to: mpsc::UnboundedSender<Result<Bytes, std::io::Error>>,
    received: u64,
}

struct Stream {
    out: mpsc::Receiver<Out>,
    out_to: mpsc::Sender<Out>,
    next: Option<Out>,
    sent: u64,
    allowed: u64,
    upload: Option<Upload>,
    read: mpsc::UnboundedReceiver<u64>,
    read_to: Option<mpsc::UnboundedSender<u64>>,
    taken: u64,
    granted: u64,
    task: Option<JoinHandle<()>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Stream {
    fn new() -> Self {
        let (out_to, out) = mpsc::channel(QUEUED);
        let (read_to, read) = mpsc::unbounded_channel();
        Self {
            out,
            out_to,
            next: None,
            sent: 0,
            allowed: WINDOW,
            upload: None,
            read,
            read_to: Some(read_to),
            taken: 0,
            granted: 0,
            task: None,
        }
    }
}

fn request(head: Head, body: Body) -> Option<Request<Body>> {
    let method = Method::from_bytes(head.method.as_bytes()).ok()?;
    let mut request = Request::builder().method(method).uri(head.path);
    for (name, value) in head.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
        request = request.header(name, HeaderValue::from_str(&value).ok()?);
    }
    request.body(body).ok()
}

async fn respond(response: Response, out: mpsc::Sender<Out>, wake: Arc<Notify>) {
    let send = async |message| {
        let sent = out.send(message).await.is_ok();
        wake.notify_one();
        sent
    };
    let (parts, body) = response.into_parts();
    let headers: Vec<_> = parts
        .headers
        .iter()
        .filter_map(|(name, value)| Some((name.as_str(), value.to_str().ok()?)))
        .collect();
    let head = json!({ "status": parts.status.as_u16(), "headers": headers });
    if !send(Out::Text(head)).await {
        return;
    }
    let mut body = body.into_data_stream();
    while let Some(chunk) = body.next().await {
        let Ok(mut chunk) = chunk else {
            send(Out::Text(json!({ "failed": true }))).await;
            return;
        };
        while !chunk.is_empty() {
            let part = chunk.split_to(chunk.len().min(MESSAGE));
            if !send(Out::Data(part)).await {
                return;
            }
        }
    }
    send(Out::Text(json!({ "end": true }))).await;
}

struct Session {
    rtc: Rtc,
    streams: HashMap<ChannelId, Stream>,
    handler: Handler,
    wake: Arc<Notify>,
    lost: Option<Instant>,
}

impl Session {
    fn close(&mut self, id: ChannelId) {
        if self.streams.remove(&id).is_some() {
            self.rtc.direct_api().close_data_channel(id);
        }
    }

    fn start(&mut self, id: ChannelId, head: Head) {
        let Some(stream) = self.streams.get_mut(&id) else {
            return;
        };
        let is_socket = head.socket;
        let body = if head.body || is_socket {
            let (to, from) = mpsc::unbounded_channel::<Result<Bytes, std::io::Error>>();
            stream.upload = Some(Upload { to, received: 0 });
            let (wake, read) = (self.wake.clone(), stream.read_to.take());
            let chunks = futures_util::stream::unfold(
                (from, wake, read),
                async |(mut from, wake, read)| {
                    let chunk = from.recv().await?;
                    if let (Ok(chunk), Some(read)) = (&chunk, &read) {
                        let _ = read.send(chunk.len() as u64);
                        wake.notify_one();
                    }
                    Some((chunk, (from, wake, read)))
                },
            );
            Body::from_stream(chunks)
        } else {
            Body::empty()
        };
        let (handler, out, wake) = (
            self.handler.clone(),
            stream.out_to.clone(),
            self.wake.clone(),
        );
        stream.task = Some(tokio::spawn(async move {
            match request(head, body) {
                Some(request) if is_socket => {
                    let (parts, body) = request.into_parts();
                    let request = Request::from_parts(parts, Body::empty());
                    let incoming = body
                        .into_data_stream()
                        .map(|part| part.map_err(std::io::Error::other));
                    let (sockets, woken) = (out.clone(), wake.clone());
                    let send = move |sent| {
                        let (out, wake) = (sockets.clone(), woken.clone());
                        let message = match sent {
                            Sent::Notice(notice) => Out::Text(notice),
                            Sent::Part(part) => Out::Data(part),
                        };
                        async move {
                            let sent = out.send(message).await.is_ok();
                            wake.notify_one();
                            sent
                        }
                        .boxed()
                    };
                    socket::run(handler, request, incoming, MESSAGE, send).await;
                }
                Some(request) => respond(handler(request).await, out.clone(), wake.clone()).await,
                None => {
                    let refused = StatusCode::BAD_REQUEST.into_response();
                    respond(refused, out.clone(), wake.clone()).await;
                }
            }
            let _ = out.send(Out::Close).await;
            wake.notify_one();
        }));
    }

    fn data(&mut self, message: ChannelData) {
        let Some(stream) = self.streams.get_mut(&message.id) else {
            return;
        };
        if message.binary {
            let size = message.data.len() as u64;
            let accepted = stream.upload.as_mut().is_some_and(|upload| {
                upload.received += size;
                upload.received <= stream.granted + WINDOW
            });
            if !accepted {
                return self.close(message.id);
            }
            if let Some(upload) = &stream.upload {
                let _ = upload.to.send(Ok(message.data.into()));
            }
            return;
        }
        if stream.task.is_none() {
            let head = (message.data.len() <= MAX_HEAD)
                .then(|| serde_json::from_slice::<Head>(&message.data).ok())
                .flatten();
            return match head {
                Some(head) => self.start(message.id, head),
                None => self.close(message.id),
            };
        }
        let Ok(value) = serde_json::from_slice::<Value>(&message.data) else {
            return self.close(message.id);
        };
        if let Some(read) = value["read"].as_u64() {
            stream.allowed = stream.allowed.max(read.saturating_add(WINDOW));
        }
        if value["end"] == true {
            stream.upload = None;
        }
    }

    fn event(&mut self, event: Event) -> Result<(), String> {
        match event {
            Event::ChannelOpen(_, label) if label == CONTROL => {}
            Event::ChannelOpen(id, _) => {
                self.streams.insert(id, Stream::new());
                if self.streams.len() > MAX_CHANNELS {
                    self.close(id);
                }
            }
            Event::ChannelData(message) => self.data(message),
            Event::ChannelClose(id) => {
                if let Some(upload) = self.streams.get_mut(&id).and_then(|s| s.upload.take()) {
                    let gone = std::io::Error::from(std::io::ErrorKind::ConnectionAborted);
                    let _ = upload.to.send(Err(gone));
                }
                self.streams.remove(&id);
            }
            Event::Connected => self.lost = None,
            Event::IceConnectionStateChange(state) => match state {
                IceConnectionState::Disconnected => {
                    self.lost.get_or_insert(Instant::now() + LOST);
                }
                IceConnectionState::Connected | IceConnectionState::Completed => self.lost = None,
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    /// Writes one message per stream at a time, so a download can't hold up everything else.
    fn pump(&mut self) {
        let mut done = Vec::new();
        for (id, stream) in &mut self.streams {
            while let Ok(read) = stream.read.try_recv() {
                stream.taken += read;
            }
            if stream.taken - stream.granted >= GRANT
                && let Some(mut channel) = self.rtc.channel(*id)
            {
                let message = json!({ "read": stream.taken }).to_string();
                match channel.write(false, message.as_bytes()) {
                    Ok(true) => stream.granted = stream.taken,
                    Ok(false) => {}
                    Err(_) => done.push(*id),
                }
            }
        }
        loop {
            let mut wrote = false;
            for (id, stream) in &mut self.streams {
                if stream.next.is_none() {
                    stream.next = stream.out.try_recv().ok();
                }
                let Some(next) = &stream.next else { continue };
                let Some(mut channel) = self.rtc.channel(*id) else {
                    continue;
                };
                let sent = match next {
                    Out::Text(value) => channel.write(false, value.to_string().as_bytes()),
                    Out::Data(data) if stream.sent + data.len() as u64 > stream.allowed => continue,
                    Out::Data(data) => channel.write(true, data),
                    Out::Close if channel.buffered_amount() > 0 => continue,
                    Out::Close => {
                        done.push(*id);
                        stream.next = None;
                        continue;
                    }
                };
                match sent {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => {
                        done.push(*id);
                        stream.next = None;
                        continue;
                    }
                }
                if let Out::Data(data) = next {
                    stream.sent += data.len() as u64;
                }
                stream.next = None;
                wrote = true;
            }
            if !wrote {
                break;
            }
        }
        for id in done {
            self.close(id);
        }
    }

    async fn drain(&mut self, sockets: &[UdpSocket]) -> Result<(Instant, bool), String> {
        let mut events = Vec::new();
        let until = loop {
            match self.rtc.poll_output().map_err(|e| e.to_string())? {
                Output::Timeout(until) => break until,
                Output::Event(event) => events.push(event),
                Output::Transmit(packet) => {
                    let from = sockets
                        .iter()
                        .find(|s| s.local_addr().is_ok_and(|at| at == packet.source));
                    if let Some(socket) = from
                        && let Err(error) =
                            socket.send_to(&packet.contents, packet.destination).await
                    {
                        tracing::trace!(%error, to = %packet.destination, "direct packet");
                    }
                }
            }
        };
        let busy = !events.is_empty();
        for event in events {
            self.event(event)?;
        }
        Ok((until, busy))
    }

    fn receive(&mut self, bytes: &[u8], from: SocketAddr, to: SocketAddr) -> Result<(), String> {
        let now = Instant::now();
        let contents = match bytes.try_into() {
            Ok(contents) => contents,
            Err(error) => {
                tracing::trace!(?error, %from, "unreadable direct packet");
                return Ok(());
            }
        };
        let packet = Receive {
            proto: Protocol::Udp,
            source: from,
            destination: to,
            contents,
        };
        let input = Input::Receive(now, packet);
        if self.rtc.accepts(&input) {
            self.rtc.handle_input(input).map_err(|e| e.to_string())?;
        } else {
            tracing::trace!(?input, "unexpected direct packet");
        }
        Ok(())
    }
}

pub async fn run(rtc: Rtc, sockets: Vec<UdpSocket>, handler: Handler) -> Result<(), String> {
    let mut session = Session {
        rtc,
        streams: HashMap::new(),
        handler,
        wake: Arc::default(),
        lost: Some(Instant::now() + SETUP),
    };
    let mut buffer = vec![0; 2048];
    while session.rtc.is_alive() {
        if session.lost.is_some_and(|at| at <= Instant::now()) {
            session.rtc.disconnect();
            return Ok(());
        }
        session.pump();
        let (until, busy) = session.drain(&sockets).await?;
        if busy {
            continue;
        }
        let until = session.lost.map_or(until, |lost| lost.min(until));
        let wake = session.wake.clone();
        let readable = select_all(sockets.iter().map(|s| Box::pin(s.readable())));
        tokio::select! {
            () = sleep_until(until.into()) => {}
            () = wake.notified() => {}
            (_, which, _) = readable => {
                let socket = &sockets[which];
                let to = socket.local_addr().map_err(|e| e.to_string())?;
                for _ in 0..PACKETS {
                    let Ok((count, from)) = socket.try_recv_from(&mut buffer) else {
                        break;
                    };
                    session.receive(&buffer[..count], from, to)?;
                    session.drain(&sockets).await?;
                }
            }
        }
        let now = Input::Timeout(Instant::now());
        session.rtc.handle_input(now).map_err(|e| e.to_string())?;
    }
    Ok(())
}
