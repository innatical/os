use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use axum::http::{HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use super::{ServiceSpec, Spec, address, valid_domain};
use crate::cloudflare::Net;

const MOST: usize = 200;
const FIXED: [&str; 7] = [
    "connection",
    "content-length",
    "transfer-encoding",
    "upgrade",
    "trailer",
    "te",
    "keep-alive",
];

/// What happens to people who come in through a domain or a public port, before the service sees them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visitors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<Net>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub block: Vec<Net>,
    /// Whether requests have to come through Cloudflare's proxy or a tunnel.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cloudflare: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<SignIn>,
    /// Headers on answers. An empty one is taken off.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub redirects: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub proxy: bool,
    /// Whether someone keeps coming back to the same copy.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sticky: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub requests: u32,
    pub per: Duration,
}

/// Who may come in with their account. Without people or roles, that's everyone who has one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignIn {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub people: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub roles: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawVisitors {
    limit: Option<String>,
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    block: Vec<String>,
    #[serde(default)]
    cloudflare: bool,
    sign_in: Option<RawSignIn>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    redirects: BTreeMap<String, String>,
    #[serde(default)]
    proxy: bool,
    #[serde(default)]
    sticky: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawSignIn {
    Anyone(bool),
    Only(RawOnly),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOnly {
    #[serde(default)]
    people: Vec<String>,
    #[serde(default)]
    roles: Vec<String>,
}

impl Limit {
    fn read(text: &str) -> Option<Self> {
        let (count, per) = text.split_once('/')?;
        let per = match per.trim() {
            "s" => 1,
            "m" => 60,
            "h" => 60 * 60,
            _ => return None,
        };
        let requests = count.trim().parse().ok().filter(|count| (1..=1_000_000).contains(count))?;
        Some(Self { requests, per: Duration::from_secs(per) })
    }
}

fn nets(key: &str, texts: Vec<String>, problem: &mut impl FnMut(&str)) -> Vec<Net> {
    if texts.len() > MOST {
        problem(&format!("List at most {MOST} addresses in {key}."));
    }
    let mut found = Vec::new();
    for text in texts {
        match Net::read(&text) {
            Some(net) => found.push(net),
            None => problem(&format!(
                "{text} in {key} isn't an address or a range, like \"203.0.113.7\" or \"10.0.0.0/8\"."
            )),
        }
    }
    found
}

fn valid_target(to: &str) -> bool {
    let whole = to.strip_prefix("https://").or_else(|| to.strip_prefix("http://"));
    let fits = to.len() <= 1000 && to.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    fits && match whole {
        Some(rest) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            valid_domain(host.split(':').next().unwrap_or_default())
        }
        None => to.starts_with('/') && !to.starts_with("//"),
    }
}

fn redirect_problem(from: &str, to: &str) -> Option<String> {
    if !valid_target(to) {
        return Some(format!("{to} isn't somewhere to redirect to. Use a path like \"/new\" or an address like \"https://example.com\"."));
    }
    let (path, rest) = (from.starts_with('/'), from.ends_with("/*"));
    let known = match path {
        true => {
            let plain = from.strip_suffix("/*").unwrap_or(from);
            from.len() <= 1000 && !plain.contains(['*', '?', '#']) && from.bytes().all(|b| b.is_ascii_graphic())
        }
        false => address::valid_host(from) && !from.starts_with("*."),
    };
    if !known {
        return Some(format!("{from} isn't something to redirect. Use a path like \"/old\", everything under one like \"/old/*\", or one of the service's domains."));
    }
    if to.contains('*') && !(rest && to.ends_with("/*") && to.matches('*').count() == 1) {
        return Some(format!("{to} can only end in /* when the path it's for does too."));
    }
    let same = from == to || (rest && to.starts_with('/') && to.starts_with(from.trim_end_matches('*')));
    same.then(|| format!("The redirect from {from} goes around in a circle."))
}

