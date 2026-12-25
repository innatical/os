use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use hyper::body::Bytes;
use serde::{Deserialize, Serialize};
use socket2::{Domain, SockRef, Socket, TcpKeepalive, Type};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    sync::{Semaphore, mpsc},
    task::JoinHandle,
    time::sleep,
};

use crate::{
    alerts::{Raise, Severity},
    deploy::{ServiceSpec, Spec},
    mesh::{self, Io},
    node::Node,
    services::Services,
};
use innos::error::Result;

const TAKEN: [u16; 6] = [22, 80, 443, 7180, 8090, 8091];
const MOST: usize = 20;
const VISITORS: usize = 4096;
const WAITING: usize = 128;
const DATAGRAM: usize = 65_535;
const PIPE: usize = 256 * 1024;
const QUIET: Duration = Duration::from_secs(120);
const UNANSWERED: Duration = Duration::from_secs(30);
const CHECKED: Duration = Duration::from_secs(5);
const KEEPALIVE: Duration = Duration::from_secs(60);
const CLOSED_FOR: Duration = Duration::from_secs(30);
const ALERTS: &str = "entry:port:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PublicPort {
    pub port: u16,
    pub to: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub udp: bool,
}

impl fmt::Display for PublicPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.port, if self.udp { "/udp" } else { "" })
    }
}

impl PublicPort {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (ports, udp) = match text.split_once('/') {
            None | Some((_, "tcp")) => (text.trim_end_matches("/tcp"), false),
            Some((ports, "udp")) => (ports, true),
            Some(_) => return None,
        };
        let (port, to) = ports.split_once(':').unwrap_or((ports, ports));
        let number = |text: &str| {
            let digits = text.bytes().all(|b| b.is_ascii_digit());
            text.parse::<u16>().ok().filter(|port| digits && *port > 0)
        };
        Some(Self {
            port: number(port)?,
            to: number(to)?,
            udp,
        })
    }
}

pub fn check(raw: &[String], problem: &mut impl FnMut(&str)) -> Vec<PublicPort> {
    if raw.len() > MOST {
        problem(&format!("Open at most {MOST} public ports."));
    }
    let mut found = BTreeSet::new();
    for text in raw {
        match PublicPort::parse(text) {
            None => problem(&format!(
                "{text} isn't a public port. Write it like \"25565\", \"2222:22\" or \"5353/udp\"."
            )),
            Some(port) if TAKEN.contains(&port.port) => problem(&format!(
                "Port {} is used by the server itself. Use another one, like \"{}:{}\".",
                port.port,
                u32::from(port.port) + 2000,
                port.to
            )),
            Some(port) => {
                found.insert(port);
            }
        }
    }
    found.into_iter().collect()
}

pub fn clashes(services: &BTreeMap<String, ServiceSpec>) -> Vec<(String, String)> {
    let mut claimed: BTreeMap<(u16, bool), &String> = BTreeMap::new();
    let mut found = Vec::new();
    for (name, service) in services {
        for port in &service.public {
            if let Some(other) = claimed.insert((port.port, port.udp), name) {
                let by = if other == name { "listed twice".into() } else { format!("already used by {other}") };
                found.push((name.clone(), format!("The public port {port} is {by}.")));
            }
        }
    }
    found
}

type Target = (String, PublicPort);

struct Opened(JoinHandle<()>);

impl Drop for Opened {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Default)]
pub struct Ports {
    open: BTreeMap<Target, Opened>,
    noted: bool,
}

impl Ports {
    pub async fn tick(&mut self, server: &Node, spec: &Spec, entry: bool) {
        let wanted: BTreeSet<Target> = spec
            .services
            .iter()
            .filter(|_| entry)
            .flat_map(|(name, service)| service.public.iter().map(|port| (name.clone(), *port)))
            .collect();
        self.open.retain(|target, task| wanted.contains(target) && !task.0.is_finished());
        let mut closed = BTreeSet::new();
        for target in wanted {
            if self.open.contains_key(&target) {
                continue;
            }
            match open(server, &target) {
                Ok(task) => {
                    self.open.insert(target, Opened(task));
                }
                Err(error) => {
                    let key = format!("{ALERTS}{}", target.1);
                    note(server, &key, &target, error.kind()).await;
                    closed.insert(key);
                }
            }
        }
        if self.noted || !closed.is_empty() {
            if let Err(error) = server.services.alerts.keep_only(ALERTS, &closed).await {
                tracing::warn!(%error, "noting which ports are open");
                return;
            }
        }
        self.noted = !closed.is_empty();
    }
}

