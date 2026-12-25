use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, header};
use innos::cloud::Http;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::{sleep, timeout};

use crate::{
    deploy::{Reading, Spec, address, outlet::To},
    node::{Hosted, Node},
    project_tunnels::{
        CLUSTER_FILE, Cloudflare, Record, Result, fingerprint, key_for, missing_token, token_for,
    },
    vaults::Lookup,
    zones::{At, Kind, Zones},
};

const EVERY: Duration = Duration::from_secs(30);
const RECHECK: Duration = Duration::from_secs(10 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
const AWAY: Duration = Duration::from_secs(10 * 60);
const SPREAD: Duration = Duration::from_secs(20);
const SPREAD_ELSEWHERE: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 16 * 1024;
const KEPT: &str = "INNOS_KEPT_RECORDS";
const WHERE_AM_I: [&str; 2] = [
    "https://1.1.1.1/cdn-cgi/trace",
    "https://[2606:4700:4700::1111]/cdn-cgi/trace",
];

static HERE: Mutex<BTreeSet<IpAddr>> = Mutex::new(BTreeSet::new());

type Addresses = BTreeMap<u64, BTreeSet<IpAddr>>;

#[derive(Debug, PartialEq)]
struct Group {
    service: String,
    secret: String,
    at: Option<At>,
    hosts: BTreeSet<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    service: String,
    project: Option<String>,
    secret: String,
    zones: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<At>,
    /// The names it made records for, where they can't be found by a comment.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    hosts: BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    addresses: Addresses,
    #[serde(default)]
    kept: BTreeMap<String, Kept>,
    #[serde(default)]
    problems: BTreeMap<String, String>,
}

#[derive(Default)]
struct Memory {
    looked: Option<Instant>,
    mine: [Option<(IpAddr, Instant)>; 2],
    missing: HashMap<(u64, bool), Instant>,
    checked: BTreeMap<String, (String, Instant)>,
    said: BTreeMap<String, String>,
}

impl Memory {
    fn say(&mut self, what: &str, outcome: Result<()>) {
        match outcome {
            Ok(()) => {
                self.said.remove(what);
            }
            Err(message) => {
                if self.said.get(what) != Some(&message) {
                    tracing::warn!(records = what, %message, "keeping DNS records");
                    self.said.insert(what.to_owned(), message);
                }
            }
        }
    }
}

/// The public addresses this server is reached at, as far as it knows.
pub fn here() -> BTreeSet<IpAddr> {
    HERE.lock().unwrap().clone()
}

fn wanted(spec: &Spec) -> BTreeMap<String, Group> {
    let mut found: BTreeMap<String, Group> = BTreeMap::new();
    for (name, service) in &spec.services {
        let Some(secret) = &service.dns else {
            continue;
        };
        found
            .entry(key_for(spec, name))
            .or_insert_with(|| Group {
                service: name.clone(),
                secret: secret.clone(),
                at: service.dns_at.clone(),
                hosts: BTreeSet::new(),
            })
            .hosts
            .extend(service.domains.iter().map(|d| address::host(d).to_owned()));
    }
    found
}

/// Entries that stop answering keep their addresses for a while, and the last ones are never dropped.
fn settle(
    saved: &mut Addresses,
    entries: &BTreeSet<u64>,
    seen: &Addresses,
    missing: &mut HashMap<(u64, bool), Instant>,
    now: Instant,
) -> BTreeSet<IpAddr> {
    let of = |all: &Addresses, id: u64, six: bool| -> Vec<IpAddr> {
        all.get(&id)
            .into_iter()
            .flatten()
            .filter(|ip| ip.is_ipv6() == six)
            .copied()
            .collect()
    };
    let mut next = Addresses::new();
    for id in entries {
        for six in [false, true] {
            let mut addresses = of(seen, *id, six);
            if addresses.is_empty() {
                addresses = of(saved, *id, six);
                let since = *missing.entry((*id, six)).or_insert(now);
                if now.duration_since(since) >= AWAY {
                    continue;
                }
            } else {
                missing.remove(&(*id, six));
            }
            if !addresses.is_empty() {
                next.entry(*id).or_default().extend(addresses);
            }
        }
    }
    if !next.is_empty() {
        *saved = next;
    }
    saved.values().flatten().copied().collect()
}

fn read_saved(text: Option<&str>) -> Saved {
    text.and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default()
}

pub async fn problems(server: &Hosted) -> BTreeMap<String, String> {
    let found = server.vaults.server_secrets(KEPT).await.unwrap_or_default();
    read_saved(found.last().map(|(_, text)| text.as_str())).problems
}

pub async fn keep(server: Node) {
    let mut memory = Memory::default();
    loop {
        round(&server, &mut memory).await;
        sleep(EVERY).await;
    }
}

async fn round(server: &Node, memory: &mut Memory) {
    let Some(traffic) = server.cluster.traffic_state().await else {
        return;
    };
    let reading = server.cluster.deploy_reading().await;
    if matches!(reading, Reading::Unreadable) {
        return;
    }
    let groups = wanted(&reading.or_default());
    let entries: BTreeSet<u64> = traffic
        .entries
        .iter()
        .filter(|(_, role)| role.ports)
        .map(|(id, _)| *id)
        .collect();
    let me = server.cluster.me().await;
    if !groups.is_empty() && me.is_some_and(|me| entries.contains(&me)) {
        look(server.cloud.http(), memory).await;
    }
    if reading.is_current() && server.cluster.leading().await {
        reconcile(server, &reading.or_default(), &groups, &entries, memory).await;
    } else {
        memory.missing.clear();
    }
}

async fn look(http: &Http, memory: &mut Memory) {
    if let Ok(set) = std::env::var("INNOS_PUBLIC_ADDRESS") {
        *HERE.lock().unwrap() = set.split(',').filter_map(|ip| ip.trim().parse().ok()).collect();
        return;
    }
    let recent = memory.looked.is_some_and(|at| at.elapsed() < LOOK_EVERY);
    if recent && !here().is_empty() {
        return;
    }
    let (four, six) = tokio::join!(ask(http, WHERE_AM_I[0]), ask(http, WHERE_AM_I[1]));
    let answers = [
        four.filter(IpAddr::is_ipv4),
        six.filter(IpAddr::is_ipv6),
    ];
    for (mine, answer) in memory.mine.iter_mut().zip(answers) {
        if let Some(ip) = answer {
            *mine = Some((ip, Instant::now()));
        } else if mine.is_some_and(|(_, at)| at.elapsed() >= AWAY) {
            *mine = None;
        }
    }
    memory.looked = Some(Instant::now());
    *HERE.lock().unwrap() = memory.mine.iter().flatten().map(|(ip, _)| *ip).collect();
}

async fn ask(http: &Http, url: &str) -> Option<IpAddr> {
    let request = Request::builder()
        .uri(url)
        .header(header::USER_AGENT, "innos")
        .body(Full::new(Bytes::new()))
        .ok()?;
    let answer = async {
        let response = http.request(request).await.ok()?;
        let body = Limited::new(response.into_body(), MAX_BODY).collect().await;
        Some(body.ok()?.to_bytes())
    };
    let body = timeout(TIMEOUT, answer).await.ok()??;
    said_address(&String::from_utf8_lossy(&body))
}

fn said_address(trace: &str) -> Option<IpAddr> {
    trace
        .lines()
        .find_map(|line| line.strip_prefix("ip="))?
        .trim()
        .parse()
        .ok()
}

pub(crate) async fn mark(server: &Hosted, key: &str) -> Result<String> {
    let view = server.cluster.view().await.ok().flatten();
    let cluster = view.ok_or("There's no cluster yet.")?.id;
    Ok(fingerprint(&[&cluster, key]))
}

async fn reconcile(
    server: &Node,
    spec: &Spec,
    groups: &BTreeMap<String, Group>,
    entries: &BTreeSet<u64>,
    memory: &mut Memory,
) {
    let text = match server.vaults.server_secrets(KEPT).await {
        Ok(found) => found.into_iter().next_back().map(|(_, text)| text),
        Err(error) => {
            let message = format!("Waiting for the server vault: {error}");
            memory.say("kept", Err(message));
            return;
        }
    };
    let mut saved = read_saved(text.as_deref());
    if groups.is_empty() && saved.kept.is_empty() {
        return;
    }
    let seen = server.cluster.public_addresses().await;
    let now = Instant::now();
    let addresses = settle(&mut saved.addresses, entries, &seen, &mut memory.missing, now);
    let before = std::mem::take(&mut saved.problems);
    let mut pointed = BTreeSet::new();
    for (key, group) in groups {
        let lookup = spec.lookup(&group.service);
        let Some(token) = token_for(server, &lookup, &group.secret).await else {
            saved.problems.insert(key.clone(), missing(&group.secret, group.at.as_ref()));
            continue;
        };
        if let Some(moved) = saved.kept.get(key).filter(|kept| kept.at != group.at) {
            if let Err(problem) = remove(server, spec, key, moved).await {
                saved.problems.insert(key.clone(), problem);
                continue;
            }
            saved.kept.remove(key);
        }
        if addresses.is_empty() {
            saved.problems.insert(
                key.clone(),
                "There's no entry with a public address to point DNS records at yet. Turn one on with ports 80 and 443 open, and check that it can reach the internet.".into(),
            );
            continue;
        }
        let hosts: Vec<&str> = group.hosts.iter().map(String::as_str).collect();
        let ips: Vec<String> = addresses.iter().map(IpAddr::to_string).collect();
        let print = fingerprint(&[&token, &hosts.join(","), &ips.join(",")]);
        let fresh = memory
            .checked
            .get(key)
            .is_some_and(|(have, at)| *have == print && at.elapsed() < RECHECK);
        if fresh && saved.kept.contains_key(key) {
            if let Some(problem) = before.get(key) {
                saved.problems.insert(key.clone(), problem.clone());
            }
            pointed.extend(group.hosts.iter().cloned());
            continue;
        }
        let (zones, made) =
            saved.kept.get(key).map(|k| (k.zones.clone(), k.hosts.clone())).unwrap_or_default();
        let mut kept = Kept {
            service: group.service.clone(),
            project: (key != CLUSTER_FILE).then(|| key.clone()),
            secret: group.secret.clone(),
            zones: BTreeSet::new(),
            at: group.at.clone(),
            hosts: BTreeSet::new(),
        };
        let published = match &group.at {
            None => {
                let cf = Cloudflare::new(server.cloud.http(), &token);
                publish(server, &cf, key, group, &addresses, &zones).await
            }
            Some(at) => {
                kept.hosts = made.union(&group.hosts).cloned().collect();
                saved.kept.insert(key.clone(), kept.clone());
                let place = Place { at, port: port(at, spec), token: &token };
                publish_at(server, place, key, &group.hosts, &addresses, &made).await
            }
        };
        let outcome = match published {
            Ok((zones, found)) => {
                kept.zones = zones;
                if kept.at.is_some() {
                    kept.hosts = group.hosts.clone();
                }
                saved.kept.insert(key.clone(), kept);
                pointed.extend(group.hosts.iter().cloned());
                match found.is_empty() {
                    true => Ok(()),
                    false => Err(found.join(" ")),
                }
            }
            Err(error) => Err(error),
        };
        match &outcome {
            Ok(()) => {
                memory.checked.insert(key.clone(), (print, Instant::now()));
            }
            Err(problem) => {
                memory.checked.remove(key);
                saved.problems.insert(key.clone(), problem.clone());
            }
        }
        memory.say(&format!("{key} publish"), outcome);
    }
    server.deployer.front.point(&pointed);
    let gone: Vec<String> = saved
        .kept
        .keys()
        .filter(|key| !groups.contains_key(*key))
        .cloned()
        .collect();
    for key in gone {
        let what = format!("{key} remove");
        let outcome = remove(server, spec, &key, &saved.kept[&key]).await;
        if outcome.is_ok() {
            saved.kept.remove(&key);
            memory.checked.remove(&key);
        }
        memory.say(&what, outcome);
    }
    if saved.kept.is_empty() && groups.is_empty() {
        saved.addresses.clear();
    }
    let new = serde_json::to_string(&saved).unwrap_or_default();
    if text.as_deref() != Some(&new) {
        let outcome = server
            .vaults
            .set_secret_in(innos::vault::SERVER, "", KEPT, &new)
            .await
            .map_err(|error| format!("Couldn't save which DNS records are kept: {error}"));
        memory.say("kept", outcome);
    }
}

fn comment(mark: &str) -> String {
    format!("Points at your innaticalOS entries, kept by innos {mark}")
}

async fn publish(
    server: &Hosted,
    cf: &Cloudflare<'_>,
    key: &str,
    group: &Group,
    addresses: &BTreeSet<IpAddr>,
    before: &BTreeSet<String>,
) -> Result<(BTreeSet<String>, Vec<String>)> {
    let comment = comment(&mark(server, key).await?);
    let records: BTreeSet<Record> = addresses
        .iter()
        .map(|ip| Record {
            kind: if ip.is_ipv6() { "AAAA" } else { "A" },
            content: ip.to_string(),
            proxied: None,
        })
        .collect();
    let mut by_zone: BTreeMap<String, BTreeMap<String, BTreeSet<Record>>> = BTreeMap::new();
    for host in &group.hosts {
        let (zone, _) = cf.zone(host).await?;
        by_zone
            .entry(zone)
            .or_default()
            .insert(host.clone(), records.clone());
    }
    let zones: BTreeSet<String> = by_zone.keys().cloned().collect();
    let mut problems = Vec::new();
    for zone in before.union(&zones) {
        let want = by_zone.remove(zone).unwrap_or_default();
        cf.sync_dns(zone, &comment, &want, &mut problems).await?;
    }
    Ok((zones, problems))
}

fn missing(secret: &str, at: Option<&At>) -> String {
    match at {
        None => missing_token(secret),
        Some(at) => format!("Set the secret {secret} to {}.", at.key()),
    }
}

fn port(at: &At, spec: &Spec) -> u16 {
    match at {
        At::Own(to) => to.port(spec),
        _ => 0,
    }
}

struct Place<'a> {
    at: &'a At,
    port: u16,
    token: &'a str,
}

