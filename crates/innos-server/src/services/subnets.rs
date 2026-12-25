use std::{collections::BTreeMap, fmt, net::Ipv4Addr};

use serde_json::{Map, Value, json};

use super::Services;

// Docker's own ranges only hold about 30 networks, and it hands them out from 172.17 up.
const BASES: [u8; 8] = [16, 30, 29, 28, 27, 26, 25, 24];
const BITS: u32 = 23;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subnet {
    at: u32,
    bits: u32,
}

impl fmt::Display for Subnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.at), self.bits)
    }
}

impl Subnet {
    pub fn parse(text: &str) -> Option<Self> {
        let (at, bits) = text.split_once('/')?;
        let (at, bits) = (at.parse::<Ipv4Addr>().ok()?, bits.parse().ok()?);
        (bits <= 32).then_some(Self { at: at.into(), bits })
    }

    fn overlaps(self, other: Self) -> bool {
        let shared = self.bits.min(other.bits);
        (self.at ^ other.at).checked_shr(32 - shared).unwrap_or(0) == 0
    }

    fn ours(self) -> bool {
        let [first, second, ..] = Ipv4Addr::from(self.at).octets();
        self.bits == BITS && first == 172 && BASES.contains(&second)
    }
}

fn free(taken: &[Subnet]) -> Option<Subnet> {
    let each = BASES.into_iter().flat_map(|base| {
        let start = u32::from(Ipv4Addr::new(172, base, 0, 0));
        (0..1 << (BITS - 16)).map(move |n| Subnet { at: start + (n << (32 - BITS)), bits: BITS })
    });
    let mut each = each.filter(|subnet| !taken.iter().any(|other| subnet.overlaps(*other)));
    each.next()
}

/// The networks this machine reaches, as Linux lists them, so none of them gets covered.
fn routes(table: &str) -> Vec<Subnet> {
    let number = |hex: &str| u32::from_str_radix(hex, 16).ok().map(u32::swap_bytes);
    let read = |line: &str| {
        let mut fields = line.split_whitespace();
        let (at, mask) = (number(fields.nth(1)?)?, number(fields.nth(5)?)?);
        (mask != 0).then_some(Subnet { at, bits: mask.leading_ones() })
    };
    table.lines().skip(1).filter_map(read).collect()
}

/// The networks compose makes for a service, by their names in the file and in Docker.
fn made(config: &Value) -> BTreeMap<&str, &str> {
    let networks = config["networks"].as_object().into_iter().flatten();
    networks
        .filter(|(_, network)| network["external"] != true)
        .filter(|(_, network)| network["ipam"]["config"].as_array().is_none_or(Vec::is_empty))
        .filter_map(|(key, network)| Some((key.as_str(), network["name"].as_str()?)))
        .collect()
}

impl Services {
    pub(super) async fn subnet_overlay(&self, config: &Value) -> Option<String> {
        let made = made(config);
        let names: Vec<&str> = made.values().copied().collect();
        let chosen = self.subnets_for(&names).await;
        let networks: Map<String, Value> = made
            .into_iter()
            .filter_map(|(key, name)| {
                let subnet = chosen.get(name)?.to_string();
                Some((key.to_owned(), json!({ "ipam": { "config": [{ "subnet": subnet }] } })))
            })
            .collect();
        (!networks.is_empty()).then(|| json!({ "networks": networks }).to_string())
    }

    /// A network that Docker already gave an address range keeps it, so it isn't named here.
    pub(super) async fn subnets_for(&self, names: &[&str]) -> BTreeMap<String, Subnet> {
        if names.is_empty() {
            return BTreeMap::new();
        }
        let mut chosen = self.subnets.lock().await;
        let Ok(known) = self.docker.networks().await else {
            return BTreeMap::new();
        };
        chosen.retain(|name, _| !known.contains_key(name));
        let table = tokio::fs::read_to_string("/proc/net/route").await.unwrap_or_default();
        let mut taken = routes(&table);
        taken.extend(known.values().flatten());
        let mut found = BTreeMap::new();
        for name in names {
            let subnet = match known.get(*name) {
                Some(has) => has.iter().copied().find(|subnet| subnet.ours()),
                None => {
                    let kept = chosen.get(*name).copied();
                    let others = chosen.iter().filter(|(other, _)| other != name).map(|(_, subnet)| *subnet);
                    let taken: Vec<Subnet> = taken.iter().copied().chain(others).collect();
                    let kept = kept.filter(|kept| !taken.iter().any(|other| kept.overlaps(*other)));
                    let subnet = kept.or_else(|| free(&taken));
                    if let Some(subnet) = subnet {
                        chosen.insert((*name).to_owned(), subnet);
                    }
                    subnet
                }
            };
            if let Some(subnet) = subnet {
                found.insert((*name).to_owned(), subnet);
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subnet(text: &str) -> Subnet {
        Subnet::parse(text).unwrap()
    }

    #[test]
    fn finds_room_for_many_networks_without_covering_others() {
        let mut taken = vec![subnet("172.17.0.0/16"), subnet("172.16.0.0/22"), subnet("172.28.0.0/16")];
        for _ in 0..800 {
            let next = free(&taken).unwrap();
            assert!(next.ours() && !taken.iter().any(|other| other.overlaps(next)), "{next}");
            taken.push(next);
        }
        assert_eq!(taken[3].to_string(), "172.16.4.0/23");
        assert!(free(&[subnet("172.16.0.0/12")]).is_none());
    }

    #[test]
    fn knows_which_ranges_overlap() {
        assert!(subnet("172.16.0.0/12").overlaps(subnet("172.30.2.0/23")));
        assert!(subnet("0.0.0.0/0").overlaps(subnet("10.0.0.0/8")));
        assert!(!subnet("172.16.2.0/23").overlaps(subnet("172.16.4.0/23")));
        assert!(!subnet("172.19.0.0/16").ours());
        assert_eq!(Subnet::parse("fd00::/64"), None);
    }

    #[test]
    fn reads_the_machines_routes() {
        let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
                     eth0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                     eth0\t000010AC\t00000000\t0001\t0\t0\t0\t00F0FFFF\t0\t0\t0\n\
                     eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
        let found: Vec<String> = routes(table).iter().map(ToString::to_string).collect();
        assert_eq!(found, ["172.16.0.0/20", "192.168.1.0/24"]);
    }

    #[test]
    fn only_names_networks_that_compose_makes_itself() {
        let config = json!({ "networks": {
            "default": { "name": "innos-app_default", "ipam": {} },
            "innos-svc-app": { "name": "innos-svc-app", "external": true },
            "own": { "name": "innos-app_own", "ipam": { "config": [{ "subnet": "10.9.0.0/24" }] } },
        } });
        assert_eq!(made(&config), BTreeMap::from([("default", "innos-app_default")]));
    }
}
