use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use innos_ui_client::{Grant, NewPerson, NewToken, Person};
use innterm::{Progress, Table, accent, bold, dim, done, next, note, prompt, red, warn, yellow};
use serde_json::json;

use crate::{
    roles::{ACCOUNTS, changed, describe, grants, through},
    server::Server,
    show::{self, ago, confirm, node},
};

#[derive(Subcommand)]
pub enum People {
    /// Lists who can use this server
    List,
    /// Adds someone, by username, or by their innaticalID's email on a Cloud server
    Add {
        person: String,
        /// admin, standard, limited, or a role from: inn os roles
        #[arg(long, default_value = "standard")]
        role: String,
        /// Only gives them the role in this project. Can be given more than once
        #[arg(long)]
        project: Vec<String>,
        /// Their username on a Cloud server, instead of one made from their email
        #[arg(long)]
        username: Option<String>,
    },
    /// Changes what someone may do, by account type or by giving them a role
    Role {
        person: String,
        /// admin, standard, limited, or a role from: inn os roles
        role: String,
        /// Only changes the role in this project. Can be given more than once
        #[arg(long)]
        project: Vec<String>,
        /// Takes the role away instead
        #[arg(long)]
        remove: bool,
    },
    /// Takes away someone's access
    Remove {
        person: String,
        #[arg(long, short)]
        yes: bool,
    },
}

fn person(people: Vec<Person>, wanted: &str) -> Result<Person> {
    people
        .into_iter()
        .find(|p| {
            p.id == wanted
                || p.name.eq_ignore_ascii_case(wanted)
                || p.account.as_deref() == Some(wanted)
        })
        .with_context(|| {
            format!("there's nobody called {wanted:?}. See everyone with: inn os people")
        })
}

/// The start of an email, made to fit what Linux takes as a username.
fn username(email: &str) -> String {
    let start = email.split('@').next().unwrap_or_default().to_lowercase();
    let name: String = start
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_-".contains(*c))
        .collect();
    let name = match name.chars().next() {
        Some(first) if !first.is_ascii_lowercase() && first != '_' => format!("u{name}"),
        _ => name,
    };
    name.chars().take(32).collect()
}

fn new_password(who: &str) -> Result<String> {
    if !prompt::interactive() {
        return crate::secrets::hidden_value("");
    }
    loop {
        let password = prompt::hidden(&format!("A password for {who}:"))?;
        if password == prompt::hidden("The same password again:")? {
            return Ok(password);
        }
        warn("Those don't match");
    }
}

fn is_account(role: &str, projects: &[String]) -> Result<bool> {
    let account = ACCOUNTS.contains(&role);
    if account && !projects.is_empty() {
        bail!("{role} is an account type, so it can't be for one project. Give a role instead");
    }
    Ok(account)
}

async fn check_role(server: &Server, role: &str) -> Result<()> {
    let known = server.roles().await?.roles;
    if known.iter().any(|known| known.name == role) {
        return Ok(());
    }
    let names: Vec<_> = known.iter().map(|known| known.name.as_str()).collect();
    bail!(
        "there's no {role:?} role. Pick from {}, or an account type: {}",
        names.join(", "),
        ACCOUNTS.join(", ")
    );
}

async fn give(server: &Server, wanted: &str, account: &str, change: &[Grant]) -> Result<()> {
    let people = server.people().await?.people;
    let added = people
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(wanted) || p.id.eq_ignore_ascii_case(wanted))
        .or_else(|| people.iter().find(|p| p.account.as_deref() == Some(account)));
    let given = match added {
        Some(person) => server.give_roles(&person.id, change).await.map(|_| ()),
        None => bail!("{wanted} was added without a role. Give it with: inn os people role"),
    };
    given.with_context(|| {
        format!("{wanted} was added without a role. Give it with: inn os people role")
    })
}

