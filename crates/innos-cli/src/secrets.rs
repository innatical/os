use std::io::{IsTerminal, Read, stdin};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use innos_ui_client::{
    Secret,
    passwords::{Entry, FieldKind, Kind, LockedVault, Opened, Unlocked},
};
use innterm::{Progress, Table, accent, dim, done, next, note, prompt, step, warn};
use serde_json::json;

use crate::{
    server::Server,
    show::{self, ago, confirm},
};

const SHARED: &str = "server";
const EVERY: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(clap::Args, Clone, Default)]
#[group(multiple = false)]
pub struct Place {
    /// A vault, by name or title. The shared one is `server`
    #[arg(long)]
    vault: Option<String>,
    /// Your own secrets
    #[arg(long)]
    mine: bool,
    /// A deployed service's own secrets
    #[arg(long)]
    service: Option<String>,
    /// A deployed project's secrets
    #[arg(long)]
    project: Option<String>,
}

#[derive(Subcommand)]
pub enum Secrets {
    /// Lists secrets by name, from every vault that's open or from one
    List {
        #[command(flatten)]
        place: Place,
    },
    /// Prints a secret
    Get {
        name: String,
        #[command(flatten)]
        place: Place,
        /// The field to print from a locked vault's entry, like username
        #[arg(long)]
        field: Option<String>,
    },
    /// Saves a secret, asked for or read from stdin
    Set {
        name: String,
        #[command(flatten)]
        place: Place,
        /// What it's for
        #[arg(long)]
        note: Option<String>,
        /// The field to change in a locked vault's entry, like username
        #[arg(long)]
        field: Option<String>,
    },
    /// Deletes a secret
    #[command(visible_alias = "delete")]
    Rm {
        name: String,
        #[command(flatten)]
        place: Place,
        #[arg(long, short)]
        yes: bool,
    },
    /// Lists vaults
    Vaults,
    /// Makes a vault
    CreateVault {
        title: String,
        /// Lets deploys use its secrets, so the server can read them
        #[arg(long)]
        deploys: bool,
    },
    /// Deletes a vault and everything in it
    DeleteVault {
        vault: String,
        #[arg(long, short)]
        yes: bool,
    },
}

enum Found {
    Open(String),
    Locked(LockedVault),
    Service(String),
    Project(String),
}

/// A value piped in, or typed without showing it.
pub fn hidden_value(question: &str) -> Result<String> {
    if stdin().is_terminal() {
        return prompt::hidden(question);
    }
    let mut value = String::new();
    stdin().read_to_string(&mut value)?;
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    Ok(value)
}

async fn find(server: &Server, place: Place) -> Result<Found> {
    if place.mine {
        return Ok(Found::Open("mine".into()));
    }
    if let Some(mut service) = place.service {
        crate::names::meant(server, [&mut service]).await?;
        return Ok(Found::Service(service));
    }
    if let Some(project) = place.project {
        return Ok(Found::Project(project));
    }
    let wanted = place.vault.unwrap_or_else(|| SHARED.into());
    if [SHARED, "mine"].contains(&wanted.as_str()) {
        return Ok(Found::Open(wanted));
    }
    let same = |name: &str, title: &str| {
        name.eq_ignore_ascii_case(&wanted) || title.eq_ignore_ascii_case(&wanted)
    };
    let status = server.secrets_status().await?;
    if let Some(vault) = status
        .vaults
        .iter()
        .find(|v| same(&v.which, v.title.as_deref().unwrap_or_default()))
    {
        return Ok(Found::Open(vault.which.clone()));
    }
    let locked = server.locked_vaults().await?;
    locked
        .into_iter()
        .find(|v| same(&v.name, &v.title))
        .map(Found::Locked)
        .with_context(|| {
            format!("there's no vault called {wanted:?}. See them with: inn os secrets vaults")
        })
}

/// Opens the person's keyring. Its password never leaves this computer.
async fn unlock(server: &Server) -> Result<Unlocked> {
    let view = server.keyring().await?;
    let Some(keyring) = &view.keyring else {
        bail!("set up your vaults in the Passwords app first");
    };
    if keyring.password.is_some() && prompt::interactive() {
        loop {
            let password = prompt::hidden("Vault password:")?;
            if password.is_empty() {
                break;
            }
            let opening = Progress::start("Unlocking");
            let opened = Unlocked::with_password(&view, &password);
            drop(opening);
            match opened {
                Ok(unlocked) => return Ok(unlocked),
                Err(error) => warn(error.code.trim_end_matches('.')),
            }
            if keyring.cloud.is_some() {
                note("Leave it empty to unlock with your innaticalID instead");
            }
        }
    }
    if keyring.cloud.is_none() {
        bail!("unlocking these needs your vault password, typed on a terminal");
    }
    let (holder, started) = server.start_cloud_unlock().await?;
    step(format!("Approve the unlock at {}", accent(&started.url)));
    let waiting = Progress::start("Waiting for you to approve it");
    loop {
        tokio::time::sleep(EVERY).await;
        if let Some(unlocked) = server.cloud_unlock_status(&view, &holder, &started).await? {
            drop(waiting);
            return Ok(unlocked);
        }
    }
}

