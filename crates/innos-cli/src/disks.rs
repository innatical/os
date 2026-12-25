use anyhow::{Result, bail};
use clap::Subcommand;
use innterm::{Table, accent, dim, done, note};

use crate::{
    server::Server,
    show::{self, confirm},
};

#[derive(Subcommand)]
pub enum Disks {
    /// Lists the cloud disks that hold services' volumes
    List,
    /// Deletes a disk that nothing uses anymore, and everything on it
    Delete {
        disk: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Checks a disk provider by making a 1 GB disk, attaching it to a server and deleting it again
    Try {
        provider: String,
        /// The server to attach it to
        #[arg(long)]
        on: String,
    },
}

pub async fn run(server: &Server, command: Option<Disks>, json: bool) -> Result<()> {
    let command = command.unwrap_or(Disks::List);
    if let Disks::Try { provider, on } = command {
        let tried = server.try_disk_provider(&provider, &on).await?;
        if json {
            return show::json(&tried);
        }
        let mut wrong = 0;
        for step in &tried.steps {
            match &step.problem {
                None => done(&step.what),
                Some(problem) => {
                    wrong += 1;
                    println!("{} {}\n  {problem}", accent("✗"), step.what);
                }
            }
        }
        match wrong {
            0 => return Ok(()),
            _ => bail!("{provider} got {wrong} of {} steps wrong", tried.steps.len()),
        }
    }
    let disks = server.disks().await?;
    match command {
        Disks::Try { .. } => {}
        Disks::List => {
            if json {
                return show::json(&disks);
            }
            if disks.is_empty() {
                note("No service keeps its volumes on a cloud disk.");
                return Ok(());
            }
            let mut table = Table::new(["Disk", "Service", "Volume", "Size", "Zone", "On"]);
            for disk in &disks {
                let on = match (&disk.server, disk.used) {
                    (_, false) => "not used anymore",
                    (Some(server), true) => server,
                    (None, true) => "no server",
                };
                table.row([
                    &accent(&disk.name),
                    &disk.service,
                    &disk.volume,
                    &format!("{} GB", disk.size),
                    &dim(&disk.zone),
                    &dim(on),
                ]);
            }
            table.print();
        }
        Disks::Delete { disk, yes } => {
            let Some(found) = disks.iter().find(|d| d.name == disk) else {
                bail!("there's no disk called {disk:?}. See them with: inn os disks");
            };
            if found.used {
                bail!(
                    "{} still uses this disk. Take the service out of the deploy file first",
                    found.service
                );
            }
            confirm(
                yes,
                &format!(
                    "Delete {disk} with {}'s {:?} volume on it? This can't be undone.",
                    found.service, found.volume
                ),
            )?;
            server.delete_disk(&disk).await?;
            done(format!("Deleted {disk}"));
        }
    }
    Ok(())
}
