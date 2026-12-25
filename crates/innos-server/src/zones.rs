//! DNS records at providers other than Cloudflare.

use std::{collections::BTreeSet, net::IpAddr};

use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    autoscale::{
        Reply,
        aws::{Signing, between, encode, stamp},
        azure, call, google, plain,
    },
    deploy::outlet::{self, Sent, To},
    node::Hosted,
};

type Result<T> = std::result::Result<T, String>;
pub type Values = BTreeSet<String>;

const LASTS: u32 = 60;
const DIGITALOCEAN: &str = "https://api.digitalocean.com/v2";
const ROUTE53: &str = "route53.amazonaws.com";
const GOOGLE: &str = "https://dns.googleapis.com/dns/v1/projects";
const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/ndev.clouddns.readwrite";
const AZURE: &str = "https://management.azure.com";
const AZURE_VERSION: &str = "api-version=2018-05-01";
const PAGES: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum At {
    Digitalocean,
    Route53,
    Google,
    Azure,
    Own(To),
}

impl At {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "digitalocean" => Self::Digitalocean,
            "route53" => Self::Route53,
            "google" => Self::Google,
            "azure" => Self::Azure,
            _ => return None,
        })
    }

    /// What the secret for it has to hold.
    pub fn key(&self) -> &'static str {
        match self {
            Self::Digitalocean => "a DigitalOcean API token",
            Self::Route53 => "an AWS access key, as its ID and its secret with a colon between them",
            Self::Google => "a Google Cloud service account key",
            Self::Azure => "an Azure service principal, as the JSON that --json-auth prints",
            Self::Own(_) => "the token your DNS provider expects",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    A,
    Aaaa,
    Cname,
    Txt,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::Aaaa => "AAAA",
            Self::Cname => "CNAME",
            Self::Txt => "TXT",
        }
    }

    fn read(self, value: &str) -> String {
        match self {
            Self::A | Self::Aaaa => value.parse::<IpAddr>().map_or_else(|_| value.to_owned(), |ip| ip.to_string()),
            Self::Cname => value.trim_end_matches('.').to_owned(),
            Self::Txt => value.trim_matches('"').to_owned(),
        }
    }

    fn written(self, value: &str) -> String {
        match self {
            Self::Txt => format!("\"{value}\""),
            _ => value.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    id: String,
    name: String,
}

/// The name of a record inside its zone.
fn inside<'a>(name: &'a str, zone: &str) -> &'a str {
    match name.strip_suffix(zone) {
        Some("") => "@",
        Some(rest) => rest.trim_end_matches('.'),
        None => name,
    }
}

fn holds(zone: &str, host: &str) -> bool {
    host == zone || host.strip_suffix(zone).is_some_and(|rest| rest.ends_with('.'))
}

enum Session {
    Token(String),
    Aws { id: String, secret: String },
    Google { token: String, project: String },
    Azure { token: String, subscription: String },
}

pub struct Zones<'a> {
    server: &'a Hosted,
    at: &'a At,
    port: u16,
    session: Session,
    zones: Vec<Zone>,
}

fn whole(reply: Reply, what: impl Fn(&Reply) -> String) -> Result<Value> {
    match reply.status.is_success() {
        true => Ok(reply.json()),
        false => Err(what(&reply)),
    }
}

