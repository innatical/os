use axum::http::StatusCode;

use crate::{
    api::Server,
    cluster::{Site, TrafficChange},
    error::{AppError, Result},
};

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

pub async fn entries(server: &Server) -> Entries {
    let traffic = server.cluster.traffic_state().await;
    Entries {
        cluster: traffic.is_some(),
        entry: traffic.is_some_and(|t| !t.entries.is_empty()),
    }
}

pub async fn set_up_entry(server: &std::sync::Arc<Server>, on: Option<u64>) -> Result<Entries> {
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

pub async fn domain_of(server: &Server, app: &str) -> Option<String> {
    let me = server.cluster.me().await?;
    let traffic = server.cluster.traffic_state().await?;
    traffic
        .sites
        .into_iter()
        .find(|(_, site)| site.server == me && site.app == app)
        .map(|(domain, _)| domain)
}

pub async fn claim(server: &Server, app: &str, domain: &str) -> Result<()> {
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
        .is_some_and(|site| site.server != me || site.app != app);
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

pub async fn register(server: &Server, app: &str, domain: &str) -> Result<()> {
    let me = server
        .cluster
        .me()
        .await
        .ok_or(AppError::Api(StatusCode::CONFLICT, "no_cluster"))?;
    let port = server
        .apps
        .web_target(app)
        .await?
        .ok_or(AppError::Api(StatusCode::CONFLICT, "no_web_port"))?;
    release_except(server, app, Some(domain)).await?;
    let site = Site {
        server: me,
        app: app.to_owned(),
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

pub async fn release(server: &Server, app: &str) -> Result<()> {
    release_except(server, app, None).await
}

async fn release_except(server: &Server, app: &str, keep: Option<&str>) -> Result<()> {
    let (Some(me), Some(traffic)) = (
        server.cluster.me().await,
        server.cluster.traffic_state().await,
    ) else {
        return Ok(());
    };
    for (domain, site) in traffic.sites {
        if site.server == me && site.app == app && Some(domain.as_str()) != keep {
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
