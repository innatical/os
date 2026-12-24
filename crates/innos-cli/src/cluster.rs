use anyhow::{Context, Result, bail};
use clap::Subcommand;
use innos_ui_client::ClusterState;
use innterm::{Progress, Table, accent, bold, dim, done, green, next, note, red, yellow};

use crate::{
    secrets::hidden_value,
    server::Server,
    show::{self, confirm},
};

#[derive(Subcommand)]
pub enum Cluster {
    /// Lists the cluster's servers and how they're doing
    #[command(visible_alias = "servers")]
    Status,
    /// Starts a cluster with this server in it
    Create { name: String },
    /// Adds a new server, using the code from `sudo inn os setup` on it
    Add {
        address: String,
        /// The setup code, asked for when it isn't given
        #[arg(long)]
        code: Option<String>,
    },
    /// Removes a server from the cluster
    Remove {
        server: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Prints the token a server joins with
    Token {
        /// Makes a new one, so the old one stops working
        #[arg(long)]
        rotate: bool,
    },
    /// Sets the server that leads and takes database writes when it can
    Primary {
        #[arg(required_unless_present = "none")]
        server: Option<String>,
        /// Lets the cluster choose
        #[arg(long, conflicts_with = "server")]
        none: bool,
    },
    /// Makes a server only vote, without running services
    Witness {
        server: String,
        /// Lets it run services again
        #[arg(long)]
        off: bool,
    },
    /// Makes a server answer for your domains
    Entry { server: Option<String> },
    /// Takes this server out of its cluster
    Leave {
        #[arg(long, short)]
        yes: bool,
    },
    /// Starts the cluster again from this server alone, when most of the others are lost for good
    Recover {
        #[arg(long, short)]
        yes: bool,
    },
}

pub fn health(health: &str) -> String {
    match health {
        "up" | "healthy" | "ok" => green(health).to_string(),
        "down" => red(health).to_string(),
        _ => yellow(health.replace('_', " ")).to_string(),
    }
}

fn print(state: &ClusterState, json: bool) -> Result<()> {
    if json {
        return show::json(state);
    }
    let Some(cluster) = &state.cluster else {
        note("This server isn't in a cluster");
        next(format!(
            "Start one with {}",
            accent("inn os cluster create <name>")
        ));
        return Ok(());
    };
    note(format!("Cluster {}", bold(&cluster.name)));
    let mut table = Table::new(["Server", "Status", "Address", ""]);
    for server in &cluster.servers {
        let marks = [
            (server.me, "this one"),
            (server.primary, "primary"),
            (server.leader, "leads"),
            (server.witness, "only votes"),
        ];
        let marks: Vec<_> = marks
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, mark)| *mark)
            .collect();
        table.row([
            &accent(&server.name),
            &health(&server.health),
            &server.address,
            &dim(marks.join(", ")),
        ]);
    }
    table.print();
    Ok(())
}

async fn member(server: &Server, wanted: &str) -> Result<(String, String)> {
    let cluster = server
        .cluster()
        .await?
        .cluster
        .context("this server isn't in a cluster")?;
    if let Some(found) = cluster
        .servers
        .iter()
        .find(|s| s.id == wanted || s.name.eq_ignore_ascii_case(wanted))
    {
        return Ok((found.id.clone(), found.name.clone()));
    }
    let names = show::list(cluster.servers.iter().map(|s| s.name.as_str()));
    bail!("there's no server called {wanted:?} in the cluster. It has {names}")
}

pub async fn run(server: &Server, command: Option<Cluster>, json: bool) -> Result<()> {
    match command.unwrap_or(Cluster::Status) {
        Cluster::Status => print(&server.cluster().await?, json)?,
        Cluster::Create { name } => {
            let state = server.create_cluster(&name).await?;
            done(format!("Started {name}"));
            print(&state, json)?;
            next(format!(
                "Add a server with {}",
                accent("inn os cluster add <address>")
            ));
        }
        Cluster::Add { address, code } => {
            let code = match code {
                Some(code) => code,
                None => hidden_value("Setup code:")?,
            };
            let adding = Progress::start(format!("Adding {address}"));
            let state = server.add_cluster_server(&address, code.trim()).await?;
            adding.done(format!("Added {address}"));
            print(&state, json)?;
        }
        Cluster::Remove {
            server: wanted,
            yes,
        } => {
            let (id, name) = member(server, &wanted).await?;
            let servers = server
                .cluster()
                .await?
                .cluster
                .map(|cluster| cluster.servers)
                .unwrap_or_default();
            if servers
                .iter()
                .any(|s| s.id == id && !s.me && (s.leader || s.primary))
            {
                let other = servers
                    .iter()
                    .find(|s| s.id != id && !s.witness)
                    .map_or("<server>", |s| s.name.as_str());
                bail!(
                    "{name} leads the cluster. Let another server lead first, with inn os cluster primary {other}, and try \
                     again in a minute"
                );
            }
            confirm(
                yes,
                &format!("Remove {name} from the cluster? Its services move to the others."),
            )?;
            server.remove_cluster_server(&id).await?;
            done(format!("Removed {name}"));
        }
        Cluster::Token { rotate } => {
            let token = match rotate {
                true => server.rotate_cluster_token().await?,
                false => server.cluster_token().await?,
            };
            match json {
                true => show::json(&token)?,
                false => println!("{}", token.token),
            }
        }
        Cluster::Primary { server: wanted, .. } => {
            let member = match &wanted {
                Some(wanted) => Some(member(server, wanted).await?),
                None => None,
            };
            server
                .set_primary(member.as_ref().map(|(id, _)| id.as_str()))
                .await?;
            match member {
                Some((_, name)) => done(format!("{name} is the primary now")),
                None => done("The cluster chooses who leads now"),
            }
        }
        Cluster::Witness {
            server: wanted,
            off,
        } => {
            let (id, name) = member(server, &wanted).await?;
            server.set_witness(&id, !off).await?;
            match off {
                true => done(format!("{name} runs services again")),
                false => done(format!("{name} only votes now")),
            }
        }
        Cluster::Entry { server: wanted } => {
            let member = match &wanted {
                Some(wanted) => Some(member(server, wanted).await?),
                None => None,
            };
            server.servers().await?;
            let name = member
                .as_ref()
                .map_or(server.name.as_str(), |(_, name)| name);
            let setting = Progress::start(format!("Setting up {name}"));
            server
                .set_up_entry(member.as_ref().map(|(id, _)| id.as_str()))
                .await?;
            setting.done(format!("{name} answers for your domains"));
        }
        Cluster::Leave { yes } => {
            confirm(yes, &format!("Take {} out of its cluster?", server.name))?;
            server.leave_cluster().await?;
            done(format!("{} is on its own now", server.name));
        }
        Cluster::Recover { yes } => {
            confirm(
                yes,
                "Start the cluster again from this server alone? Only do this when most of the others are never \
                 coming back. If they do, two clusters may change the same data.",
            )?;
            let state = server.recover_cluster().await?;
            done("The cluster runs from this server");
            print(&state, json)?;
        }
    }
    Ok(())
}
