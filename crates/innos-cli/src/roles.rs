use anyhow::{Result, bail};
use clap::Subcommand;
use innos_ui_client::Grant;
use innterm::{Table, accent, dim, done, note, warn};

use crate::{
    server::Server,
    show::{self, ago, confirm},
};

/// Account types, which people have next to their roles.
pub const ACCOUNTS: [&str; 3] = ["admin", "standard", "limited"];

/// One grant for each project, or one for the whole cluster when there are none.
pub fn grants(role: &str, projects: &[String]) -> Vec<Grant> {
    let grant = |project: Option<&String>| Grant {
        role: role.to_owned(),
        project: project.cloned(),
    };
    match projects {
        [] => vec![grant(None)],
        projects => projects.iter().map(|project| grant(Some(project))).collect(),
    }
}

pub fn describe(grants: &[Grant]) -> String {
    grants
        .iter()
        .map(|grant| match &grant.project {
            Some(project) => format!("{} on {project}", grant.role),
            None => grant.role.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Subcommand)]
pub enum Roles {
    /// Lists roles and what they allow
    List,
    /// Makes a role, or changes one you made
    Save {
        name: String,
        /// What it allows, like logs,operate. Every role can see things
        #[arg(long, value_delimiter = ',', required = true)]
        allow: Vec<String>,
        /// What it's for
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Deletes a role nobody has
    Delete {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
}

pub async fn roles(server: &Server, command: Option<Roles>, json: bool) -> Result<()> {
    match command.unwrap_or(Roles::List) {
        Roles::List => {
            let found = server.roles().await?;
            if json {
                return show::json(&found);
            }
            let mut table = Table::new(["Role", "Allows", ""]);
            for role in &found.roles {
                table.row([
                    &accent(&role.name),
                    &role.permissions.join(", "),
                    &dim(&role.note),
                ]);
            }
            table.print();
        }
        Roles::Save { name, allow, note } => {
            let known = server.roles().await?.permissions;
            if let Some(wrong) = allow.iter().find(|p| !known.iter().any(|k| k.name == **p)) {
                let names: Vec<_> = known.iter().map(|k| k.name.as_str()).collect();
                bail!("{wrong:?} isn't a permission. Pick from {}", names.join(", "));
            }
            server.save_role(&name, &allow, &note).await?;
            done(format!("Saved {name}"));
        }
        Roles::Delete { name, yes } => {
            confirm(yes, &format!("Delete the {name} role?"))?;
            server.delete_role(&name).await?;
            done(format!("Deleted {name}"));
        }
    }
    Ok(())
}

#[derive(clap::Args)]
pub struct Audit {
    /// Only shows what one person or token did
    #[arg(long)]
    who: Option<String>,
    /// How many entries to show
    #[arg(long, short = 'n', default_value_t = 50)]
    limit: u32,
}

pub async fn audit(server: &Server, args: Audit, json: bool) -> Result<()> {
    let log = server.audit(args.who.as_deref(), None, args.limit).await?;
    if json {
        return show::json(&log);
    }
    if log.entries.is_empty() {
        note("Nothing has been recorded yet");
    } else {
        let mut table = Table::new(["When", "Who", "What", "", "Result", "From", "Server"]);
        for entry in &log.entries {
            let who = match entry.token {
                true => format!("{} (token)", entry.who),
                false => entry.who.clone(),
            };
            table.row([
                &ago(entry.at),
                &accent(&who),
                &entry.action,
                &entry.target,
                &entry.result,
                &dim(entry.address.as_deref().unwrap_or("-")),
                &dim(&entry.server),
            ]);
        }
        table.print();
    }
    if !log.unreachable.is_empty() {
        warn(format!("Couldn't reach {}, so its entries are missing", log.unreachable.join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_grant_for_each_project() {
        let shop = grants("developer", &["shop".into(), "blog".into()]);
        assert_eq!(describe(&shop), "developer on shop, developer on blog");
        assert_eq!(describe(&grants("viewer", &[])), "viewer");
    }
}
