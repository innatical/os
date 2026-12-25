use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use innos_ui_client::{Service, StoreService};
use innterm::{Table, accent, dim, done, green, note, red, yellow};
use jiff::tz::TimeZone;
use serde_json::json;

use crate::{
    server::Server,
    show::{self, Facts, confirm, node, wait},
};

#[derive(Subcommand)]
pub enum Services {
    /// Lists every service and where it runs
    List,
    /// Shows a service's version, address and settings
    Show {
        service: String,
    },
    Start {
        service: String,
    },
    Stop {
        service: String,
    },
    Restart {
        service: String,
        /// Only restarts the copy on this server
        #[arg(long)]
        on: Option<String>,
    },
    /// Lists the services you can install
    Store {
        search: Option<String>,
    },
    /// Installs a service from the store
    Install {
        service: String,
        /// Settings, like PORT=25565
        settings: Vec<String>,
        /// The version, instead of the newest settled one
        #[arg(long)]
        version: Option<String>,
        /// The domain it answers on
        #[arg(long)]
        domain: Option<String>,
        /// The server in the cluster to install it on
        #[arg(long)]
        on: Option<String>,
    },
    /// Changes a service to another version
    Update {
        service: String,
        /// The version, instead of the newest settled one
        #[arg(long)]
        version: Option<String>,
        /// Settings the new version needs, like PORT=25565
        #[arg(long = "set", value_name = "KEY=VALUE")]
        settings: Vec<String>,
    },
    /// Changes a service's settings
    Set {
        service: String,
        /// Settings, like PORT=25565
        #[arg(required = true, value_name = "KEY=VALUE")]
        settings: Vec<String>,
    },
    /// Changes the domain a service answers on
    Domain {
        service: String,
        #[arg(required_unless_present = "remove")]
        domain: Option<String>,
        #[arg(long, conflicts_with = "domain")]
        remove: bool,
    },
    /// Moves a service to another server in the cluster
    Move {
        service: String,
        #[arg(long)]
        to: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Uninstalls a service, keeping its data
    Remove {
        service: String,
        /// Deletes its data too
        #[arg(long)]
        delete_data: bool,
        #[arg(long, short)]
        yes: bool,
    },
}

type Values = BTreeMap<String, String>;

fn values(settings: &[String]) -> Result<Values> {
    settings
        .iter()
        .map(|setting| {
            let (key, value) = setting
                .split_once('=')
                .with_context(|| format!("{setting:?} needs a value, like {setting}=something"))?;
            Ok((key.to_owned(), value.to_owned()))
        })
        .collect()
}

fn timezone() -> String {
    TimeZone::system().iana_name().unwrap_or("UTC").to_owned()
}

pub fn status(status: &str) -> String {
    match status {
        "running" | "healthy" => green(status).to_string(),
        "stopped" | "exited" => dim(status).to_string(),
        "unhealthy" | "failed" | "dead" => red(status).to_string(),
        _ => yellow(status).to_string(),
    }
}

async fn find(server: &Server, name: &str) -> Result<Service> {
    let services = server.services().await?;
    services
        .into_iter()
        .find(|service| service.name == name)
        .with_context(|| {
            format!("there's no service called {name:?}. See them with: inn os services")
        })
}

async fn listed(server: &Server, name: &str) -> Result<StoreService> {
    let store: innos_ui_client::Store = server.get("/store/services").await?;
    store
        .services
        .into_iter()
        .find(|service| service.id == name)
        .with_context(|| {
            format!("the store has no {name:?}. Search it with: inn os services store")
        })
}

fn version(service: &StoreService, wanted: Option<&str>) -> Result<(String, String)> {
    let found = match wanted {
        Some(wanted) => service
            .versions
            .iter()
            .find(|v| v.version == wanted)
            .with_context(|| {
                let versions = service.versions.iter().take(8).map(|v| v.version.as_str());
                format!(
                    "{} has no version {wanted}. Its newest are {}",
                    service.name,
                    show::list(versions)
                )
            })?,
        None => {
            let mut stable = service.versions.iter().filter(|v| v.channel == "stable");
            stable
                .clone()
                .find(|v| !v.fresh)
                .or_else(|| stable.next())
                .or_else(|| service.versions.first())
                .with_context(|| format!("{} has no versions to install", service.name))?
        }
    };
    if found.fresh {
        note(format!(
            "{} is less than a week old, so problems may still turn up",
            found.version
        ));
    }
    Ok((found.version.clone(), found.digest.clone()))
}

/// Settings to send: what's set now, the defaults for the rest and then the changes.
fn merged(
    service: &StoreService,
    have: &Values,
    changes: Values,
    installed: bool,
) -> Result<Values> {
    let mut settings = Values::new();
    for setting in &service.settings {
        let value = have.get(&setting.id).or(setting.default.as_ref()).cloned();
        let value = value.unwrap_or_else(|| match setting.kind.as_str() {
            "switch" => "false".into(),
            "choice" => setting
                .choices
                .first()
                .map(|choice| choice.value.clone())
                .unwrap_or_default(),
            _ => String::new(),
        });
        settings.insert(setting.id.clone(), value);
    }
    for (key, value) in changes {
        let Some(setting) = service.settings.iter().find(|setting| setting.id == key) else {
            let known = service.settings.iter().map(|setting| setting.id.as_str());
            bail!(
                "{} has no setting called {key}. It has {}",
                service.name,
                show::list(known)
            );
        };
        if installed && setting.once {
            bail!("{key} can only be set when {} is installed", service.name);
        }
        settings.insert(key, value);
    }
    let missing: Vec<_> = service
        .settings
        .iter()
        .filter(|setting| {
            setting.required && settings.get(&setting.id).is_none_or(String::is_empty)
        })
        .filter(|setting| !(installed && setting.once))
        .map(|setting| format!("  {}  {}", setting.id, setting.description))
        .collect();
    if !missing.is_empty() {
        bail!(
            "{} needs these settings, as KEY=value:\n{}",
            service.name,
            missing.join("\n")
        );
    }
    Ok(settings)
}

pub async fn list(server: &Server, json: bool) -> Result<()> {
    let services = server.services().await?;
    if json {
        return show::json(&services);
    }
    if services.is_empty() {
        note("Nothing is installed yet. See what you can install with: inn os services store");
        return Ok(());
    }
    let mut table = Table::new(["Service", "Status", "Version", "Server", "Domain"]);
    for service in &services {
        table.row([
            &accent(&service.name),
            &status(&service.status),
            &service.version.as_deref().unwrap_or("-"),
            &service.server_name.as_deref().unwrap_or(&server.name),
            &service.domain.as_deref().unwrap_or("-"),
        ]);
    }
    table.print();
    Ok(())
}

async fn act(server: &Server, service: &str, action: &str, past: &str) -> Result<()> {
    find(server, service).await?;
    let working = innterm::Progress::start(format!("{service}: {action}"));
    server.act(service, action).await?;
    working.done(format!("{past} {service}"));
    Ok(())
}

pub async fn run(server: &Server, command: Option<Services>, json: bool) -> Result<()> {
    let mut command = command.unwrap_or(Services::List);
    crate::names::meant(server, command.named()).await?;
    match command {
        Services::List => list(server, json).await?,
        Services::Show { service } => {
            let copies: Vec<_> = server
                .services()
                .await?
                .into_iter()
                .filter(|s| s.name == service)
                .collect();
            let Some(first) = copies.first() else {
                find(server, &service).await?;
                return Ok(());
            };
            if json {
                return show::json(&copies);
            }
            let mut table = Facts::new();
            table.row("Service", &accent(&first.name));
            for copy in &copies {
                let on = copy.server_name.as_deref().unwrap_or(&server.name);
                table.row("On", &format!("{on} {}", status(&copy.status)));
            }
            table.row("Version", &first.version.as_deref().unwrap_or("-"));
            if let Some(domain) = &first.domain {
                table.row("Domain", domain);
            }
            for (key, value) in first.settings.iter().flatten() {
                table.row(key, value);
            }
            table.print();
        }
        Services::Start { service } => act(server, &service, "start", "Started").await?,
        Services::Stop { service } => act(server, &service, "stop", "Stopped").await?,
        Services::Restart { service, on: None } => {
            act(server, &service, "restart", "Restarted").await?
        }
        Services::Restart {
            service,
            on: Some(on),
        } => {
            server.services().await?;
            let id = node(server, &on).await?;
            let working = innterm::Progress::start(format!("{service}: restart"));
            server.restart_on(&service, &id).await?;
            working.done(format!("Restarted {service} on {on}"));
        }
        Services::Store { search } => {
            let store: innos_ui_client::Store = server.get("/store/services").await?;
            let search = search.unwrap_or_default().to_lowercase();
            let found: Vec<_> = store
                .services
                .into_iter()
                .filter(|s| {
                    format!("{} {} {} {}", s.id, s.name, s.tagline, s.category)
                        .to_lowercase()
                        .contains(&search)
                })
                .collect();
            if json {
                return show::json(&found);
            }
            let mut table = Table::new(["Service", "Version", "About"]);
            for service in &found {
                let newest = service.versions.first().map_or("-", |v| v.version.as_str());
                table.row([&accent(&service.id), &newest, &service.tagline]);
            }
            table.print();
        }
        Services::Install {
            service,
            settings,
            version: wanted,
            domain,
            on,
        } => {
            let item = listed(server, &service).await?;
            let settings = merged(&item, &Values::new(), values(&settings)?, false)?;
            if item.domain.as_deref() == Some("required") && domain.is_none() {
                bail!("{} needs a domain. Add one with --domain", item.name);
            }
            let (version, digest) = version(&item, wanted.as_deref())?;
            server.services().await?;
            let on = match on {
                Some(on) => Some(node(server, &on).await?),
                None => None,
            };
            if domain.is_some() && !server.site_entries(on.as_deref()).await?.entry {
                bail!(
                    "no server answers for your domains yet. Make one with: inn os cluster entry <server>"
                );
            }
            let body = json!({
                "name": item.id,
                "compose": item.compose,
                "local": item.home_network || !item.open_ports.is_empty(),
                "embed": item.embed,
                "screen": item.screen,
                "version": version,
                "digest": digest,
                "timezone": timezone(),
                "web_port": item.web_port,
                "settings": settings,
                "domain": domain,
            });
            server.install(body, on.as_deref()).await?;
            wait(server, &service).await?;
            done(format!("Installed {service} {version}"));
        }
        Services::Update {
            service,
            version: wanted,
            settings,
        } => {
            let installed = find(server, &service).await?;
            let item = listed(server, &service).await?;
            let settings = merged(
                &item,
                &installed.settings.unwrap_or_default(),
                values(&settings)?,
                true,
            )?;
            let (version, digest) = version(&item, wanted.as_deref())?;
            if installed.version.as_ref() == Some(&version) {
                done(format!("{service} is already on {version}"));
                return Ok(());
            }
            let body = json!({
                "compose": item.compose,
                "version": version,
                "digest": digest,
                "timezone": timezone(),
                "settings": settings,
            });
            server.change_version(&service, body).await?;
            wait(server, &service).await?;
            done(format!("{service} is now on {version}"));
        }
        Services::Set { service, settings } => {
            let installed = find(server, &service).await?;
            let item = listed(server, &service).await?;
            let settings = merged(
                &item,
                &installed.settings.unwrap_or_default(),
                values(&settings)?,
                true,
            )?;
            let body =
                json!({ "compose": item.compose, "timezone": timezone(), "settings": settings });
            server.change_settings(&service, body).await?;
            wait(server, &service).await?;
            done(format!("Changed {service}'s settings"));
        }
        Services::Domain {
            service, domain, ..
        } => {
            find(server, &service).await?;
            let item = listed(server, &service).await?;
            let body = json!({ "compose": item.compose, "timezone": timezone(), "domain": domain });
            server.change_domain(&service, body).await?;
            wait(server, &service).await?;
            match domain {
                Some(domain) => done(format!("{service} answers on {domain}")),
                None => done(format!("{service} has no domain anymore")),
            }
        }
        Services::Move { service, to, yes } => {
            let from = find(server, &service)
                .await?
                .server
                .context("this server isn't in a cluster, so there's nowhere to move it")?;
            let id = node(server, &to).await?;
            if from == id {
                done(format!("{service} is already on {to}"));
                return Ok(());
            }
            confirm(
                yes,
                &format!("Move {service} to {to}? It stops while its data is copied."),
            )?;
            server.move_service(&service, &from, &id).await?;
            wait(server, &service).await?;
            done(format!("Moved {service} to {to}"));
        }
        Services::Remove {
            service,
            delete_data,
            yes,
        } => {
            find(server, &service).await?;
            confirm(
                yes,
                &match delete_data {
                    true => format!(
                        "Uninstall {service} from {} and delete its data?",
                        server.name
                    ),
                    false => format!(
                        "Uninstall {service} from {}? Its data is kept.",
                        server.name
                    ),
                },
            )?;
            server.remove_service(&service, delete_data).await?;
            wait(server, &service).await?;
            done(format!("Uninstalled {service}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item() -> StoreService {
        serde_json::from_value(json!({
            "id": "game", "name": "Game", "tagline": "", "description": "", "category": "", "icon": "", "compose": "",
            "settings": [
                { "id": "EULA", "name": "", "description": "Accept it", "kind": "text", "required": true },
                { "id": "MODE", "name": "", "description": "", "kind": "text", "default": "easy" },
                { "id": "SEED", "name": "", "description": "", "kind": "text", "once": true },
            ],
            "versions": [
                { "version": "3", "digest": "c", "channel": "stable", "released": "", "fresh": true },
                { "version": "2", "digest": "b", "channel": "stable", "released": "", "fresh": false },
            ],
        }))
        .unwrap()
    }

    #[test]
    fn merges_settings() {
        let missing = merged(&item(), &Values::new(), Values::new(), false).unwrap_err();
        assert!(missing.to_string().contains("EULA"));
        let set = values(&["EULA=a=b".into()]).unwrap();
        let settings = merged(&item(), &Values::new(), set.clone(), false).unwrap();
        assert_eq!(settings["EULA"], "a=b");
        assert_eq!(settings["MODE"], "easy");
        let have = Values::from([
            ("EULA".into(), "yes".into()),
            ("MODE".into(), "hard".into()),
        ]);
        assert_eq!(
            merged(&item(), &have, Values::new(), true).unwrap()["MODE"],
            "hard"
        );
        let seed = values(&["SEED=1".into()]).unwrap();
        assert!(merged(&item(), &have, seed, true).is_err());
        assert!(merged(&item(), &have, values(&["NOPE=1".into()]).unwrap(), true).is_err());
        assert!(values(&["EULA".into()]).is_err());
    }

    #[test]
    fn picks_the_newest_settled_version() {
        assert_eq!(version(&item(), None).unwrap().0, "2");
        assert_eq!(version(&item(), Some("3")).unwrap().1, "c");
        assert!(version(&item(), Some("9")).is_err());
    }
}
