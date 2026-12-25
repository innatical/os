use std::collections::BTreeMap;

use serde::Deserialize;

use super::{Problem, Spec, outlet::To, providers::valid_url};
use crate::zones::At;

const CLOUDFLARE: &str = "cloudflare";

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum RawDns {
    Cloudflare(String),
    At(RawAt),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawAt {
    provider: Option<String>,
    service: Option<String>,
    url: Option<String>,
    key: String,
}

impl RawDns {
    /// The reference to its secret, and where the records are if it isn't Cloudflare.
    pub fn check(self, problem: &mut impl FnMut(&str)) -> (String, Option<At>) {
        let raw = match self {
            Self::Cloudflare(token) => return (token, None),
            Self::At(raw) => raw,
        };
        let at = match (raw.provider.as_deref(), raw.service, raw.url) {
            (Some(CLOUDFLARE), None, None) => None,
            (Some(name), None, None) => {
                let at = At::named(name);
                if at.is_none() {
                    problem(&format!(
                        "innaticalOS doesn't know the DNS provider {name}. Use cloudflare, digitalocean, route53, google or azure, or set service or url to one of your own."
                    ));
                }
                at
            }
            (None, Some(service), None) => Some(At::Own(To::Service(service))),
            (None, None, Some(url)) => {
                if !valid_url(&url) {
                    problem("Set url in dns to a full address, like \"https://dns.example.com\".");
                }
                Some(At::Own(To::Url(url.trim_end_matches('/').to_owned())))
            }
            _ => {
                problem("Set one of provider, service and url in dns, to say where the records are.");
                None
            }
        };
        (raw.key, at)
    }
}

impl Spec {
    pub(super) fn dns_problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let mut places: BTreeMap<Option<&str>, &Option<At>> = BTreeMap::new();
        for (name, service) in self.services.iter().filter(|(_, service)| service.dns.is_some()) {
            let project = self.project_of(name);
            if *places.entry(project).or_insert(&service.dns_at) != &service.dns_at {
                problems.push(Problem::service(
                    name,
                    "A project keeps its DNS records at one provider, so its services must all set dns to the same one.",
                ));
            }
            let Some(At::Own(to)) = &service.dns_at else {
                continue;
            };
            let wrong = match to {
                To::Url(_) => project.map(|_| {
                    "Only the cluster file can use a DNS provider at a url. Name one of the project's services instead.".to_owned()
                }),
                To::Service(provider) => match self.services.get(provider) {
                    None => Some(format!("There's no service called {provider}, which dns names.")),
                    Some(_) if self.project_of(provider).is_some_and(|other| Some(other) != project) => {
                        Some(format!("{provider} belongs to another project, so it can't keep DNS records for this one."))
                    }
                    Some(spec) if spec.port().is_none() => {
                        Some(format!("Give {provider} a port, so the cluster can ask it for DNS records."))
                    }
                    Some(_) => None,
                },
            };
            problems.extend(wrong.map(|text| Problem::service(name, text)));
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{merge_as, parse_toml, reading::needs};

    fn read(dns: &str) -> Result<Option<At>, String> {
        let text = format!(
            "[services.web]\nimage = 'web'\nport = 80\ndomains = ['shop.com']\ndns = {dns}\n[services.zones]\nimage = 'zones'\nport = 80\n\
             [services.idle]\nimage = 'idle'\nbackground = true\n"
        );
        let spec = parse_toml(&text).map_err(|problems| problems[0].message.clone())?;
        assert_eq!(spec.services["web"].dns.as_deref(), Some("KEY"));
        assert_eq!(needs(&spec).contains("dns-providers"), spec.services["web"].dns_at.is_some());
        Ok(spec.services["web"].dns_at.clone())
    }

    #[test]
    fn records_can_be_kept_at_other_providers() {
        assert_eq!(read("'${KEY}'"), Ok(None));
        assert_eq!(read("{ provider = 'cloudflare', key = '${KEY}' }"), Ok(None));
        assert_eq!(read("{ provider = 'route53', key = '${KEY}' }"), Ok(Some(At::Route53)));
        assert_eq!(read("{ service = 'zones', key = '${KEY}' }"), Ok(Some(At::Own(To::Service("zones".into())))));
        for wrong in [
            "{ provider = 'acme', key = '${KEY}' }",
            "{ provider = 'route53', service = 'zones', key = '${KEY}' }",
            "{ provider = 'route53', key = 'secret' }",
            "{ service = 'nobody', key = '${KEY}' }",
            "{ service = 'idle', key = '${KEY}' }",
            "{ url = 'dns.example.com', key = '${KEY}' }",
            "{ key = '${KEY}' }",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_project_only_uses_its_own_dns_provider() {
        let zones = "[services.zones]\nimage = 'zones'\nport = 80\n";
        let web = |dns: &str| format!("[services.web]\nimage = 'web'\nport = 80\ndomains = ['shop.com']\ndns = {{ {dns}, key = '${{KEY}}' }}\n");
        let deploy = |shop: String| {
            let projects = BTreeMap::from([("shop".to_owned(), shop), ("blog".to_owned(), zones.to_owned())]);
            let naming = BTreeMap::from([("shop".to_owned(), true), ("blog".to_owned(), true)]);
            parse_toml(&merge_as("", &projects, &naming).unwrap())
        };
        let spec = deploy(format!("{}{zones}", web("service = 'zones'"))).unwrap();
        assert_eq!(spec.services["shop-web"].dns_at, Some(At::Own(To::Service("shop-zones".into()))));
        assert!(deploy(web("service = 'blog/zones'")).is_err());
        assert!(deploy(web("url = 'http://10.0.0.1'")).is_err());
    }
}
