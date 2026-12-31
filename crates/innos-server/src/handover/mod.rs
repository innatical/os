//! Keeps connections between services open while innos restarts. Nothing goes through them until the next innos has
//! checked that they may go on, so a database is never written to without a lease.

use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, TcpListener as StdListener, TcpStream as StdStream},
    os::fd::{AsFd, OwnedFd},
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::watch,
    time::{sleep, timeout},
};

mod flow;
mod link;
#[cfg(target_os = "linux")]
mod systemd;

pub use flow::{Flow, both_ways};
pub use link::{Link, Records};

use crate::{
    lease::{Guarded, Leases},
    mesh::Io,
    node::Node,
};

const PAUSES_WITHIN: Duration = Duration::from_secs(1);
#[cfg(target_os = "linux")]
const STOPS_WITHIN: Duration = Duration::from_secs(2);
const RESUMES_WITHIN: Duration = Duration::from_secs(15);
const ASK_AGAIN: Duration = Duration::from_millis(100);
/// systemd puts a name for each in one environment variable, which can't be longer than 128 KB.
const MOST: usize = 16_000;

pub struct Carrying {
    pub caller: Box<dyn Io>,
    pub upstream: Box<dyn Io>,
    pub there: Flow,
    pub back: Flow,
}

impl Carrying {
    pub fn new(caller: Box<dyn Io>, upstream: Box<dyn Io>) -> Self {
        Self { caller, upstream, there: Flow::default(), back: Flow::default() }
    }

    pub async fn carry(&mut self) -> io::Result<()> {
        both_ways(&mut self.caller, &mut self.upstream, &mut self.there, &mut self.back).await
    }
}

/// A connection to a copy on this server that stops taking writes when the lease lapses.
pub struct Local {
    guarded: Guarded<TcpStream>,
    socket: OwnedFd,
}

impl Local {
    pub fn new(leases: &Leases, service: &str, socket: TcpStream) -> io::Result<Self> {
        let same = socket.as_fd().try_clone_to_owned()?;
        Ok(Self { guarded: leases.guard(service, socket), socket: same })
    }
}

impl AsyncRead for Local {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.guarded).poll_read(cx, buf)
    }
}

impl AsyncWrite for Local {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.guarded).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.guarded).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.guarded).poll_shutdown(cx)
    }
}

#[derive(Serialize, Deserialize)]
struct End {
    inode: u64,
    encrypted: Option<link::Saved>,
}

#[derive(Serialize, Deserialize)]
struct Kept {
    service: String,
    reads: bool,
    caller: End,
    upstream: End,
    there: Flow,
    back: Flow,
}

#[derive(Default, Serialize, Deserialize)]
struct Everything {
    connections: Vec<Kept>,
    listeners: Vec<(SocketAddr, u64)>,
}

#[derive(Default)]
struct Held {
    fds: Vec<OwnedFd>,
    all: Everything,
}

pub struct Handover {
    stopping: watch::Sender<bool>,
    held: Mutex<Held>,
    came: Mutex<(HashMap<u64, OwnedFd>, Everything)>,
}

impl Default for Handover {
    fn default() -> Self {
        Self {
            stopping: watch::Sender::new(false),
            held: Mutex::default(),
            came: Mutex::default(),
        }
    }
}

fn inode(fd: &OwnedFd) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::File::from(fd.try_clone()?).metadata()?.ino())
}

fn give_up(io: Box<dyn Io>) -> Option<(OwnedFd, Option<link::Saved>)> {
    let any = match io.into_any().downcast::<TcpStream>() {
        Ok(socket) => return Some((socket.into_std().ok()?.into(), None)),
        Err(any) => any,
    };
    let any = match any.downcast::<Local>() {
        Ok(local) => return Some((local.socket, None)),
        Err(any) => any,
    };
    let any = match any.downcast::<Link>() {
        Ok(link) => return link.save().map(|(socket, saved)| (socket, Some(saved))),
        Err(any) => any,
    };
    give_up(*any.downcast::<Box<dyn Io>>().ok()?)
}

/// Every one of these has to end before what's held can be given away.
pub struct Stopping(watch::Receiver<bool>);

impl Stopping {
    pub async fn wait(&mut self) {
        if self.0.wait_for(|stopping| *stopping).await.is_err() {
            std::future::pending().await
        }
    }
}

impl Handover {
    pub fn stopping(&self) -> Stopping {
        Stopping(self.stopping.subscribe())
    }

