use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use innos_ui_client::{Backup, ConnectBucket};
use innterm::{Progress, Table, accent, bold, dim, done, next, note, prompt, warn};
use serde_json::json;

use crate::{
    databases::home,
    secrets::hidden_value,
    server::Server,
    show::{self, Facts, ago, confirm, date, size, wait},
};

#[derive(Subcommand)]
pub enum Backups {
    /// Lists backups, newest first
    List { service: Option<String> },
    /// Backs up a service now
    Run { service: String },
    /// Puts a service back to a backup
    Restore {
        service: String,
        /// The backup's id, instead of the newest one
        backup: Option<String>,
        #[arg(long, short)]
        yes: bool,
    },
    /// Deletes a backup
    Delete {
        service: String,
        backup: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Copies of backups in an S3 bucket away from your servers
    #[command(subcommand)]
    Offsite(Offsite),
}

#[derive(Subcommand)]
pub enum Offsite {
    /// Shows where copies go and how they're doing
    Status,
    /// Starts copying backups to a bucket
    Connect {
        /// Like https://s3.example.com
        endpoint: String,
        bucket: String,
        #[arg(long, default_value = "auto")]
        region: String,
        /// The folder to use in the bucket
        #[arg(long, default_value = "")]
        prefix: String,
        /// Puts the bucket's name in the path instead of the address
        #[arg(long)]
        path_style: bool,
        #[arg(long, env = "AWS_ACCESS_KEY_ID", hide_env_values = true)]
        access_key: Option<String>,
        /// The secret key, asked for when it isn't given
        #[arg(long, env = "AWS_SECRET_ACCESS_KEY", hide_env_values = true)]
        secret_key: Option<String>,
        /// Asks for the recovery key of backups another cluster made
        #[arg(long)]
        recover: bool,
    },
    /// Stops copying backups, leaving what's in the bucket
    Disconnect {
        #[arg(long, short)]
        yes: bool,
    },
    /// Prints the key that opens these backups if every server is lost
    RecoveryKey,
    /// Lists the backups in the bucket
    List { service: Option<String> },
    /// Restores a service from the bucket, even one that isn't installed anymore
    Restore {
        #[arg(required_unless_present = "all")]
        service: Option<String>,
        /// The backup's id, instead of the newest one
        #[arg(long)]
        backup: Option<String>,
        /// Puts a database back to a moment, like "2026-12-21 10:00" or 2h
        #[arg(long, conflicts_with = "backup")]
        to: Option<String>,
        /// Restores every service that isn't installed
        #[arg(long, conflicts_with_all = ["service", "backup", "to"])]
        all: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Lists the clusters that have a copy in the bucket
    Clusters,
    /// Brings a whole cluster back on new servers
    RestoreCluster {
        /// The copy to use, instead of the newest one of another cluster
        id: Option<String>,
        /// Starts its services even if some of their data couldn't be restored
        #[arg(long)]
        anyway: bool,
        #[arg(long, short)]
        yes: bool,
    },
}

fn pick(backups: Vec<Backup>, service: &str, wanted: Option<&str>) -> Result<Backup> {
    let mut mine = backups
        .into_iter()
        .filter(|backup| backup.service == service);
    match wanted {
        Some(wanted) => mine.find(|backup| backup.id == wanted).with_context(|| {
            format!(
                "{service} has no backup {wanted}. See them with: inn os backups list {service}"
            )
        }),
        None => mine
            .next()
            .with_context(|| format!("{service} has no backups yet")),
    }
}

/// Bucket restores start on their own, so this waits for the job before following it.
async fn follow(server: &Server, service: &str, before: i64) -> Result<()> {
    for _ in 0..15 {
        let jobs = server.jobs().await?;
        if jobs
            .iter()
            .any(|job| job.name == service && job.started_at > before)
        {
            return wait(server, service).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    bail!("the restore hasn't started. See what's wrong with: inn os alerts")
}

async fn offsite(server: &Server, command: Offsite, json: bool) -> Result<()> {
    match command {
        Offsite::Status => {
            let offsite = server.offsite().await?;
            if json {
                return show::json(&offsite);
            }
            let Some(target) = &offsite.target else {
                note("Backups only stay on your servers");
                next(format!(
                    "Copy them to a bucket with {}",
                    accent("inn os backups offsite connect")
                ));
                return Ok(());
            };
            let status = &offsite.status;
            let mut table = Facts::new();
            table.row("Bucket", &accent(&target.bucket));
            table.row("Endpoint", &target.endpoint);
            if !target.prefix.is_empty() {
                table.row("Folder", &target.prefix);
            }
            table.row("Last copy", &status.last_upload.map_or("never".into(), ago));
            table.row("Waiting", &status.waiting);
            table.print();
            if let Some(problem) = &status.problem {
                warn(problem);
            }
        }
        Offsite::Connect {
            endpoint,
            bucket,
            region,
            prefix,
            path_style,
            access_key,
            secret_key,
            recover,
        } => {
            let access_key = match access_key {
                Some(key) => key,
                None => prompt::ask("Access key:", None)?,
            };
            let secret_key = match secret_key {
                Some(key) => key,
                None => hidden_value("Secret key:")?,
            };
            let recovery_key = match recover {
                true => Some(prompt::hidden("Recovery key:")?),
                false => None,
            };
            let checking = Progress::start("Checking the bucket");
            let connected = server
                .connect_bucket(ConnectBucket {
                    endpoint,
                    region,
                    bucket: bucket.clone(),
                    prefix,
                    path_style,
                    access_key: Some(access_key),
                    secret_key: Some(secret_key),
                    recovery_key,
                })
                .await?;
            checking.done(format!("Backups are copied to {bucket}"));
            if let Some(key) = connected.recovery_key {
                note(format!(
                    "Backups are encrypted. This key opens them if every server is lost:\n\n  {}\n",
                    bold(&key)
                ));
                warn("Keep it somewhere that isn't on these servers");
            }
        }
        Offsite::Disconnect { yes } => {
            confirm(
                yes,
                "Stop copying backups away from your servers? Copies in the bucket stay.",
            )?;
            server.disconnect_bucket().await?;
            done("Backups only stay on your servers now");
        }
        Offsite::RecoveryKey => {
            let key = server.backup_recovery_key().await?;
            match json {
                true => show::json(&json!({ "recovery_key": key }))?,
                false => println!("{key}"),
            }
        }
        Offsite::List { service } => {
            let mut found = server.remote_backups().await?;
            found
                .services
                .retain(|s| service.as_ref().is_none_or(|wanted| *wanted == s.service));
            if json {
                return show::json(&found);
            }
            let mut table = Table::new(["Service", "Backup", "Made", ""]);
            for service in &found.services {
                for backup in &service.backups {
                    let gone = if service.installed {
                        ""
                    } else {
                        "not installed"
                    };
                    table.row([
                        &accent(&service.service),
                        &backup.id,
                        &date(backup.created_at),
                        &dim(gone),
                    ]);
                }
            }
            table.print();
        }
        Offsite::Restore { all: true, yes, .. } => {
            confirm(
                yes,
                "Restore every service in the bucket that isn't installed?",
            )?;
            server.restore_everything_remote().await?;
            done("Restoring everything that's missing");
            next(format!("Follow it with {}", accent("inn os services")));
        }
        Offsite::Restore {
            service,
            backup,
            to,
            yes,
            ..
        } => {
            let service = service.context("name the service to restore")?;
            let at = to.as_deref().map(show::moment).transpose()?;
            let found = server.remote_backups().await?;
            let Some(kept) = found.services.iter().find(|s| s.service == service) else {
                bail!("the bucket has no backups of {service}");
            };
            let newest = || {
                kept.backups
                    .iter()
                    .max_by_key(|b| b.created_at)
                    .map(|b| b.id.clone())
            };
            let backup = match at {
                Some(_) => None,
                None => Some(
                    backup
                        .or_else(newest)
                        .context("the bucket has no whole backup of it")?,
                ),
            };
            let when = match (at, &backup) {
                (Some(at), _) => date(at),
                (None, Some(id)) => {
                    let found = kept.backups.iter().find(|b| b.id == *id);
                    date(
                        found
                            .with_context(|| format!("the bucket has no backup {id} of {service}"))?
                            .created_at,
                    )
                }
                (None, None) => String::new(),
            };
            confirm(
                yes,
                &match kept.installed {
                    true => format!("Put {service} back to {when}? Changes since then are undone."),
                    false => format!("Install {service} again as it was at {when}?"),
                },
            )?;
            let jobs = server.jobs().await?;
            if jobs.iter().any(|job| job.name == service && !job.done) {
                bail!("{service} is busy with something else. Try again when it's finished");
            }
            let before = jobs
                .iter()
                .filter(|j| j.name == service)
                .map(|j| j.started_at)
                .max()
                .unwrap_or_default();
            let on = match home(server, &service).await? {
                Some(id) => Some(id),
                None => server
                    .services()
                    .await?
                    .into_iter()
                    .find(|s| s.name == service)
                    .and_then(|s| s.server),
            };
            let path = server.on(on.as_deref(), "/backups/offsite/restore");
            let body = json!({ "service": service, "id": backup, "at": at });
            server.post::<serde_json::Value>(&path, body).await?;
            follow(server, &service, before).await?;
            done(format!("{service} is back to {when}"));
        }
        Offsite::Clusters => {
            let found = server.saved_clusters().await?;
            if json {
                return show::json(&found);
            }
            if found.clusters.is_empty() {
                note("The bucket has no copy of a cluster yet");
                return Ok(());
            }
            let mut table = Table::new(["Cluster", "Copy", "Saved", "Services", "People", ""]);
            for cluster in &found.clusters {
                table.row([
                    &accent(&cluster.name),
                    &cluster.id,
                    &date(cluster.at * 1000),
                    &cluster.services.len(),
                    &cluster.people,
                    &dim(if cluster.mine { "this one" } else { "" }),
                ]);
            }
            table.print();
        }
        Offsite::RestoreCluster { id, anyway, yes } => {
            let mut found = server.saved_clusters().await?.clusters;
            let (name, id) = match id {
                Some(id) => {
                    let has = |c: &innos_ui_client::SavedCluster| c.id == id || c.earlier.iter().any(|e| e.id == id);
                    let one = found.into_iter().find(has).with_context(|| {
                        format!("the bucket has no copy {id}. See them with: inn os backups offsite clusters")
                    })?;
                    (one.name, id)
                }
                None => {
                    found.retain(|cluster| !cluster.mine);
                    if found.len() > 1 {
                        bail!("the bucket has more than one cluster. Name one from: inn os backups offsite clusters");
                    }
                    let one = found.pop().context("the bucket has no other cluster's copy")?;
                    (one.name, one.id)
                }
            };
            confirm(
                yes,
                &format!("Bring {name} back here? Its people, roles, secrets, services and data come to these servers."),
            )?;
            server.restore_cluster(&id, anyway).await?;
            recover(server).await?;
        }
    }
    Ok(())
}

async fn recover(server: &Server) -> Result<()> {
    let mut last = String::new();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(now) = server.offsite().await?.status.recovery else {
            bail!("the server restarted before it was finished. Start it again to go on");
        };
        if now.going() {
            let about = now.about();
            if about != last {
                note(&about);
                last = about;
            }
            continue;
        }
        for (service, problem) in &now.failed {
            warn(format!("{service} couldn't be restored: {problem}"));
        }
        if now.step == "done" {
            done(now.about());
            next(format!("Follow its services with {}", accent("inn os deploy status")));
            return Ok(());
        }
        match now.problem {
            Some(problem) => bail!("{problem}"),
            None => bail!("nothing was deployed. Go on without that data with --anyway"),
        }
    }
}

pub async fn run(server: &Server, command: Option<Backups>, json: bool) -> Result<()> {
    let mut command = command.unwrap_or(Backups::List { service: None });
    crate::names::meant(server, command.named()).await?;
    match command {
        Backups::List { service } => {
            let mut backups = server.backups().await?;
            backups.retain(|backup| {
                service
                    .as_ref()
                    .is_none_or(|wanted| *wanted == backup.service)
            });
            if json {
                return show::json(&backups);
            }
            if backups.is_empty() {
                note("There are no backups yet");
                next(format!(
                    "Make one with {}",
                    accent("inn os backups run <service>")
                ));
                return Ok(());
            }
            let mut table = Table::new(["Service", "Backup", "Made", "Size", "Kind", "On"]);
            for backup in &backups {
                let on = match backup.servers.as_slice() {
                    [] => server.name.clone(),
                    servers => servers
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                table.row([
                    &accent(&backup.service),
                    &backup.id,
                    &date(backup.created_at),
                    &size(backup.size),
                    &dim(backup.kind.replace('_', " ")),
                    &dim(on),
                ]);
            }
            table.print();
        }
        Backups::Run { service } => {
            if !server.services().await?.iter().any(|s| s.name == service) {
                bail!("there's no service called {service:?}. See them with: inn os services");
            }
            match home(server, &service).await? {
                Some(id) => server.back_up_on(&service, &id).await?,
                None => server.back_up(&service).await?,
            };
            wait(server, &service).await?;
            done(format!("Backed up {service}"));
        }
        Backups::Restore {
            service,
            backup,
            yes,
        } => {
            server.services().await?;
            let backup = pick(server.backups().await?, &service, backup.as_deref())?;
            let when = date(backup.created_at);
            confirm(
                yes,
                &format!(
                    "Put {service} back to its backup from {when}? Changes since then are undone."
                ),
            )?;
            match home(server, &service).await? {
                Some(id) => server.restore_on(&backup, &id).await?,
                None => server.restore(&backup).await?,
            };
            wait(server, &service).await?;
            done(format!("{service} is back to {when}"));
        }
        Backups::Delete {
            service,
            backup,
            yes,
        } => {
            server.services().await?;
            let backup = pick(server.backups().await?, &service, Some(&backup))?;
            confirm(
                yes,
                &format!(
                    "Delete {service}'s backup from {}?",
                    date(backup.created_at)
                ),
            )?;
            server.delete_backup(&backup).await?;
            done("Deleted the backup");
        }
        Backups::Offsite(command) => offsite(server, command, json).await?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_newest_backup_of_a_service() {
        let backup = |id: &str, service: &str| -> Backup {
            serde_json::from_value(json!({
                "id": id, "service": service, "kind": "manual", "created_at": 1, "version": null, "size": 1,
            }))
            .unwrap()
        };
        let all = || {
            vec![
                backup("3", "other"),
                backup("2", "game"),
                backup("1", "game"),
            ]
        };
        assert_eq!(pick(all(), "game", None).unwrap().id, "2");
        assert_eq!(pick(all(), "game", Some("1")).unwrap().id, "1");
        assert!(pick(all(), "game", Some("3")).is_err() && pick(all(), "none", None).is_err());
    }
}
