use axum::http::StatusCode;

use crate::node::{Hosted, Node};
use crate::{cluster::{Site, TrafficChange}};
use innos::error::{AppError, Result};

pub fn valid(domain: &str) -> bool {
    crate::deploy::valid_domain(domain)
        && domain != "innatical.cloud"
        && !domain.ends_with(".innatical.cloud")
}

#[derive(serde::Serialize)]
pub struct Entries {
    pub cluster: bool,
    pub entry: bool,
}

pub async fn entries(server: &Hosted) -> Entries {
    let traffic = server.cluster.traffic_state().await;
    Entries {
        cluster: traffic.is_some(),
        entry: traffic.is_some_and(|t| !t.entries.is_empty()),
    }
}

pub async fn set_up_entry(server: &Node, on: Option<u64>) -> Result<Entries> {
    if server.cluster.traffic_state().await.is_none() {
        server.cluster.create("").await?;
        for _ in 0..50 {
            if server.cluster.me().await.is_some() && server.cluster.leading().await {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    let traffic = server.cluster.traffic_state().await.unwrap_or_default();
    if traffic.entries.is_empty() {
        let node = match on {
            Some(node) => node,
            None => server
                .cluster
                .me()
                .await
                .ok_or(AppError::Api(StatusCode::CONFLICT, "no_cluster"))?,
        };
        if server.cluster.witnesses().await.contains(&node) {
            return Err(AppError::Api(StatusCode::CONFLICT, "server_witness"));
        }
        let entry = crate::cluster::EntryRole {
            ports: true,
            only: false,
        };
        server
            .cluster
            .traffic_change(TrafficChange::Entry {
                node,
                entry: Some(entry),
            })
            .await?;
    }
    Ok(entries(server).await)
}

pub async fn domain_of(server: &Hosted, service: &str) -> Option<String> {
    let me = server.cluster.me().await?;
    let traffic = server.cluster.traffic_state().await?;
    traffic
        .sites
        .into_iter()
        .find(|(_, site)| site.server == me && site.service == service)
        .map(|(domain, _)| domain)
}

pub async fn claim(server: &Hosted, service: &str, domain: &str) -> Result<()> {
    if !valid(domain) {
        return Err(AppError::Api(StatusCode::BAD_REQUEST, "invalid_domain"));
    }
    let (Some(me), Some(traffic)) = (
        server.cluster.me().await,
        server.cluster.traffic_state().await,
    ) else {
        return Err(AppError::Api(StatusCode::CONFLICT, "no_entry"));
    };
    if traffic.entries.is_empty() {
        return Err(AppError::Api(StatusCode::CONFLICT, "no_entry"));
    }
    let taken_by_site = traffic
        .sites
        .get(domain)
        .is_some_and(|site| site.server != me || site.service != service);
    let deployed = server
        .cluster
        .deploy_state()
        .await
        .unwrap_or_default()
        .deployed
        .and_then(|d| crate::deploy::parse_toml(&d.source).ok())
        .unwrap_or_default();
    if taken_by_site || deployed.routes().contains_key(domain) {
        return Err(AppError::Api(StatusCode::CONFLICT, "domain_taken"));
    }
    Ok(())
}

pub async fn register(server: &Hosted, service: &str, domain: &str) -> Result<()> {
    let me = server
        .cluster
        .me()
        .await
        .ok_or(AppError::Api(StatusCode::CONFLICT, "no_cluster"))?;
    let port = server
        .services
        .web_target(service)
        .await?
        .ok_or(AppError::Api(StatusCode::CONFLICT, "no_web_port"))?;
    release_except(server, service, Some(domain)).await?;
    let site = Site {
        server: me,
        service: service.to_owned(),
        port,
    };
    server
        .cluster
        .traffic_change(TrafficChange::Site {
            domain: domain.to_owned(),
            site: Some(site),
        })
        .await
}

pub async fn release(server: &Hosted, service: &str) -> Result<()> {
    release_except(server, service, None).await
}

async fn release_except(server: &Hosted, service: &str, keep: Option<&str>) -> Result<()> {
    let (Some(me), Some(traffic)) = (
        server.cluster.me().await,
        server.cluster.traffic_state().await,
    ) else {
        return Ok(());
    };
    for (domain, site) in traffic.sites {
        if site.server == me && site.service == service && Some(domain.as_str()) != keep {
            server
                .cluster
                .traffic_change(TrafficChange::Site { domain, site: None })
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn innatical_addresses_are_not_for_sites() {
        assert!(valid("blog.example.com"));
        assert!(!valid("innatical.cloud"));
        assert!(!valid("ghost.adam.innatical.cloud"));
        assert!(!valid("Blog.example.com"));
    }
}