async fn publish_at(
    server: &Hosted,
    place: Place<'_>,
    key: &str,
    hosts: &BTreeSet<String>,
    addresses: &BTreeSet<IpAddr>,
    before: &BTreeSet<String>,
) -> Result<(BTreeSet<String>, Vec<String>)> {
    let zones = Zones::open(server, place.at, place.port, place.token).await?;
    let mark = format!("innos {}", mark(server, key).await?);
    for host in before.difference(hosts).filter(|host| zones.zone(host).is_ok()) {
        zones.point(host, &mark, &BTreeSet::new()).await?;
    }
    let mut problems = Vec::new();
    for host in hosts {
        if !zones.point(host, &mark, addresses).await? {
            problems.push(format!(
                "{host} already has a DNS record that innos didn't make. Delete it and innos will make its own."
            ));
        }
    }
    Ok((BTreeSet::new(), problems))
}

async fn remove(server: &Hosted, spec: &Spec, key: &str, kept: &Kept) -> Result<()> {
    if let Some(At::Own(To::Service(provider))) = &kept.at
        && !spec.services.contains_key(provider)
    {
        tracing::warn!(provider, "the DNS records innos made are left, because the service that keeps them is gone");
        return Ok(());
    }
    let lookup = Lookup {
        service: &kept.service,
        from: None,
        project: kept.project.as_deref(),
        preview: None,
    };
    let Some(token) = token_for(server, &lookup, &kept.secret).await else {
        tracing::warn!(
            secret = kept.secret,
            "the DNS records innos made are left, because the secret for them is gone"
        );
        return Ok(());
    };
    if let Some(at) = &kept.at {
        let place = Place { at, port: port(at, spec), token: &token };
        let nothing = BTreeSet::new();
        return publish_at(server, place, key, &nothing, &BTreeSet::new(), &kept.hosts).await.map(drop);
    }
    let cf = Cloudflare::new(server.cloud.http(), &token);
    let comment = comment(&mark(server, key).await?);
    for zone in &kept.zones {
        cf.sync_dns(zone, &comment, &BTreeMap::new(), &mut Vec::new())
            .await?;
    }
    Ok(())
}