impl RawVisitors {
    /// With `sealed`, the service does its own encryption, so nobody else sees its requests.
    pub fn check(self, domains: &[String], public: bool, sealed: bool, problem: &mut impl FnMut(&str)) -> Visitors {
        let limit = self.limit.as_deref().and_then(|text| {
            let found = Limit::read(text);
            if found.is_none() {
                problem("Set limit to how many requests a visitor may make, like \"20/s\", \"300/m\" or \"5000/h\".");
            }
            found
        });
        let allow = nets("allow", self.allow, problem);
        let block = nets("block", self.block, problem);
        let sign_in = match self.sign_in {
            None | Some(RawSignIn::Anyone(false)) => None,
            Some(RawSignIn::Anyone(true)) => Some(SignIn::default()),
            Some(RawSignIn::Only(only)) => {
                if only.people.is_empty() && only.roles.is_empty() {
                    problem("List people or roles in sign_in, or set it to true for everyone with an account.");
                }
                Some(SignIn {
                    people: only.people.iter().map(|name| name.trim().to_lowercase()).collect(),
                    roles: only.roles.into_iter().collect(),
                })
            }
        };
        let mut headers = BTreeMap::new();
        for (name, value) in self.headers {
            let name = name.to_lowercase();
            if HeaderName::from_bytes(name.as_bytes()).is_err() || FIXED.contains(&name.as_str()) {
                problem(&format!("{name} isn't a header that can be set."));
            } else if HeaderValue::from_str(&value).is_err() {
                problem(&format!("The header {name} has a value that can't be sent."));
            } else {
                headers.insert(name, value);
            }
        }
        if headers.len() + self.redirects.len() > MOST {
            problem(&format!("Use at most {MOST} headers and redirects."));
        }
        let mut redirects = BTreeMap::new();
        for (from, to) in self.redirects {
            let from = if from.starts_with('/') { from } else { from.to_lowercase() };
            if let Some(text) = redirect_problem(&from, &to) {
                problem(&text);
            } else if !from.starts_with('/') && !domains.iter().any(|d| address::covers(address::host(d), &from)) {
                problem(&format!("List {from} in domains, so people who go there reach this service first."));
            }
            redirects.insert(from, to);
        }
        let web =
            limit.is_some() || sign_in.is_some() || self.sticky || !headers.is_empty() || !redirects.is_empty();
        if web && domains.is_empty() {
            problem("limit, sign_in, sticky, headers and redirects are for people who come in through a domain, so list one in domains.");
        }
        if web && sealed {
            problem("With protocol = \"tls\" the entry can't read requests, so limit, sign_in, sticky, headers and redirects don't work.");
        }
        if self.cloudflare && domains.is_empty() {
            problem("cloudflare is for people who come in through a domain, so list one in domains.");
        }
        if self.cloudflare && sealed {
            problem("Cloudflare's proxy doesn't pass on a service's own encryption, so cloudflare doesn't work with protocol = \"tls\".");
        }
        if self.proxy && !public && !sealed {
            problem("proxy tells the service who connects to its public ports, so list one in public. Other services find the visitor's address in X-Forwarded-For.");
        }
        if domains.is_empty() && !public && !(allow.is_empty() && block.is_empty()) {
            problem("allow and block are for people who come in through a domain or a public port. Use reached_by for other services.");
        }
        Visitors {
            limit,
            allow,
            block,
            cloudflare: self.cloudflare,
            sign_in,
            headers,
            redirects,
            proxy: self.proxy,
            sticky: self.sticky,
        }
    }
}

impl Visitors {
    /// What it does to visitors of a domain, in a few words each.
    pub fn told(&self) -> Vec<String> {
        let mut told = Vec::new();
        if self.sign_in.is_some() {
            told.push("Asks people to sign in".to_owned());
        }
        if let Some(limit) = self.limit {
            let per = match limit.per.as_secs() {
                1 => "a second",
                60 => "a minute",
                _ => "an hour",
            };
            told.push(format!("{} requests {per} for each visitor", limit.requests));
        }
        if self.cloudflare {
            told.push("Only through Cloudflare".to_owned());
        }
        if !self.allow.is_empty() {
            told.push("Only from listed addresses".to_owned());
        }
        if !self.block.is_empty() {
            told.push("Blocks some addresses".to_owned());
        }
        if self.sticky {
            told.push("Keeps each visitor on one copy".to_owned());
        }
        told
    }
}

impl Spec {
    pub fn signs_in(&self) -> bool {
        self.services.values().any(ServiceSpec::signs_in)
    }
}