fn texts(list: &Value, key: &str) -> Vec<String> {
    let all = list.as_array().into_iter().flatten();
    all.filter_map(|one| one[key].as_str()).map(str::to_owned).collect()
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

fn unescaped(text: &str) -> String {
    text.replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

#[derive(Debug, PartialEq)]
struct Set {
    lasts: String,
    values: Values,
}

/// Route 53 answers with the first set at or after the one that's asked for.
fn route53_set(xml: &str, name: &str, kind: Kind) -> Option<Set> {
    let set = between(xml, "ResourceRecordSet").first().copied()?;
    let first = |tag: &str| between(set, tag).first().map(|text| text.trim().to_owned());
    let found = first("Name")?.replace("\\052", "*");
    if found.trim_end_matches('.') != name || first("Type")? != kind.name() {
        return None;
    }
    let mut values: Values = between(set, "Value").iter().map(|value| kind.read(&unescaped(value))).collect();
    values.extend(first("DNSName"));
    Some(Set { lasts: first("TTL").unwrap_or_default(), values })
}

fn route53_change(action: &str, name: &str, kind: Kind, set: &Set) -> String {
    let values: String = set
        .values
        .iter()
        .map(|value| format!("<ResourceRecord><Value>{}</Value></ResourceRecord>", escaped(&kind.written(value))))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<ChangeResourceRecordSetsRequest xmlns=\"https://route53.amazonaws.com/doc/2013-04-01/\"><ChangeBatch><Changes><Change>\
<Action>{action}</Action><ResourceRecordSet><Name>{}</Name><Type>{}</Type><TTL>{}</TTL>\
<ResourceRecords>{values}</ResourceRecords></ResourceRecordSet></Change></Changes></ChangeBatch></ChangeResourceRecordSetsRequest>",
        escaped(name),
        kind.name(),
        set.lasts,
    )
}

fn azure_values(properties: &Value, kind: Kind) -> Values {
    let found = match kind {
        Kind::A => texts(&properties["ARecords"], "ipv4Address"),
        Kind::Aaaa => texts(&properties["AAAARecords"], "ipv6Address"),
        Kind::Cname => properties["CNAMERecord"]["cname"].as_str().map(str::to_owned).into_iter().collect(),
        Kind::Txt => {
            let all = properties["TXTRecords"].as_array().into_iter().flatten();
            all.map(|one| one["value"].as_array().into_iter().flatten().filter_map(Value::as_str).collect()).collect()
        }
    };
    found.iter().map(|value| kind.read(value)).collect()
}

fn azure_properties(kind: Kind, values: &Values) -> Value {
    let (key, each): (_, fn(&String) -> Value) = match kind {
        Kind::A => ("ARecords", |ip| json!({ "ipv4Address": ip })),
        Kind::Aaaa => ("AAAARecords", |ip| json!({ "ipv6Address": ip })),
        Kind::Cname => ("CNAMERecords", |name| json!({ "cname": name })),
        Kind::Txt => ("TXTRecords", |text| json!({ "value": [text] })),
    };
    let mut properties = json!({ "TTL": LASTS });
    properties[key] = values.iter().map(each).collect();
    properties
}

impl<'a> Zones<'a> {
    pub async fn open(server: &'a Hosted, at: &'a At, port: u16, key: &str) -> Result<Self> {
        let wrong = || format!("The secret for DNS has to hold {}.", at.key());
        let session = match at {
            At::Digitalocean | At::Own(_) => Session::Token(key.trim().to_owned()),
            At::Route53 => {
                let (id, secret) = key.trim().split_once(':').ok_or_else(wrong)?;
                Session::Aws { id: id.trim().to_owned(), secret: secret.trim().to_owned() }
            }
            At::Google => {
                let account: Value = serde_json::from_str(key).map_err(|_| wrong())?;
                let project = account["project_id"].as_str().filter(|project| plain(project)).ok_or_else(wrong)?;
                let token = google::token(&account, GOOGLE_SCOPE)
                    .await
                    .map_err(|error| error.replace("GOOGLE_CREDENTIALS", "The secret for DNS"))?;
                Session::Google { token, project: project.to_owned() }
            }
            At::Azure => {
                let account: Value = serde_json::from_str(key).map_err(|_| wrong())?;
                let read = |name: &str| account[name].as_str().ok_or_else(wrong);
                let (tenant, subscription) = (read("tenantId")?, read("subscriptionId")?);
                if !plain(tenant) || !plain(subscription) {
                    return Err(wrong());
                }
                let token = azure::token(tenant, read("clientId")?, read("clientSecret")?).await?;
                Session::Azure { token, subscription: subscription.to_owned() }
            }
        };
        let mut zones = Self { server, at, port, session, zones: Vec::new() };
        zones.zones = zones.list().await?;
        Ok(zones)
    }

    /// The closest zone a name is in.
    pub fn zone(&self, host: &str) -> Result<&Zone> {
        let host = host.trim_start_matches("*.");
        let found = self.zones.iter().filter(|zone| holds(&zone.name, host));
        found.max_by_key(|zone| zone.name.len()).ok_or_else(|| {
            format!("There's no DNS zone for {host} that the secret for DNS gives access to.")
        })
    }

    async fn digitalocean(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let Session::Token(token) = &self.session else {
            return Err("DigitalOcean needs a token.".into());
        };
        let headers = [("authorization", format!("Bearer {token}")), ("content-type", "application/json".to_owned())];
        let body = body.map(|body| body.to_string().into_bytes()).unwrap_or_default();
        let reply = call(method, &format!("{DIGITALOCEAN}{path}"), &headers, body).await?;
        whole(reply, |reply| {
            let said = reply.json()["message"].as_str().map_or_else(|| reply.text(), str::to_owned);
            format!("DigitalOcean refused it: {said}")
        })
    }

    async fn route53(&self, method: Method, path: &str, query: &[(&str, &str)], body: String) -> Result<String> {
        let Session::Aws { id, secret } = &self.session else {
            return Err("Route 53 needs an access key.".into());
        };
        let at = stamp(innos::now());
        let query: Vec<String> = query.iter().map(|(key, value)| format!("{key}={}", encode(value))).collect();
        let query = query.join("&");
        let signing = Signing { access: id, secret, region: "us-east-1", service: "route53", at: &at };
        let signed = [("host", ROUTE53), ("x-amz-date", at.as_str())];
        let path = format!("/2013-04-01/{path}");
        let authorization = signing.authorization(method.as_str(), &path, &query, &signed, body.as_bytes());
        let headers = [("x-amz-date", at.clone()), ("authorization", authorization), ("content-type", "text/xml".to_owned())];
        let reply = call(method, &format!("https://{ROUTE53}{path}?{query}"), &headers, body.into_bytes()).await?;
        let text = String::from_utf8_lossy(&reply.body).into_owned();
        match reply.status.is_success() {
            true => Ok(text),
            false => {
                let said = between(&text, "Message").first().map_or_else(|| reply.text(), |said| unescaped(said));
                Err(format!("Route 53 refused it: {said}"))
            }
        }
    }

    async fn google(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<Value>> {
        let Session::Google { token, project } = &self.session else {
            return Err("Google Cloud DNS needs a service account.".into());
        };
        let headers = [("authorization", format!("Bearer {token}")), ("content-type", "application/json".to_owned())];
        let body = body.map(|body| body.to_string().into_bytes()).unwrap_or_default();
        let reply = call(method, &format!("{GOOGLE}/{project}/managedZones{path}"), &headers, body).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        whole(reply, |reply| format!("Google Cloud DNS refused it: {}", google::problem(reply))).map(Some)
    }

    async fn azure(&self, method: Method, url: &str, body: Option<Value>) -> Result<Option<Value>> {
        let Session::Azure { token, .. } = &self.session else {
            return Err("Azure DNS needs a service principal.".into());
        };
        if !url.starts_with(&format!("{AZURE}/")) {
            return Err("Azure sent an address that isn't its own.".into());
        }
        let headers = [("authorization", format!("Bearer {token}")), ("content-type", "application/json".to_owned())];
        let body = body.map(|body| body.to_string().into_bytes()).unwrap_or_default();
        let reply = call(method, url, &headers, body).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        whole(reply, |reply| format!("Azure DNS refused it: {}", google::problem(reply))).map(Some)
    }

    async fn own(&self, to: &To, method: Method, path: String, body: Value) -> Result<Value> {
        let Session::Token(token) = &self.session else {
            return Err("Your DNS provider needs a token.".into());
        };
        let body = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        let headers = vec![("authorization", format!("Bearer {token}"))];
        let sent = Sent { method, path, headers, body };
        let (status, body) = outlet::send(self.server, to, self.port, sent).await?;
        whole(Reply { status, body, location: None }, |reply| {
            let said = reply.json()["error"].as_str().map_or_else(|| reply.text(), str::to_owned);
            format!("Your DNS provider answered {}: {said}", reply.status)
        })
    }

    async fn list(&self) -> Result<Vec<Zone>> {
        let mut found = Vec::new();
        match self.at {
            At::Digitalocean => {
                for page in 1..=PAGES {
                    let reply = self.digitalocean(Method::GET, &format!("/domains?per_page=200&page={page}"), None).await?;
                    let names = texts(&reply["domains"], "name");
                    let last = names.len() < 200;
                    found.extend(names.into_iter().map(|name| Zone { id: name.clone(), name }));
                    if last {
                        break;
                    }
                }
            }
            At::Route53 => {
                let mut marker = String::new();
                for _ in 0..PAGES {
                    let mut query = vec![("maxitems", "100")];
                    if !marker.is_empty() {
                        query.insert(0, ("marker", &marker));
                    }
                    let reply = self.route53(Method::GET, "hostedzone", &query, String::new()).await?;
                    for zone in between(&reply, "HostedZone") {
                        let first = |tag: &str| between(zone, tag).first().map(|text| text.trim().to_owned());
                        if let (Some(id), Some(name)) = (first("Id"), first("Name"))
                            && first("PrivateZone").as_deref() != Some("true")
                        {
                            let id = id.trim_start_matches("/hostedzone/").to_owned();
                            found.push(Zone { id, name: name.trim_end_matches('.').to_owned() });
                        }
                    }
                    match between(&reply, "NextMarker").first() {
                        Some(next) => marker = (*next).to_owned(),
                        None => break,
                    }
                }
            }
            At::Google => {
                let mut token = String::new();
                for _ in 0..PAGES {
                    let page = if token.is_empty() { String::new() } else { format!("?pageToken={}", encode(&token)) };
                    let reply = self.google(Method::GET, &page, None).await?.unwrap_or_default();
                    for zone in reply["managedZones"].as_array().into_iter().flatten() {
                        if let (Some(id), Some(name)) = (zone["name"].as_str(), zone["dnsName"].as_str())
                            && zone["visibility"] != "private"
                        {
                            found.push(Zone { id: id.to_owned(), name: name.trim_end_matches('.').to_owned() });
                        }
                    }
                    match reply["nextPageToken"].as_str() {
                        Some(next) => token = next.to_owned(),
                        None => break,
                    }
                }
            }
            At::Azure => {
                let Session::Azure { subscription, .. } = &self.session else {
                    return Ok(found);
                };
                let mut url =
                    format!("{AZURE}/subscriptions/{subscription}/providers/Microsoft.Network/dnszones?{AZURE_VERSION}");
                for _ in 0..PAGES {
                    let reply = self.azure(Method::GET, &url, None).await?.unwrap_or_default();
                    for zone in reply["value"].as_array().into_iter().flatten() {
                        if let (Some(id), Some(name)) = (zone["id"].as_str(), zone["name"].as_str()) {
                            found.push(Zone { id: id.to_owned(), name: name.to_owned() });
                        }
                    }
                    match reply["nextLink"].as_str() {
                        Some(next) => url = next.to_owned(),
                        None => break,
                    }
                }
            }
            At::Own(to) => {
                let reply = self.own(to, Method::GET, "/zones".into(), Value::Null).await?;
                let names = reply["zones"].as_array().into_iter().flatten().filter_map(Value::as_str);
                found.extend(names.map(|name| {
                    let name = name.trim_end_matches('.').to_owned();
                    Zone { id: name.clone(), name }
                }));
            }
        }
        for zone in &mut found {
            zone.name.make_ascii_lowercase();
        }
        Ok(found)
    }

    async fn digitalocean_records(&self, zone: &Zone, name: &str, kind: Kind) -> Result<Vec<(u64, String)>> {
        let path = format!("/domains/{}/records?per_page=200&type={}&name={}", zone.name, kind.name(), encode(name));
        let reply = self.digitalocean(Method::GET, &path, None).await?;
        let found = reply["domain_records"].as_array().into_iter().flatten();
        Ok(found.filter_map(|one| Some((one["id"].as_u64()?, kind.read(one["data"].as_str()?)))).collect())
    }

    async fn route53_set(&self, zone: &Zone, name: &str, kind: Kind) -> Result<Option<Set>> {
        let query = [("maxitems", "1"), ("name", name), ("type", kind.name())];
        let reply = self.route53(Method::GET, &format!("hostedzone/{}/rrset", zone.id), &query, String::new()).await?;
        Ok(route53_set(&reply, name, kind))
    }

    fn azure_url(&self, zone: &Zone, name: &str, kind: Kind) -> String {
        format!("{AZURE}{}/{}/{}?{AZURE_VERSION}", zone.id, kind.name(), encode(inside(name, &zone.name)))
    }

    pub async fn get(&self, zone: &Zone, name: &str, kind: Kind) -> Result<Values> {
        match self.at {
            At::Digitalocean => {
                let found = self.digitalocean_records(zone, name, kind).await?;
                Ok(found.into_iter().map(|(_, value)| value).collect())
            }
            At::Route53 => Ok(self.route53_set(zone, name, kind).await?.map(|set| set.values).unwrap_or_default()),
            At::Google => {
                let path = format!("/{}/rrsets/{}./{}", zone.id, encode(name), kind.name());
                let reply = self.google(Method::GET, &path, None).await?.unwrap_or_default();
                let found = reply["rrdatas"].as_array().into_iter().flatten().filter_map(Value::as_str);
                Ok(found.map(|value| kind.read(value)).collect())
            }
            At::Azure => {
                let reply = self.azure(Method::GET, &self.azure_url(zone, name, kind), None).await?.unwrap_or_default();
                Ok(azure_values(&reply["properties"], kind))
            }
            At::Own(to) => {
                let path = format!("/records?name={}&type={}", encode(name), kind.name());
                let reply = self.own(to, Method::GET, path, Value::Null).await?;
                let found = reply["values"].as_array().into_iter().flatten().filter_map(Value::as_str);
                Ok(found.map(|value| kind.read(value)).collect())
            }
        }
    }

    /// Makes these the only values, or takes the record away without any.
    pub async fn set(&self, zone: &Zone, name: &str, kind: Kind, values: &Values) -> Result<()> {
        if let At::Own(to) = self.at {
            let body = json!({ "name": name, "type": kind.name(), "values": values, "ttl": LASTS });
            return self.own(to, Method::PUT, "/records".into(), body).await.map(drop);
        }
        if let At::Digitalocean = self.at {
            let mut spare = Vec::new();
            let mut missing = values.clone();
            for (id, value) in self.digitalocean_records(zone, name, kind).await? {
                if !missing.remove(&value) {
                    spare.push(id);
                }
            }
            let records = format!("/domains/{}/records", zone.name);
            for value in missing {
                let body = json!({ "type": kind.name(), "name": inside(name, &zone.name), "data": value, "ttl": LASTS });
                self.digitalocean(Method::POST, &records, Some(body)).await?;
            }
            for id in spare {
                self.digitalocean(Method::DELETE, &format!("{records}/{id}"), None).await?;
            }
            return Ok(());
        }
        let before = self.get(zone, name, kind).await?;
        if before == *values {
            return Ok(());
        }
        match self.at {
            At::Route53 => {
                let (action, set) = match values.is_empty() {
                    false => ("UPSERT", Some(Set { lasts: LASTS.to_string(), values: values.clone() })),
                    true => ("DELETE", self.route53_set(zone, name, kind).await?),
                };
                if let Some(set) = set {
                    let body = route53_change(action, name, kind, &set);
                    self.route53(Method::POST, &format!("hostedzone/{}/rrset/", zone.id), &[], body).await?;
                }
            }
            At::Google => {
                let all = format!("/{}/rrsets", zone.id);
                let one = format!("{all}/{}./{}", encode(name), kind.name());
                let data: Vec<String> = values.iter().map(|value| kind.written(value)).collect();
                let body = json!({ "name": format!("{name}."), "type": kind.name(), "ttl": LASTS, "rrdatas": data });
                match (before.is_empty(), values.is_empty()) {
                    (_, true) => self.google(Method::DELETE, &one, None).await?,
                    (true, false) => self.google(Method::POST, &all, Some(body)).await?,
                    (false, false) => self.google(Method::PATCH, &one, Some(body)).await?,
                };
            }
            At::Azure => {
                let url = self.azure_url(zone, name, kind);
                match values.is_empty() {
                    true => self.azure(Method::DELETE, &url, None).await?,
                    false => {
                        let body = json!({ "properties": azure_properties(kind, values) });
                        self.azure(Method::PUT, &url, Some(body)).await?
                    }
                };
            }
            At::Digitalocean | At::Own(_) => {}
        }
        Ok(())
    }

    /// Adds one value to a record that others may be using too, or takes it off.
    pub async fn with(&self, name: &str, kind: Kind, value: &str, there: bool) -> Result<()> {
        let zone = self.zone(name)?;
        let mut values = self.get(zone, name, kind).await?;
        let changed = if there { values.insert(value.to_owned()) } else { values.remove(value) };
        match changed {
            true => self.set(zone, name, kind, &values).await,
            false => Ok(()),
        }
    }

    /// Points a name at these addresses, unless somebody else made its records.
    pub async fn point(&self, host: &str, mark: &str, addresses: &BTreeSet<IpAddr>) -> Result<bool> {
        let zone = self.zone(host)?;
        let owner = owner(host);
        let ours = self.get(zone, &owner, Kind::Txt).await?.contains(mark);
        if !ours {
            if addresses.is_empty() {
                return Ok(true);
            }
            for kind in [Kind::A, Kind::Aaaa, Kind::Cname] {
                if !self.get(zone, host, kind).await?.is_empty() {
                    return Ok(false);
                }
            }
            self.set(zone, &owner, Kind::Txt, &Values::from([mark.to_owned()])).await?;
        }
        for (kind, six) in [(Kind::A, false), (Kind::Aaaa, true)] {
            let values = addresses.iter().filter(|ip| ip.is_ipv6() == six).map(IpAddr::to_string).collect();
            self.set(zone, host, kind, &values).await?;
        }
        if addresses.is_empty() {
            self.set(zone, &owner, Kind::Txt, &Values::new()).await?;
        }
        Ok(true)
    }
}

/// The record that says innos made the ones for a name, since other providers have no comments.
fn owner(host: &str) -> String {
    match host.strip_prefix("*.") {
        Some(base) => format!("_innos-wildcard.{base}"),
        None => format!("_innos.{host}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(list: &[&str]) -> Values {
        list.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn names_fit_their_zone() {
        assert_eq!(inside("example.com", "example.com"), "@");
        assert_eq!(inside("*.shop.example.com", "example.com"), "*.shop");
        assert!(holds("example.com", "a.example.com") && holds("example.com", "example.com"));
        assert!(!holds("example.com", "badexample.com"));
        assert_eq!(owner("*.example.com"), "_innos-wildcard.example.com");
        assert_eq!(owner("shop.example.com"), "_innos.shop.example.com");
    }

    #[test]
    fn reads_and_writes_route53_records() {
        let xml = "<ListResourceRecordSetsResponse><ResourceRecordSets><ResourceRecordSet><Name>\\052.example.com.</Name>\
            <Type>A</Type><TTL>300</TTL><ResourceRecords><ResourceRecord><Value>203.0.113.1</Value></ResourceRecord>\
            <ResourceRecord><Value>203.0.113.2</Value></ResourceRecord></ResourceRecords></ResourceRecordSet></ResourceRecordSets>";
        let set = route53_set(xml, "*.example.com", Kind::A).unwrap();
        assert_eq!(set, Set { lasts: "300".into(), values: values(&["203.0.113.1", "203.0.113.2"]) });
        assert_eq!(route53_set(xml, "a.example.com", Kind::A), None, "it's the next set, not the one asked for");
        assert_eq!(route53_set(xml, "*.example.com", Kind::Txt), None);
        let alias = "<ResourceRecordSet><Name>a.com.</Name><Type>A</Type><AliasTarget><DNSName>b.com.</DNSName></AliasTarget></ResourceRecordSet>";
        assert!(!route53_set(alias, "a.com", Kind::A).unwrap().values.is_empty(), "an alias counts as taken");
        let text = Set { lasts: "60".into(), values: values(&["a<b"]) };
        let change = route53_change("UPSERT", "a.com", Kind::Txt, &text);
        assert!(change.contains("<Value>&quot;a&lt;b&quot;</Value>"), "{change}");
        let back = format!("<ResourceRecordSet>{}</ResourceRecordSet>", between(&change, "ResourceRecordSet")[0]);
        assert_eq!(route53_set(&back, "a.com", Kind::Txt), Some(text));
    }

    #[test]
    fn reads_and_writes_azure_records() {
        for (kind, list) in [
            (Kind::A, values(&["203.0.113.1", "203.0.113.2"])),
            (Kind::Aaaa, values(&["2001:db8::1"])),
            (Kind::Txt, values(&["one", "two"])),
        ] {
            assert_eq!(azure_values(&azure_properties(kind, &list), kind), list);
        }
    }

    #[test]
    fn values_compare_however_they_are_written() {
        assert_eq!(Kind::Aaaa.read("2001:DB8:0::1"), "2001:db8::1");
        assert_eq!(Kind::Txt.read("\"abc\""), "abc");
        assert_eq!(Kind::Cname.read("a.com."), "a.com");
        assert_eq!(At::named("route53"), Some(At::Route53));
        assert_eq!(At::named("cloudflare"), None);
    }
}
