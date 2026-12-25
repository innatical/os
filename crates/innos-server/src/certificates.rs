//! Certificates that people bring themselves, instead of the ones the entry gets.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use rustls::{client::verify_server_name, server::ParsedCertificate, sign::CertifiedKey};
use rustls_pki_types::ServerName;

use crate::{
    alerts::{Raise, Severity},
    deploy::{Spec, address},
    entry::{certified, not_after},
    node::Hosted,
    project_tunnels::{fingerprint, token_for},
};

const SOON: u64 = 14 * 24 * 60 * 60;
const ALERTS: &str = "cluster:certificate:";

#[derive(Clone, Default)]
pub struct Own {
    pub key: Option<Arc<CertifiedKey>>,
    pub expires_at: Option<u64>,
    pub problem: Option<String>,
    service: String,
    print: String,
}

fn days_left(seconds: u64) -> String {
    match seconds.div_ceil(24 * 60 * 60) {
        0 | 1 => "within a day".into(),
        days => format!("in {days} days"),
    }
}

fn covers(key: &CertifiedKey, host: &str) -> bool {
    let name = match host.strip_prefix("*.") {
        Some(base) => format!("innos.{base}"),
        None => host.to_owned(),
    };
    let Some(first) = key.cert.first() else {
        return false;
    };
    let (Ok(parsed), Ok(name)) = (ParsedCertificate::try_from(first), ServerName::try_from(name)) else {
        return false;
    };
    verify_server_name(&parsed, &name).is_ok()
}

fn read(service: &str, host: &str, secret: &str, text: &str, print: String, now: u64) -> Own {
    let mut own = Own { service: service.to_owned(), print, ..Own::default() };
    let Some(key) = certified(text, text) else {
        own.problem = Some(format!(
            "{secret} has to hold a certificate, any certificates between it and its authority, and its private key, all as PEM."
        ));
        return own;
    };
    own.expires_at = key.cert.first().and_then(|first| not_after(first));
    own.problem = match own.expires_at {
        _ if !covers(&key, host) => Some(format!("The certificate in {secret} isn't for {host}.")),
        Some(at) if at <= now => Some(format!("The certificate in {secret} has expired. Put a new one in it.")),
        Some(at) if at <= now + SOON => {
            Some(format!("The certificate in {secret} expires {}. Put a new one in it.", days_left(at - now)))
        }
        _ => None,
    };
    own.key = Some(key);
    own
}

/// Reads the certificates that services bring. One that can't be read for now stays as it was.
pub async fn load(server: &Hosted, spec: &Spec, before: &BTreeMap<String, Own>) -> BTreeMap<String, Own> {
    let mut found = BTreeMap::new();
    for (name, service) in &spec.services {
        let Some(secret) = &service.certificate else {
            continue;
        };
        let text = token_for(server, &spec.lookup(name), secret).await;
        let day = (innos::now() / (24 * 60 * 60)).to_string();
        for domain in &service.domains {
            let host = address::host(domain);
            let last = before.get(host).filter(|own| own.service == *name);
            let own = match (&text, last) {
                (None, Some(last)) if last.key.is_some() => last.clone(),
                (None, _) => Own {
                    service: name.clone(),
                    problem: Some(format!("Set the secret {secret} to the certificate and its private key.")),
                    ..Own::default()
                },
                (Some(text), last) => {
                    let print = fingerprint(&[secret, text, &day]);
                    match last.filter(|last| last.print == print) {
                        Some(last) => last.clone(),
                        None => read(name, host, secret, text, print, innos::now()),
                    }
                }
            };
            found.entry(host.to_owned()).or_insert(own);
        }
    }
    found
}

/// Tells people about certificates that don't work or run out soon, while there's time to replace them.
pub async fn warn(server: &Hosted, held: &BTreeMap<String, Own>) {
    let alerts = &server.services.alerts;
    let mut still = BTreeSet::new();
    for (host, own) in held {
        let Some(problem) = &own.problem else {
            continue;
        };
        let key = format!("{ALERTS}{host}");
        let raise = Raise {
            key: key.clone(),
            kind: "server",
            severity: Severity::Bad,
            title: format!("The certificate for {host} needs a look"),
            text: problem.clone(),
            service: Some(&own.service),
            server: None,
        };
        still.insert(key);
        if let Err(error) = alerts.raise(raise).await {
            tracing::warn!(%error, host, "noting a certificate that needs a look");
        }
    }
    if let Err(error) = alerts.keep_only(ALERTS, &still).await {
        tracing::warn!(%error, "noting which certificates are fine");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pem(names: &[&str], until: i32) -> String {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let mut params = rcgen::CertificateParams::new(names).unwrap();
        params.not_after = rcgen::date_time_ymd(until, 3, 14);
        let key = rcgen::KeyPair::generate().unwrap();
        format!("{}{}", params.self_signed(&key).unwrap().pem(), key.serialize_pem())
    }

    #[test]
    fn a_certificate_has_to_work_for_its_domain() {
        let look = |host: &str, text: &str, now: u64| read("web", host, "CERT", text, String::new(), now);
        let expires = 1_931_212_800;
        let good = pem(&["shop.com", "*.shop.com"], 2031);
        for host in ["shop.com", "www.shop.com", "*.shop.com"] {
            let own = look(host, &good, expires - 60 * 24 * 60 * 60);
            assert!(own.key.is_some() && own.problem.is_none(), "{host}: {:?}", own.problem);
            assert_eq!(own.expires_at, Some(expires));
        }
        let problem = |host: &str, text: &str, now: u64| look(host, text, now).problem.unwrap();
        assert!(problem("other.com", &good, 0).contains("isn't for other.com"));
        assert!(problem("*.a.shop.com", &good, 0).contains("isn't for"));
        assert!(problem("shop.com", &good, expires - 3 * 24 * 60 * 60).contains("expires in 3 days"));
        assert!(problem("shop.com", &good, expires).contains("has expired"));
        let halves = (pem(&["shop.com"], 2031), pem(&["shop.com"], 2031));
        let at = |text: &str| text.find("-----BEGIN PRIVATE").unwrap();
        let mixed = format!("{}{}", &halves.0[..at(&halves.0)], &halves.1[at(&halves.1)..]);
        for wrong in ["", "hello", &good[..at(&good)], &mixed] {
            assert!(look("shop.com", wrong, 0).key.is_none());
        }
    }
}
