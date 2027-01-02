use std::{fmt::Write as _, path::Path, process::ExitCode};

use anyhow::{Result, anyhow, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use innterm::{accent, bold, dim, println};

use crate::{
    admin, backups, client, cluster, databases, deploy, disks, exec, forward, logs, overview, roles,
    saved::Servers,
    sdk, secret, secrets,
    server::{self, Pick, Server},
    services, show,
};

const HELP: &str = "inn: the innaticalOS command-line tool

Usage:
  inn os <command>      Install, connect and run innaticalOS servers
  inn version           Print this tool's version

Run `inn os help` for its commands.
";

#[derive(Parser)]
#[command(name = "inn os", bin_name = "inn os", styles = innterm::styles(), infer_subcommands = false)]
struct Cli {
    #[command(flatten)]
    pick: Pick,
    /// Prints JSON for scripts
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Signs in to a server that isn't on innaticalCloud
    Connect(server::Connect),
    /// Lists your servers
    Servers,
    /// Picks the server that commands are for
    Use { name: Option<String> },
    /// Signs out of a server and takes it off the list
    Forget { name: String },
    /// Shows how a server is doing
    Status,
    /// Shows when the servers' processors were busy, and what with
    Spikes,
    /// Manages services
    Services {
        #[command(subcommand)]
        command: Option<services::Services>,
    },
    /// Prints a service's logs from every server in the cluster
    Logs(logs::Logs),
    /// Runs a command inside a running service
    Exec(exec::Exec),
    /// Opens a service's port on this computer
    Forward(forward::Forward),
    /// Deploys services from a file or a git repository
    Deploy {
        #[command(subcommand)]
        command: Option<deploy::Deploy>,
    },
    /// Shows what a deploy file would change
    Plan(deploy::File),
    /// Applies a deploy file
    Apply(deploy::Apply),
    /// Reads and changes secrets
    #[command(alias = "secret")]
    Secrets {
        #[command(subcommand)]
        command: Option<secrets::Secrets>,
    },
    /// Queries, rewinds and switches databases
    #[command(alias = "databases")]
    Db {
        #[command(subcommand)]
        command: Option<databases::Databases>,
    },
    /// Makes and restores backups
    Backups {
        #[command(subcommand)]
        command: Option<backups::Backups>,
    },
    /// Lists and deletes the cloud disks volumes are on
    Disks {
        #[command(subcommand)]
        command: Option<disks::Disks>,
    },
    /// Manages the cluster's servers
    Cluster {
        #[command(subcommand)]
        command: Option<cluster::Cluster>,
    },
    /// Manages who can use a server
    People {
        #[command(subcommand)]
        command: Option<admin::People>,
    },
    /// Manages what roles allow
    Roles {
        #[command(subcommand)]
        command: Option<roles::Roles>,
    },
    /// Shows who did what
    Audit(roles::Audit),
    /// Shows what needs attention
    Alerts {
        #[command(subcommand)]
        command: Option<admin::Alerts>,
    },
    /// Updates innaticalOS and Linux packages
    Updates {
        #[command(subcommand)]
        command: Option<admin::Updates>,
    },
    /// Manages developer tokens
    Tokens {
        #[command(subcommand)]
        command: Option<admin::Tokens>,
    },
    /// Builds native apps for innaticalOS
    Sdk {
        #[command(subcommand)]
        command: sdk::Sdk,
    },
}

type Lines = &'static [(&'static str, &'static str)];

const GROUPS: [(&str, Lines); 6] = [
    (
        "Your servers",
        &[
            ("servers", "List your servers"),
            ("use [server]", "Pick the server that commands are for"),
            (
                "connect <address>",
                "Sign in to a server that isn't on innaticalCloud",
            ),
            (
                "forget <server>",
                "Sign out of a server and take it off the list",
            ),
            ("status", "Show how a server is doing"),
            ("spikes", "Show when the processors were busy, and what with"),
        ],
    ),
    (
        "What runs on them",
        &[
            (
                "services",
                "List, install, restart, move and change services",
            ),
            (
                "logs <service> [-f]",
                "Print a service's logs from every server",
            ),
            (
                "exec <service>",
                "Open a shell or run a command inside a service",
            ),
            (
                "forward <service>",
                "Open a service's port on this computer",
            ),
            (
                "deploy",
                "Plan, apply, follow, approve and roll back deploys",
            ),
            ("secrets", "Read and change secrets"),
            ("db", "Query, rewind and switch databases"),
            ("backups", "Make and restore backups, here and in a bucket"),
            ("disks", "List and delete cloud disks"),
        ],
    ),
    (
        "Running them",
        &[
            ("cluster", "Add, remove and arrange the cluster's servers"),
            ("people", "Manage who can use a server"),
            ("alerts", "Show what needs attention"),
            ("updates", "Update innaticalOS and Linux packages"),
            ("tokens", "Manage tokens for CI and tools"),
        ],
    ),
    (
        "Over ssh",
        &[
            ("install <user@host>", "Install innaticalOS on a server"),
            ("setup <user@host>", "Open a server's setup page"),
            ("update [user@host]", "Update a server, or this machine"),
            ("versions", "List the releases you can install"),
        ],
    ),
    (
        "On a server, with sudo",
        &[
            ("setup", "Print the code for setting it up"),
            ("fingerprint", "Print its certificate's fingerprint"),
            ("join <token>", "Join a cluster"),
            (
                "secrets --here",
                "Read and change secrets without signing in",
            ),
        ],
    ),
    (
        "Building apps",
        &[("sdk", "Create, build and install native apps")],
    ),
];

fn help() -> String {
    let mut text = format!(
        "{} {}\n",
        bold("Usage:"),
        accent("inn os <command> [--server <name>] [--json]")
    );
    for (title, lines) in GROUPS {
        let _ = write!(text, "\n{}\n", bold(title));
        for (command, about) in lines {
            let _ = writeln!(
                text,
                "  {}{}",
                accent(command),
                format_args!("{:1$}{about}", "", 24 - command.len())
            );
        }
    }
    let _ = write!(
        text,
        "\n{}",
        dim("Add --help to a command for its details.")
    );
    text
}

fn cli() -> clap::Command {
    Cli::command().override_help(help())
}

pub fn invoked(program: Option<&str>) -> bool {
    program
        .and_then(|program| Path::new(program).file_stem())
        .is_some_and(|name| name == "inn")
}

const ON_MACHINE: [&str; 6] = [
    "setup-code",
    "fingerprint",
    "cloud",
    "connect-info",
    "join",
    "--config",
];

const OVER_SSH: [&str; 4] = ["setup", "install", "update", "versions"];

const INNOS: &str = "/usr/local/bin/innos";

pub async fn run() -> ExitCode {
    innterm::init("inn");
    let mut argv = std::env::args();
    let program = argv.next();
    let mut args: Vec<String> = argv.collect();
    if invoked(program.as_deref()) {
        match args.first().map(String::as_str) {
            Some("os") => drop(args.remove(0)),
            Some("version" | "--version" | "-V") => {}
            None | Some("help" | "--help" | "-h") => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            Some(other) => {
                innterm::error(&anyhow!(
                    "there's no command called {other:?}. See them with: inn help"
                ));
                return ExitCode::FAILURE;
            }
        }
    }
    match go(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            innterm::error(&show::explain(error));
            ExitCode::FAILURE
        }
    }
}