    pub fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    pub async fn hold(&self, service: &str, reads: bool, mut carrying: Carrying) {
        let flushed = timeout(PAUSES_WITHIN, async {
            carrying.caller.flush().await?;
            carrying.upstream.flush().await
        });
        if !matches!(flushed.await, Ok(Ok(()))) {
            return;
        }
        carrying.there.pause();
        carrying.back.pause();
        let (Some(caller), Some(upstream)) = (give_up(carrying.caller), give_up(carrying.upstream)) else {
            tracing::debug!(service, "a connection that can't be kept over a restart");
            return;
        };
        let mut held = self.held.lock().unwrap();
        let (Ok(from), Ok(to), true) = (inode(&caller.0), inode(&upstream.0), held.fds.len() + 2 < MOST) else {
            return;
        };
        held.fds.extend([caller.0, upstream.0]);
        held.all.connections.push(Kept {
            service: service.to_owned(),
            reads,
            caller: End { inode: from, encrypted: caller.1 },
            upstream: End { inode: to, encrypted: upstream.1 },
            there: carrying.there,
            back: carrying.back,
        });
    }

    /// New connections wait in the listener until the next innos accepts them.
    pub fn hold_listener(&self, listener: TcpListener) {
        let held = (|| {
            let at = listener.local_addr()?;
            let listener: OwnedFd = listener.into_std()?.into();
            io::Result::Ok((at, inode(&listener)?, listener))
        })();
        let mut all = self.held.lock().unwrap();
        if let Ok((at, inode, listener)) = held
            && all.fds.len() + 1 < MOST
        {
            all.fds.push(listener);
            all.all.listeners.push((at, inode));
        }
    }

    pub fn listener(&self, at: SocketAddr) -> Option<TcpListener> {
        let mut came = self.came.lock().unwrap();
        let found = came.1.listeners.iter().position(|(on, _)| *on == at)?;
        let (_, inode) = came.1.listeners.swap_remove(found);
        let listener = StdListener::from(came.0.remove(&inode)?);
        listener.set_nonblocking(true).ok()?;
        TcpListener::from_std(listener).ok()
    }

