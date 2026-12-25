use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use innos_ui_client::{ClusterServer, ClusterState, ServerLabels, Staying};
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
    /// Moves a server's services to the others, so you can work on it or take it away
    Empty {
        server: String,
        /// Lets it run services again
        #[arg(long)]
        off: bool,
        /// How many minutes to wait for the services to move, or 0 to not wait
        #[arg(long, value_name = "MINUTES", default_value_t = 15, conflicts_with = "off")]
        wait: u64,
    },
    /// Describes a server, so services can choose where they run with `on`
    Label {
        server: String,
        /// Labels to add or change, like `ssd=true` or `zone=garage`
        #[arg(value_name = "NAME=VALUE", value_parser = label)]
        labels: Vec<(String, String)>,
        /// The names of labels to take off
        #[arg(long, value_name = "NAME")]
        remove: Vec<String>,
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

fn label(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((name, value)) if !name.is_empty() && !value.is_empty() => {
            Ok((name.to_owned(), value.to_owned()))
        }
        _ => Err("write it like ssd=true".to_owned()),
    }
}

fn relabel(set: &mut ServerLabels, add: Vec<(String, String)>, remove: &[String]) {
    for name in remove {
        match name.as_str() {
            "zone" => set.zone = None,
            name => {
                set.labels.remove(name);
            }
        }
    }
    for (name, value) in add {
        match name.as_str() {
            "zone" => set.zone = Some(value),
            _ => {
                set.labels.insert(name, value);
            }
        }
    }
}

fn described(server: &ClusterServer) -> String {
    let zone = server.about.zone.iter().map(|zone| format!("zone={zone}"));
    let labels = server.about.labels.iter().map(|(name, value)| format!("{name}={value}"));
    let all: Vec<String> = server.arch.iter().cloned().chain(zone).chain(labels).collect();
    all.join(" ")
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
    let mut table = Table::new(["Server", "Status", "Address", "Disk", "Labels", ""]);
    for server in &cluster.servers {
        let marks = [
            (server.me, "this one"),
            (server.primary, "primary"),
            (server.leader, "leads"),
            (server.witness, "only votes"),
            (server.empty, "being emptied"),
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
            &server.disk.map(|disk| format!("{}%", disk.used_percent())).unwrap_or_default(),
            &described(server),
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

/// Whether waiting longer could still move something. Services that just say they can't move get a few looks first.
fn settled(staying: &[Staying], looks: u32) -> bool {
    staying.is_empty() || (looks >= 6 && staying.iter().all(|s| !s.moving))
}

async fn empty(server: &Server, id: &str, name: &str, wait: Duration, json: bool) -> Result<()> {
    let moving = Progress::start(format!("Emptying {name}"));
    let started = Instant::now();
    let (mut looks, mut now) = (0, None);
    loop {
        // The server itself may be the one that hands over the cluster, so it can miss a few answers.
        match server.server_emptying(id).await {
            Ok(found) => {
                looks += 1;
                now = Some(found);
            }
            Err(error) if started.elapsed() >= wait => return Err(error.into()),
            Err(_) => {}
        }
        let finished = now.as_ref().is_some_and(|now| settled(&now.staying, looks));
        if finished || started.elapsed() >= wait {
            break;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let left = now.context("the server didn't say what's left")?;
    if json {
        return show::json(&left);
    }
    if left.staying.is_empty() {
        moving.done(format!("{name} is empty"));
    } else {
        moving.done(format!("{name} takes nothing new, and these are still on it"));
        let mut table = Table::new(["Service", "Why"]);
        for staying in &left.staying {
            table.row([&accent(&staying.service).to_string(), &staying.why]);
        }
        table.print();
    }
    next(format!("Let it run services again with {}", accent(format!("inn os cluster empty {name} --off"))));
    Ok(())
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
        Cluster::Empty { server: wanted, off, wait } => {
            let (id, name) = member(server, &wanted).await?;
            server.set_server_empty(&id, !off).await?;
            if off {
                done(format!("{name} runs services again"));
            } else {
                empty(server, &id, &name, Duration::from_secs(wait * 60), json).await?;
            }
        }
        Cluster::Label {
            server: wanted,
            labels,
            remove,
        } => {
            let (id, name) = member(server, &wanted).await?;
            let state = server.cluster().await?;
            let found = |state: ClusterState| state.cluster?.servers.into_iter().find(|s| s.id == id);
            let mut now = found(state).context("that server isn't in the cluster any more")?;
            if !labels.is_empty() || !remove.is_empty() {
                relabel(&mut now.set, labels, &remove);
                let state = server.set_server_labels(&id, &now.set).await?;
                now = found(state).context("that server isn't in the cluster any more")?;
            }
            match json {
                true => show::json(&now)?,
                false => done(format!("{name} has {}", described(&now))),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_while_something_can_still_move() {
        let staying = |moving| [Staying { service: "web".into(), moving, why: String::new() }];
        assert!(settled(&[], 1));
        assert!(!settled(&staying(false), 1));
        assert!(settled(&staying(false), 6));
        assert!(!settled(&staying(true), 60));
    }

    #[test]
    fn labels_are_added_changed_and_taken_off() {
        let mut set = ServerLabels::default();
        let add = ["zone=garage", "ssd=true", "rack=1"].map(|text| label(text).unwrap());
        relabel(&mut set, add.into(), &[]);
        relabel(&mut set, vec![label("rack=2").unwrap()], &["ssd".into(), "zone".into()]);
        assert_eq!(set.zone, None);
        assert_eq!(set.labels, [("rack".to_owned(), "2".to_owned())].into());
        assert!(label("ssd").is_err());
        assert!(label("ssd=").is_err());
    }
}
