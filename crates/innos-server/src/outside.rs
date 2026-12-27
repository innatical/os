use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::{
    deploy::{Spec, run::hex, valid_domain},
    mesh::{IMAGE, LOCKED, SPEC_LABEL, forwarded, script},
    node::{Hosted, Node},
    services::{MESH_NETWORK, network_of},
};
use innos::error::{AppError, Result};

const INTERNET: &str = "internet";
pub(crate) const STUB: &str = "innos-out-";
const LABEL: &str = "innos.outside";
const MOST: usize = 20;
const EVERY: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaches {
    pub services: BTreeSet<String>,
    pub internet: bool,
    pub outside: BTreeSet<(String, u16)>,
}

impl Reaches {
    pub fn check(raw: Vec<String>, problem: &mut impl FnMut(&str)) -> Self {
        let mut found = Self::default();
        for entry in raw {
            let entry = entry.trim().to_lowercase();
            let Some((host, port)) = entry.rsplit_once(':') else {
                match entry.as_str() {
                    INTERNET => found.internet = true,
                    name if crate::services::valid_name(name) => {
                        found.services.insert(entry);
                    }
                    _ => problem(&format!(
                        "{entry} in reaches isn't something innaticalOS knows. List services, databases, \"internet\", or domains with their port like \"api.example.com:443\"."
                    )),
                }
                continue;
            };
            let port = port.parse::<u16>().ok().filter(|port| *port > 0);
            match port {
                Some(port) if valid_domain(host) => {
                    found.outside.insert((host.to_owned(), port));
                }
                _ => problem(&format!(
                    "{entry} in reaches isn't a domain with a port, like \"api.example.com:443\". Addresses in numbers and wildcards don't work there."
                )),
            }
        }
        if found.outside.len() > MOST {
            problem(&format!("List at most {MOST} domains in reaches."));
        }
        found
    }

    pub fn cut(&self) -> bool {
        !self.internet
    }
}

type Key = (String, String);

struct Listening {
    gateway: IpAddr,
    local: u16,
    task: JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Ips = Arc<Mutex<HashMap<Key, IpAddr>>>;

#[derive(Default)]
struct Outside {
    listening: HashMap<(Key, u16), Listening>,
    ips: Ips,
    cleared: bool,
}

pub async fn keep_outside(server: Node) {
    let mut outside = Outside::default();
    loop {
        if let Err(error) = outside.tick(&server).await {
            tracing::warn!(%error, "keeping the ways out for services");
        }
        sleep(EVERY).await;
    }
}

fn wanted(spec: &Spec, networks: &BTreeSet<String>) -> BTreeMap<Key, BTreeSet<u16>> {
    let services = spec.services.iter().map(|(name, s)| (name, s.reaches.as_ref()));
    let jobs = spec.jobs.iter().map(|(name, j)| (name, j.reaches.as_ref()));
    let mut found: BTreeMap<Key, BTreeSet<u16>> = BTreeMap::new();
    for (name, reaches) in services.chain(jobs) {
        let Some(reaches) = reaches.filter(|r| r.cut() && networks.contains(&network_of(name, true))) else {
            continue;
        };
        for (host, port) in &reaches.outside {
            found.entry((name.to_owned(), host.clone())).or_default().insert(*port);
        }
    }
    found
}

fn stub_name((service, host): &Key) -> String {
    format!("{STUB}{service}-{}", hex(host))
}

impl Outside {
    async fn tick(&mut self, server: &Node) -> Result<()> {
        let state = server.cluster.deploy_state().await.unwrap_or_default();
        let reading = server.cluster.read_deploy(&state);
        let Some(spec) = reading.spec() else {
            return Ok(());
        };
        let asks = spec.services.values().any(|s| s.reaches.is_some()) || spec.jobs.values().any(|j| j.reaches.is_some());
        if !asks && self.cleared {
            return Ok(());
        }
        let networks = server.services.service_networks().await?;
        let wanted = wanted(spec, &networks);
        let stubs = self.stubs(server).await?;
        for stub in stubs.keys().filter(|stub| !wanted.keys().any(|key| stub_name(key) == **stub)) {
            let _ = server.services.docker(&["rm", "--force", stub]).await;
        }
        self.cleared = !asks;
        self.listening
            .retain(|(key, port), _| wanted.get(key).is_some_and(|ports| ports.contains(port)));
        if wanted.is_empty() {
            self.ips.lock().unwrap().clear();
            return Ok(());
        }
        let gateway: IpAddr = server
            .services
            .mesh_network()
            .await?
            .parse()
            .map_err(|_| AppError::internal("the service network has no gateway"))?;
        self.listening.retain(|_, listening| listening.gateway == gateway);
        let mut ips = HashMap::new();
        for (key, ports) in &wanted {
            let name = stub_name(key);
            let known = self.listening.keys().any(|(listening, _)| listening == key);
            let before = match stubs.contains_key(&name) && !known {
                true => forwarded(&server.services, &name).await,
                false => HashMap::new(),
            };
            for port in ports {
                self.listen(gateway, key, *port, before.get(&(*port, false))).await?;
            }
            match self.stub(server, gateway, key, ports, stubs.get(&name)).await {
                Ok(Some(ip)) => {
                    self.ips.lock().unwrap().insert(key.clone(), ip);
                    ips.insert(key.clone(), ip);
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, service = key.0, host = key.1, "opening a way out for a service"),
            }
        }
        *self.ips.lock().unwrap() = ips;
        Ok(())
    }

