use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    time::Duration,
};

use crate::api::{relayed, relayed_json};
use crate::node::{Hosted, Node};
use serde_json::{Value, json};
use tokio::time::{interval, sleep};

use crate::cluster::Health;
use innos::{auth::ADMIN, error::Result, store::User};

use crate::visits::sha256;

const EVERY: Duration = Duration::from_secs(10 * 60);

pub(crate) fn robot() -> User {
    User {
        id: "innos".into(),
        username: "innaticalOS".into(),
        role: ADMIN.into(),
    }
}

pub fn chosen(
    servers: &[u64],
    running: &HashSet<u64>,
    primary: Option<u64>,
    service: &str,
    copies: u8,
) -> Vec<u64> {
    let mut order = servers.to_vec();
    order.sort_by_key(|server| {
        (
            !running.contains(server),
            primary != Some(*server),
            sha256(&format!("{service}:{server}")),
        )
    });
    let want = if copies == 0 {
        order.len()
    } else {
        usize::from(copies).min(order.len())
    };
    order.truncate(want);
    order
}

pub async fn keep_copies(server: Node) {
    let mut backed_up = server.services.backed_up.subscribe();
    let mut tick = interval(EVERY);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = backed_up.changed() => {
                if changed.is_err() {
                    return;
                }
                sleep(Duration::from_secs(2)).await;
            }
        }
        if let Err(error) = pass(&server).await {
            tracing::warn!(%error, "keeping copies of backups");
        }
    }
}

async fn ask(server: &Hosted, on: u64, path: &str) -> Result<Value> {
    let client = SocketAddr::from(([127, 0, 0, 1], 0));
    relayed_json(relayed(server, on, &robot(), client, "GET", path.to_owned(), None).await?).await
}

pub async fn pass(server: &Hosted) -> Result<()> {
    let Some(me) = server.cluster.me().await else {
        return Ok(());
    };
    let Some(view) = server.cluster.view().await? else {
        return Ok(());
    };
    let up: Vec<u64> = view
        .servers
        .iter()
        .filter(|s| s.health == Health::Up)
        .filter_map(|s| s.id.parse().ok())
        .collect();
    let witnesses: HashSet<u64> = view
        .servers
        .iter()
        .filter(|s| s.witness)
        .filter_map(|s| s.id.parse().ok())
        .collect();
    if up.len() < 2 {
        return Ok(());
    }
    let copies = server.services.backup_copies().await?;
    let primary = server.cluster.primary().await;
    let mut services: HashMap<u64, HashSet<String>> = HashMap::new();
    let mut held: HashMap<u64, HashSet<(String, String)>> = HashMap::new();
    let mut reachable = Vec::new();
    for &on in &up {
        let (Ok(listed), Ok(backups)) = (
            ask(server, on, "/api/services").await,
            ask(server, on, "/api/backups").await,
        ) else {
            continue;
        };
        reachable.push(on);
        services.insert(
            on,
            listed
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["name"].as_str().map(str::to_owned))
                .collect(),
        );
        held.insert(
            on,
            backups
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| {
                    Some((
                        b["service"].as_str()?.to_owned(),
                        b["id"].as_str()?.to_owned(),
                    ))
                })
                .collect(),
        );
    }
    if reachable.len() < 2 || !reachable.contains(&me) {
        return Ok(());
    }
    let mine: Vec<(String, String)> = held[&me].iter().cloned().collect();
    for (service, id) in mine {
        let running: HashSet<u64> = reachable
            .iter()
            .copied()
            .filter(|s| services[s].contains(&service))
            .collect();
        let targets: Vec<u64> = reachable
            .iter()
            .copied()
            .filter(|s| !witnesses.contains(s))
            .collect();
        let wanted = chosen(&targets, &running, primary, &service, copies);
        let holders: HashSet<u64> = reachable
            .iter()
            .copied()
            .filter(|s| held[s].contains(&(service.clone(), id.clone())))
            .collect();
        let mut order = reachable.clone();
        order.sort_by_key(|s| (!wanted.contains(s), sha256(&format!("{service}:{s}"))));
        let pusher = order.iter().copied().find(|s| holders.contains(s));
        if pusher == Some(me) {
            for target in wanted.iter().copied().filter(|s| !holders.contains(s)) {
                let client = SocketAddr::from(([127, 0, 0, 1], 0));
                let body = json!({ "from": me.to_string(), "service": service, "id": id });
                let sent = relayed(
                    server,
                    target,
                    &robot(),
                    client,
                    "POST",
                    "/api/backups/receive".into(),
                    Some(body),
                )
                .await;
                if let Err(error) = sent {
                    tracing::warn!(%error, service, target, "sending a copy of a backup");
                }
            }
        }
        if !wanted.is_empty() && !wanted.contains(&me) && wanted.iter().all(|s| holders.contains(s)) {
            server.services.delete_backup(&service, &id).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_running_an_service_always_keeps_its_backups() {
        let servers = [1, 2, 3, 4];
        let running = HashSet::from([3]);
        let two = chosen(&servers, &running, None, "memos", 2);
        assert_eq!(two.len(), 2);
        assert_eq!(two[0], 3);
        assert_eq!(chosen(&servers, &running, None, "memos", 1), vec![3]);
        assert_eq!(chosen(&servers, &running, None, "memos", 0).len(), 4);
        assert_eq!(chosen(&servers, &running, None, "memos", 9).len(), 4);
        assert_eq!(
            chosen(&servers, &running, None, "memos", 2),
            two,
            "the same servers are picked every time"
        );
        assert_eq!(
            chosen(&servers, &running, Some(1), "memos", 2),
            vec![3, 1],
            "the primary is the next choice after the server running the service"
        );
    }
}
