use std::{path::Path, time::Duration};

use axum::{
    extract::{
        FromRequestParts, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, request::Parts},
    response::Response,
};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use innos::{
    api::{Forwarded, refused},
    error::{AppError, Result},
    roles::{Caller, Permission},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::{Instant, timeout},
};

use crate::{node::Node, terminal::Size};

pub(crate) const FIRST_WORD: Duration = Duration::from_secs(10);
const ANSWER: Duration = Duration::from_secs(30);
pub(crate) const PING: Duration = Duration::from_secs(20);
pub(crate) const SILENT_FOR: Duration = Duration::from_secs(60);
pub(crate) const EOF: &str = r#"{"eof":true}"#;
const HANG_UP: Duration = Duration::from_secs(5);
const CHUNK: usize = 32 * 1024;
const STDOUT: u8 = 1;
pub(crate) const STDERR: u8 = 2;

pub(crate) type Attached = TokioIo<hyper::upgrade::Upgraded>;

/// Someone's one-time ticket. A cookie alone would let another website open a session.
pub struct Operator(pub(crate) Caller);

impl FromRequestParts<Node> for Operator {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let user = match parts.extensions.get::<Forwarded>() {
            Some(Forwarded(user)) => user.clone(),
            None => innos::files::query_values(parts.uri.query().unwrap_or_default(), "ticket")
                .and_then(|tickets| tickets.into_iter().next())
                .and_then(|ticket| state.terminals.redeem(&ticket))
                .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?,
        };
        let who = Caller {
            reach: crate::roles::reach(state.auth.store(), &user).await?,
            by: user.username.clone(),
            user,
        };
        match who.reach.may_somewhere(Permission::Exec) {
            true => Ok(Self(who)),
            false => Err(refused(&who, Permission::Exec)),
        }
    }
}

#[derive(Deserialize)]
struct Wanted {
    service: String,
    container: String,
    command: Vec<String>,
    #[serde(default)]
    terminal: Option<String>,
    #[serde(default)]
    size: Option<Size>,
}