async fn note(server: &Node, key: &str, (service, port): &Target, why: ErrorKind) {
    let text = match why {
        ErrorKind::AddrInUse => "Another program on that server is using it. Stop that program, or give the service another port.",
        ErrorKind::PermissionDenied => "The server isn't allowed to open it.",
        _ => "The server couldn't open it, and keeps trying.",
    };
    let raise = Raise {
        key: key.to_owned(),
        kind: "server",
        severity: Severity::Bad,
        title: format!("Port {port} isn't open on {}", crate::cluster::host_name()),
        text: text.into(),
        service: Some(service),
        server: None,
    };
    if let Err(error) = server.services.alerts.raise_after(raise, CLOSED_FOR).await {
        tracing::warn!(%error, "noting a port that isn't open");
    }
}

fn open(server: &Node, (service, port): &Target) -> std::io::Result<JoinHandle<()>> {
    let (server, service, to) = (server.clone(), service.clone(), port.to);
    Ok(if port.udp {
        let socket = listen_udp(port.port)?;
        let (door, name) = (server.clone(), service.clone());
        let lets_in = move |ip| door.deployer.front.door.lets_in(&name, ip);
        tokio::spawn(datagrams(server, Copies { service, port: to, near: false }, socket, lets_in))
    } else {
        tokio::spawn(connections(server, service, to, crate::entry::listen(port.port)?))
    })
}

