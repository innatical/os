use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    net::IpAddr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_util::future::join_all;
use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use super::{
    Problem, ServiceSpec, Spec,
    outlet::{self, Sent, To, secret_in},
    disks::{DIGITALOCEAN, DiskCloud, Found, Machine},
    plan::World,
};
use crate::{
    autoscale::{aws::encode, plain},
    cluster::Health,
    node::{Hosted, Node},
};

const BUILT_IN: [&str; 4] = [DIGITALOCEAN, "aws", "google", "azure"];
const ANSWER: Duration = Duration::from_secs(60);
const IDENTIFY: Duration = Duration::from_secs(10);
const CONFIRM: Duration = Duration::from_secs(5 * 60);
const POLL: Duration = Duration::from_secs(2);
const ASK_AGAIN: Duration = Duration::from_secs(10 * 60);
const ASK_SOON: Duration = Duration::from_secs(10);
const SLOTS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub to: To,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawProvider {
    service: Option<String>,
    url: Option<String>,
    token: Option<String>,
}

pub(super) fn valid_url(url: &str) -> bool {
    url.parse::<hyper::Uri>().is_ok_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https")) && uri.host().is_some() && uri.query().is_none()
    })
}

pub fn check(
    raw: BTreeMap<String, RawProvider>,
    services: &BTreeMap<String, ServiceSpec>,
) -> Result<BTreeMap<String, Provider>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut found = BTreeMap::new();
    for (name, raw) in raw {
        let mut problem = |text: String| problems.push(Problem::file(text));
        if !crate::services::valid_name(&name) {
            problem(format!("{name} isn't a valid name for a disk provider. Use lowercase letters, numbers and dashes."));
        }
        if BUILT_IN.contains(&name.as_str()) {
            problem(format!("{name} is the name of a cloud innaticalOS knows, so call your disk provider something else."));
        }
        let to = match (raw.service, raw.url) {
            (Some(service), None) => {
                match services.get(&service) {
                    None => problem(format!("There's no service called {service}, which [disks.{name}] names.")),
                    Some(spec) if spec.port().is_none() => {
                        problem(format!("Give {service} a port, so the cluster can ask it for disks."));
                    }
                    Some(spec) if !spec.disks.is_empty() => problem(format!(
                        "{service} provides disks, so it can't keep its own data on one. Use an ordinary volume or none."
                    )),
                    Some(_) => {}
                }
                To::Service(service)
            }
            (None, Some(url)) => {
                if !valid_url(&url) {
                    problem(format!("Set url in [disks.{name}] to a full address, like \"https://disks.example.com\"."));
                }
                To::Url(url.trim_end_matches('/').to_owned())
            }
            _ => {
                problem(format!("Set either service or url in [disks.{name}], to say where the provider runs."));
                continue;
            }
        };
        let token = match raw.token.as_deref() {
            None => None,
            Some(text) => match secret_in(text) {
                Some(secret) => Some(secret),
                None => {
                    problem(format!("Set token in [disks.{name}] to the name of a secret, like \"${{DISKS_TOKEN}}\"."));
                    None
                }
            },
        };
        found.insert(name, Provider { to, token });
    }
    for (name, service) in services {
        if let Some(provider) = &service.provider
            && !found.contains_key(provider)
        {
            problems.push(Problem::service(
                name,
                format!("There's no disk provider called {provider}. Add [disks.{provider}] to the cluster file."),
            ));
        }
    }
    match problems.is_empty() {
        true => Ok(found),
        false => Err(problems),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hardware {
    pub vendor: String,
    pub product: String,
    pub uuid: String,
}

pub fn hardware() -> Hardware {
    static HERE: OnceLock<Hardware> = OnceLock::new();
    let read = |name: &str| {
        let text = std::fs::read_to_string(format!("/sys/class/dmi/id/{name}")).unwrap_or_default();
        text.trim().chars().take(200).collect::<String>()
    };
    HERE.get_or_init(|| Hardware {
        vendor: read("sys_vendor"),
        product: read("product_name"),
        uuid: read("product_uuid").to_lowercase(),
    })
    .clone()
}

pub(crate) fn safe_device(path: &str) -> bool {
    path.len() <= 255
        && path.strip_prefix("/dev/").is_some_and(|rest| {
            rest.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '+' | '='))
            })
        })
}

pub struct Provided<'a> {
    server: &'a Hosted,
    name: String,
    to: To,
    port: u16,
    token: Option<String>,
}

fn problem_in(body: &Value) -> Option<String> {
    let text: String = body["error"].as_str()?.trim().chars().take(300).collect();
    (!text.is_empty()).then_some(text)
}

