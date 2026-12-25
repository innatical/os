use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    HeaderMap, Request,
    body::Bytes,
    header::{self, HeaderName},
};
use innos::cloud::Http;
use serde::{Deserialize, Serialize};
use tokio::time::{sleep, timeout};

const LIST_URL: &str = "https://api.cloudflare.com/client/v4/ips";
const FRESH_FOR: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY: Duration = Duration::from_secs(60 * 60);
const IDLE: Duration = Duration::from_secs(5 * 60);
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 64 * 1024;
const WIDEST_V4: u32 = 8;
const WIDEST_V6: u32 = 16;

const BUILT_IN: &[&str] = &[
    "173.245.48.0/20",
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "141.101.64.0/18",
    "108.162.192.0/18",
    "190.93.240.0/20",
    "188.114.96.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
    "162.158.0.0/15",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "172.64.0.0/13",
    "131.0.72.0/22",
    "2400:cb00::/32",
    "2606:4700::/32",
    "2803:f800::/32",
    "2405:b500::/32",
    "2405:8100::/32",
    "2a06:98c0::/29",
    "2c0f:f248::/32",
];

pub fn strip(headers: &mut HeaderMap) {
    let names: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("cf-") || name.as_str() == "true-client-ip")
        .cloned()
        .collect();
    for name in names {
        headers.remove(name);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Net {
    v6: bool,
    base: u128,
    bits: u32,
}

impl From<Net> for String {
    fn from(net: Net) -> Self {
        let address: IpAddr = match net.v6 {
            true => Ipv6Addr::from(net.base).into(),
            false => Ipv4Addr::from(net.base as u32).into(),
        };
        format!("{address}/{}", net.bits)
    }
}

impl TryFrom<String> for Net {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::read(&text).ok_or("not an address or a range")
    }
}

impl Net {
    fn parse(text: &str) -> Option<Self> {
        let net = Self::read(text).filter(|_| text.contains('/'))?;
        let widest = if net.v6 { WIDEST_V6 } else { WIDEST_V4 };
        (net.bits >= widest).then_some(net)
    }

    /// Reads one address, or a range of any size.
    pub fn read(text: &str) -> Option<Self> {
        let (address, bits) = match text.trim().split_once('/') {
            Some((address, bits)) => (address, Some(bits.parse::<u32>().ok()?)),
            None => (text.trim(), None),
        };
        let (v6, value, width) = match address.parse::<IpAddr>().ok()? {
            IpAddr::V4(ip) => (false, u128::from(u32::from(ip)), 32),
            IpAddr::V6(ip) => (true, u128::from(ip), 128),
        };
        let bits = bits.unwrap_or(width);
        let fits = bits <= width && value & !mask(bits, width) == 0;
        fits.then_some(Self { v6, base: value, bits })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let (v6, value, width) = match ip.to_canonical() {
            IpAddr::V4(ip) => (false, u128::from(u32::from(ip)), 32),
            IpAddr::V6(ip) => (true, u128::from(ip), 128),
        };
        v6 == self.v6 && value & mask(self.bits, width) == self.base
    }
}

fn mask(bits: u32, width: u32) -> u128 {
    let all = if width == 32 {
        u128::from(u32::MAX)
    } else {
        u128::MAX
    };
    match bits {
        0 => 0,
        _ if bits >= width => all,
        _ => all & !(all >> bits),
    }
}

fn parse_all<'a>(list: impl IntoIterator<Item = &'a str>) -> Option<Vec<Net>> {
    let nets: Option<Vec<Net>> = list.into_iter().map(Net::parse).collect();
    nets.filter(|nets| nets.iter().any(|n| !n.v6) && nets.iter().any(|n| n.v6))
}

pub struct Ranges {
    nets: RwLock<Vec<Net>>,
}

impl Default for Ranges {
    fn default() -> Self {
        Self {
            nets: RwLock::new(parse_all(BUILT_IN.iter().copied()).unwrap_or_default()),
        }
    }
}

impl Ranges {
    pub fn contains(&self, ip: IpAddr) -> bool {
        self.nets.read().unwrap().iter().any(|n| n.contains(ip))
    }

    fn set(&self, nets: Vec<Net>) {
        *self.nets.write().unwrap() = nets;
    }
}

#[derive(Deserialize)]
struct Reply {
    success: bool,
    result: Lists,
}

#[derive(Deserialize)]
struct Lists {
    ipv4_cidrs: Vec<String>,
    ipv6_cidrs: Vec<String>,
}

fn read_reply(body: &[u8]) -> Option<(Vec<Net>, Vec<String>)> {
    let reply: Reply = serde_json::from_slice(body).ok()?;
    if !reply.success {
        return None;
    }
    let all: Vec<String> = reply
        .result
        .ipv4_cidrs
        .into_iter()
        .chain(reply.result.ipv6_cidrs)
        .collect();
    let nets = parse_all(all.iter().map(String::as_str))?;
    Some((nets, all))
}