    pub fn forget_listeners(&self) {
        let mut came = self.came.lock().unwrap();
        for (_, inode) in std::mem::take(&mut came.1.listeners) {
            came.0.remove(&inode);
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn take_over(&self) {}

    #[cfg(not(target_os = "linux"))]
    pub async fn hand_over(&self) {}

    /// Has to run before anything starts another program, which would get these connections too.
    #[cfg(target_os = "linux")]
    pub fn take_over(&self) {
        use std::io::{Read, Seek};
        let mut fds = HashMap::new();
        let mut all = None;
        for fd in systemd::take() {
            let Ok(number) = inode(&fd) else { continue };
            let mut file = std::fs::File::from(fd);
            if file.metadata().is_ok_and(|about| about.is_file()) {
                let mut text = Vec::new();
                let read = file.rewind().and_then(|()| file.read_to_end(&mut text));
                all = read.ok().and_then(|_| serde_json::from_slice::<Everything>(&text).ok());
            } else {
                fds.insert(number, file.into());
            }
        }
        let Some(all) = all else { return };
        *self.came.lock().unwrap() = (fds, all);
    }

    #[cfg(target_os = "linux")]
    pub async fn hand_over(&self) {
        use std::io::Write;
        if !systemd::keeps() {
            return;
        }
        self.stopping.send_replace(true);
        if timeout(STOPS_WITHIN, self.stopping.closed()).await.is_err() {
            tracing::warn!("some connections between services couldn't be paused in time");
        }
        let held = std::mem::take(&mut *self.held.lock().unwrap());
        let given = serde_json::to_vec(&held.all).map_err(io::Error::from).and_then(|text| {
            let mut file = std::fs::File::from(systemd::memory()?);
            file.write_all(&text)?;
            let file = OwnedFd::from(file);
            let fds: Vec<_> = held.fds.iter().chain([&file]).map(AsFd::as_fd).collect();
            systemd::give(&fds)
        });
        match given {
            Ok(()) => tracing::info!(connections = held.all.connections.len(), "left connections between services with systemd"),
            Err(error) => tracing::warn!(%error, "keeping connections between services over a restart"),
        }
    }
}

struct Back {
    carrying: Carrying,
    service: String,
    reads: bool,
    /// The other server it goes to, or none if the copy is on this one.
    server: Option<u64>,
}

fn open(fds: &mut HashMap<u64, OwnedFd>, end: End) -> Option<Box<dyn Io>> {
    let socket = StdStream::from(fds.remove(&end.inode)?);
    socket.set_nonblocking(true).ok()?;
    let socket = TcpStream::from_std(socket).ok()?;
    Some(match end.encrypted {
        Some(saved) => Box::new(Link::resume(socket, saved)?),
        None => Box::new(socket),
    })
}

fn bring_back(leases: &Leases, fds: &mut HashMap<u64, OwnedFd>, kept: Kept) -> Option<Back> {
    let server = match &kept.upstream.encrypted {
        Some(saved) => Some(saved.server?),
        None => None,
    };
    let caller = open(fds, kept.caller)?;
    let mut upstream = open(fds, kept.upstream)?;
    if server.is_none() && !kept.reads {
        let socket = *upstream.into_any().downcast::<TcpStream>().ok()?;
        upstream = Box::new(Local::new(leases, &kept.service, socket).ok()?);
    }
    Some(Back {
        carrying: Carrying { caller, upstream, there: kept.there, back: kept.back },
        service: kept.service,
        reads: kept.reads,
        server,
    })
}

pub fn resume(node: &Node) {
    let handover = &node.services.handover;
    let mut came = handover.came.lock().unwrap();
    let connections = std::mem::take(&mut came.1.connections);
    if !connections.is_empty() {
        tracing::info!(connections = connections.len(), "taking over connections between services");
    }
    for kept in connections {
        let Some(back) = bring_back(&node.services.leases, &mut came.0, kept) else {
            continue;
        };
        tokio::spawn(go_on(node.clone(), back));
    }
}

async fn go_on(node: Node, back: Back) {
    let Back { carrying, service, reads, server } = back;
    let services = &node.services;
    let key = match reads {
        true => crate::services::reads(&service),
        false => service.clone(),
    };
    let allowed = timeout(RESUMES_WITHIN, async {
        loop {
            let round = services.round(&key);
            if may_go_on(&node, &service, reads, server, round).await {
                return round;
            }
            sleep(ASK_AGAIN).await;
        }
    });
    let Ok(round) = allowed.await else {
        tracing::info!(service, "closed a connection that may not go on after the restart");
        return;
    };
    let carried = match reads && server.is_none() {
        true => crate::mesh::carry_reads(&node.cluster, services, &service, round, carrying).await,
        false => services.carry(&service, reads, round, carrying).await,
    };
    if let Err(error) = carried {
        tracing::debug!(%error, service, "a connection that went on after a restart");
    }
}

async fn may_go_on(node: &Node, service: &str, reads: bool, server: Option<u64>, round: Option<u64>) -> bool {
    let leases = &node.services.leases;
    if !node.cluster.in_cluster() {
        return leases.ready().await;
    }
    let (Some(me), Some(state)) = (node.cluster.me().await, node.cluster.deploy_state().await) else {
        return false;
    };
    if reads {
        return server.is_some() || crate::mesh::may_read(&node.cluster, &node.services, service).await;
    }
    let Some(writer) = state.writers.get(service) else {
        return leases.ready().await;
    };
    if writer.server != server.unwrap_or(me) {
        return false;
    }
    if server.is_some() {
        // The first check after a start cuts off every database that is written to on another server.
        return round.is_some();
    }
    let shared = state.placed.get(service).is_some_and(|on| on.len() > 1);
    // Right after a start, every database counts as open until the other servers have been heard.
    leases.open(service) && (!shared || leases.leased(service))
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[cfg(target_os = "linux")]
    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (a, b) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
        (a.unwrap(), b.unwrap().0)
    }

    fn passed_on(handover: &Handover) -> (HashMap<u64, OwnedFd>, Everything) {
        let held = std::mem::take(&mut *handover.held.lock().unwrap());
        let all = serde_json::from_str(&serde_json::to_string(&held.all).unwrap()).unwrap();
        (held.fds.into_iter().map(|fd| (inode(&fd).unwrap(), fd)).collect(), all)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_connection_goes_on_in_the_next_process() {
        let ((mut caller, near), (far, mut service)) = (pair().await, pair().await);
        let leases = Leases::default();
        let upstream = Local::new(&leases, "main", far).unwrap();
        let handover = Handover::default();
        handover.hold("main", false, Carrying::new(Box::new(near), Box::new(upstream))).await;
        caller.write_all(b"while it restarts").await.unwrap();
        let (mut fds, mut all) = passed_on(&handover);
        let back = bring_back(&leases, &mut fds, all.connections.pop().unwrap()).unwrap();
        assert!(fds.is_empty() && back.server.is_none());
        let mut carrying = back.carrying;
        assert!(carrying.carry().await.is_err());
        let mut heard = Vec::new();
        drop(carrying);
        let _ = service.read_to_end(&mut heard).await;
        assert!(heard.is_empty(), "nothing may reach a database before there's a lease");
    }

    #[tokio::test]
    async fn new_connections_wait_for_the_next_process() {
        let handover = Handover::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        handover.hold_listener(listener);
        let mut caller = TcpStream::connect(at).await.unwrap();
        caller.write_all(b"hi").await.unwrap();
        let next = Handover::default();
        *next.came.lock().unwrap() = passed_on(&handover);
        let (mut accepted, _) = next.listener(at).unwrap().accept().await.unwrap();
        let mut heard = [0; 2];
        accepted.read_exact(&mut heard).await.unwrap();
        assert_eq!(&heard, b"hi");
        assert!(next.listener(at).is_none());
    }
}
