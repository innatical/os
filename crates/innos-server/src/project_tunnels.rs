use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, body::Bytes, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::{
    deploy::Spec,
    entry::{INTERNAL, PROJECT_TUNNEL_LABEL, keep_connector},
    node::Node,
    vaults::{Lookup, ServiceVaults},
};
use innos::cloud::Http;

const API: &str = "https://api.cloudflare.com/client/v4";
const EVERY: Duration = Duration::from_secs(30);
const RECHECK: Duration = Duration::from_secs(10 * 60);
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 4 * 1024 * 1024;
const CLUSTER_FILE: &str = "_cluster";
const PUBLISHED: &str = "INNOS_PUBLISHED_TUNNELS";

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
struct Wanted {
    service: String,
    secret: String,
    domains: BTreeSet<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Published {
    name: String,
    service: String,
    project: Option<String>,
    secret: String,
    account: String,
    tunnel: String,
    zones: BTreeSet<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    published: BTreeMap<String, Published>,
    #[serde(default)]
    problems: BTreeMap<String, String>,
}

struct Connector {
    fingerprint: String,
    token: String,
    at: Instant,
}

#[derive(Default)]
struct Memory {
    connectors: BTreeMap<String, Connector>,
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
                    tracing::warn!(tunnel = what, %message, "publishing through Cloudflare Tunnel");
                    self.said.insert(what.to_owned(), message);
                }
            }
        }
    }
}

fn wanted(spec: &Spec) -> BTreeMap<String, Wanted> {
    let mut found: BTreeMap<String, Wanted> = BTreeMap::new();
    for (name, service) in &spec.services {
        let Some(secret) = &service.tunnel else {
            continue;
        };
        let key = key_for(spec, name);
        found
            .entry(key)
            .or_insert_with(|| Wanted {
                service: name.clone(),
                secret: secret.clone(),
                domains: BTreeSet::new(),
            })
            .domains
            .extend(service.domains.iter().cloned());
    }
    found
}

fn tunnel_name(cluster: &str, key: &str) -> String {
    let cluster: String = cluster
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    match key {
        CLUSTER_FILE => format!("innos-{cluster}"),
        project => format!("innos-{cluster}-{project}"),
    }
}

fn container(key: &str) -> String {
    match key {
        CLUSTER_FILE => "innos-tunnel".into(),
        project => format!("innos-tunnel-{project}"),
    }
}

fn comment(name: &str) -> String {
    format!("Published by innos through the {name} tunnel")
}

