use anyhow::Result;
use innterm::{Table, accent, bold, dim, next, warn};
use serde_json::json;

use crate::{
    cluster::health,
    server::Server,
    services::status,
    show::{self, Facts, ago, size, span},
};

fn part(used: u64, total: u64) -> String {
    let percent = used
        .saturating_mul(100)
        .checked_div(total)
        .unwrap_or_default();
    format!(
        "{} of {} {}",
        size(used),
        size(total),
        dim(format!("{percent}%"))
    )
}

/// When each server's processor was busy, newest first.
pub async fn spikes(server: &Server, json: bool) -> Result<()> {
    let members = server.cluster().await?.cluster.map(|cluster| cluster.servers).unwrap_or_default();
    let mut places: Vec<(String, Option<String>)> =
        members.into_iter().map(|member| (member.name, Some(member.id))).collect();
    if places.is_empty() {
        places.push((server.name.clone(), None));
    }
    let mut found = Vec::new();
    for (name, id) in places {
        match server.spikes(id.as_deref()).await {
            Ok(spikes) => found.extend(spikes.into_iter().map(|spike| (name.clone(), spike))),
            Err(error) => warn(format!("{name}: {error}")),
        }
    }
    found.sort_by_key(|(_, spike)| std::cmp::Reverse(spike.at));
    if json {
        let all: Vec<_> = found.iter().map(|(name, spike)| json!({ "server": name, "spike": spike })).collect();
        return show::json(&all);
    }
    if found.is_empty() {
        println!("No processor has been busy since innos started.");
        return Ok(());
    }
    let mut table = Table::new(["Server", "When", "For", "Average", "Peak", "With"]);
    for (name, spike) in found.iter().take(30) {
        let causes: Vec<String> = spike
            .causes
            .iter()
            .take(4)
            .map(|cause| match &cause.app {
                Some(app) => format!("{} ({app}) {:.0}%", cause.name, cause.cpu),
                None => format!("{} {:.0}%", cause.name, cause.cpu),
            })
            .collect();
        table.row([
            name,
            &ago(spike.at),
            &format!("{}s", spike.seconds),
            &format!("{:.0}%", spike.average),
            &format!("{:.0}%", spike.peak),
            &causes.join(", "),
        ]);
    }
    table.print();
    Ok(())
}

/// How the server and what runs on it are doing.
pub async fn run(server: &Server, json: bool) -> Result<()> {
    if server.developer {
        return crate::deploy::run(server, None, json).await;
    }
    let services = server.services().await?;
    let (system, cluster) = tokio::try_join!(server.system(), server.cluster())?;
    let (alerts, update) = tokio::join!(server.alerts(), server.update(false));
    let mut alerts = alerts.map(|found| found.alerts).unwrap_or_default();
    alerts.retain(|alert| alert.resolved_at.is_none() && alert.dismissed_at.is_none());
    let update = update.ok();
    let available = update.as_ref().and_then(|update| update.available.as_ref());
    if json {
        return show::json(&json!({
            "server": server.name,
            "address": server.address,
            "system": system,
            "cluster": cluster.cluster,
            "services": services,
            "alerts": alerts,
            "update": available,
        }));
    }
    let mut table = Facts::new();
    table.row("Server", &bold(accent(&server.name)));
    table.row("innaticalOS", &system.version);
    if let Some(os) = &system.os {
        table.row("Linux", &format!("{os} {}", dim(&system.arch)));
    }
    table.row("Up for", &span(system.uptime));
    table.row(
        "Processor",
        &format!("{:.0}% of {} cores", system.cpu_percent, system.cpu_cores),
    );
    table.row("Memory", &part(system.memory.used, system.memory.total));
    if let Some(disk) = &system.disk {
        table.row("Disk", &part(disk.used, disk.total));
    }
    for (index, member) in cluster
        .cluster
        .iter()
        .flat_map(|cluster| &cluster.servers)
        .enumerate()
    {
        let label = if index == 0 { "Cluster" } else { "" };
        table.row(
            label,
            &format!("{} {}", member.name, health(&member.health)),
        );
    }
    let running = services
        .iter()
        .filter(|service| service.status == "running")
        .count();
    let count = match services.len() {
        0 => "none".into(),
        all => format!("{running} of {all} running"),
    };
    table.row("Services", &count);
    for service in services
        .iter()
        .filter(|service| service.status != "running")
    {
        table.row("", &format!("{} {}", service.name, status(&service.status)));
    }
    table.print();
    for alert in &alerts {
        warn(&alert.title);
    }
    if !alerts.is_empty() {
        next(format!("See more with {}", accent("inn os alerts")));
    }
    if let Some(version) = available {
        next(format!(
            "innaticalOS {version} is available. Install it with {}",
            accent("inn os updates install")
        ));
    }
    Ok(())
}