fn listen_udp(port: u16) -> std::io::Result<UdpSocket> {
    let bind = |domain, address: SocketAddr| {
        let socket = Socket::new(domain, Type::DGRAM, None)?;
        if domain == Domain::IPV6 {
            socket.set_only_v6(false)?;
        }
        socket.set_nonblocking(true)?;
        socket.bind(&address.into())?;
        UdpSocket::from_std(socket.into())
    };
    match bind(Domain::IPV6, (Ipv6Addr::UNSPECIFIED, port).into()) {
        Err(error) if !matches!(error.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => {
            bind(Domain::IPV4, (Ipv4Addr::UNSPECIFIED, port).into())
        }
        bound => bound,
    }
}

async fn connections(server: Node, service: String, port: u16, listener: TcpListener) {
    let turn = Arc::new(AtomicUsize::new(0));
    let room = Arc::new(Semaphore::new(VISITORS));
    loop {
        let Ok(space) = room.clone().acquire_owned().await else {
            return;
        };
        let Ok((mut socket, visitor)) = listener.accept().await else {
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        let door = &server.deployer.front.door;
        if !door.lets_in(&service, visitor.ip()) {
            continue;
        }
        let first = match (door.sends_proxy(&service), socket.local_addr()) {
            (true, Ok(here)) => crate::visitors::proxy_header(visitor, here),
            _ => Vec::new(),
        };
        let _ = socket.set_nodelay(true);
        let alive = TcpKeepalive::new().with_time(KEEPALIVE).with_interval(KEEPALIVE / 4);
        let _ = SockRef::from(&socket).set_tcp_keepalive(&alive);
        let (server, service, turn) = (server.clone(), service.clone(), turn.clone());
        tokio::spawn(async move {
            let _space = space;
            if let Err(error) = mesh::pass(&server, &service, port, &mut socket, &turn, &first).await {
                tracing::debug!(%error, service, port, "a public connection");
            }
        });
    }
}

pub(crate) struct Copies {
    pub service: String,
    pub port: u16,
    /// Whether a copy on this server goes first.
    pub near: bool,
}

pub(crate) async fn datagrams(server: Node, to: Copies, socket: UdpSocket, lets_in: impl Fn(IpAddr) -> bool) {
    let Copies { service, port, near } = to;
    let socket = Arc::new(socket);
    let turn = Arc::new(AtomicUsize::new(0));
    let mut visitors: HashMap<SocketAddr, mpsc::Sender<Bytes>> = HashMap::new();
    let mut buffer = vec![0; DATAGRAM];
    loop {
        let Ok((length, visitor)) = socket.recv_from(&mut buffer).await else {
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        if !lets_in(visitor.ip()) {
            continue;
        }
        let packet = Bytes::copy_from_slice(&buffer[..length]);
        if let Some(known) = visitors.get(&visitor)
            && !known.is_closed()
        {
            let _ = known.try_send(packet);
            continue;
        }
        if visitors.len() >= VISITORS {
            visitors.retain(|_, known| !known.is_closed());
            if visitors.len() >= VISITORS {
                continue;
            }
        }
        let (sender, packets) = mpsc::channel(WAITING);
        let _ = sender.try_send(packet);
        visitors.insert(visitor, sender);
        let (server, service, socket, turn) = (server.clone(), service.clone(), socket.clone(), turn.clone());
        tokio::spawn(async move {
            match mesh::open_datagrams(&server, &service, port, &turn, near).await {
                Ok(upstream) => talk(upstream, packets, &socket, visitor).await,
                Err(error) => tracing::debug!(%error, service, port, "a public visitor"),
            }
        });
    }
}

async fn talk(upstream: Box<dyn Io>, mut packets: mpsc::Receiver<Bytes>, socket: &UdpSocket, visitor: SocketAddr) {
    let (mut from, mut to) = tokio::io::split(upstream);
    let last = std::sync::Mutex::new(Instant::now());
    let answered = AtomicBool::new(false);
    let sent = async {
        while let Some(packet) = packets.recv().await {
            *last.lock().unwrap() = Instant::now();
            if write(&mut to, &packet).await.is_err() {
                return;
            }
        }
    };
    let returned = async {
        while let Ok(packet) = read(&mut from).await {
            *last.lock().unwrap() = Instant::now();
            answered.store(true, Ordering::Relaxed);
            let _ = socket.send_to(&packet, visitor).await;
        }
    };
    let quiet = async {
        loop {
            sleep(CHECKED).await;
            let limit = if answered.load(Ordering::Relaxed) { QUIET } else { UNANSWERED };
            if last.lock().unwrap().elapsed() >= limit {
                return;
            }
        }
    };
    tokio::select! {
        () = sent => {}
        () = returned => {}
        () = quiet => {}
    }
}

async fn write(to: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> std::io::Result<()> {
    let Ok(length) = u16::try_from(packet.len()) else {
        return Ok(());
    };
    let mut framed = Vec::with_capacity(packet.len() + 2);
    framed.extend_from_slice(&length.to_be_bytes());
    framed.extend_from_slice(packet);
    to.write_all(&framed).await?;
    to.flush().await
}

async fn read(from: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Vec<u8>> {
    let length = from.read_u16().await?;
    let mut packet = vec![0; length.into()];
    from.read_exact(&mut packet).await?;
    Ok(packet)
}

/// One visitor's way to a copy on this server.
pub struct Here {
    services: Arc<Services>,
    service: String,
    round: Option<u64>,
    ip: IpAddr,
    socket: UdpSocket,
}

impl Here {
    pub async fn open(services: &Arc<Services>, service: &str, port: u16) -> Result<Option<Self>> {
        let round = services.round(service);
        let Some(ip) = services.copy_for(service).await? else {
            return Ok(None);
        };
        let any: IpAddr = if ip.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
        let socket = UdpSocket::bind((any, 0)).await?;
        socket.connect((ip, port)).await?;
        Ok(Some(Self {
            services: services.clone(),
            service: service.to_owned(),
            round,
            ip,
            socket,
        }))
    }

    pub fn piped(self) -> Box<dyn Io> {
        let (near, far) = tokio::io::duplex(PIPE);
        tokio::spawn(self.relay(far));
        Box::new(near)
    }

    pub async fn relay(self, stream: impl Io) {
        let (mut from, mut to) = tokio::io::split(stream);
        let sent = async {
            while let Ok(packet) = read(&mut from).await {
                let _ = self.socket.send(&packet).await;
            }
        };
        let returned = async {
            let mut buffer = vec![0; DATAGRAM];
            loop {
                match self.socket.recv(&mut buffer).await {
                    Ok(length) if write(&mut to, &buffer[..length]).await.is_err() => return,
                    Ok(_) => {}
                    Err(_) => sleep(Duration::from_millis(100)).await,
                }
            }
        };
        let gone = async {
            loop {
                sleep(CHECKED).await;
                if self.services.round(&self.service) != self.round
                    || !self.services.runs_at(&self.service, self.ip).await
                {
                    return;
                }
            }
        };
        tokio::select! {
            () = sent => {}
            () = returned => {}
            () = gone => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{parse_toml, reading::needs};

    #[test]
    fn reads_public_ports() {
        let port = |port, to, udp| Some(PublicPort { port, to, udp });
        assert_eq!(PublicPort::parse("25565"), port(25565, 25565, false));
        assert_eq!(PublicPort::parse("2222:22"), port(2222, 22, false));
        assert_eq!(PublicPort::parse("5353/udp"), port(5353, 5353, true));
        assert_eq!(PublicPort::parse("53:5353/udp"), port(53, 5353, true));
        assert_eq!(PublicPort::parse("53/tcp"), port(53, 53, false));
        for bad in ["", "0", "70000", "+5", "a", "1:2:3", "53/sctp", "53/udp/tcp", ":5", "5:"] {
            assert_eq!(PublicPort::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_service_can_open_ports_that_nobody_else_uses() {
        let spec = parse_toml(
            "[services.game]\nimage = \"g\"\nbackground = true\npublic = [\"25565\", \"19132/udp\", \"2222:22\"]\n\
             [services.dns]\nimage = \"d\"\nbackground = true\npublic = [\"25565/udp\"]",
        )
        .unwrap();
        assert!(needs(&spec).contains("public-ports"));
        assert_eq!(spec.services["game"].public.len(), 3);
        assert_eq!(spec.services["game"].container().unwrap().ports, [22, 25565], "the mesh can carry them");
        for (source, says) in [
            ("[services.a]\nimage = \"a\"\nbackground = true\npublic = [\"443\"]", "server itself"),
            ("[services.a]\nimage = \"a\"\nbackground = true\npublic = [\"x\"]", "isn't a public port"),
            ("[services.a]\nimage = \"a\"\nbackground = true\npublic = [\"5\", \"5:6\"]", "listed twice"),
            ("[services.a]\nfrom = \"store:immich\"\npublic = [\"5\"]", "your own services"),
            (
                "[services.a]\nimage = \"a\"\nbackground = true\npublic = [\"5\"]\n\
                 [services.b]\nimage = \"b\"\nbackground = true\npublic = [\"5\"]",
                "already used by a",
            ),
        ] {
            let problems = parse_toml(source).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{source}: {problems:?}");
        }
    }

    #[tokio::test]
    async fn datagrams_keep_their_edges_in_a_stream() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        for packet in [&b"one"[..], b"", b"three"] {
            write(&mut a, packet).await.unwrap();
        }
        drop(a);
        assert_eq!(read(&mut b).await.unwrap(), b"one");
        assert_eq!(read(&mut b).await.unwrap(), b"");
        assert_eq!(read(&mut b).await.unwrap(), b"three");
        assert!(read(&mut b).await.is_err());
    }

    #[tokio::test]
    async fn a_visitor_gets_the_answers_to_what_they_sent() {
        let visitor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let public = listen_udp(0).unwrap();
        let (near, mut far) = tokio::io::duplex(1024);
        let (sender, packets) = mpsc::channel(4);
        let mut to = visitor.local_addr().unwrap();
        if public.local_addr().unwrap().is_ipv6() {
            to.set_ip(Ipv4Addr::LOCALHOST.to_ipv6_mapped().into());
        }
        let talking = tokio::spawn(async move { talk(Box::new(near), packets, &public, to).await });
        sender.send(Bytes::from_static(b"ping")).await.unwrap();
        assert_eq!(read(&mut far).await.unwrap(), b"ping");
        write(&mut far, b"pong").await.unwrap();
        let mut buffer = [0; 16];
        let (length, _) = visitor.recv_from(&mut buffer).await.unwrap();
        assert_eq!(&buffer[..length], b"pong");
        drop(far);
        talking.await.unwrap();
    }
}