pub async fn people(server: &Server, command: Option<People>, json: bool) -> Result<()> {
    let found = server.people().await?;
    match command.unwrap_or(People::List) {
        People::List => {
            if json {
                return show::json(&found);
            }
            let given = server.roles().await.ok();
            let mut table = Table::new(["Name", "Username", "Account", "Roles", ""]);
            for person in &found.people {
                let role = if person.owner {
                    "owner"
                } else {
                    person.role.as_str()
                };
                let mut roles = Vec::new();
                if let Some(given) = given.as_ref().filter(|_| person.role != "admin") {
                    roles.push(describe(given.of(&person.name)));
                    roles.extend(given.through(&person.name).into_iter().map(through));
                }
                roles.retain(|roles| !roles.is_empty());
                let roles = match roles.is_empty() {
                    true => "-".to_owned(),
                    false => roles.join(", "),
                };
                let mark = match (person.me, person.pending) {
                    (true, _) => "you",
                    (_, true) => "invited",
                    _ => "",
                };
                table.row([
                    &accent(&person.name),
                    &person.account.as_deref().unwrap_or("-"),
                    &role,
                    &roles,
                    &dim(mark),
                ]);
            }
            table.print();
        }
        People::Add {
            person,
            role: wanted_role,
            project,
            username: wanted,
        } => {
            let is_account = is_account(&wanted_role, &project)?;
            if !is_account {
                check_role(server, &wanted_role).await?;
            }
            let role = match is_account {
                true => wanted_role.clone(),
                false => "limited".to_owned(),
            };
            let account = wanted.unwrap_or_else(|| match found.cloud {
                true => username(&person),
                false => person.clone(),
            });
            let new = if found.cloud {
                if !person.contains('@') {
                    bail!("this server is on innaticalCloud, so add people by their email");
                }
                NewPerson::Cloud {
                    role,
                    email: person.clone(),
                    account: account.clone(),
                }
            } else {
                let confirm = Some(prompt::hidden("Your own password:")?);
                let password = new_password(&person)?;
                NewPerson::Local {
                    role,
                    username: person.clone(),
                    password,
                    confirm,
                }
            };
            server.add_person(&new).await?;
            if !is_account {
                give(server, &person, &account, &grants(&wanted_role, &project)).await?;
            }
            done(match found.cloud {
                true => format!("Invited {person}"),
                false => format!("Added {person}"),
            });
        }
        People::Role {
            person: wanted,
            role,
            project,
            remove,
        } => {
            let cloud = found.cloud;
            let person = person(found.people, &wanted)?;
            if is_account(&role, &project)? {
                if remove {
                    bail!("{role} is an account type. Pick another one instead of removing it");
                }
                let password = match (role.as_str(), cloud) {
                    ("admin", false) => Some(prompt::hidden("Your own password:")?),
                    _ => None,
                };
                server
                    .set_role(&person.id, &role, password.as_deref())
                    .await?;
                done(format!("{}'s account is {role} now", person.name));
                return Ok(());
            }
            let change = grants(&role, &project);
            if !remove {
                check_role(server, &role).await?;
            }
            let given = server.roles().await?;
            let have = given.of(&person.name);
            if remove && !have.iter().any(|grant| change.contains(grant)) {
                bail!("{} doesn't have {}", person.name, describe(&change));
            }
            let now = changed(have, &change, remove);
            if person.role == "admin" {
                if remove {
                    bail!("{} is an admin, so roles don't change anything", person.name);
                }
                server.set_role(&person.id, "limited", None).await?;
            }
            server.give_roles(&person.id, &now).await?;
            done(match now.is_empty() {
                true => format!("{} has no roles now", person.name),
                false => format!("{} has {} now", person.name, describe(&now)),
            });
        }
        People::Remove {
            person: wanted,
            yes,
        } => {
            let person = person(found.people, &wanted)?;
            confirm(
                yes,
                &format!("Take away {}'s access to {}?", person.name, server.name),
            )?;
            server.remove_person(&person.id).await?;
            done(format!("Removed {}", person.name));
        }
    }
    Ok(())
}