/// Proves that a domain is ours with a DNS record, which is the only way to get a wildcard certificate.
pub struct Check<'a> {
    server: &'a Hosted,
    token: String,
    zone: String,
    name: String,
    comment: String,
    elsewhere: Option<(Zones<'a>, Mutex<Vec<String>>)>,
}

impl<'a> Check<'a> {
    pub async fn new(server: &'a Hosted, spec: &'a Spec, domain: &str) -> Result<Self> {
        let Some((service, secret)) = spec.dns_for(domain) else {
            return Err(format!(
                "A certificate for {domain} needs access to its DNS. Set dns on its service, like dns = \"${{CLOUDFLARE_TOKEN}}\", or certificate if you have your own."
            ));
        };
        let token = token_for(server, &spec.lookup(service), secret)
            .await
            .ok_or_else(|| missing(secret, spec.services[service].dns_at.as_ref()))?;
        let (zone, elsewhere) = match &spec.services[service].dns_at {
            None => {
                let (zone, _) = Cloudflare::new(server.cloud.http(), &token).zone(domain).await?;
                (zone, None)
            }
            Some(at) => {
                let zones = Zones::open(server, at, port(at, spec), &token).await?;
                (String::new(), Some((zones, Mutex::default())))
            }
        };
        let base = domain.trim_start_matches("*.");
        let check = Self {
            elsewhere,
            comment: format!("Certificate check by innos {}", mark(server, domain).await?),
            name: format!("_acme-challenge.{base}"),
            server,
            token,
            zone,
        };
        check.clean_up().await?;
        Ok(check)
    }