    async fn listen(&mut self, gateway: IpAddr, key: &Key, port: u16, before: Option<&u16>) -> Result<()> {
        let at = (key.clone(), port);
        if self.listening.contains_key(&at) {
            return Ok(());
        }
        let listener = crate::mesh::listen(gateway, before).await?;
        let local = listener.local_addr()?.port();
        let task = tokio::spawn(accept(listener, key.clone(), port, self.ips.clone()));
        self.listening.insert(at, Listening { gateway, local, task });
        Ok(())
    }

    async fn stub(
        &self,
        server: &Hosted,
        gateway: IpAddr,
        key: &Key,
        ports: &BTreeSet<u16>,
        have: Option<&(String, bool)>,
    ) -> Result<Option<IpAddr>> {
        let forwards: Vec<(u16, u16)> = ports
            .iter()
            .filter_map(|port| Some((*port, self.listening.get(&(key.clone(), *port))?.local)))
            .collect();
        let script = script(gateway, &forwards, &[]);
        let spec = hex(&format!("{IMAGE}\n{}\n{script}", LOCKED.join(" ")));
        let name = stub_name(key);
        if have != Some(&(spec.clone(), true)) {
            if have.is_some() {
                let _ = server.services.docker(&["rm", "--force", &name]).await;
            }
            let labels = [format!("{SPEC_LABEL}={spec}"), format!("{LABEL}={name}")];
            let mut args = vec!["run", "--detach", "--name", &name, "--network", MESH_NETWORK, "--restart", "unless-stopped"];
            args.extend(LOCKED);
            for label in &labels {
                args.extend(["--label", label]);
            }
            args.extend(["--entrypoint", "sh", IMAGE, "-c", &script]);
            server.services.docker(&args).await?;
        }
        let joined = server.services.networks_of(&name).await?;
        let network = network_of(&key.0, true);
        if !joined.contains_key(&network) {
            server
                .services
                .docker(&["network", "connect", "--alias", &key.1, &network, &name])
                .await?;
        }
        Ok(joined.get(MESH_NETWORK).and_then(|joined| joined.ip))
    }

    async fn stubs(&self, server: &Hosted) -> Result<HashMap<String, (String, bool)>> {
        let listed = server
            .services
            .docker(&[
                "ps",
                "--all",
                "--filter",
                &format!("label={LABEL}"),
                "--format",
                &format!("{{{{.Label \"{LABEL}\"}}}}\t{{{{.Label \"{SPEC_LABEL}\"}}}}\t{{{{.State}}}}"),
            ])
            .await?;
        Ok(String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                let stub = parts.next()?.to_owned();
                let spec = parts.next()?.to_owned();
                Some((stub, (spec, parts.next()? == "running")))
            })
            .collect())
    }
}