fn found(name: &str, disk: &Value) -> Result<Found, String> {
    let read = || {
        let on = disk["attached_to"].as_array()?;
        Some(Found {
            id: disk["id"].as_str().filter(|id| (1..=300).contains(&id.len()))?.to_owned(),
            size: disk["size"].as_u64()?,
            on: on.iter().map(|m| m.as_str().map(str::to_owned)).collect::<Option<BTreeSet<_>>>()?,
            device: disk["device"].as_str().map(str::to_owned),
            slot: None,
        })
    };
    let found = read().ok_or_else(|| {
        format!("{name} described a disk without an id, a size in gigabytes or attached_to, which is a list of machines.")
    })?;
    match &found.device {
        Some(device) if !safe_device(device) => {
            Err(format!("{name} said the disk is at {device:?}, which isn't a path under /dev/."))
        }
        _ => Ok(found),
    }
}

impl<'a> Provided<'a> {
    pub async fn open(server: &'a Hosted, spec: &Spec, name: &str) -> Result<Self, String> {
        let provider = spec
            .providers
            .get(name)
            .ok_or_else(|| format!("There's no disk provider called {name} in the deploy file any more."))?;
        let token = match &provider.token {
            None => None,
            Some(secret) => match server.vaults.server_secret(secret).await {
                Ok(Some(value)) => Some(value.trim().to_owned()),
                Ok(None) => return Err(format!("The disk provider {name} needs {secret}. Add it to the server vault.")),
                Err(_) => return Err("This server can't open the server vault yet.".into()),
            },
        };
        let port = provider.to.port(spec);
        Ok(Self { server, name: name.to_owned(), to: provider.to.clone(), port, token })
    }

    async fn send(&self, method: Method, path: &str, body: Vec<u8>) -> Result<(StatusCode, Vec<u8>), String> {
        let authorization = self.token.as_ref().map(|token| format!("Bearer {token}"));
        let sent = Sent {
            method,
            path: path.to_owned(),
            headers: authorization.map(|value| ("authorization", value)).into_iter().collect(),
            body,
        };
        outlet::send(self.server, &self.to, self.port, sent).await
    }

    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>, String> {
        let body = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let (status, body) = timeout(ANSWER, self.send(method, path, body))
            .await
            .map_err(|_| format!("The disk provider {} didn't answer in time.", self.name))??;
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        match status {
            StatusCode::NOT_FOUND => Ok(None),
            status if status.is_success() => Ok(Some(body)),
            status => Err(match problem_in(&body) {
                Some(text) => format!("{} said: {text}", self.name),
                None => format!("The disk provider {} answered {status}.", self.name),
            }),
        }
    }

    async fn change(&self, id: &str, what: &str, body: Value) -> Result<(), String> {
        let path = format!("/disks/{}/{what}", encode(id));
        match self.ask(Method::POST, &path, Some(body)).await? {
            Some(_) => Ok(()),
            None => Err(format!("{} doesn't have the disk any more.", self.name)),
        }
    }

    async fn until(&self, id: &str, what: &str, done: impl Fn(&Found) -> bool + Send + Sync) -> Result<(), String> {
        let started = Instant::now();
        loop {
            match self.get(id).await? {
                None => return Err(format!("{} doesn't have the disk any more.", self.name)),
                Some(now) if done(&now) => return Ok(()),
                Some(_) if started.elapsed() > CONFIRM => {
                    return Err(format!("{} is taking too long to {what} the disk.", self.name));
                }
                Some(_) => sleep(POLL).await,
            }
        }
    }

    async fn machine(&self, about: &Value) -> Result<Option<Machine>, String> {
        let asked = self.ask(Method::POST, "/machines/find", Some(about.clone()));
        let Some(reply) = timeout(IDENTIFY, asked)
            .await
            .map_err(|_| format!("The disk provider {} didn't answer in time.", self.name))??
        else {
            return Ok(None);
        };
        let text = |key: &str| reply[key].as_str().filter(|text| plain(text)).map(str::to_owned);
        let (Some(id), Some(zone)) = (text("id"), text("zone")) else {
            return Err(format!(
                "{} described a machine without an id and a zone. Use letters, numbers, dots, dashes and underscores.",
                self.name
            ));
        };
        Ok(Some(Machine {
            cloud: self.name.clone(),
            id,
            zone,
            slots: Some(reply["slots"].as_u64().map_or(SLOTS, |slots| slots.min(1000) as usize)),
        }))
    }
}

