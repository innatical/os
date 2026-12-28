use std::{collections::BTreeSet, time::Duration};

use serde::Serialize;
use tokio::time::sleep;

use crate::{
    cluster::{Health, View},
    deploy::{
        Placement, Spec,
        plan::{Plan, Step, World, holders},
        run::{self, Current},
    },
    node::{Hosted, Node},
};
use innos::error::Result;

const EVERY: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Serialize)]
pub struct Staying {
    pub service: String,
    pub moving: bool,
    pub why: String,
}

pub async fn move_writers_off(server: &Hosted, current: &Current, nodes: &BTreeSet<u64>) {
    for (service, writer) in &current.state.writers {
        if !nodes.contains(&writer.server) {
            continue;
        }
        let other = holders(&current.world, service)
            .into_iter()
            .find(|s| !nodes.contains(&s.id) && s.up)
            .map(|s| s.id);
        if let Some(other) = other
            && let Err(error) = run::switch_writer(server, service, other).await
        {
            tracing::warn!(%error, service, "moving writes off a server");
        }
    }
}

fn emptied(view: &View) -> BTreeSet<u64> {
    let empty = view.servers.iter().filter(|s| s.empty);
    empty.filter_map(|s| s.id.parse().ok()).collect()
}

pub async fn keep_emptying(server: Node) {
    loop {
        sleep(EVERY).await;
        if server.cluster.leading().await
            && let Err(error) = round(&server).await
        {
            tracing::debug!(%error, "emptying servers");
        }
    }
}

async fn round(server: &Hosted) -> Result<()> {
    let Some(view) = server.cluster.view().await? else {
        return Ok(());
    };
    let empty = emptied(&view);
    if empty.is_empty() {
        return Ok(());
    }
    let leading_from_empty = view.servers.iter().any(|s| s.me && s.empty);
    let other = view.servers.iter().any(|s| !s.empty && !s.witness && s.health == Health::Up);
    if leading_from_empty && other {
        tracing::info!("handing over the cluster, since this server is being emptied");
        return server.cluster.step_down().await;
    }
    if let Some(current) = run::current(server).await? {
        move_writers_off(server, &current, &empty).await;
    }
    Ok(())
}

/// What still runs on a server that should be empty.
pub async fn staying(server: &Hosted, node: u64) -> Result<Vec<Staying>> {
    let Some(current) = run::current_view(server).await? else {
        let world = run::world(server).await?;
        let services = world.services.get(&node).into_iter().flatten();
        return Ok(services.map(|s| by_hand(&s.name)).collect());
    };
    Ok(left(&current.spec, &current.world, &current.plan, node))
}

fn by_hand(service: &str) -> Staying {
    Staying {
        service: service.to_owned(),
        moving: false,
        why: "It isn't in the deploy file, so it stays until you remove it.".into(),
    }
}

fn left(spec: &Spec, world: &World, plan: &Plan, node: u64) -> Vec<Staying> {
    let services = world.services.get(&node).into_iter().flatten();
    let found = services.filter_map(|installed| {
        let service = &installed.name;
        let Some(wanted) = spec.services.get(service) else {
            let going = world.retired.contains(service);
            return (!going).then(|| by_hand(service));
        };
        if wanted.every {
            return None;
        }
        let leaves = |step: &Step| step.service() == service && step.servers().contains(&node);
        let moving = world.rolling.contains_key(service) || plan.steps.iter().any(leaves);
        let why = match &wanted.on {
            _ if moving => "It's moving.".into(),
            Placement::Servers(_) => "The deploy file says it runs here.".into(),
            Placement::Primary => "The deploy file says it runs on the primary.".into(),
            _ => {
                let notes = plan.notes.iter().filter(|n| n.service == *service);
                let notes: Vec<&str> = notes.map(|n| n.text.as_str()).collect();
                match notes.is_empty() {
                    true => "It moves soon.".into(),
                    false => notes.join(" "),
                }
            }
        };
        Some(Staying { service: service.clone(), moving, why })
    });
    found.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy::{
        parse_toml,
        plan::{Installed, Server, plan},
    };

    fn server(id: u64, name: &str) -> Server {
        Server {
            id,
            name: name.into(),
            up: true,
            offline_for: Duration::ZERO,
            primary: false,
            entry_only: false,
            temporary: false,
            draining: id == 1,
            witness: false,
            room: None,
            machine: None,
            machines: Default::default(),
            about: Default::default(),
            disk: Default::default(),
        }
    }

    #[test]
    fn says_what_moves_and_what_stays() {
        let service = |name: &str, more: &str| {
            format!("[services.{name}]\nimage = \"a\"\nbackground = true\n{more}\n")
        };
        let source = service("web", "") + &service("pinned", "on = \"tower\"") + &service("agent", "copies = \"every\"");
        let spec = parse_toml(&source).unwrap();
        let installed = ["agent", "blog", "pinned", "web"].map(|name| Installed {
            name: name.into(),
            version: None,
            settings: None,
            background: true,
            revision: None,
            status: "running".into(),
            running: 1,
            database: None,
            on_disk: false,
        });
        let mut world = World {
            servers: vec![server(1, "tower"), server(2, "attic")],
            services: [(1, installed.to_vec())].into(),
            listed: [1, 2].into(),
            ..World::default()
        };
        let seen = |world: &World| -> Vec<(String, bool)> {
            let found = left(&spec, world, &plan(&spec, world), 1);
            found.into_iter().map(|s| (s.service, s.moving)).collect()
        };
        let expected = |web| vec![("blog".to_owned(), false), ("pinned".to_owned(), false), ("web".to_owned(), web)];
        assert_eq!(seen(&world), expected(true));
        world.servers[1].up = false;
        assert_eq!(seen(&world), expected(false));
        assert!(left(&spec, &world, &plan(&spec, &world), 2).is_empty());
    }
}