impl ServiceSpec {
    pub fn signs_in(&self) -> bool {
        self.visitors.as_ref().is_some_and(|visitors| visitors.sign_in.is_some())
    }

    pub fn only_cloudflare(&self) -> bool {
        self.visitors.as_ref().is_some_and(|visitors| visitors.cloudflare)
    }

    pub fn sticky(&self) -> bool {
        self.visitors.as_ref().is_some_and(|visitors| visitors.sticky)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{parse_toml, reading::needs};

    fn read(visitors: &str) -> Result<Visitors, String> {
        let text = format!(
            "[services.web]\nimage = \"web\"\nport = 80\npublic = [\"9000\"]\n\
             domains = [\"example.com\", \"www.example.com\"]\n[services.web.visitors]\n{visitors}"
        );
        let spec = parse_toml(&text).map_err(|problems| problems[0].message.clone())?;
        assert!(needs(&spec).contains("visitors"));
        Ok(spec.services["web"].visitors.clone().unwrap())
    }

    #[test]
    fn reads_what_visitors_may_do() {
        let visitors = read(
            r#"
            limit = "300/m"
            allow = ["10.0.0.0/8", "203.0.113.7", "2001:db8::/32"]
            block = ["10.0.0.1"]
            sign_in = { people = ["Ada"], roles = ["developer"] }
            headers = { X-Frame-Options = "DENY", Server = "" }
            redirects = { "/old" = "/new", "/docs/*" = "https://docs.example.com/*", "www.example.com" = "https://example.com" }
            proxy = true
            sticky = true
            "#,
        )
        .unwrap();
        assert_eq!(visitors.limit, Some(Limit { requests: 300, per: Duration::from_secs(60) }));
        assert!(visitors.allow[1].contains("203.0.113.7".parse().unwrap()));
        assert!(!visitors.allow[1].contains("203.0.113.8".parse().unwrap()));
        assert!(visitors.sign_in.as_ref().unwrap().people.contains("ada"));
        assert_eq!(visitors.told()[1], "300 requests a minute for each visitor");
        assert_eq!(visitors.headers["server"], "");
        assert!(visitors.sticky);
        let kept: Visitors = serde_json::from_value(serde_json::to_value(&visitors).unwrap()).unwrap();
        assert_eq!(kept, visitors);
        assert_eq!(read("sign_in = true").unwrap().sign_in, Some(SignIn::default()));
        assert_eq!(read("sign_in = false").unwrap().sign_in, None);
    }

    #[test]
    fn only_cloudflare_needs_a_domain_the_entry_can_read() {
        assert!(!read("proxy = true").unwrap().cloudflare);
        assert_eq!(read("cloudflare = true").unwrap().told(), ["Only through Cloudflare"]);
        let service = |rest: &str| parse_toml(&format!("[services.web]\nimage = \"web\"\nport = 80\n{rest}\nvisitors = {{ cloudflare = true }}"));
        assert!(needs(&service("domains = [\"example.com\"]").unwrap()).contains("cloudflare-only"));
        assert!(service("").is_err());
        assert!(service("domains = [\"example.com\"]\nprotocol = \"tls\"").is_err());
    }

    #[test]
    fn mistakes_are_explained() {
        for wrong in [
            "limit = \"300\"",
            "limit = \"0/s\"",
            "limit = \"5/day\"",
            "allow = [\"home\"]",
            "allow = [\"10.0.0.1/8\"]",
            "sign_in = {}",
            "headers = { \"Content-Length\" = \"1\" }",
            "headers = { \"a b\" = \"1\" }",
            "headers = { a = \"x\\ny\" }",
            "redirects = { \"/a\" = \"/a\" }",
            "redirects = { \"/a/*\" = \"/a/b/*\" }",
            "redirects = { \"/a\" = \"//evil\" }",
            "redirects = { \"/a\" = \"/b/*\" }",
            "redirects = { \"/a\" = \"javascript:x\" }",
            "redirects = { \"other.com\" = \"https://example.com\" }",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        let alone = |extra: &str| parse_toml(&format!("[services.web]\nimage = \"web\"\nport = 80\nvisitors = {{ {extra} }}"));
        for wrong in ["sign_in = true", "allow = [\"10.0.0.1\"]", "proxy = true", "sticky = true"] {
            assert!(alone(wrong).is_err(), "{wrong}");
        }
    }
}
