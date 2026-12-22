use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    time::Duration,
};

use serde_json::json;

use super::Append;
use crate::{cluster::LogMember, node::Node};

const COPIES: usize = 2;
const SHIP_EVERY: Duration = Duration::from_secs(2);
const CHUNK: usize = 1 << 20;
const BUDGET: usize = 8 << 20;

pub fn replicas(me: u64, members: &[LogMember], copies: usize) -> Vec<u64> {
    let mut others: Vec<&LogMember> = members
        .iter()
        .filter(|m| m.id != me && !m.witness)
        .collect();
    others.sort_by_key(|m| (m.id < me, m.id));
    others
        .into_iter()
        .filter(|m| !m.down)
        .take(copies)
        .map(|m| m.id)
        .collect()
}

type Acked = HashMap<(String, String), u64>;

async fn ship_to(node: &Node, to: u64, source: &str, own: &[(String, String, u64)], acked: &mut Acked) -> bool {
    let book = &node.services.logbook;
    let mut budget = BUDGET;
    for (service, hour, len) in own {
        let key = (service.clone(), hour.clone());
        let mut at = acked.get(&key).copied().unwrap_or(0);
        while at < *len && budget > 0 {
            let Ok(text) = book.chunk(source, service, hour, at, CHUNK.min(budget)).await else {
                break;
            };
            if text.is_empty() {
                break;
            }
            budget = budget.saturating_sub(text.len());
            let sent = Append {
                source: source.to_owned(),
                service: service.clone(),
                hour: hour.clone(),
                offset: at,
                text,
            };
            let Ok(length) = node.cluster.log_call::<_, u64>(to, "/logs/append", &sent).await else {
                return false;
            };
            acked.insert(key.clone(), length);
            if length == at {
                break;
            }
            at = length;
        }
    }
    true
}

pub async fn keep_shipping(node: Node) {
    let mut acked: HashMap<u64, Acked> = HashMap::new();
    loop {
        tokio::time::sleep(SHIP_EVERY).await;
        let Some((me, members)) = node.cluster.log_members().await else {
            acked.clear();
            continue;
        };
        let source = me.to_string();
        let chosen = replicas(me, &members, COPIES);
        acked.retain(|id, _| chosen.contains(id));
        let own = node.services.logbook.own(&source).await;
        for to in chosen {
            let state = match acked.entry(to) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(slot) => {
                    let asked = json!({ "source": source });
                    let Ok(have) = node
                        .cluster
                        .log_call::<_, BTreeMap<String, u64>>(to, "/logs/have", &asked)
                        .await
                    else {
                        continue;
                    };
                    slot.insert(
                        have.into_iter()
                            .filter_map(|(key, len)| {
                                let (service, hour) = key.split_once('/')?;
                                Some(((service.to_owned(), hour.to_owned()), len))
                            })
                            .collect(),
                    )
                }
            };
            if !ship_to(&node, to, &source, &own, state).await {
                acked.remove(&to);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(id: u64, down: bool, witness: bool) -> LogMember {
        LogMember { id, name: id.to_string(), down, witness }
    }

    #[test]
    fn picks_the_next_servers_around_the_ring() {
        let members = [1, 2, 3, 4, 5].map(|id| member(id, false, false));
        assert_eq!(replicas(3, &members, 2), [4, 5]);
        assert_eq!(replicas(5, &members, 2), [1, 2]);
        let members = [member(1, false, false), member(2, true, false), member(3, false, true), member(4, false, false)];
        assert_eq!(replicas(1, &members, 2), [4]);
        assert!(replicas(1, &[member(1, false, false)], 2).is_empty());
    }
}