#[derive(Subcommand)]
pub enum Alerts {
    /// Lists what needs attention
    List {
        /// Shows the ones that are over too
        #[arg(long)]
        all: bool,
    },
    /// Puts an alert away
    Dismiss { alert: String },
    /// Sends alerts to an address of yours
    #[command(subcommand)]
    Webhook(Webhook),
}

#[derive(Subcommand)]
pub enum Webhook {
    /// Prints where alerts are sent
    Show,
    /// Sends alerts to an address, and prints the secret that signs them
    Set { url: String },
    /// Sends a test alert
    Test,
    /// Makes a new signing secret
    Rotate,
    /// Stops sending alerts
    Remove,
}

fn severity(severity: &str) -> String {
    match severity {
        "bad" => red("problem").to_string(),
        "info" => dim("note").to_string(),
        _ => yellow("warning").to_string(),
    }
}

fn secret(secret: Option<String>, json: bool) -> Result<()> {
    if json {
        return show::json(&json!({ "secret": secret }));
    }
    if let Some(secret) = secret {
        note(format!(
            "Alerts are signed with this secret, which isn't shown again:\n\n  {}\n",
            bold(&secret)
        ));
    }
    Ok(())
}

pub async fn alerts(server: &Server, command: Option<Alerts>, json: bool) -> Result<()> {
    match command.unwrap_or(Alerts::List { all: false }) {
        Alerts::List { all } => {
            let mut found = server.alerts().await?;
            found
                .alerts
                .retain(|a| all || (a.resolved_at.is_none() && a.dismissed_at.is_none()));
            if json {
                return show::json(&found);
            }
            if found.alerts.is_empty() {
                done("Nothing needs attention");
            } else {
                let mut table = Table::new(["Alert", "", "What", "Where", "Since"]);
                for alert in &found.alerts {
                    let place = alert
                        .service
                        .as_deref()
                        .or(alert.server.as_deref())
                        .unwrap_or(&alert.server_name);
                    let state = match alert.resolved_at {
                        Some(_) => dim("over").to_string(),
                        None => severity(&alert.severity),
                    };
                    table.row([
                        &dim(&alert.id),
                        &state,
                        &alert.title,
                        &place,
                        &ago(alert.raised_at),
                    ]);
                }
                table.print();
            }
            for name in &found.unreachable {
                warn(format!("Couldn't ask {name} for its alerts"));
            }
        }
        Alerts::Dismiss { alert } => {
            let found = server
                .alerts()
                .await?
                .alerts
                .into_iter()
                .find(|a| a.id == alert);
            let found = found.with_context(|| {
                format!("there's no alert {alert}. See them with: inn os alerts")
            })?;
            server.dismiss_alert(&found.server_id, &found.id).await?;
            done(format!("Dismissed {}", found.title));
        }
        Alerts::Webhook(Webhook::Show) => {
            let webhook = server.alert_webhook().await?;
            if json {
                return show::json(&webhook);
            }
            match webhook.url {
                Some(url) => println!("{url}"),
                None => note("Alerts aren't sent anywhere"),
            }
        }
        Alerts::Webhook(Webhook::Set { url }) => {
            let made = server.set_alert_webhook(&url).await?;
            done(format!("Alerts are sent to {url}"));
            secret(made.secret, json)?;
        }
        Alerts::Webhook(Webhook::Test) => {
            server.test_alert_webhook(None).await?;
            done("Sent a test alert");
        }
        Alerts::Webhook(Webhook::Rotate) => {
            let made = server.rotate_alert_webhook_secret().await?;
            done("Made a new signing secret");
            secret(made.secret, json)?;
        }
        Alerts::Webhook(Webhook::Remove) => {
            server.remove_alert_webhook().await?;
            done("Alerts aren't sent anywhere now");
        }
    }
    Ok(())
}

