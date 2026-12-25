use std::io::{IsTerminal, Read, stdin};

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use innos_ui_client::{DatabaseAnswer, DeployedItem};
use innterm::{Table, accent, bold, dim, done, next, note, println, warn};

use crate::{
    server::Server,
    services::status,
    show::{self, Facts, confirm, date, node, size, wait},
};

#[derive(Subcommand)]
pub enum Databases {
    /// Lists databases and where they take writes
    List,
    /// Shows a database's size, connections and standbys
    Show { database: String },
    /// Runs a query, which can only read unless you add --write
    Query {
        database: String,
        /// The query, instead of reading it from stdin
        query: Option<String>,
        /// The database inside the server
        #[arg(long = "in", value_name = "NAME")]
        inside: Option<String>,
        /// Lets the query change data
        #[arg(long)]
        write: bool,
    },
    /// Lists the tables, or the keys of a Redis database
    Tables {
        database: String,
        /// The database inside the server, or the pattern Redis keys match
        #[arg(long = "in", value_name = "NAME")]
        inside: Option<String>,
    },
    /// Prints the address services connect with, including its password
    Url { database: String },
    /// Puts a database back to a moment, or shows how far back it can go
    Rewind {
        database: String,
        /// A time like "2026-12-21 10:00", or an age like 10m, 2h or 3d
        #[arg(long)]
        to: Option<String>,
        #[arg(long, short)]
        yes: bool,
    },
    /// Makes another server's copy take the writes
    Switch {
        database: String,
        #[arg(long)]
        to: String,
        #[arg(long, short)]
        yes: bool,
    },
}

async fn all(server: &Server) -> Result<Vec<DeployedItem>> {
    let mut items = server.deployment().await?.items;
    items.retain(|item| item.database.is_some());
    Ok(items)
}

async fn find(server: &Server, name: &str) -> Result<DeployedItem> {
    server.services().await?;
    all(server)
        .await?
        .into_iter()
        .find(|item| item.name == name)
        .with_context(|| format!("there's no database called {name:?}. See them with: inn os db"))
}

/// The server whose copy takes writes.
fn writer(item: &DeployedItem) -> Result<String> {
    item.database
        .as_ref()
        .and_then(|database| database.writer.as_ref())
        .map(|writer| writer.server.clone())
        .or_else(|| {
            let running = |s: &&innos_ui_client::DeployedServer| {
                s.up && s.status.as_deref() == Some("running")
            };
            item.servers.iter().find(running).map(|s| s.id.clone())
        })
        .with_context(|| format!("{} isn't running anywhere right now", item.name))
}

/// The server whose copy of a database takes writes, or None for anything else.
pub async fn home(server: &Server, service: &str) -> Result<Option<String>> {
    if server.cluster().await?.cluster.is_none() {
        return Ok(None);
    }
    all(server)
        .await?
        .iter()
        .find(|item| item.name == service)
        .map(writer)
        .transpose()
}

fn redis(item: &DeployedItem) -> bool {
    item.database
        .as_ref()
        .is_some_and(|database| database.engine == "redis")
}

async fn inside(
    server: &Server,
    item: &DeployedItem,
    at: &str,
    wanted: Option<String>,
) -> Result<String> {
    if let Some(wanted) = wanted {
        return Ok(wanted);
    }
    if redis(item) {
        return Ok(String::new());
    }
    let reading = server.database_reading(&item.name, at).await?;
    let names: Vec<_> = reading
        .stats
        .inside
        .iter()
        .map(|inside| inside.name.as_str())
        .collect();
    match names.as_slice() {
        [one] => Ok((*one).to_owned()),
        names if names.contains(&"app") => Ok("app".into()),
        [] => bail!("{} has no databases in it yet", item.name),
        names => bail!(
            "pick a database with --in. It has {}",
            show::list(names.iter().copied())
        ),
    }
}