async fn go(args: Vec<String>) -> Result<()> {
    let command = args.first().map(String::as_str).unwrap_or("help");
    let rest = || args.iter().skip(1).cloned();
    match command {
        "help" | "--help" | "-h" if args.len() < 2 => {
            println!("{}", help());
            return Ok(());
        }
        "version" | "--version" | "-V" => {
            println!("{}", innos::VERSION);
            return Ok(());
        }
        "setup" if args.get(1).is_none_or(|arg| arg == "--config") => return on_machine(&args),
        command if OVER_SSH.contains(&command) => {
            if rest().any(|arg| arg == "--help" || arg == "-h") {
                println!("{}", client::USAGE);
                return Ok(());
            }
            return tokio::task::block_in_place(|| client::run(command, rest()))
                .map_err(|e| anyhow!("{e}"));
        }
        command if ON_MACHINE.contains(&command) => return on_machine(&args),
        "secret" | "secrets" if secrets_here(&args)? => {
            let mut rest: Vec<_> = rest().filter(|arg| arg != "--here").collect();
            if rest.iter().all(|arg| arg == "--mine") {
                rest.push("list".into());
            }
            return secret::run(rest.into_iter())
                .await
                .map_err(|e| anyhow!("{e}"));
        }
        _ => {}
    }
    let matches = cli().get_matches_from(std::iter::once("inn os".to_owned()).chain(args));
    let Cli {
        pick,
        json,
        command,
    } = Cli::from_arg_matches(&matches)?;
    let open = || Server::open(&pick);
    match command {
        Command::Connect(connect) => server::connect(connect, pick.fingerprint.as_deref()).await,
        Command::Servers => server::list(json).await,
        Command::Use { name } => server::select_named(name.as_deref()).await,
        Command::Forget { name } => server::forget(&name).await,
        Command::Status => overview::run(&open().await?, json).await,
        Command::Spikes => overview::spikes(&open().await?, json).await,
        Command::Services { command } => services::run(&open().await?, command, json).await,
        Command::Logs(args) => logs::run(&open().await?, args, json).await,
        Command::Exec(args) => exec::run(&open().await?, args).await,
        Command::Forward(args) => forward::run(&open().await?, args).await,
        Command::Deploy { command } => deploy::run(&open().await?, command, json).await,
        Command::Plan(file) => deploy::plan_file(&open().await?, file, json).await,
        Command::Apply(args) => deploy::apply(&open().await?, args).await,
        Command::Secrets { command } => secrets::run(&open().await?, command, json).await,
        Command::Db { command } => databases::run(&open().await?, command, json).await,
        Command::Backups { command } => backups::run(&open().await?, command, json).await,
        Command::Disks { command } => disks::run(&open().await?, command, json).await,
        Command::Cluster { command } => cluster::run(&open().await?, command, json).await,
        Command::People { command } => admin::people(&open().await?, command, json).await,
        Command::Roles { command } => roles::roles(&open().await?, command, json).await,
        Command::Audit(args) => roles::audit(&open().await?, args, json).await,
        Command::Alerts { command } => admin::alerts(&open().await?, command, json).await,
        Command::Updates { command } => admin::updates(&open().await?, command, json).await,
        Command::Tokens { command } => admin::tokens(&open().await?, command, json).await,
        Command::Sdk { command } => sdk::run(command, &pick).await,
    }
}