#[derive(Subcommand)]
pub enum Updates {
    /// Shows updates to innaticalOS and to Linux packages
    Status,
    /// Installs the newest innaticalOS, or a version, on every server
    Install {
        version: Option<String>,
        /// Only updates this server in the cluster
        #[arg(long)]
        on: Option<String>,
        #[arg(long, short)]
        yes: bool,
    },
    /// Updates Linux packages now, one server at a time
    Packages {
        #[arg(long, short)]
        yes: bool,
    },
    /// Goes on with updates that stopped after a problem
    Resume,
    /// Shows or changes the edition. Clusters and deploys need Pro
    Edition { edition: Option<Edition> },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Edition {
    Home,
    Pro,
}

const RESTART: Duration = Duration::from_secs(15 * 60);

async fn install(
    server: &Server,
    version: Option<String>,
    on: Option<String>,
    yes: bool,
) -> Result<()> {
    let (id, name) = match on {
        Some(on) => (Some(node(server, &on).await?), on),
        None => (None, server.name.clone()),
    };
    server.services().await?;
    let path = |path: &str| server.on(id.as_deref(), path);
    let now: innos_ui_client::Update = server.get(&path("/update?check=true")).await?;
    if !now.supported {
        bail!(
            "{name} can't update itself. Run the installer again with: inn os update <user>@{name}"
        );
    }
    let Some(version) = version.or(now.available) else {
        if now.unreachable {
            bail!("{name} couldn't check for updates");
        }
        done(format!(
            "{name} is already on the newest version, {}",
            now.version
        ));
        return Ok(());
    };
    if version == now.version {
        done(format!("{name} is already on {version}"));
        return Ok(());
    }
    confirm(
        yes,
        &format!(
            "Update {name} from {} to {version}? It's away for about a minute.",
            now.version
        ),
    )?;
    server
        .post::<serde_json::Value>(&path("/update"), json!({ "version": version }))
        .await?;
    let updating = Progress::start(format!("Updating {name} to {version}"));
    let started = Instant::now();
    while started.elapsed() < RESTART {
        tokio::time::sleep(Duration::from_secs(2)).await;
        // The server is away while it restarts.
        let Ok(now) = server
            .get::<innos_ui_client::Update>(&path("/update"))
            .await
        else {
            continue;
        };
        if now.version == version {
            updating.done(format!("{name} is on {version}"));
            return Ok(());
        }
        match now.state.as_str() {
            "failed" => bail!("the update failed. {}", now.detail.unwrap_or_default()),
            "ready" => {
                updating.done(format!("{version} is ready. Restart {name} to finish"));
                return Ok(());
            }
            _ => {}
        }
    }
    bail!("{name} hasn't come back on {version}. See how it's doing with: inn os status")
}

fn fleet_status(status: &str) -> &'static str {
    match status {
        "available" => "update available",
        "waiting" => "waiting for its turn",
        "updating" => "updating",
        "restarting" => "restarting",
        "failed" => "couldn't update",
        "offline" => "offline",
        "unreachable" => "couldn't reach it",
        "manual" => "updates with the installer",
        _ => "up to date",
    }
}

fn fleet_table(fleet: &innos_ui_client::FleetUpdate) {
    let mut table = Table::new(["Server", "innaticalOS", "Status"]);
    for found in &fleet.servers {
        let version = found.version.clone().unwrap_or_default();
        table.row([&accent(&found.name), &version, &fleet_status(&found.status).to_owned()]);
    }
    table.print();
}