async fn accept(listener: TcpListener, key: Key, port: u16, ips: Ips) {
    loop {
        let Ok((mut socket, peer)) = listener.accept().await else {
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        if ips.lock().unwrap().get(&key) != Some(&peer.ip()) {
            continue;
        }
        let (service, host) = key.clone();
        tokio::spawn(async move {
            match dial(&host, port).await {
                Ok(mut upstream) => {
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
                }
                Err(error) => tracing::debug!(%error, service, host, port, "a service's way out"),
            }
        });
    }
}

/// A name can point back at this server, where services that trust local connections listen.
fn elsewhere(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    let linked = match ip {
        IpAddr::V4(ip) => ip.is_link_local() || ip.is_broadcast(),
        IpAddr::V6(ip) => ip.is_unicast_link_local(),
    };
    !(linked || ip.is_loopback() || ip.is_unspecified() || ip.is_multicast())
}

async fn dial(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let refused = || std::io::Error::other(format!("{host} doesn't lead anywhere outside"));
    let connect = async {
        let mut last = refused();
        let found: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
        for address in found.into_iter().filter(|a| elsewhere(a.ip())) {
            match TcpStream::connect(address).await {
                Ok(socket) => return Ok(socket),
                Err(error) => last = error,
            }
        }
        Err(last)
    };
    timeout(CONNECT, connect).await.unwrap_or_else(|_| Err(refused()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{parse_toml, reading::needs};

    #[test]
    fn a_service_says_what_it_reaches() {
        let spec = parse_toml(
            "[databases.main]\nengine = \"postgres\"\n\
             [services.web]\nimage = \"w\"\nbackground = true\nport = 80\n\
             [services.other]\nimage = \"o\"\nbackground = true\n\
             [services.api]\nimage = \"a\"\nbackground = true\nport = 80\ndatabases = [\"main\"]\n\
             reaches = [\"web\", \"api.example.com:443\", \"smtp.example.com:587\"]\n\
             [services.open]\nimage = \"a\"\nreaches = [\"internet\"]\n\
             [jobs.nightly]\nfrom = \"api\"\nschedule = \"@daily\"",
        )
        .unwrap();
        assert!(needs(&spec).contains("reaches"));
        let api = &spec.services["api"];
        assert!(api.container().unwrap().cut && !spec.services["open"].container().unwrap().cut);
        assert!(spec.jobs["nightly"].container.cut, "a job follows the service it runs from");
        for (from, target, may) in [
            ("api", "web", true),
            ("api", "main", true),
            ("api", "api", true),
            ("api", "other", false),
            ("nightly", "main", true),
            ("nightly", "other", false),
            ("open", "web", false),
            ("web", "api", true),
        ] {
            assert_eq!(spec.may_reach(from, target), may, "{from} to {target}");
        }
        let networks = BTreeSet::from([network_of("api", true), network_of("open", false)]);
        let wanted = wanted(&spec, &networks);
        assert_eq!(wanted.len(), 2);
        assert_eq!(wanted[&("api".to_owned(), "smtp.example.com".to_owned())], BTreeSet::from([587]));
    }

    #[tokio::test]
    async fn a_service_without_the_internet_gets_a_closed_network_and_no_published_ports() {
        let compose = |reaches: &str| {
            let source = format!("[services.a]\nimage = \"a\"\nbackground = true\nport = 80\n{reaches}");
            let spec = parse_toml(&source).unwrap();
            async move {
                let none = BTreeMap::new();
                let container = spec.services["a"].container().unwrap();
                let text = container.compose("a", None, &none, &none).await.unwrap();
                serde_json::from_str::<serde_json::Value>(&text).unwrap()
            }
        };
        let cut = compose("reaches = []").await;
        assert!(cut["services"]["a"]["ports"].is_null());
        assert_eq!(cut["services"]["a"]["networks"], serde_json::json!({ "innos-cut-a": {} }));
        assert_eq!(cut["networks"]["innos-cut-a"]["external"], true);
        for open in ["", "reaches = [\"internet\"]"] {
            let open = compose(open).await;
            assert!(open["networks"].is_null() && !open["services"]["a"]["ports"].is_null());
        }
    }

    #[test]
    fn what_cant_be_enforced_is_refused() {
        for (reaches, says) in [
            ("\"ghost\"", "no service or database called ghost"),
            ("\"10.0.0.0/8\"", "isn't something"),
            ("\"10.0.0.5:5432\"", "Addresses in numbers"),
            ("\"*.example.com:443\"", "wildcards"),
            ("\"example.com:0\"", "domain with a port"),
        ] {
            let source = format!("[services.a]\nimage = \"a\"\nbackground = true\nreaches = [{reaches}]");
            let problems = parse_toml(&source).unwrap_err();
            assert!(problems.iter().any(|p| p.message.contains(says)), "{reaches}: {problems:?}");
        }
        let shown = parse_toml("[services.a]\nimage = \"a\"\nport = 80\nreaches = []").unwrap_err();
        assert!(shown[0].message.contains("background = true"), "{shown:?}");
    }

    #[test]
    fn a_name_that_points_back_here_goes_nowhere() {
        for ip in ["127.0.0.1", "::1", "0.0.0.0", "169.254.169.254", "::ffff:127.0.0.1", "fe80::1"] {
            assert!(!elsewhere(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "10.0.0.5", "2606:4700::1111"] {
            assert!(elsewhere(ip.parse().unwrap()), "{ip}");
        }
    }
}