/// Lines up an answer's columns, keeping each row on one line.
fn grid(columns: &[String], rows: &[Vec<Option<String>>]) -> Vec<Vec<String>> {
    let cell = |value: &str| -> String {
        let flat = value
            .replace("\r\n", "↵")
            .replace('\n', "↵")
            .replace('\t', " ");
        flat.chars()
            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
            .collect()
    };
    let mut lines: Vec<Vec<String>> = vec![columns.iter().map(|column| cell(column)).collect()];
    lines.extend(rows.iter().map(|row| {
        row.iter()
            .map(|v| v.as_deref().map_or("NULL".into(), &cell))
            .collect()
    }));
    let count = lines.iter().map(Vec::len).max().unwrap_or_default();
    for column in 0..count {
        let width = lines
            .iter()
            .filter_map(|line| line.get(column))
            .map(|c| c.chars().count())
            .max()
            .unwrap_or(0);
        for line in &mut lines {
            if column + 1 < line.len() {
                let short = width - line[column].chars().count();
                line[column].push_str(&" ".repeat(short));
            }
        }
    }
    lines
}

fn answer(answer: &DatabaseAnswer) -> Result<()> {
    if let Some(error) = &answer.error {
        return Err(anyhow!("{}", error.trim().trim_start_matches("1: ")));
    }
    if answer.columns.is_empty() && answer.rows.is_empty() {
        done("Done");
        return Ok(());
    }
    let mut lines = grid(&answer.columns, &answer.rows).into_iter();
    if let Some(header) = lines.next().filter(|_| !answer.columns.is_empty()) {
        println!("{}", bold(header.join("  ")));
    }
    for line in lines {
        println!("{}", line.join("  "));
    }
    if stdin().is_terminal() {
        let count = answer.rows.len();
        note(format!(
            "{count} {}",
            if count == 1 { "row" } else { "rows" }
        ));
    }
    if answer.truncated {
        warn("There were more rows than fit, so only the first are here");
    }
    Ok(())
}