impl DiskCloud for Provided<'_> {
    async fn named(&self, name: &str, zone: &str) -> Result<Option<Found>, String> {
        let path = format!("/disks?name={}&zone={}", encode(name), encode(zone));
        let reply = self.ask(Method::GET, &path, None).await?;
        reply.map(|disk| found(&self.name, &disk)).transpose()
    }

    async fn get(&self, id: &str) -> Result<Option<Found>, String> {
        let reply = self.ask(Method::GET, &format!("/disks/{}", encode(id)), None).await?;
        reply.map(|disk| found(&self.name, &disk)).transpose()
    }

    async fn create(&self, name: &str, zone: &str, size: u64) -> Result<Found, String> {
        let body = json!({ "name": name, "zone": zone, "size": size });
        let made = self.ask(Method::POST, "/disks", Some(body)).await?;
        let made = made.ok_or_else(|| format!("{} answered 404 when it was asked for a new disk.", self.name))?;
        found(&self.name, &made)
    }

    async fn attach(&self, id: &str, zone: &str, machine: &str) -> Result<(), String> {
        self.change(id, "attach", json!({ "machine": machine, "zone": zone })).await?;
        self.until(id, "attach", |now| now.on.contains(machine) && now.device.is_some()).await
    }

    async fn detach(&self, id: &str, zone: &str, machine: &str) -> Result<(), String> {
        self.change(id, "detach", json!({ "machine": machine, "zone": zone })).await?;
        self.until(id, "detach", |now| !now.on.contains(machine)).await
    }

    async fn resize(&self, id: &str, zone: &str, size: u64) -> Result<(), String> {
        self.change(id, "resize", json!({ "size": size, "zone": zone })).await?;
        self.until(id, "resize", |now| now.size >= size).await
    }

    async fn delete(&self, id: &str) -> Result<(), String> {
        self.ask(Method::DELETE, &format!("/disks/{}", encode(id)), None).await.map(drop)
    }
}

type Known = BTreeMap<(String, u64), (Option<Machine>, Instant)>;

#[derive(Default)]
pub struct Machines {
    known: Mutex<Known>,
    problems: Mutex<BTreeMap<String, String>>,
    busy: AtomicBool,
}

impl Machines {
    fn due(&self, provider: &str, server: u64) -> bool {
        let known = self.known.lock().unwrap();
        known.get(&(provider.to_owned(), server)).is_none_or(|(_, again)| Instant::now() >= *again)
    }

    fn learned(&self, provider: &str, server: u64, answer: Result<Option<Machine>, String>) {
        let mut known = self.known.lock().unwrap();
        let mut problems = self.problems.lock().unwrap();
        let key = (provider.to_owned(), server);
        let now = Instant::now();
        match answer {
            Ok(machine) => {
                let wait = if machine.is_some() { ASK_AGAIN } else { ASK_SOON };
                known.insert(key, (machine, now + wait));
                problems.remove(provider);
            }
            Err(problem) => {
                known.entry(key).or_insert((None, now)).1 = now + ASK_SOON;
                problems.insert(provider.to_owned(), problem);
            }
        }
    }

    fn found(&self) -> usize {
        self.known.lock().unwrap().values().filter(|(machine, _)| machine.is_some()).count()
    }

    pub fn fill(&self, world: &mut World) {
        let known = self.known.lock().unwrap();
        for server in &mut world.servers {
            server.machines = known
                .iter()
                .filter(|((_, on), _)| *on == server.id)
                .filter_map(|((provider, _), (machine, _))| Some((provider.clone(), machine.clone()?)))
                .collect();
        }
        world.silent_providers = self.problems.lock().unwrap().clone();
    }
}

pub async fn learn(server: &Hosted, spec: &Spec) {
    let machines = &server.deployer.machines;
    let used: BTreeSet<&String> = spec.services.values().filter_map(|s| s.provider.as_ref()).collect();
    if used.is_empty() {
        return;
    }
    let Ok(Some(view)) = server.cluster.view().await else {
        return;
    };
    let hardware = server.cluster.identities().await;
    let asked = used.into_iter().map(|name| {
        let (view, hardware) = (&view, &hardware);
        async move {
            let due: Vec<_> = view
                .servers
                .iter()
                .filter(|s| s.health == Health::Up)
                .filter_map(|s| Some((s.id.parse::<u64>().ok()?, s)))
                .filter(|(id, _)| hardware.contains_key(id) && machines.due(name, *id))
                .collect();
            if due.is_empty() {
                return;
            }
            let provider = match Provided::open(server, spec, name).await {
                Ok(provider) => provider,
                Err(problem) => {
                    due.iter().for_each(|(id, _)| machines.learned(name, *id, Err(problem.clone())));
                    return;
                }
            };
            let answers = join_all(due.iter().map(|(id, listed)| {
                let provider = &provider;
                async move {
                    let about = about(server, *id, &listed.name, &listed.address).await;
                    (*id, provider.machine(&about).await)
                }
            }))
            .await;
            for (id, answer) in answers {
                machines.learned(name, id, answer);
            }
        }
    });
    join_all(asked).await;
}