    fn cloudflare(&self) -> Cloudflare<'_> {
        Cloudflare::new(self.server.cloud.http(), &self.token)
    }

    pub async fn answer(&self, value: &str) -> Result<()> {
        if let Some((zones, answers)) = &self.elsewhere {
            answers.lock().unwrap().push(value.to_owned());
            zones.with(&self.name, Kind::Txt, value, true).await?;
            sleep(SPREAD_ELSEWHERE).await;
            return Ok(());
        }
        let record = json!({
            "type": "TXT",
            "name": self.name,
            "content": format!("\"{value}\""),
            "ttl": 60,
            "comment": self.comment,
        });
        self.cloudflare().add_record(&self.zone, record).await?;
        sleep(SPREAD).await;
        Ok(())
    }

    pub async fn clean_up(&self) -> Result<()> {
        if let Some((zones, answers)) = &self.elsewhere {
            let answers = std::mem::take(&mut *answers.lock().unwrap());
            for value in answers {
                zones.with(&self.name, Kind::Txt, &value, false).await?;
            }
            return Ok(());
        }
        let cf = self.cloudflare();
        for record in cf.records_with(&self.zone, &self.comment).await? {
            if let Some(id) = record["id"].as_str() {
                cf.remove_record(&self.zone, id).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ips(list: &[&str]) -> BTreeSet<IpAddr> {
        list.iter().map(|ip| ip.parse().unwrap()).collect()
    }

    #[test]
    fn each_project_keeps_records_for_its_domains() {
        let spec = crate::deploy::parse_toml(
            "[projects.shop]\nmembers = ['web', 'api']\n\
             [services.web]\nimage = 'web'\nport = 80\ndomains = ['shop.com', '*.shop.com']\ndns = '${CF}'\n\
             [services.api]\nimage = 'api'\nport = 80\ndomains = ['shop.com/api']\ndns = '${CF}'\n\
             [services.blog]\nimage = 'blog'\nport = 80\ndomains = ['blog.com']\n",
        )
        .unwrap();
        let groups = wanted(&spec);
        assert_eq!(groups.len(), 1);
        let hosts = BTreeSet::from(["*.shop.com".to_owned(), "shop.com".to_owned()]);
        assert_eq!(groups["shop"].hosts, hosts);
        assert_eq!(spec.dns_for("shop.com"), Some(("api", "CF")));
        assert_eq!(spec.dns_for("blog.com"), None);
    }

    #[test]
    fn offline_entries_keep_their_records_for_a_while() {
        let start = Instant::now();
        let entries = BTreeSet::from([1, 2]);
        let (mut saved, mut missing) = (Addresses::new(), HashMap::new());
        let both = Addresses::from([
            (1, ips(&["203.0.113.1", "2001:db8::1"])),
            (2, ips(&["203.0.113.2"])),
            (3, ips(&["203.0.113.3"])),
        ]);
        let all = ips(&["203.0.113.1", "203.0.113.2", "2001:db8::1"]);
        let mut at = |entries: &BTreeSet<u64>, seen: &Addresses, after: Duration| {
            settle(&mut saved, entries, seen, &mut missing, start + after)
        };
        let minute = Duration::from_secs(60);
        assert_eq!(at(&entries, &both, Duration::ZERO), all);

        let one = Addresses::from([(1, both[&1].clone())]);
        assert_eq!(at(&entries, &one, minute), all);
        assert_eq!(at(&entries, &one, minute * 5), all);
        assert_eq!(at(&entries, &one, minute * 11), both[&1]);
        assert_eq!(at(&entries, &both, minute * 12), all);

        let nobody = Addresses::new();
        assert_eq!(at(&entries, &nobody, minute * 13), all);
        assert_eq!(at(&entries, &nobody, minute * 60), all);
        assert_eq!(at(&BTreeSet::from([2]), &both, minute * 61), both[&2]);
        assert_eq!(at(&BTreeSet::new(), &both, minute * 62), both[&2]);
    }

    #[test]
    fn an_entry_that_moves_gets_its_new_address_at_once() {
        let (mut saved, mut missing) = (Addresses::new(), HashMap::new());
        let entries = BTreeSet::from([1]);
        for address in ["203.0.113.1", "203.0.113.9"] {
            let seen = Addresses::from([(1, ips(&[address]))]);
            let found = settle(&mut saved, &entries, &seen, &mut missing, Instant::now());
            assert_eq!(found, ips(&[address]));
        }
    }

    #[test]
    fn reads_the_address_cloudflare_saw() {
        assert_eq!(said_address("fl=1\nip=203.0.113.7\nts=1\n"), "203.0.113.7".parse().ok());
        assert_eq!(said_address("ip=2001:db8::7\n"), "2001:db8::7".parse().ok());
        assert_eq!(said_address("fl=1\n"), None);
    }
}