impl Wanted {
    fn valid(&self) -> bool {
        let terminal = self.terminal.as_ref().is_none_or(|name| {
            (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
        });
        terminal
            && self.command.first().is_some_and(|program| !program.is_empty())
            && self.command.len() <= 1000
            && self.command.iter().all(|part| !part.contains('\0'))
    }
}

pub async fn socket(
    State(state): State<Node>,
    Operator(who): Operator,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade.on_upgrade(move |socket| async move {
        let (mut sink, mut stream) = socket.split();
        let last = match begin(&state, &who, &mut stream).await {
            Ok((session, attached)) => {
                let Some(code) = session.serve(attached, &mut sink, &mut stream).await else {
                    session.hang_up().await;
                    return;
                };
                json!({ "exit": code })
            }
            Err(AppError::Api(_, code)) => json!({ "error": code }),
            Err(error) => {
                tracing::warn!(%error, "opening a session in a container");
                json!({ "error": "docker_unavailable" })
            }
        };
        let _ = sink.send(Message::Text(last.to_string().into())).await;
        say_goodbye(&mut sink, &mut stream).await;
    })
}

/// Reads until the other side closes too. If it's still answering a ping when the connection ends, it can miss the last message.
pub(crate) async fn say_goodbye(sink: &mut SplitSink<WebSocket, Message>, stream: &mut SplitStream<WebSocket>) {
    let _ = timeout(HANG_UP, async {
        if sink.close().await.is_ok() {
            while let Some(Ok(_)) = stream.next().await {}
        }
    })
    .await;
}

struct Session {
    state: Node,
    id: String,
    terminal: bool,
}

async fn begin(
    state: &Node,
    who: &Caller,
    stream: &mut SplitStream<WebSocket>,
) -> Result<(Session, Attached)> {
    let invalid = || AppError::Api(StatusCode::BAD_REQUEST, "invalid_command");
    let Ok(Some(Ok(Message::Text(text)))) = timeout(FIRST_WORD, stream.next()).await else {
        return Err(invalid());
    };
    let wanted: Wanted = serde_json::from_str(&text).map_err(|_| invalid())?;
    if !wanted.valid() {
        return Err(invalid());
    }
    crate::api::scope::require(state, who, Permission::Exec, &wanted.service).await?;
    let running = state.services.copies().await?.into_iter().any(|(service, copy)| {
        service == wanted.service && copy.id == wanted.container && copy.state == "running"
    });
    if !running {
        return Err(AppError::Api(StatusCode::NOT_FOUND, "copy_not_found"));
    }
    let terminal = wanted.terminal.is_some();
    let env: Vec<String> = wanted.terminal.iter().map(|t| format!("TERM={t}")).collect();
    let socket = &state.docker.socket;
    let id = make(socket, &wanted.container, &wanted.command, &env, terminal).await?;
    tracing::info!(
        person = who.user.username,
        service = wanted.service,
        container = wanted.container,
        "opened a session in a container"
    );
    crate::audit::did(
        state.auth.store(),
        &who.user,
        "Ran a command",
        format!("{} in {}", wanted.command[0], wanted.service),
    )
    .await;
    let attached = attach(socket, &id, terminal).await?;
    let session = Session {
        state: state.clone(),
        id,
        terminal,
    };
    if let Some(size) = wanted.size {
        session.resize(size).await;
    }
    Ok((session, attached))
}

impl Session {
    /// Passes everything along until the command ends, or gives None when the person is gone.
    async fn serve(
        &self,
        attached: Attached,
        sink: &mut SplitSink<WebSocket, Message>,
        stream: &mut SplitStream<WebSocket>,
    ) -> Option<i64> {
        let (mut output, mut input) = tokio::io::split(attached);
        let sent = async {
            let mut ping = tokio::time::interval(PING);
            let (chunks, mut ready) = tokio::sync::mpsc::channel(4);
            let read = async move {
                while let Some(chunk) = next_chunk(&mut output, self.terminal).await {
                    if chunks.send(chunk).await.is_err() {
                        break;
                    }
                }
            };
            let write = async move {
                loop {
                    let message = tokio::select! {
                        chunk = ready.recv() => match chunk {
                            Some(chunk) => Message::Binary(chunk.into()),
                            None => return true,
                        },
                        _ = ping.tick() => Message::Ping(Bytes::new()),
                    };
                    if sink.send(message).await.is_err() {
                        return false;
                    }
                }
            };
            tokio::pin!(read, write);
            tokio::select! {
                finished = &mut write => finished,
                () = &mut read => write.await,
            }
        };
        let received = async {
            let mut open = true;
            while let Ok(Some(Ok(message))) = timeout(SILENT_FOR, stream.next()).await {
                match message {
                    Message::Binary(data) if open => open = input.write_all(&data).await.is_ok(),
                    Message::Text(text) if text.as_str() == EOF => {
                        open = false;
                        let _ = input.shutdown().await;
                    }
                    Message::Text(text) => {
                        if let Ok(size) = serde_json::from_str::<Size>(&text) {
                            self.resize(size).await;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        };
        tokio::select! {
            finished = sent => match finished {
                true => Some(self.exit_code().await),
                false => None,
            },
            () = received => None,
        }
    }

    async fn look(&self) -> Result<Value> {
        let path = format!("/exec/{}/json", self.id);
        call(&self.state.docker.socket, Method::GET, &path, None).await
    }

    async fn exit_code(&self) -> i64 {
        let started = Instant::now();
        while started.elapsed() < HANG_UP {
            if let Ok(found) = self.look().await
                && found["Running"] == false
                && let Some(code) = found["ExitCode"].as_i64()
            {
                return code;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        255
    }

    async fn resize(&self, size: Size) {
        if !self.terminal {
            return;
        }
        let (rows, cols) = (size.rows.max(1), size.cols.max(1));
        let path = format!("/exec/{}/resize?h={rows}&w={cols}", self.id);
        if let Err(error) = call(&self.state.docker.socket, Method::POST, &path, None).await {
            tracing::debug!(%error, "resizing a session");
        }
    }

    /// Docker leaves the command running when nobody is attached anymore.
    async fn hang_up(&self) {
        for signal in [libc::SIGHUP, libc::SIGKILL] {
            let Ok(found) = self.look().await else {
                return;
            };
            let pid = found["Pid"].as_i64().and_then(|pid| i32::try_from(pid).ok());
            let Some(pid) = pid.filter(|pid| *pid > 1 && found["Running"] == true) else {
                return;
            };
            unsafe { libc::kill(pid, signal) };
            tokio::time::sleep(HANG_UP).await;
        }
    }
}

/// The next output, after a byte for which stream it's from. Without a terminal, Docker puts a header on each piece.
pub(crate) async fn next_chunk(output: &mut (impl AsyncRead + Unpin), terminal: bool) -> Option<Vec<u8>> {
    if terminal {
        let mut chunk = vec![STDOUT; CHUNK];
        let read = output.read(&mut chunk[1..]).await.ok().filter(|n| *n > 0)?;
        chunk.truncate(read + 1);
        return Some(chunk);
    }
    loop {
        let mut head = [0; 8];
        output.read_exact(&mut head).await.ok()?;
        let length = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        if length == 0 {
            continue;
        }
        let mut chunk = vec![if head[0] == STDERR { STDERR } else { STDOUT }];
        let read = output.take(length.into()).read_to_end(&mut chunk).await.ok()?;
        return (read == length as usize).then_some(chunk);
    }
}

fn failed(error: impl std::fmt::Display) -> AppError {
    crate::failed::docker(error.to_string())
}

async fn send(
    socket: &Path,
    request: Request<Full<Bytes>>,
) -> Result<hyper::Response<hyper::body::Incoming>> {
    let work = async {
        let stream = UnixStream::connect(socket).await.map_err(failed)?;
        let (mut sender, connection) =
            http1::handshake(TokioIo::new(stream)).await.map_err(failed)?;
        tokio::spawn(connection.with_upgrades());
        sender.send_request(request).await.map_err(failed)
    };
    timeout(ANSWER, work).await.map_err(failed)?
}

fn ask(method: Method, path: &str) -> hyper::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "docker")
        .header(header::CONTENT_TYPE, "application/json")
}

async fn call(socket: &Path, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    let request = ask(method, path).body(Full::from(body)).map_err(failed)?;
    let response = send(socket, request).await?;
    let status = response.status();
    let body = timeout(ANSWER, response.into_body().collect())
        .await
        .map_err(failed)?
        .map_err(failed)?
        .to_bytes();
    if !status.is_success() {
        return Err(failed(format!("{path}: {status}")));
    }
    Ok(serde_json::from_slice(&body).unwrap_or_default())
}

pub(crate) async fn make(
    socket: &Path,
    container: &str,
    command: &[String],
    env: &[String],
    terminal: bool,
) -> Result<String> {
    let wanted = json!({
        "AttachStdin": true,
        "AttachStdout": true,
        "AttachStderr": true,
        "Tty": terminal,
        "Env": env,
        "Cmd": command,
    });
    let made = call(socket, Method::POST, &format!("/containers/{container}/exec"), Some(wanted)).await?;
    let id = made["Id"].as_str().ok_or_else(|| failed("no session was made"))?;
    Ok(id.to_owned())
}

pub(crate) async fn attach(socket: &Path, id: &str, terminal: bool) -> Result<Attached> {
    let body = json!({ "Detach": false, "Tty": terminal }).to_string();
    let path = format!("/exec/{id}/start");
    let request = ask(Method::POST, &path)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "tcp")
        .body(Full::from(body))
        .map_err(failed)?;
    let response = send(socket, request).await?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(failed(format!("{path}: {}", response.status())));
    }
    let attached = timeout(ANSWER, hyper::upgrade::on(response))
        .await
        .map_err(failed)?
        .map_err(failed)?;
    Ok(TokioIo::new(attached))
}

/// Runs a command without input and gives back its exit code, output and errors.
pub(crate) async fn output(socket: &Path, container: &str, command: &[&str]) -> Result<(i64, Vec<u8>, Vec<u8>)> {
    let wanted = json!({ "AttachStdout": true, "AttachStderr": true, "Cmd": command });
    let made = call(socket, Method::POST, &format!("/containers/{container}/exec"), Some(wanted)).await?;
    let id = made["Id"].as_str().ok_or_else(|| failed("no session was made"))?;
    let (out, errors) = split(&mut attach(socket, id, false).await?).await.map_err(failed)?;
    let started = Instant::now();
    while started.elapsed() < HANG_UP {
        let found = call(socket, Method::GET, &format!("/exec/{id}/json"), None).await?;
        if found["Running"] == false
            && let Some(code) = found["ExitCode"].as_i64()
        {
            return Ok((code, out, errors));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(failed("the command didn't report how it ended"))
}

/// Unlike `next_chunk`, output that's cut off is an error.
async fn split(from: &mut (impl AsyncRead + Unpin)) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    loop {
        let mut head = [0; 8];
        if from.read(&mut head[..1]).await? == 0 {
            return Ok((out, errors));
        }
        from.read_exact(&mut head[1..]).await?;
        let length = u64::from(u32::from_be_bytes([head[4], head[5], head[6], head[7]]));
        let into = if head[0] == STDERR { &mut errors } else { &mut out };
        if (&mut *from).take(length).read_to_end(into).await? as u64 != length {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(pieces: &[(u8, &str)]) -> Vec<u8> {
        let mut framed = Vec::new();
        for (from, text) in pieces {
            framed.extend([*from, 0, 0, 0]);
            framed.extend((text.len() as u32).to_be_bytes());
            framed.extend(text.as_bytes());
        }
        framed
    }

    #[tokio::test]
    async fn output_that_is_cut_off_is_an_error() {
        let whole = framed(&[(1, "a 1\n"), (2, "oops"), (1, ""), (1, "b 2\n")]);
        let (out, errors) = split(&mut &whole[..]).await.unwrap();
        assert_eq!((out.as_slice(), errors.as_slice()), (&b"a 1\nb 2\n"[..], &b"oops"[..]));
        assert!(split(&mut &whole[..whole.len() - 1]).await.is_err());
        assert!(split(&mut &whole[..3]).await.is_err());
        assert_eq!(split(&mut &b""[..]).await.unwrap(), (Vec::new(), Vec::new()));
    }

    #[tokio::test]
    async fn runs_a_command_and_reports_how_it_ended() {
        let socket = std::env::temp_dir().join(format!("innos-exec-{}.sock", uuid::Uuid::new_v4().simple()));
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let docker = tokio::spawn(async move {
            let json = |body: &str| {
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
            };
            let mut started = b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n".to_vec();
            started.extend(framed(&[(1, "out"), (2, "err")]));
            let replies = [
                json(r#"{"Id":"e1"}"#),
                started,
                json(r#"{"Running":true,"ExitCode":null}"#),
                json(r#"{"Running":false,"ExitCode":3}"#),
            ];
            let mut asked = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 4096];
                let read = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..read]).into_owned();
                asked.push(request.lines().next().unwrap_or_default().to_owned());
                stream.write_all(&reply).await.unwrap();
            }
            asked
        });
        let (code, out, errors) = output(&socket, "c1", &["sh", "-c", "true"]).await.unwrap();
        assert_eq!((code, out.as_slice(), errors.as_slice()), (3, &b"out"[..], &b"err"[..]));
        let asked = docker.await.unwrap();
        assert_eq!(asked[0], "POST /containers/c1/exec HTTP/1.1");
        assert_eq!(asked[1], "POST /exec/e1/start HTTP/1.1");
        assert_eq!(asked[3], "GET /exec/e1/json HTTP/1.1");
        std::fs::remove_file(&socket).unwrap();
    }

    #[tokio::test]
    async fn keeps_output_and_errors_apart() {
        let mut framed: Vec<u8> = Vec::new();
        for (from, text) in [(1, "out"), (2, ""), (2, "err")] {
            framed.extend([from, 0, 0, 0, 0, 0, 0, text.len() as u8]);
            framed.extend(text.as_bytes());
        }
        framed.extend([1, 0, 0, 0, 0, 0, 0, 9, b'x']);
        let mut output = &framed[..];
        assert_eq!(next_chunk(&mut output, false).await.unwrap(), b"\x01out");
        assert_eq!(next_chunk(&mut output, false).await.unwrap(), b"\x02err");
        assert!(next_chunk(&mut output, false).await.is_none());
        let mut output = &b"raw"[..];
        assert_eq!(next_chunk(&mut output, true).await.unwrap(), b"\x01raw");
        assert!(next_chunk(&mut output, true).await.is_none());
    }

    #[test]
    fn refuses_odd_commands() {
        let valid = |command: Value, terminal: Value| {
            let text = json!({ "service": "a", "container": "c", "command": command, "terminal": terminal });
            serde_json::from_value::<Wanted>(text).unwrap().valid()
        };
        assert!(valid(json!(["sh", "-c", "echo hi"]), json!("xterm-256color")));
        assert!(valid(json!(["true"]), Value::Null));
        assert!(!valid(json!([]), Value::Null));
        assert!(!valid(json!([""]), Value::Null));
        assert!(!valid(json!(["a\0b"]), Value::Null));
        assert!(!valid(json!(["sh"]), json!("x\nPATH=/tmp")));
    }
}
