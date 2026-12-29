use std::{
    collections::HashMap,
    ffi::CString,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{
        FromRequestParts, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, request::Parts},
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use innos::{
    api::{current_user, forbidden, refused},
    auth::LIMITED,
    error::{AppError, Result},
    roles::{Caller, Permission},
    store::User,
};
use serde::{Deserialize, Serialize};
use tokio::{io::unix::AsyncFd, sync::mpsc};

use crate::node::Node;

pub const KEEP_DETACHED: Duration = Duration::from_secs(10 * 60);
const REPLAY: usize = 1 << 20;
const TICKET_LIFE: Duration = Duration::from_secs(30);
const PER_PERSON: usize = 16;
const PROCESS_POLL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct Terminals {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    tickets: Mutex<HashMap<String, (User, Instant)>>,
    keep: Option<Duration>,
}

pub struct Session {
    id: String,
    owner: String,
    account: String,
    started: u64,
    master: AsyncFd<OwnedFd>,
    pid: i32,
    state: Mutex<Shared>,
}

#[derive(Default)]
struct Shared {
    replay: Vec<u8>,
    viewers: Vec<mpsc::UnboundedSender<Event>>,
    detached: u64,
    exited: Option<i32>,
}

#[derive(Clone)]
enum Event {
    Output(Arc<[u8]>),
    Exit(i32),
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Listed {
    pub id: String,
    pub account: String,
    pub started: u64,
    pub attached: bool,
}

#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

impl Terminals {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn keeping(keep: Duration) -> Self {
        Self { keep: Some(keep), ..Self::default() }
    }

    fn keep(&self) -> Duration {
        self.keep.unwrap_or(KEEP_DETACHED)
    }

    pub fn ticket(&self, user: User) -> String {
        let mut bytes = [0u8; 32];
        aws_lc_rs::rand::fill(&mut bytes).expect("system randomness");
        let ticket = URL_SAFE_NO_PAD.encode(bytes);
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, (_, at)| at.elapsed() < TICKET_LIFE);
        tickets.insert(ticket.clone(), (user, Instant::now()));
        ticket
    }

    pub fn redeem(&self, ticket: &str) -> Option<User> {
        let (user, at) = self.tickets.lock().unwrap().remove(ticket)?;
        (at.elapsed() < TICKET_LIFE).then_some(user)
    }

    pub fn list(&self, user: &User) -> Vec<Listed> {
        let mut listed: Vec<Listed> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.owner == user.id)
            .map(|s| Listed {
                id: s.id.clone(),
                account: s.account.clone(),
                started: s.started,
                attached: !s.state.lock().unwrap().viewers.is_empty(),
            })
            .collect();
        listed.sort_by(|a, b| a.started.cmp(&b.started).then(a.id.cmp(&b.id)));
        listed
    }

    fn get(&self, user: &User, id: &str) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .filter(|s| s.owner == user.id)
            .cloned()
            .ok_or(AppError::Api(StatusCode::NOT_FOUND, "not_found"))
    }

    pub fn open(
        self: &Arc<Self>,
        user: &User,
        account: &innos::accounts::Account,
        runuser: PathBuf,
        size: Size,
    ) -> Result<Listed> {
        if self.list(user).len() >= PER_PERSON {
            return Err(AppError::Api(StatusCode::CONFLICT, "too_many_terminals"));
        }
        let (master, pid) = spawn(&runuser, &account.name, size).map_err(AppError::internal)?;
        let mut id = [0u8; 12];
        aws_lc_rs::rand::fill(&mut id).expect("system randomness");
        let session = Arc::new(Session {
            id: URL_SAFE_NO_PAD.encode(id),
            owner: user.id.clone(),
            account: account.name.clone(),
            started: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            master: unsafe { AsyncFd::register(master) }.map_err(|e| AppError::internal(io::Error::from(e)))?,
            pid,
            state: Mutex::default(),
        });
        self.sessions
            .lock()
            .unwrap()
            .insert(session.id.clone(), session.clone());
        tokio::spawn(pump(self.clone(), session.clone()));
        self.detached(&session, 0);
        Ok(Listed {
            id: session.id.clone(),
            account: session.account.clone(),
            started: session.started,
            attached: false,
        })
    }

    pub fn close(&self, user: &User, id: &str) -> Result<()> {
        let session = self.get(user, id)?;
        session.hang_up();
        self.sessions.lock().unwrap().remove(id);
        Ok(())
    }

    fn detached(self: &Arc<Self>, session: &Arc<Session>, generation: u64) {
        let terminals = Arc::downgrade(self);
        let session = Arc::downgrade(session);
        let keep = self.keep();
        tokio::spawn(async move {
            tokio::time::sleep(keep).await;
            let (Some(terminals), Some(session)) = (terminals.upgrade(), session.upgrade()) else {
                return;
            };
            let idle = {
                let state = session.state.lock().unwrap();
                state.viewers.is_empty() && state.detached == generation
            };
            if idle {
                session.hang_up();
                terminals.sessions.lock().unwrap().remove(&session.id);
            }
        });
    }

    fn attach(&self, session: &Session) -> (Vec<u8>, Option<i32>, mpsc::UnboundedReceiver<Event>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut state = session.state.lock().unwrap();
        state.viewers.push(sender);
        (state.replay.clone(), state.exited, receiver)
    }

    fn detach(self: &Arc<Self>, session: &Arc<Session>) {
        let generation = {
            let mut state = session.state.lock().unwrap();
            state.viewers.retain(|v| !v.is_closed());
            if !state.viewers.is_empty() {
                return;
            }
            state.detached += 1;
            state.detached
        };
        self.detached(session, generation);
    }
}