async fn about(server: &Hosted, id: u64, name: &str, address: &str) -> Value {
    let mut addresses: BTreeSet<IpAddr> =
        server.cluster.public_addresses().await.remove(&id).unwrap_or_default();
    addresses.extend(address_of(address));
    let hardware = server.cluster.identities().await.remove(&id).unwrap_or_default();
    json!({ "name": name, "addresses": addresses, "hardware": hardware })
}

fn address_of(address: &str) -> Option<IpAddr> {
    let socket = address.parse::<std::net::SocketAddr>().ok().map(|a| a.ip());
    socket.or_else(|| address.trim_matches(['[', ']']).parse().ok())
}

pub fn keep_learning(server: &Node, spec: &Spec) {
    let used = spec.services.values().any(|s| s.provider.is_some());
    if !used || server.deployer.machines.busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let (server, spec) = (server.clone(), spec.clone());
    tokio::spawn(async move {
        let machines = &server.deployer.machines;
        let before = machines.found();
        learn(&server, &spec).await;
        machines.busy.store(false, Ordering::SeqCst);
        if machines.found() != before {
            server.deployer.finished.notify_one();
        }
    });
}

#[derive(Serialize)]
pub struct Tried {
    pub what: &'static str,
    pub problem: Option<String>,
}

struct Trial(Vec<Tried>);

impl Trial {
    async fn step<T>(
        &mut self,
        what: &'static str,
        does: impl Future<Output = Result<T, String>>,
        right: impl FnOnce(&T) -> Result<(), String>,
    ) -> Option<T> {
        let outcome = does.await.and_then(|value| right(&value).map(|()| value));
        let (value, problem) = match outcome {
            Ok(value) => (Some(value), None),
            Err(problem) => (None, Some(problem)),
        };
        self.0.push(Tried { what, problem });
        value
    }
}

fn is(right: bool, otherwise: &str) -> Result<(), String> {
    right.then_some(()).ok_or_else(|| otherwise.to_owned())
}

pub async fn try_out(cloud: &impl DiskCloud, machine: &Machine, name: &str) -> Vec<Tried> {
    let (zone, on) = (machine.zone.as_str(), machine.id.as_str());
    let mut trial = Trial(Vec::new());
    trial
        .step("Looks for a disk that doesn't exist", cloud.named(name, zone), |found| {
            is(found.is_none(), "It found one. Answer 404 for a name that has no disk.")
        })
        .await;
    let made = trial
        .step("Makes a disk", cloud.create(name, zone, 1), |disk| {
            is(disk.size >= 1 && disk.on.is_empty(), "A new disk should have the size it was asked for, and not be attached to anything.")
        })
        .await;
    let Some(made) = made else { return trial.0 };
    let id = made.id.as_str();
    trial
        .step("Finds the disk by its name", cloud.named(name, zone), |found| {
            is(found.as_ref().is_some_and(|f| f.id == id), "It didn't find the disk it just made, so a lost answer would leave a disk behind.")
        })
        .await;
    trial
        .step("Doesn't make it twice", cloud.create(name, zone, 1), |again| {
            is(again.id == id, "It made a second disk with the same name. Answer with the one that's there.")
        })
        .await;
    for what in ["Attaches it", "Attaches it again without trouble"] {
        trial.step(what, cloud.attach(id, zone, on), |()| Ok(())).await;
    }
    trial
        .step("Says where it's attached", cloud.get(id), |now| {
            let right = now.as_ref().is_some_and(|n| n.on.len() == 1 && n.on.contains(on));
            is(right, "attached_to should be exactly the machine it was attached to.")
        })
        .await;
    trial.step("Makes it bigger", cloud.resize(id, zone, 2), |()| Ok(())).await;
    for what in ["Detaches it", "Detaches it again without trouble"] {
        trial.step(what, cloud.detach(id, zone, on), |()| Ok(())).await;
    }
    let free = trial
        .step("Says that it's free", cloud.get(id), |now| {
            is(now.as_ref().is_some_and(|n| n.on.is_empty()), "attached_to should be empty after detaching.")
        })
        .await;
    if free.is_none() {
        return trial.0;
    }
    for what in ["Deletes it", "Deletes it again without trouble"] {
        trial.step(what, cloud.delete(id), |()| Ok(())).await;
    }
    trial
        .step("Says that it's gone", cloud.get(id), |now| is(now.is_none(), "Answer 404 for a disk that was deleted."))
        .await;
    trial.0
}