async fn open(server: &Server, vault: &LockedVault) -> Result<Opened> {
    let unlocked = unlock(server).await?;
    server
        .open_locked(&unlocked, vault)
        .await
        .map_err(|error| anyhow!("{}", error.code.trim_end_matches('.')))
}

fn pick<'a>(opened: &'a Opened, name: &str) -> Result<Option<&'a (String, Entry)>> {
    let same = |(_, entry): &&(String, Entry)| entry.title.eq_ignore_ascii_case(name);
    let mut found = opened.entries.iter().filter(same);
    let first = found.next();
    if found.next().is_some() {
        bail!(
            "{} has more than one {name:?}. Rename one in the Passwords app first",
            opened.vault.title
        );
    }
    Ok(first)
}

/// The field a secret is in: the one asked for, or the first that's hidden.
fn field(entry: &Entry, wanted: Option<&str>) -> Result<usize> {
    let at = match wanted {
        Some(wanted) => entry.fields.iter().position(|f| {
            f.key.eq_ignore_ascii_case(wanted) || f.label.eq_ignore_ascii_case(wanted)
        }),
        None => entry
            .fields
            .iter()
            .position(|f| f.kind == FieldKind::Hidden),
    };
    at.with_context(|| {
        let fields = show::list(entry.fields.iter().map(|f| f.key.as_str()));
        format!(
            "pick one of {}'s fields with --field. It has {fields}",
            entry.title
        )
    })
}

async fn list(server: &Server, place: Place, json: bool) -> Result<()> {
    let everywhere =
        place.vault.is_none() && !place.mine && place.service.is_none() && place.project.is_none();
    let mut rows: Vec<(String, String, Option<i64>)> = Vec::new();
    if everywhere {
        let status = server.secrets_status().await?;
        for vault in status.vaults.iter().filter(|v| v.exists && v.unlocked) {
            let title = vault.title.as_deref().unwrap_or(&vault.which);
            for secret in server.secrets(&vault.which).await? {
                rows.push((secret.name, title.to_owned(), Some(secret.updated_at)));
            }
        }
        for vault in status.vaults.iter().filter(|v| v.exists && !v.unlocked) {
            let title = vault.title.as_deref().unwrap_or(&vault.which);
            warn(format!(
                "{title} is locked on this server. Unlock it in the Secrets app."
            ));
        }
        if let Ok(deployed) = server.deployment().await {
            for service in &deployed.vaults.services {
                let place = format!("service {}", service.service);
                rows.extend(
                    service
                        .own
                        .iter()
                        .map(|s| (s.name.clone(), place.clone(), Some(s.updated_at))),
                );
                let missing: Vec<_> = service
                    .needs
                    .iter()
                    .filter(|n| n.from.is_none())
                    .map(|n| n.name.as_str())
                    .collect();
                if !missing.is_empty() && !service.removed {
                    warn(format!(
                        "{} is waiting for {}",
                        service.service,
                        show::list(missing)
                    ));
                }
            }
            for project in &deployed.vaults.projects {
                let place = format!("project {}", project.project);
                rows.extend(
                    project
                        .own
                        .iter()
                        .map(|s| (s.name.clone(), place.clone(), Some(s.updated_at))),
                );
            }
        }
    } else {
        match find(server, place).await? {
            Found::Open(vault) => {
                for secret in server.secrets(&vault).await? {
                    rows.push((secret.name, vault.clone(), Some(secret.updated_at)));
                }
            }
            Found::Locked(vault) => {
                for (_, entry) in open(server, &vault).await?.entries {
                    rows.push((
                        entry.title,
                        vault.title.clone(),
                        Some(entry.updated_at).filter(|at| *at > 0),
                    ));
                }
            }
            Found::Service(name) => {
                let deployed = server.deployment().await?.vaults;
                let found = deployed.services.into_iter().find(|s| s.service == name);
                let found =
                    found.with_context(|| format!("{name} isn't deployed or has no secrets"))?;
                rows.extend(
                    found
                        .own
                        .into_iter()
                        .map(|s| (s.name, format!("service {name}"), Some(s.updated_at))),
                );
            }
            Found::Project(name) => {
                let deployed = server.deployment().await?.vaults;
                let found = deployed.projects.into_iter().find(|p| p.project == name);
                let found = found.with_context(|| {
                    format!("{name} isn't a deployed project or has no secrets")
                })?;
                rows.extend(
                    found
                        .own
                        .into_iter()
                        .map(|s| (s.name, format!("project {name}"), Some(s.updated_at))),
                );
            }
        }
    }
    if json {
        let list: Vec<_> = rows
            .iter()
            .map(|(name, place, at)| json!({ "name": name, "in": place, "updated_at": at }))
            .collect();
        return show::json(&list);
    }
    if rows.is_empty() {
        note("There are no secrets here yet");
        next(format!(
            "Add one with {}",
            accent("inn os secrets set <name>")
        ));
        return Ok(());
    }
    let mut table = Table::new(["Secret", "In", "Changed"]);
    for (name, place, at) in &rows {
        table.row([&accent(name), place, &dim(at.map(ago).unwrap_or_default())]);
    }
    table.print();
    Ok(())
}