async fn install_everywhere(server: &Server, version: Option<String>, yes: bool) -> Result<()> {
    let now = server.fleet_update(true).await?;
    let Some(version) = version.or(now.available) else {
        if now.unreachable {
            bail!("{} couldn't check for updates", server.name);
        }
        done(format!("Every server is already on the newest version, {}", now.version));
        return Ok(());
    };
    confirm(
        yes,
        &format!("Update {} servers to {version}, one at a time?", now.servers.len()),
    )?;
    server.start_fleet_update(&version).await?;
    let updating = Progress::start(format!("Updating every server to {version}"));
    let mut heard = Instant::now();
    while heard.elapsed() < RESTART {
        tokio::time::sleep(Duration::from_secs(3)).await;
        // The server we're asking restarts too.
        let Ok(now) = server.fleet_update(false).await else {
            continue;
        };
        heard = Instant::now();
        let Some(update) = now.update else {
            bail!("the update was stopped");
        };
        if let Some(problem) = update.problem {
            bail!("{problem} Go on with: inn os updates resume");
        }
        if update.finished.is_some() {
            updating.done(format!("Every server is on {version}"));
            return Ok(());
        }
    }
    bail!("{} hasn't answered for a while. See how it's doing with: inn os updates", server.name)
}

pub async fn updates(server: &Server, command: Option<Updates>, json: bool) -> Result<()> {
    match command.unwrap_or(Updates::Status) {
        Updates::Status => {
            let fleet = match server.cluster().await?.cluster {
                Some(_) => server.fleet_update(true).await.ok(),
                None => None,
            };
            let os = server.update(true).await?;
            let packages = server.system_updates().await?;
            if json {
                return show::json(&json!({ "os": os, "servers": fleet, "packages": packages }));
            }
            if let Some(fleet) = &fleet {
                fleet_table(fleet);
                if let Some(problem) = fleet.update.as_ref().and_then(|u| u.problem.as_ref()) {
                    warn(problem);
                }
            }
            match &os.available {
                Some(version) => {
                    note(format!(
                        "innaticalOS {version} is available. {} has {}",
                        server.name, os.version
                    ));
                    next(format!(
                        "Install it with {}",
                        accent("inn os updates install")
                    ));
                }
                None if os.unreachable => warn("Couldn't check for a new innaticalOS"),
                None => done(format!("innaticalOS {} is the newest", os.version)),
            }
            let mut table = Table::new(["Server", "Packages", "Checked"]);
            for found in &packages.servers {
                let pending = found
                    .report
                    .as_ref()
                    .and_then(|report| report.pending.as_ref());
                let text = match pending {
                    None => "not checked yet".into(),
                    Some(pending) if pending.packages.is_empty() => "up to date".into(),
                    Some(pending) => {
                        let security = pending.packages.iter().filter(|p| p.security).count();
                        match security {
                            0 => format!("{} waiting", pending.packages.len()),
                            _ => format!(
                                "{} waiting, {security} for security",
                                pending.packages.len()
                            ),
                        }
                    }
                };
                let checked = pending.map(|p| ago(p.checked_at)).unwrap_or_default();
                table.row([&accent(&found.name), &text, &dim(checked)]);
            }
            table.print();
            if let Some(paused) = &packages.paused {
                warn(format!("Package updates stopped: {}", paused.reason));
                next(format!("Go on with {}", accent("inn os updates resume")));
            }
        }
        Updates::Install { version, on: None, yes } if server.cluster().await?.cluster.is_some() => {
            install_everywhere(server, version, yes).await?
        }
        Updates::Install { version, on, yes } => install(server, version, on, yes).await?,
        Updates::Packages { yes } => {
            confirm(
                yes,
                "Update Linux packages now? Servers may restart, one at a time.",
            )?;
            server.update_system_now().await?;
            done("Updating packages");
            next(format!("Follow it with {}", accent("inn os updates")));
        }
        Updates::Resume => {
            let stopped = server.cluster().await?.cluster.is_some()
                && server
                    .fleet_update(false)
                    .await?
                    .update
                    .is_some_and(|u| u.finished.is_none() && u.problem.is_some());
            if stopped {
                server.resume_fleet_update().await?;
                done("The innaticalOS update goes on");
            } else {
                server.resume_system_updates().await?;
                done("Package updates go on");
            }
        }
        Updates::Edition { edition: None } => {
            let found = server.edition().await?;
            match json {
                true => show::json(&found)?,
                false => println!("{}", found.edition),
            }
        }
        Updates::Edition {
            edition: Some(edition),
        } => {
            let (id, name) = match edition {
                Edition::Home => ("home", "Home"),
                Edition::Pro => ("pro", "Pro"),
            };
            server.set_edition(id).await?;
            done(format!("{} is on {name} now", server.name));
        }
    }
    Ok(())
}