pub async fn run(server: &Server, command: Option<Databases>, json: bool) -> Result<()> {
    let mut command = command.unwrap_or(Databases::List);
    crate::names::meant(server, command.named()).await?;
    match command {
        Databases::List => {
            let items = all(server).await?;
            if json {
                return show::json(&items);
            }
            if items.is_empty() {
                note("There are no databases yet. Add one to your deploy file under [databases].");
                return Ok(());
            }
            let mut table = Table::new(["Database", "Engine", "Status", "Writes on", "Used by"]);
            for item in &items {
                let Some(database) = &item.database else {
                    continue;
                };
                let on = writer(item)
                    .ok()
                    .and_then(|id| item.servers.iter().find(|s| s.id == id));
                table.row([
                    &accent(&item.name),
                    &format!("{} {}", database.engine, database.version),
                    &status(on.and_then(|s| s.status.as_deref()).unwrap_or("down")),
                    &on.map_or("-", |s| s.name.as_str()),
                    &dim(show::list(database.used_by.iter().map(String::as_str))),
                ]);
            }
            table.print();
        }
        Databases::Show { database } => {
            let item = find(server, &database).await?;
            let at = writer(&item)?;
            let reading = server.database_reading(&database, &at).await?;
            if json {
                return show::json(&reading);
            }
            let stats = &reading.stats;
            let mut table = Facts::new();
            table.row("Database", &accent(&database));
            table.row("Engine", &format!("{} {}", reading.engine, reading.version));
            table.row("Size", &size(stats.size));
            let limit = stats
                .max_connections
                .map(|max| format!(" of {max}"))
                .unwrap_or_default();
            table.row("Connections", &format!("{}{limit}", stats.connections));
            if let Some(keys) = stats.keys {
                table.row("Keys", &keys);
            }
            for copy in &item.servers {
                let role = if copy.id == at {
                    "takes writes"
                } else {
                    "standby"
                };
                let state = status(copy.status.as_deref().unwrap_or("down"));
                table.row("On", &format!("{} {state} {}", copy.name, dim(role)));
            }
            for inside in &stats.inside {
                table.row(
                    "Holds",
                    &format!("{} {}", inside.name, dim(size(inside.size))),
                );
            }
            table.print();
            if stats.archive_failing {
                warn("Its changes aren't being saved for rewinding. See: inn os alerts");
            }
        }
        Databases::Query {
            database,
            query,
            inside: wanted,
            write,
        } => {
            let query = match query {
                Some(query) => query,
                None if stdin().is_terminal() => {
                    bail!("write the query after the name, or pipe it in")
                }
                None => {
                    let mut text = String::new();
                    stdin().read_to_string(&mut text)?;
                    text
                }
            };
            let item = find(server, &database).await?;
            let at = writer(&item)?;
            let inside = inside(server, &item, &at, wanted).await?;
            let found = server
                .database_query(&database, &at, &inside, &query, write)
                .await?;
            if json && found.error.is_none() {
                return show::json(&found);
            }
            answer(&found)?;
        }
        Databases::Tables {
            database,
            inside: wanted,
        } => {
            let item = find(server, &database).await?;
            let at = writer(&item)?;
            let inside = match redis(&item) {
                true => wanted.unwrap_or_else(|| "*".into()),
                false => inside(server, &item, &at, wanted).await?,
            };
            let tables = server.database_tables(&database, &at, &inside).await?;
            if json {
                return show::json(&tables);
            }
            let mut table =
                Table::new([if redis(&item) { "Key" } else { "Table" }, "Rows", "Size"]);
            for found in &tables {
                let rows = found.rows.map_or("-".into(), |rows| rows.to_string());
                table.row([
                    &accent(&found.name),
                    &rows,
                    &dim(found.size.map(size).unwrap_or_default()),
                ]);
            }
            table.print();
        }
        Databases::Url { database } => {
            let connection = server.database_connection(&database).await?;
            let url = connection
                .url
                .context("the database doesn't have a password yet. Try again in a moment")?;
            match json {
                true => show::json(&serde_json::json!({ "url": url }))?,
                false => println!("{url}"),
            }
        }
        Databases::Rewind { database, to, yes } => {
            let item = find(server, &database).await?;
            let at = writer(&item)?;
            let window = server.rewind_window(&database, &at).await?;
            let Some(window) = window else {
                bail!(
                    "{database} can't be rewound yet. It needs a backup first: inn os backups run {database}"
                );
            };
            let Some(to) = to else {
                if json {
                    return show::json(&window);
                }
                note(format!(
                    "{database} can go back to any moment from {} to {}",
                    date(window.from),
                    date(window.to)
                ));
                next(format!(
                    "Rewind it with {}",
                    accent(format!("inn os db rewind {database} --to 10m"))
                ));
                return Ok(());
            };
            let moment = show::moment(&to)?;
            if moment < window.from || moment > window.to {
                bail!(
                    "{database} can only go back to between {} and {}",
                    date(window.from),
                    date(window.to)
                );
            }
            confirm(
                yes,
                &format!(
                    "Put {database} back to {}? Changes since then are undone.",
                    date(moment)
                ),
            )?;
            server.rewind(&database, &at, moment).await?;
            wait(server, &database).await?;
            done(format!("{database} is back to {}", date(moment)));
        }
        Databases::Switch { database, to, yes } => {
            let item = find(server, &database).await?;
            let id = node(server, &to).await?;
            if writer(&item).is_ok_and(|writer| writer == id) {
                done(format!("{database} already takes writes on {to}"));
                return Ok(());
            }
            confirm(
                yes,
                &format!("Switch {database} to {to}? Writes stop for a few seconds."),
            )?;
            server.switch_writer(&database, &id).await?;
            done(format!("{database} is switching to {to}"));
            next(format!(
                "Follow it with {}",
                accent(format!("inn os db show {database}"))
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_up_rows() {
        let rows = vec![
            vec![Some("1".into()), Some("a\nb".into())],
            vec![Some("200".into()), None],
        ];
        let lines: Vec<_> = grid(&["id".into(), "name".into()], &rows)
            .iter()
            .map(|l| l.join("  "))
            .collect();
        assert_eq!(lines, ["id   name", "1    a↵b", "200  NULL"]);
        assert_eq!(
            grid(&["x".into()], &[vec![Some("\u{1b}[2J".into())]])[1][0],
            "\u{fffd}[2J"
        );
    }

    #[test]
    fn finds_the_copy_that_takes_writes() {
        let item = |writer: serde_json::Value| -> DeployedItem {
            serde_json::from_value(serde_json::json!({
                "name": "orders", "kind": "database",
                "database": { "engine": "postgres", "version": "17", "port": 5432, "address": "orders", "writer": writer },
                "servers": [
                    { "id": "a", "name": "one", "up": false, "status": "running" },
                    { "id": "b", "name": "two", "up": true, "status": "running" },
                ],
            }))
            .unwrap()
        };
        assert_eq!(
            writer(&item(serde_json::json!({ "server": "a", "since": 0 }))).unwrap(),
            "a"
        );
        assert_eq!(writer(&item(serde_json::Value::Null)).unwrap(), "b");
    }
}