async fn id(server: &Server, vault: &str, name: &str) -> Result<Option<String>> {
    Ok(server
        .secrets(vault)
        .await?
        .into_iter()
        .find(|s| s.name == name)
        .map(|s| s.id))
}

fn no_secret(name: &str) -> anyhow::Error {
    anyhow!("there's no secret called {name:?} there. See them with: inn os secrets list")
}

async fn set(
    server: &Server,
    name: &str,
    place: Place,
    about: Option<String>,
    wanted: Option<String>,
) -> Result<()> {
    let found = find(server, place).await?;
    if wanted.is_some() && !matches!(found, Found::Locked(_)) {
        bail!("only entries in locked vaults have fields");
    }
    if about.is_some() && matches!(found, Found::Service(_) | Found::Project(_)) {
        bail!("secrets of services and projects can't have a note");
    }
    let opened = match &found {
        Found::Locked(vault) => Some(open(server, vault).await?),
        _ => None,
    };
    let value = hidden_value(&format!("Value for {name}:"))?;
    if value.is_empty() {
        bail!("the value is empty");
    }
    match found {
        Found::Open(vault) => match id(server, &vault, name).await? {
            Some(id) => {
                let note = match about {
                    Some(note) => note,
                    None => server.secret(&vault, &id).await?.note,
                };
                let secret = Secret {
                    name: name.into(),
                    value,
                    note,
                };
                server.change_secret(&vault, &id, &secret).await?;
            }
            None => {
                let secret = Secret {
                    name: name.into(),
                    value,
                    note: about.unwrap_or_default(),
                };
                server.create_secret(&vault, &secret).await?;
            }
        },
        Found::Service(service) => {
            server.set_service_secret(&service, name, &value).await?;
        }
        Found::Project(project) => {
            server.set_project_secret(&project, name, &value).await?;
        }
        Found::Locked(_) => {
            let opened = opened.context("the vault isn't open")?;
            let now = jiff::Timestamp::now().as_second();
            let old = pick(&opened, name)?;
            let mut entry = match old {
                Some((_, entry)) => entry.clone(),
                None => Entry {
                    title: name.into(),
                    created_at: now,
                    ..Entry::new(Kind::Login)
                },
            };
            let at = field(&entry, wanted.as_deref())?;
            entry.fields[at].value = value;
            entry.updated_at = now;
            if let Some(note) = about {
                entry.notes = note;
            }
            if let Some((_, old)) = old {
                entry.remember(old, now);
            }
            server
                .save_entry(&opened, old.map(|(id, _)| id.as_str()), &entry)
                .await?;
        }
    }
    done(format!("Saved {name}"));
    Ok(())
}

