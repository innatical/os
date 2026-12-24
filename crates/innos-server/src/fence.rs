use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use tokio::time::{MissedTickBehavior, interval};

use crate::node::Node;

const EVERY: Duration = Duration::from_secs(1);
pub const FENCE_AFTER: Duration = Duration::from_secs(4);
const FROZEN: Duration = Duration::from_secs(4);

#[derive(Clone, Copy)]
enum Why {
    CutOff,
    TakenOver,
    Frozen,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Why::CutOff => {
                "this server lost touch with the cluster, so its database copy is read-only until it's back"
            }
            Why::TakenOver => {
                "another server takes writes for this database now, so this copy is read-only until it follows"
            }
            Why::Frozen => {
                "this server was frozen for a while, so its database copy is read-only until the cluster confirms it"
            }
        }
    }
}

pub async fn keep_fenced(server: Node) {
    let mut tick = interval(EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last = Instant::now();
    let mut cut_off: Option<Instant> = None;
    let mut fenced: BTreeMap<String, Option<Instant>> = BTreeMap::new();
    let mut writers: BTreeMap<String, u64> = BTreeMap::new();
    let mut taken_over: BTreeSet<String> = BTreeSet::new();
    let renew = crate::databases::REDIS_FENCE / 3;
    let mut paused_check = true;
    loop {
        tick.tick().await;
        let frozen = last.elapsed() >= FROZEN;
        last = Instant::now();
        let Some(me) = server.cluster.me().await else {
            continue;
        };
        let state = server.cluster.deploy_state().await.unwrap_or_default();
        for (service, writer) in &state.writers {
            if writer.server != me && writers.get(service) != Some(&writer.server) {
                taken_over.insert(service.clone());
            }
        }
        writers = state
            .writers
            .iter()
            .map(|(service, writer)| (service.clone(), writer.server))
            .collect();
        taken_over.retain(|service| writers.get(service).is_some_and(|w| *w != me));
        for service in taken_over.clone() {
            if fence(&server, &service, true, Why::TakenOver).await.is_some() {
                taken_over.remove(&service);
            }
        }
        let elsewhere = |name: &str| {
            state
                .placed
                .get(name)
                .is_some_and(|servers| servers.iter().any(|id| *id != me))
        };
        if frozen {
            for name in local_databases(&server, &writers).await {
                if elsewhere(&name) {
                    fence(&server, &name, true, Why::Frozen).await;
                }
            }
        }
        if server.cluster.reaches_quorum().await {
            if cut_off.take().is_some() && fenced.values().any(Option::is_some) {
                tracing::info!("the cluster is back; the writer will lift read-only mode");
                paused_check = true;
            }
            fenced.clear();
            server.services.reconnect();
            if paused_check {
                match server.services.unpause_databases().await {
                    Ok(names) => {
                        paused_check = false;
                        for name in names {
                            tracing::info!(service = name, "the cluster is back; unpaused the database");
                        }
                    }
                    Err(error) => tracing::warn!(%error, "unpausing databases"),
                }
            }
            continue;
        }
        let since = *cut_off.get_or_insert_with(Instant::now);
        if since.elapsed() < FENCE_AFTER {
            continue;
        }
        for name in local_databases(&server, &writers).await {
            let first = match fenced.get(&name) {
                None => true,
                Some(None) => continue,
                Some(Some(at)) => {
                    let lapses = server
                        .services
                        .database(&name)
                        .await
                        .is_some_and(|d| d.fence_lapses());
                    if !lapses || at.elapsed() < renew {
                        continue;
                    }
                    false
                }
            };
            if !elsewhere(&name) {
                continue;
            }
            if let Some(done) = fence(&server, &name, first, Why::CutOff).await {
                fenced.insert(name, done.then(Instant::now));
            }
        }
    }
}

async fn local_databases(server: &Node, writers: &BTreeMap<String, u64>) -> Vec<String> {
    let Ok(services) = server.services.list().await else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for service in services.into_iter().filter(|service| service.is_up()) {
        let name = service.name();
        if writers.contains_key(name) || server.services.database(name).await.is_some() {
            found.push(name.to_owned());
        }
    }
    found
}

async fn fence(server: &Node, name: &str, first: bool, why: Why) -> Option<bool> {
    let hard = matches!(why, Why::CutOff);
    match server.services.fence_database(name, first, hard).await {
        Ok(done) => {
            if done && first {
                tracing::warn!(service = name, "{}", why.text());
                if !matches!(why, Why::TakenOver) {
                    let here = server
                        .cluster
                        .view()
                        .await
                        .ok()
                        .flatten()
                        .and_then(|view| view.servers.into_iter().find(|s| s.me))
                        .map(|s| s.name);
                    let noted = server
                        .services
                        .alerts
                        .event(crate::alerts::Raise {
                            key: format!("fence:{name}"),
                            kind: "database",
                            severity: crate::alerts::Severity::Warn,
                            title: match &here {
                                Some(here) => format!("{name} was made read-only on {here}"),
                                None => format!("{name} was made read-only on this server"),
                            },
                            text: format!("{}.", capitalized(why.text())),
                            service: Some(name),
                            server: here,
                        })
                        .await;
                    if let Err(error) = noted {
                        tracing::warn!(%error, "noting an alert");
                    }
                }
            }
            Some(done)
        }
        Err(error) => {
            tracing::warn!(%error, service = name, "making the database read-only");
            None
        }
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}