#[derive(Subcommand)]
pub enum Tokens {
    /// Lists developer tokens
    List,
    /// Makes a developer token, which can deploy, read logs and install apps
    Create {
        name: String,
        /// Only lets it do what a role allows. Can be given more than once
        #[arg(long)]
        role: Vec<String>,
        /// Only lets it reach one project. Can be given more than once with --role
        #[arg(long)]
        project: Vec<String>,
    },
    /// Deletes a developer token, by name or id
    Delete {
        token: String,
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn tokens(server: &Server, command: Option<Tokens>, json: bool) -> Result<()> {
    match command.unwrap_or(Tokens::List) {
        Tokens::List => {
            let tokens = server.dev_tokens().await?;
            if json {
                return show::json(&tokens);
            }
            if tokens.is_empty() {
                note("There are no developer tokens");
                return Ok(());
            }
            let mut table = Table::new(["Token", "Id", "Reach", "Made", "Used"]);
            for token in &tokens {
                let used = token.last_used_at.map_or("never".into(), ago);
                let reach = match token.roles.is_empty() {
                    true => token.project.as_deref().unwrap_or("whole cluster").into(),
                    false => describe(&token.roles),
                };
                table.row([
                    &accent(&token.name),
                    &dim(&token.id),
                    &reach,
                    &ago(token.created_at),
                    &used,
                ]);
            }
            table.print();
        }
        Tokens::Create {
            name,
            role,
            project,
        } => {
            let body = match (role.is_empty(), project.as_slice()) {
                (true, []) => json!({ "name": name }),
                (true, [project]) => json!({ "name": name, "project": project }),
                (true, _) => bail!("say what it may do in those projects with --role"),
                (false, _) => {
                    let roles: Vec<Grant> =
                        role.iter().flat_map(|role| grants(role, &project)).collect();
                    json!({ "name": name, "roles": roles })
                }
            };
            let made: NewToken = server.post("/dev/tokens", body).await?;
            if !role.is_empty() && made.token.roles.is_empty() {
                server.delete_dev_token(&made.token.id).await?;
                bail!("this server is too old for tokens with roles. Update it first");
            }
            if json {
                return show::json(&made);
            }
            println!("{}", made.secret);
            note(format!(
                "It isn't shown again. Use it in INNOS_TOKEN, with {} in INNOS_SERVER",
                server.address
            ));
            if let Some(fingerprint) = &server.fingerprint {
                note(format!("Set INNOS_FINGERPRINT to {fingerprint} too"));
            }
        }
        Tokens::Delete { token, yes } => {
            let tokens = server.dev_tokens().await?;
            let mut found = tokens.iter().filter(|t| t.id == token || t.name == token);
            let first = found.next();
            if found.next().is_some() {
                bail!("more than one token is called {token:?}. Use its id from: inn os tokens");
            }
            let found = first.with_context(|| format!("there's no token called {token:?}"))?;
            confirm(
                yes,
                &format!("Delete {}? Whatever uses it stops working.", found.name),
            )?;
            server.delete_dev_token(&found.id).await?;
            done(format!("Deleted {}", found.name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_usernames_from_emails() {
        assert_eq!(username("Sam.Smith@example.com"), "samsmith");
        assert_eq!(username("7up@example.com"), "u7up");
        assert_eq!(username("a_b-c@example.com"), "a_b-c");
    }
}