pub async fn run(server: &Server, command: Option<Secrets>, json: bool) -> Result<()> {
    match command.unwrap_or(Secrets::List {
        place: Place::default(),
    }) {
        Secrets::List { place } => list(server, place, json).await?,
        Secrets::Get {
            name,
            place,
            field: wanted,
        } => match find(server, place).await? {
            Found::Open(vault) => {
                let id = id(server, &vault, &name)
                    .await?
                    .ok_or_else(|| no_secret(&name))?;
                let secret = server.secret(&vault, &id).await?;
                match json {
                    true => show::json(&secret)?,
                    false => println!("{}", secret.value),
                }
            }
            Found::Locked(vault) => {
                let opened = open(server, &vault).await?;
                let (_, entry) = pick(&opened, &name)?.ok_or_else(|| no_secret(&name))?;
                match json {
                    true => show::json(entry)?,
                    false => println!("{}", entry.fields[field(entry, wanted.as_deref())?].value),
                }
            }
            Found::Service(_) | Found::Project(_) => {
                bail!("secrets of services and projects can be changed but not read back")
            }
        },
        Secrets::Set {
            name,
            place,
            note,
            field,
        } => set(server, &name, place, note, field).await?,
        Secrets::Rm { name, place, yes } => {
            let found = find(server, place).await?;
            let ask = || confirm(yes, &format!("Delete {name}?"));
            match found {
                Found::Open(vault) => {
                    let id = id(server, &vault, &name)
                        .await?
                        .ok_or_else(|| no_secret(&name))?;
                    ask()?;
                    server.delete_secret(&vault, &id).await?;
                }
                Found::Locked(vault) => {
                    let opened = open(server, &vault).await?;
                    let (id, _) = pick(&opened, &name)?.ok_or_else(|| no_secret(&name))?;
                    ask()?;
                    server.delete_entry(&opened, id).await?;
                }
                Found::Service(service) => {
                    ask()?;
                    server.delete_service_secret(&service, &name).await?;
                }
                Found::Project(project) => {
                    ask()?;
                    server.delete_project_secret(&project, &name).await?;
                }
            }
            done(format!("Deleted {name}"));
        }
        Secrets::Vaults => {
            let status = server.secrets_status().await?;
            let locked = server.locked_vaults().await?;
            if json {
                let locked: Vec<_> = locked
                    .iter()
                    .map(|v| json!({ "name": v.name, "title": v.title, "personal": v.personal, "items": v.items }))
                    .collect();
                return show::json(&json!({ "open": status.vaults, "locked": locked }));
            }
            let mut table = Table::new(["Vault", "Title", "Secrets", "Who can read it"]);
            for vault in &status.vaults {
                let title = vault
                    .title
                    .as_deref()
                    .unwrap_or(match vault.which.as_str() {
                        SHARED => "Shared",
                        "mine" => "Yours",
                        _ => "",
                    });
                let count = if vault.exists && !vault.unlocked {
                    "locked".into()
                } else {
                    vault.secrets.to_string()
                };
                table.row([
                    &accent(&vault.which),
                    &title,
                    &count,
                    &dim(match vault.deploys || vault.which == SHARED {
                        true => "admins and deploys",
                        false => "you and your apps",
                    }),
                ]);
            }
            for vault in &locked {
                let who = if vault.personal {
                    "only you"
                } else {
                    "its members, not the server"
                };
                table.row([&accent(&vault.name), &vault.title, &vault.items, &dim(who)]);
            }
            table.print();
        }
        Secrets::CreateVault { title, deploys } => {
            let vault = server.create_vault(&title, deploys).await?;
            done(format!("Made {}", vault.title));
            next(format!(
                "Add to it with {}",
                accent(format!("inn os secrets set <name> --vault {}", vault.name))
            ));
        }
        Secrets::DeleteVault { vault, yes } => {
            let place = Place {
                vault: Some(vault),
                ..Place::default()
            };
            let name = match find(server, place).await? {
                Found::Locked(vault) if vault.personal => {
                    bail!("your personal vault can't be deleted")
                }
                Found::Locked(vault) => vault.name,
                Found::Open(name) if [SHARED, "mine"].contains(&name.as_str()) => {
                    bail!("that vault can't be deleted")
                }
                Found::Open(name) => name,
                Found::Service(_) | Found::Project(_) => bail!("name a vault"),
            };
            confirm(
                yes,
                &format!("Delete {name} and every secret in it? This can't be undone."),
            )?;
            server.delete_vault(&name).await?;
            done(format!("Deleted {name}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_an_entrys_field() {
        let entry = Entry::new(Kind::Login);
        assert_eq!(entry.fields[field(&entry, None).unwrap()].key, "password");
        assert_eq!(
            entry.fields[field(&entry, Some("Username")).unwrap()].key,
            "username"
        );
        assert!(
            field(&entry, Some("nope"))
                .unwrap_err()
                .to_string()
                .contains("username, password and totp")
        );
        assert!(field(&Entry::new(Kind::Note), None).is_err());
    }
}