async fn fetch(http: &Http) -> Result<(Vec<Net>, Vec<String>), String> {
    let request = Request::get(LIST_URL)
        .header(header::USER_AGENT, "innos")
        .body(Full::new(Bytes::new()))
        .map_err(|e| e.to_string())?;
    let response = timeout(TIMEOUT, http.request(request))
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Cloudflare answered {}", response.status()));
    }
    let body = timeout(
        TIMEOUT,
        Limited::new(response.into_body(), MAX_BODY).collect(),
    )
    .await
    .map_err(|_| "timed out".to_owned())?
    .map_err(|e| e.to_string())?
    .to_bytes();
    read_reply(&body).ok_or_else(|| "the list didn't look right".to_owned())
}

pub async fn keep_fresh(
    ranges: Arc<Ranges>,
    http: Http,
    saved: PathBuf,
    wanted: impl Fn() -> bool,
) {
    if let Ok(text) = tokio::fs::read_to_string(&saved).await
        && let Ok(list) = serde_json::from_str::<Vec<String>>(&text)
        && let Some(nets) = parse_all(list.iter().map(String::as_str))
    {
        ranges.set(nets);
    }
    loop {
        if !wanted() {
            sleep(IDLE).await;
            continue;
        }
        match fetch(&http).await {
            Ok((nets, list)) => {
                ranges.set(nets);
                let text = serde_json::to_string(&list).unwrap_or_default();
                if let Err(error) = tokio::fs::write(&saved, text).await {
                    tracing::debug!(%error, "saving Cloudflare's addresses");
                }
                sleep(FRESH_FOR).await;
            }
            Err(error) => {
                tracing::debug!(error, "fetching Cloudflare's addresses");
                sleep(RETRY).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn knows_cloudflares_addresses() {
        let ranges = Ranges::default();
        assert!(ranges.contains(ip("173.245.48.1")));
        assert!(ranges.contains(ip("104.23.255.255")));
        assert!(ranges.contains(ip("::ffff:162.159.1.1")));
        assert!(ranges.contains(ip("2606:4700:10::6816:1")));
        assert!(ranges.contains(ip("2a06:98c7:ffff::1")));
        assert!(!ranges.contains(ip("104.15.255.255")));
        assert!(!ranges.contains(ip("8.8.8.8")));
        assert!(!ranges.contains(ip("127.0.0.1")));
        assert!(!ranges.contains(ip("2606:4701::1")));
    }

    #[test]
    fn refuses_lists_that_would_trust_too_much() {
        assert!(Net::parse("0.0.0.0/0").is_none());
        assert!(Net::parse("10.0.0.0/7").is_none());
        assert!(Net::parse("::/0").is_none());
        assert!(Net::parse("2000::/3").is_none());
        assert!(Net::parse("104.16.0.1/13").is_none());
        assert!(Net::parse("104.16.0.0/33").is_none());
        assert!(Net::parse("1.2.3.4").is_none());
        assert!(Net::parse("1.2.3.4/32").is_some());
        assert!(
            Net::parse("2606:4700::1/128")
                .unwrap()
                .contains(ip("2606:4700::1"))
        );

        let good = br#"{"success":true,"result":{"ipv4_cidrs":["104.16.0.0/13"],"ipv6_cidrs":["2606:4700::/32"],"etag":"x"}}"#;
        let (nets, list) = read_reply(good).unwrap();
        assert_eq!(nets.len(), 2);
        assert_eq!(list, vec!["104.16.0.0/13", "2606:4700::/32"]);
        let wide = br#"{"success":true,"result":{"ipv4_cidrs":["0.0.0.0/0"],"ipv6_cidrs":["2606:4700::/32"]}}"#;
        assert!(read_reply(wide).is_none());
        let empty =
            br#"{"success":true,"result":{"ipv4_cidrs":[],"ipv6_cidrs":["2606:4700::/32"]}}"#;
        assert!(read_reply(empty).is_none());
        let failed = br#"{"success":false,"result":{"ipv4_cidrs":["104.16.0.0/13"],"ipv6_cidrs":["2606:4700::/32"]}}"#;
        assert!(read_reply(failed).is_none());
    }

    #[test]
    fn strips_every_cloudflare_header() {
        let mut headers = HeaderMap::new();
        for name in [
            "cf-connecting-ip",
            "cf-ipcountry",
            "cf-access-jwt-assertion",
            "true-client-ip",
            "x-request-id",
        ] {
            headers.insert(HeaderName::from_static(name), HeaderValue::from_static("1"));
        }
        strip(&mut headers);
        assert_eq!(headers.len(), 1);
        assert!(headers.contains_key("x-request-id"));
    }
}