impl Session {
    fn hang_up(self: &Arc<Self>) {
        unsafe { libc::kill(-self.pid, libc::SIGHUP) };
        let session = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let state = session.state.lock().unwrap();
            if state.exited.is_none() {
                unsafe { libc::kill(-session.pid, libc::SIGKILL) };
            }
        });
    }

    fn resize(&self, size: Size) {
        set_size(self.master.get_ref().as_raw_fd(), size);
    }

    async fn write(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let mut guard = self.master.writable().await?;
            match guard.try_io(|fd| {
                let n = unsafe { libc::write(fd.as_raw_fd(), data.as_ptr().cast(), data.len()) };
                if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
            }) {
                Ok(Ok(n)) => data = &data[n..],
                Ok(Err(error)) => return Err(error),
                Err(_) => continue,
            }
        }
        Ok(())
    }

    async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.master.readable().await?;
            match guard.try_io(|fd| {
                let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
                if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
            }) {
                Ok(result) => return result,
                Err(_) => continue,
            }
        }
    }

    fn process(&self) -> Option<String> {
        let group = unsafe { libc::tcgetpgrp(self.master.get_ref().as_raw_fd()) };
        if group <= 0 {
            return None;
        }
        let comm = std::fs::read_to_string(format!("/proc/{group}/comm")).ok()?;
        Some(comm.trim().to_owned()).filter(|n| !n.is_empty())
    }

    fn publish(&self, data: &[u8]) {
        let mut state = self.state.lock().unwrap();
        keep_tail(&mut state.replay, data);
        let chunk: Arc<[u8]> = data.into();
        state
            .viewers
            .retain(|viewer| viewer.send(Event::Output(chunk.clone())).is_ok());
    }

    fn finish(&self, code: i32) {
        let mut state = self.state.lock().unwrap();
        state.exited = Some(code);
        for viewer in state.viewers.drain(..) {
            let _ = viewer.send(Event::Exit(code));
        }
    }
}