/// On a server, secrets are read through its own socket unless a server was picked.
fn secrets_here(args: &[String]) -> Result<bool> {
    let has = |names: &[&str]| {
        args.iter()
            .any(|arg| names.contains(&arg.split('=').next().unwrap_or_default()))
    };
    if has(&["--here", "--socket"]) {
        return Ok(true);
    }
    if has(&["--server", "--help", "-h"])
        || std::env::var_os("INNOS_SERVER").is_some_and(|server| !server.is_empty())
    {
        return Ok(false);
    }
    let server = Path::new(INNOS).exists() && cfg!(target_os = "linux");
    let socket = std::env::var_os("INNOS_CONTROL_SOCKET").is_some();
    Ok((server || socket) && Servers::load()?.current().is_none())
}

fn on_machine(args: &[String]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    if !cfg!(target_os = "linux") || !Path::new(INNOS).exists() {
        if args[0] == "setup" {
            bail!("name the server to set up, like: inn os setup user@server. On the server itself, use: sudo inn os setup");
        }
        bail!(
            "innaticalOS isn't installed on this machine. Run this on the server, over ssh or in its Terminal app"
        );
    }
    let error = std::process::Command::new(INNOS).args(args).exec();
    bail!("couldn't run {INNOS}: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("inn os").chain(line.split(' ')))
    }

    #[test]
    fn the_commands_are_sound() {
        cli().debug_assert();
    }

    #[test]
    fn a_server_can_be_picked_anywhere() {
        for line in [
            "--server tower services",
            "services --server tower",
            "services restart game --server tower",
        ] {
            assert_eq!(
                parse(line).unwrap().pick.server.as_deref(),
                Some("tower"),
                "{line}"
            );
        }
        let removing = parse("cluster remove two --server tower --yes").unwrap();
        assert_eq!(removing.pick.server.as_deref(), Some("tower"));
        assert!(matches!(
            removing.command,
            Command::Cluster { command: Some(cluster::Cluster::Remove { server, yes: true }) } if server == "two"
        ));
    }

    #[test]
    fn every_command_in_the_help_exists() {
        let known: Vec<String> = cli()
            .get_subcommands()
            .map(|command| command.get_name().to_owned())
            .collect();
        for (_, lines) in GROUPS {
            for command in lines.iter().flat_map(|(line, _)| line.split(", ")) {
                let name = command.split(' ').next().unwrap();
                let known = known.iter().any(|known| known == name);
                assert!(
                    known || ON_MACHINE.contains(&name) || OVER_SSH.contains(&name),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn older_commands_still_work() {
        for line in [
            "secret list",
            "plan innos.toml",
            "apply innos.toml",
            "logs game -f",
            "databases list",
        ] {
            assert!(parse(line).is_ok(), "{line}");
        }
    }

    #[test]
    fn local_secrets_need_no_server() {
        let args = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert!(secrets_here(&args("secrets --here list")).unwrap());
        assert!(secrets_here(&args("secret --socket=/tmp/x list")).unwrap());
        assert!(!secrets_here(&args("secrets list --server tower")).unwrap());
    }
}