fn fingerprint(parts: &[&str]) -> String {
    crate::visits::sha256(&parts.join("\n"))
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn token_for(server: &Node, lookup: &Lookup<'_>, secret: &str) -> Option<String> {
    server
        .vaults
        .resolve_in(lookup, &[secret.to_owned()])
        .await
        .ok()?
        .remove(secret)
        .map(|(value, _)| value)
}

fn missing_token(secret: &str) -> String {
    format!("Set the secret {secret} to a Cloudflare API token.")
}

pub fn key_for(spec: &Spec, service: &str) -> String {
    spec.project_of(service).unwrap_or(CLUSTER_FILE).to_owned()
}

pub async fn problems(server: &crate::node::Hosted) -> BTreeMap<String, String> {
    server
        .vaults
        .server_secrets(PUBLISHED)
        .await
        .ok()
        .and_then(|found| found.into_iter().next_back())
        .and_then(|(_, text)| serde_json::from_str::<Saved>(&text).ok())
        .map(|saved| saved.problems)
        .unwrap_or_default()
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
    let state = server.cluster.deploy_state().await.unwrap_or_default();
    let spec = state
        .deployed
        .as_ref()
        .and_then(|d| crate::deploy::parse_toml(&d.source).ok())
        .unwrap_or_default();
    let groups = wanted(&spec);
    let cluster = server
        .cluster
        .name()
        .await
        .unwrap_or_else(|| "cluster".into());
    let mut tokens = BTreeMap::new();
    for (key, group) in &groups {
        match token_for(server, &spec.lookup(&group.service), &group.secret).await {
            Some(token) => {
                tokens.insert(key.clone(), token);
                memory.say(&format!("{key} token"), Ok(()));
            }
            None => memory.say(&format!("{key} token"), Err(missing_token(&group.secret))),
        }
    }
    if server.cluster.leading().await {
        reconcile(server, &cluster, &groups, &tokens, memory).await;
    }
    let me = server.cluster.me().await;
    let entry = me.is_some_and(|me| traffic.entries.contains_key(&me));
    connect(server, &cluster, &groups, &tokens, entry, memory).await;
}

async fn reconcile(
    server: &Node,
    cluster: &str,
    groups: &BTreeMap<String, Wanted>,
    tokens: &BTreeMap<String, String>,
    memory: &mut Memory,
) {
    let saved = match server.vaults.server_secrets(PUBLISHED).await {
        Ok(found) => found.into_iter().next_back().map(|(_, text)| text),
        Err(error) => {
            memory.say(
                "published",
                Err(format!("Waiting for the server vault: {error}")),
            );
            return;
        }
    };
    let before: Saved = saved
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    let mut known = before.published;
    let mut problems = BTreeMap::new();
    for (key, group) in groups {
        let Some(token) = tokens.get(key) else {
            problems.insert(key.clone(), missing_token(&group.secret));
            continue;
        };
        let name = tunnel_name(cluster, key);
        let domains: Vec<&str> = group.domains.iter().map(String::as_str).collect();
        let print = fingerprint(&[&name, token, &domains.join(",")]);
        let fresh = memory
            .checked
            .get(key)
            .is_some_and(|(have, at)| *have == print && at.elapsed() < RECHECK);
        if fresh && known.contains_key(key) {
            if let Some(problem) = before.problems.get(key) {
                problems.insert(key.clone(), problem.clone());
            }
            continue;
        }
        let cf = Cloudflare::new(server.cloud.http(), token);
        let zones = known.get(key).map(|p| p.zones.clone()).unwrap_or_default();
        let what = format!("{key} publish");
        match publish(&cf, &name, &group.domains, &zones).await {
            Ok((account, tunnel, zones, found)) => {
                known.insert(
                    key.clone(),
                    Published {
                        name,
                        service: group.service.clone(),
                        project: (key != CLUSTER_FILE).then(|| key.clone()),
                        secret: group.secret.clone(),
                        account,
                        tunnel,
                        zones,
                    },
                );
                if found.is_empty() {
                    memory.checked.insert(key.clone(), (print, Instant::now()));
                    memory.say(&what, Ok(()));
                } else {
                    memory.checked.remove(key);
                    problems.insert(key.clone(), found.join(" "));
                    memory.say(&what, Err(found.join(" ")));
                }
            }
            Err(error) => {
                memory.checked.remove(key);
                problems.insert(key.clone(), error.clone());
                memory.say(&what, Err(error));
            }
        }
    }
    let gone: Vec<String> = known
        .keys()
        .filter(|key| !groups.contains_key(*key))
        .cloned()
        .collect();
    for key in gone {
        let published = known[&key].clone();
        let lookup = Lookup {
            service: &published.service,
            from: None,
            project: published.project.as_deref(),
        };
        let what = format!("{key} remove");
        let Some(token) = token_for(server, &lookup, &published.secret).await else {
            memory.say(
                &what,
                Err(format!(
                    "The {} tunnel and its DNS records are left in Cloudflare because the secret {} is gone.",
                    published.name, published.secret
                )),
            );
            known.remove(&key);
            continue;
        };
        let cf = Cloudflare::new(server.cloud.http(), &token);
        match unpublish(&cf, &published).await {
            Ok(()) => {
                known.remove(&key);
                memory.checked.remove(&key);
                memory.say(&what, Ok(()));
            }
            Err(error) => memory.say(&what, Err(error)),
        }
    }
    let text = serde_json::to_string(&Saved {
        published: known,
        problems,
    })
    .unwrap_or_default();
    let empty = serde_json::to_string(&Saved::default()).unwrap_or_default();
    if saved.as_deref().unwrap_or(&empty) != text {
        let outcome = server
            .vaults
            .set_secret_in(innos::vault::SERVER, "", PUBLISHED, &text)
            .await
            .map_err(|error| format!("Couldn't save the published tunnels: {error}"));
        memory.say("published", outcome);
    }
}

async fn publish(
    cf: &Cloudflare<'_>,
    name: &str,
    domains: &BTreeSet<String>,
    before: &BTreeSet<String>,
) -> Result<(String, String, BTreeSet<String>, Vec<String>)> {
    let mut account: Option<String> = None;
    let mut by_zone: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for domain in domains {
        let (zone, owner) = cf.zone(domain).await?;
        if account.as_ref().is_some_and(|have| *have != owner) {
            return Err("A project's tunnel domains must all be in one Cloudflare account.".into());
        }
        account = Some(owner);
        by_zone.entry(zone).or_default().insert(domain.clone());
    }
    let account = account.ok_or("The tunnel has no domains to publish.")?;
    let tunnel = match cf.find_tunnel(&account, name).await? {
        Some(id) => id,
        None => cf.create_tunnel(&account, name).await?,
    };
    cf.configure(&account, &tunnel, domains).await?;
    let target = format!("{tunnel}.cfargotunnel.com");
    let mut problems = Vec::new();
    let zones: BTreeSet<&String> = before.iter().chain(by_zone.keys()).collect();
    for zone in zones {
        let want = by_zone.get(zone).cloned().unwrap_or_default();
        cf.sync_dns(zone, name, &target, &want, &mut problems)
            .await?;
    }
    Ok((account, tunnel, by_zone.into_keys().collect(), problems))
}

async fn unpublish(cf: &Cloudflare<'_>, published: &Published) -> Result<()> {
    for zone in &published.zones {
        cf.sync_dns(zone, &published.name, "", &BTreeSet::new(), &mut Vec::new())
            .await?;
    }
    if cf
        .find_tunnel(&published.account, &published.name)
        .await?
        .is_some()
    {
        cf.call(
            Method::DELETE,
            &format!(
                "/accounts/{}/cfd_tunnel/{}",
                published.account, published.tunnel
            ),
            None,
        )
        .await?;
    }
    Ok(())
}

async fn connect(
    server: &Node,
    cluster: &str,
    groups: &BTreeMap<String, Wanted>,
    tokens: &BTreeMap<String, String>,
    entry: bool,
    memory: &mut Memory,
) {
    let mut running = BTreeSet::new();
    if entry {
        for (key, group) in groups {
            let Some(token) = tokens.get(key) else {
                continue;
            };
            let name = tunnel_name(cluster, key);
            let print = fingerprint(&[&name, token]);
            let cached = memory
                .connectors
                .get(key)
                .filter(|c| c.fingerprint == print && c.at.elapsed() < RECHECK)
                .map(|c| c.token.clone());
            let tunnel_token = match cached {
                Some(cached) => Some(cached),
                None => {
                    let cf = Cloudflare::new(server.cloud.http(), token);
                    let what = format!("{key} connect");
                    match connector_token(&cf, &name, &group.domains).await {
                        Ok(Some(found)) => {
                            memory.connectors.insert(
                                key.clone(),
                                Connector {
                                    fingerprint: print,
                                    token: found.clone(),
                                    at: Instant::now(),
                                },
                            );
                            memory.say(&what, Ok(()));
                            Some(found)
                        }
                        Ok(None) => None,
                        Err(error) => {
                            memory.say(&what, Err(error));
                            memory.connectors.get(key).map(|c| c.token.clone())
                        }
                    }
                }
            };
            let Some(tunnel_token) = tunnel_token else {
                continue;
            };
            let name = container(key);
            let file = server
                .data_dir
                .join("cloudflared")
                .join("projects")
                .join(key)
                .join("token");
            keep_connector(server, &name, &file, Some(&tunnel_token), Some(key)).await;
            running.insert(name);
        }
    }
    let listed = server
        .services
        .docker(&[
            "ps",
            "--all",
            "--filter",
            &format!("label={PROJECT_TUNNEL_LABEL}"),
            "--format",
            &format!("{{{{.Names}}}}\t{{{{.Label \"{PROJECT_TUNNEL_LABEL}\"}}}}"),
        ])
        .await
        .unwrap_or_default();
    for line in String::from_utf8_lossy(&listed).lines() {
        let Some((name, key)) = line.split_once('\t') else {
            continue;
        };
        if running.contains(name) {
            continue;
        }
        let _ = server.services.docker(&["rm", "--force", name]).await;
        if !key.is_empty() && !key.contains(['/', '.']) {
            let _ = std::fs::remove_dir_all(
                server
                    .data_dir
                    .join("cloudflared")
                    .join("projects")
                    .join(key),
            );
        }
        memory.connectors.remove(key);
    }
}

async fn connector_token(
    cf: &Cloudflare<'_>,
    name: &str,
    domains: &BTreeSet<String>,
) -> Result<Option<String>> {
    let Some(domain) = domains.first() else {
        return Ok(None);
    };
    let (_, account) = cf.zone(domain).await?;
    let Some(tunnel) = cf.find_tunnel(&account, name).await? else {
        return Ok(None);
    };
    let token = cf
        .call(
            Method::GET,
            &format!("/accounts/{account}/cfd_tunnel/{tunnel}/token"),
            None,
        )
        .await?;
    Ok(token.as_str().map(str::to_owned))
}

struct Cloudflare<'a> {
    http: &'a Http,
    token: &'a str,
}