fn keep_tail(replay: &mut Vec<u8>, data: &[u8]) {
    replay.extend_from_slice(data);
    if replay.len() <= REPLAY {
        return;
    }
    let over = replay.len() - REPLAY;
    let cut = replay[over..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(over, |at| over + at + 1);
    replay.drain(..cut);
}

async fn pump(terminals: Arc<Terminals>, session: Arc<Session>) {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match session.read(&mut buffer).await {
            Ok(0) => break,
            Ok(n) => session.publish(&buffer[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let pid = session.pid;
    let code = tokio::task::spawn_blocking(move || {
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) }
    })
    .await
    .unwrap_or(-1);
    session.finish(code);
    terminals.sessions.lock().unwrap().remove(&session.id);
}

fn set_size(fd: RawFd, size: Size) {
    let size = libc::winsize {
        ws_row: size.rows.max(1),
        ws_col: size.cols.max(1),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) };
}

fn spawn(runuser: &std::path::Path, account: &str, size: Size) -> io::Result<(OwnedFd, i32)> {
    let (mut master, mut slave) = (0, 0);
    if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    set_size(master.as_raw_fd(), size);
    unsafe {
        libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    CString::new(account).map_err(|_| io::Error::other("invalid account name"))?;
    let mut command = std::process::Command::new(runuser);
    command
        .arg("-l")
        .arg(account)
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("LANG", std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".into()))
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .current_dir("/")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            let score = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            if score >= 0 {
                libc::write(score, c"0".as_ptr().cast(), 1);
                libc::close(score);
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok((master, child.id() as i32))
}

pub struct Viewer(pub User);

impl FromRequestParts<Node> for Viewer {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &Node) -> Result<Self> {
        let refused = match current_user(parts, &state.core).await {
            Ok(user) => return Ok(Self(user)),
            Err(error) => error,
        };
        let ticket = innos::files::query_values(parts.uri.query().unwrap_or_default(), "ticket")
            .and_then(|t| t.into_iter().next())
            .ok_or(refused)?;
        let user = state
            .terminals
            .redeem(&ticket)
            .ok_or(AppError::Api(StatusCode::UNAUTHORIZED, "unauthenticated"))?;
        match user.role == LIMITED {
            true => Err(forbidden()),
            false => Ok(Self(user)),
        }
    }
}

async fn account_for(state: &Node, user: &User) -> Result<(innos::accounts::Account, PathBuf)> {
    let refused = |code| AppError::Api(StatusCode::FORBIDDEN, code);
    let name = state.core.linux_name(user).await?.ok_or(refused("no_account"))?;
    let accounts = state.core.auth.accounts();
    let account = accounts.find(&name).ok_or(refused("no_account"))?;
    let runuser = accounts
        .program("runuser")
        .ok_or_else(|| AppError::internal("runuser is not installed"))?;
    Ok((account, runuser))
}

pub async fn list(State(state): State<Node>, Viewer(user): Viewer) -> Json<Vec<Listed>> {
    Json(state.terminals.list(&user))
}

pub async fn open(
    State(state): State<Node>,
    Viewer(user): Viewer,
    Json(size): Json<Size>,
) -> Result<Json<Listed>> {
    let (account, runuser) = account_for(&state, &user).await?;
    state.terminals.open(&user, &account, runuser, size).map(Json)
}

pub async fn close(
    State(state): State<Node>,
    Viewer(user): Viewer,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.terminals.close(&user, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct Ticket {
    ticket: String,
}

/// Limited people need one to run commands in a service, which is all a ticket gets them.
pub async fn ticket(State(state): State<Node>, who: Caller) -> Result<Json<Ticket>> {
    if who.user.role == LIMITED && !who.reach.may_somewhere(Permission::Exec) {
        return Err(refused(&who, Permission::Exec));
    }
    Ok(Json(Ticket { ticket: state.terminals.ticket(who.user) }))
}

#[derive(Deserialize)]
pub struct Attach {
    cols: Option<u16>,
    rows: Option<u16>,
}

pub async fn socket(
    State(state): State<Node>,
    Viewer(user): Viewer,
    Path(id): Path<String>,
    Query(attach): Query<Attach>,
    upgrade: WebSocketUpgrade,
) -> Result<Response> {
    let session = state.terminals.get(&user, &id)?;
    if let (Some(cols), Some(rows)) = (attach.cols, attach.rows) {
        session.resize(Size { cols, rows });
    }
    let terminals = state.terminals.clone();
    Ok(upgrade.on_upgrade(move |socket| serve(terminals, session, socket)))
}

async fn serve(terminals: Arc<Terminals>, session: Arc<Session>, socket: WebSocket) {
    let (replay, exited, mut events) = terminals.attach(&session);
    let (mut sink, mut stream) = socket.split();
    let sent = async {
        if !replay.is_empty() {
            sink.send(Message::Binary(replay.into())).await?;
        }
        if let Some(code) = exited {
            return sink.send(Message::Text(format!(r#"{{"exit":{code}}}"#).into())).await;
        }
        let mut poll = tokio::time::interval(PROCESS_POLL);
        let mut process = None;
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(Event::Output(chunk)) => sink.send(Message::Binary(chunk.to_vec().into())).await?,
                    Some(Event::Exit(code)) => {
                        return sink.send(Message::Text(format!(r#"{{"exit":{code}}}"#).into())).await;
                    }
                    None => return Ok(()),
                },
                _ = poll.tick() => {
                    if let Some(name) = session.process()
                        && process.as_ref() != Some(&name)
                    {
                        sink.send(Message::Text(serde_json::json!({ "process": name }).to_string().into())).await?;
                        process = Some(name);
                    }
                }
            }
        }
    };
    let received = async {
        while let Some(Ok(message)) = stream.next().await {
            match message {
                Message::Binary(data) => {
                    if session.write(&data).await.is_err() {
                        break;
                    }
                }
                Message::Text(text) => {
                    if let Ok(size) = serde_json::from_str::<Size>(&text) {
                        session.resize(size);
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = sent => {}
        _ = received => {}
    }
    terminals.detach(&session);
    crate::exec::say_goodbye(&mut sink, &mut stream).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_keeps_the_last_megabyte_from_a_line_start() {
        let mut replay = Vec::new();
        keep_tail(&mut replay, &vec![b'a'; REPLAY - 10]);
        keep_tail(&mut replay, b"bbbbbbbbbbbbbbbbbbbb\ncc");
        assert!(replay.len() <= REPLAY);
        assert_eq!(replay, b"cc");
        let mut replay = Vec::new();
        keep_tail(&mut replay, &vec![b'a'; REPLAY + 5]);
        assert_eq!(replay.len(), REPLAY);
    }

    #[test]
    fn tickets_work_once() {
        let terminals = Terminals::new();
        let user = User { id: "a".into(), username: "a".into(), role: "admin".into() };
        let ticket = terminals.ticket(user.clone());
        assert_eq!(terminals.redeem(&ticket).map(|u| u.id), Some("a".into()));
        assert!(terminals.redeem(&ticket).is_none());
        assert!(terminals.redeem("nope").is_none());
    }
}