pub async fn try_on(server: &Hosted, spec: &Spec, name: &str, on: &str) -> Result<Vec<Tried>, String> {
    let provider = Provided::open(server, spec, name).await?;
    let view = server.cluster.view().await.ok().flatten().ok_or("There's no cluster yet.")?;
    let listed = view
        .servers
        .iter()
        .find(|s| s.name == on)
        .ok_or_else(|| format!("There's no server called {on} in the cluster."))?;
    let id = listed.id.parse::<u64>().map_err(|e| e.to_string())?;
    let about = about(server, id, &listed.name, &listed.address).await;
    let machine = provider
        .machine(&about)
        .await?
        .ok_or_else(|| format!("{name} answered 404 when it was asked which machine {on} is."))?;
    let disk = format!("innos-try-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    Ok(try_out(&provider, &machine, &disk).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::parse_toml;

    const FILE: &str = "[disks.acme]\nservice = \"acme-disks\"\ntoken = \"${DISKS_TOKEN}\"\n\
        [services.acme-disks]\nimage = \"acme/disks\"\nport = 8080\nbackground = true\n\
        [services.files]\nimage = \"files\"\nport = 80\n\
        volumes = { data = { path = \"/data\", disk = \"10g\", provider = \"acme\" } }\n";

    fn refused(file: &str) -> String {
        let problems = parse_toml(file).unwrap_err();
        problems.into_iter().map(|p| p.message).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_service_can_provide_disks() {
        let spec = parse_toml(FILE).unwrap();
        assert_eq!(
            spec.providers["acme"],
            Provider { to: To::Service("acme-disks".into()), token: Some("DISKS_TOKEN".into()) }
        );
        assert_eq!(spec.services["files"].provider.as_deref(), Some("acme"));
        assert_eq!(spec.services["files"].disks["data"], 10);
        assert!(crate::deploy::reading::needs(&spec).contains("disk-providers"));
    }

    #[test]
    fn providers_that_cannot_work_are_refused() {
        for (from, to, says) in [
            ("[disks.acme]", "[disks.aws]", "something else"),
            ("service = \"acme-disks\"", "service = \"other\"", "no service called other"),
            ("service = \"acme-disks\"", "url = \"disks\"", "full address"),
            ("service = \"acme-disks\"\n", "", "either service or url"),
            ("${DISKS_TOKEN}", "secret", "name of a secret"),
            ("provider = \"acme\"", "provider = \"other\"", "no disk provider called other"),
            ("port = 8080\n", "", "a port"),
            (
                "background = true",
                "volumes = { own = { path = \"/own\", disk = \"1g\", provider = \"acme\" } }",
                "can't keep its own data",
            ),
        ] {
            let said = refused(&FILE.replacen(from, to, 1));
            assert!(said.contains(says), "{to}: {said}");
        }
    }

    #[test]
    fn reads_disks_carefully() {
        let disk = json!({ "id": "a/1", "size": 10, "attached_to": ["m1"], "device": "/dev/disk/by-path/ip-10.0.0.5:3260-lun-1" });
        let read = found("acme", &disk).unwrap();
        assert_eq!((read.id.as_str(), read.size, read.on.len()), ("a/1", 10, 1));
        for (key, value) in [
            ("attached_to", Value::Null),
            ("attached_to", json!([1])),
            ("size", json!("10")),
            ("id", json!("")),
            ("device", json!("/etc/passwd")),
            ("device", json!("/dev/../etc/passwd")),
            ("device", json!("/dev/sd a")),
        ] {
            let mut bad = disk.clone();
            bad[key] = value.clone();
            assert!(found("acme", &bad).is_err(), "{key} {value}");
        }
    }

    #[test]
    fn a_silent_provider_keeps_what_it_said_before() {
        let machines = Machines::default();
        let machine = Machine { cloud: "acme".into(), id: "m1".into(), zone: "a".into(), slots: Some(4) };
        assert!(machines.due("acme", 1));
        machines.learned("acme", 1, Ok(Some(machine.clone())));
        assert!(!machines.due("acme", 1));
        machines.learned("acme", 1, Err("no answer".into()));
        let known = machines.known.lock().unwrap();
        assert_eq!(known[&("acme".to_owned(), 1)].0, Some(machine));
        assert_eq!(machines.problems.lock().unwrap()["acme"], "no answer");
    }
}