impl<'a> Cloudflare<'a> {
    fn new(http: &'a Http, token: &'a str) -> Self {
        Self { http, token }
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{API}{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::USER_AGENT, "innos");
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Full::new(Bytes::from(body.to_string()))
            }
            None => Full::new(Bytes::new()),
        };
        let request = request.body(body).map_err(|e| e.to_string())?;
        let response = timeout(TIMEOUT, self.http.request(request))
            .await
            .map_err(|_| "Cloudflare didn't answer in time.".to_owned())?
            .map_err(|e| format!("Couldn't reach Cloudflare: {e}"))?;
        let status = response.status();
        let bytes = timeout(
            TIMEOUT,
            Limited::new(response.into_body(), MAX_BODY).collect(),
        )
        .await
        .map_err(|_| "Cloudflare didn't answer in time.".to_owned())?
        .map_err(|e| e.to_string())?
        .to_bytes();
        let reply: Value =
            serde_json::from_slice(&bytes).map_err(|_| format!("Cloudflare answered {status}."))?;
        if reply["success"].as_bool() != Some(true) {
            let message = reply["errors"][0]["message"]
                .as_str()
                .unwrap_or("no reason given");
            return Err(format!("Cloudflare refused it ({status}): {message}"));
        }
        Ok(reply["result"].clone())
    }

    async fn list(&self, path: &str) -> Result<Vec<Value>> {
        Ok(self
            .call(Method::GET, path, None)
            .await?
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    async fn zone(&self, domain: &str) -> Result<(String, String)> {
        let labels: Vec<&str> = domain.split('.').collect();
        for start in 0..labels.len().saturating_sub(1) {
            let candidate = labels[start..].join(".");
            if let Some(zone) = self
                .list(&format!("/zones?name={candidate}"))
                .await?
                .first()
            {
                let id = zone["id"].as_str().unwrap_or_default();
                let account = zone["account"]["id"].as_str().unwrap_or_default();
                if !id.is_empty() && !account.is_empty() {
                    return Ok((id.to_owned(), account.to_owned()));
                }
            }
        }
        Err(format!(
            "The Cloudflare token can't see a zone for {domain}. Give it DNS access to that zone."
        ))
    }

    async fn find_tunnel(&self, account: &str, name: &str) -> Result<Option<String>> {
        let found = self
            .list(&format!(
                "/accounts/{account}/cfd_tunnel?name={name}&is_deleted=false"
            ))
            .await?;
        Ok(found
            .iter()
            .find(|t| t["name"] == name)
            .and_then(|t| t["id"].as_str())
            .map(str::to_owned))
    }

    async fn create_tunnel(&self, account: &str, name: &str) -> Result<String> {
        let made = self
            .call(
                Method::POST,
                &format!("/accounts/{account}/cfd_tunnel"),
                Some(json!({ "name": name, "config_src": "cloudflare" })),
            )
            .await?;
        made["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Cloudflare didn't say which tunnel it made.".into())
    }

    async fn configure(
        &self,
        account: &str,
        tunnel: &str,
        domains: &BTreeSet<String>,
    ) -> Result<()> {
        let mut ingress: Vec<Value> = domains
            .iter()
            .map(|domain| json!({ "hostname": domain, "service": format!("http://localhost:{INTERNAL}") }))
            .collect();
        ingress.push(json!({ "service": "http_status:404" }));
        self.call(
            Method::PUT,
            &format!("/accounts/{account}/cfd_tunnel/{tunnel}/configurations"),
            Some(json!({ "config": { "ingress": ingress } })),
        )
        .await
        .map(|_| ())
    }

    async fn sync_dns(
        &self,
        zone: &str,
        name: &str,
        target: &str,
        want: &BTreeSet<String>,
        problems: &mut Vec<String>,
    ) -> Result<()> {
        let comment = comment(name);
        let ours = self
            .list(&format!(
                "/zones/{zone}/dns_records?per_page=500&comment.exact={}",
                comment.replace(' ', "%20")
            ))
            .await?;
        let mut have = BTreeSet::new();
        for record in &ours {
            let id = record["id"].as_str().unwrap_or_default();
            let domain = record["name"].as_str().unwrap_or_default();
            if !want.contains(domain) {
                self.call(
                    Method::DELETE,
                    &format!("/zones/{zone}/dns_records/{id}"),
                    None,
                )
                .await?;
                continue;
            }
            have.insert(domain.to_owned());
            if record["type"] != "CNAME" || record["content"] != target || record["proxied"] != true
            {
                self.call(
                    Method::PATCH,
                    &format!("/zones/{zone}/dns_records/{id}"),
                    Some(json!({ "type": "CNAME", "content": target, "proxied": true })),
                )
                .await?;
            }
        }
        for domain in want.difference(&have) {
            if !self
                .list(&format!("/zones/{zone}/dns_records?name={domain}"))
                .await?
                .is_empty()
            {
                problems.push(format!(
                    "{domain} already has a DNS record that innos didn't make. Delete it in Cloudflare and innos will point {domain} at the tunnel."
                ));
                continue;
            }
            self.call(
                Method::POST,
                &format!("/zones/{zone}/dns_records"),
                Some(json!({
                    "type": "CNAME",
                    "name": domain,
                    "content": target,
                    "proxied": true,
                    "ttl": 1,
                    "comment": comment,
                })),
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_project_gets_one_tunnel_for_all_its_domains() {
        let root = "[services.site]\nimage = 'site'\nport = 80\ndomains = ['example.com']\ntunnel = '${CF}'\n";
        let shop = "[services.api]\nimage = 'api'\nport = 80\ndomains = ['api.shop.com']\ntunnel = '${CLOUDFLARE_TOKEN}'\n\n\
                    [services.web]\nimage = 'web'\nport = 80\ndomains = ['shop.com', 'www.shop.com']\ntunnel = '${CLOUDFLARE_TOKEN}'\n\n\
                    [services.admin]\nimage = 'admin'\nport = 80\ndomains = ['admin.shop.com']\n";
        let projects = BTreeMap::from([("shop".to_owned(), shop.to_owned())]);
        let spec =
            crate::deploy::parse_toml(&crate::deploy::merge(root, &projects).unwrap()).unwrap();
        let groups = wanted(&spec);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups["shop"].secret, "CLOUDFLARE_TOKEN");
        assert_eq!(
            groups["shop"].domains,
            BTreeSet::from([
                "api.shop.com".into(),
                "shop.com".into(),
                "www.shop.com".into()
            ])
        );
        assert_eq!(groups[CLUSTER_FILE].secret, "CF");
        assert_eq!(tunnel_name("Pacific", "shop"), "innos-pacific-shop");
        assert_eq!(tunnel_name("Pacific", CLUSTER_FILE), "innos-pacific");
        assert_eq!(container("shop"), "innos-tunnel-shop");
    }

    #[test]
    fn a_tunnel_needs_a_secret_domains_and_one_token_per_project() {
        let bad = |text: &str| crate::deploy::parse_toml(text).is_err();
        assert!(bad(
            "[services.a]\nimage = 'a'\nport = 80\ntunnel = '${CF}'\n"
        ));
        assert!(bad(
            "[services.a]\nimage = 'a'\nport = 80\ndomains = ['a.com']\ntunnel = 'plain'\n"
        ));
        assert!(bad(
            "[services.a]\nimage = 'a'\nport = 80\ndomains = ['a.com']\ntunnel = '${ONE}'\n\
             [services.b]\nimage = 'b'\nport = 80\ndomains = ['b.com']\ntunnel = '${TWO}'\n"
        ));
        assert!(!bad(
            "[services.a]\nimage = 'a'\nport = 80\ndomains = ['a.com']\ntunnel = '${CF}'\n"
        ));
    }
}
