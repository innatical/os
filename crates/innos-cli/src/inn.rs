use std::{path::Path, process::ExitCode};

pub const HELP: &str = "inn: the innaticalOS command-line tool

Usage:
  inn os <command>      Install, connect and run innaticalOS servers
  inn os sdk <command>  Build native apps for innaticalOS
  inn version           Print this tool's version

Run `inn os help` or `inn os sdk help` for their commands.
";

pub const OS_HELP: &str = "inn os: install, connect and run innaticalOS servers

From your computer, over ssh:
  inn os install [--beta | --version <v> | --archive <file>] <server>
                        Install innaticalOS on a server
  inn os update [--beta | --version <v> | --archive <file>] [--force] [<server>]
                        Update a server, or this machine without <server>
  inn os connect <server>
                        Open a server's setup page through ssh
  inn os versions [--beta]
                        List the releases you can install

On a server (with sudo):
  inn os setup-code     Print the code for setting up this server
  inn os fingerprint    Print this server's certificate fingerprint
  inn os use-local      Use this server on your home network only
  inn os use-cloud      Use this server through innaticalCloud
  inn os join <token>   Join a cluster with a token from Settings > Servers
  inn os secret [--mine] list | get <name> | set <name> | rm <name> | status
                        Read and change the server's secrets, or yours with --mine

Deploying to a cluster:
  inn os plan <file>    Show what a deploy file would change
  inn os apply <file>   Apply a deploy file
  inn os logs <service> [-f]
                        Print a service's logs from every server in the cluster

Building apps:
  inn os sdk <command>  See `inn os sdk help`

<server> is anything ssh accepts, like user@host or a Host from ~/.ssh/config.
Server commands take --config <file> to use a config other than /etc/innos/config.json.
";

const OS_COMMANDS: [&str; 15] = [
    "install",
    "update",
    "connect",
    "versions",
    "setup-code",
    "fingerprint",
    "use-local",
    "use-cloud",
    "connect-info",
    "join",
    "secret",
    "plan",
    "apply",
    "logs",
    "--config",
];

pub enum Route {
    Innos(Vec<String>),
    Sdk(Vec<String>),
    Help(&'static str),
    Unknown(String, &'static str),
}

pub fn invoked(program: Option<&str>) -> bool {
    program
        .and_then(|program| Path::new(program).file_stem())
        .is_some_and(|name| name == "inn")
}

pub fn route(mut args: Vec<String>) -> Route {
    if args.is_empty() {
        return Route::Help(HELP);
    }
    let rest = args.split_off(1);
    match args[0].as_str() {
        "help" | "--help" | "-h" => Route::Help(HELP),
        "version" | "--version" | "-V" => Route::Innos(vec!["version".into()]),
        "os" => match rest.first().map(String::as_str) {
            None | Some("help" | "--help" | "-h") => Route::Help(OS_HELP),
            Some("sdk") => Route::Sdk(rest[1..].to_vec()),
            Some(command) if OS_COMMANDS.contains(&command) => Route::Innos(rest),
            Some(command) => Route::Unknown(format!("inn os {command}"), OS_HELP),
        },
        command => Route::Unknown(format!("inn {command}"), HELP),
    }
}

const ON_MACHINE: [&str; 7] = [
    "setup-code",
    "fingerprint",
    "use-local",
    "use-cloud",
    "connect-info",
    "join",
    "--config",
];

const INNOS: &str = "/usr/local/bin/innos";

pub async fn run() -> ExitCode {
    let mut argv = std::env::args();
    let program = argv.next();
    let mut args: Vec<String> = argv.collect();
    if invoked(program.as_deref()) {
        match route(args) {
            Route::Innos(rest) => args = rest,
            Route::Sdk(rest) => {
                let result = tokio::task::block_in_place(|| crate::sdk::run(&rest));
                return finish(result.map_err(|e| e.to_string()));
            }
            Route::Help(text) => {
                print!("{text}");
                return ExitCode::SUCCESS;
            }
            Route::Unknown(command, help) => {
                eprint!("error: there's no `{command}` command\n\n{help}");
                return ExitCode::FAILURE;
            }
        }
    }
    let command = args.first().cloned().unwrap_or_default();
    let rest = args.clone().into_iter().skip(1);
    match command.as_str() {
        "connect" | "install" | "update" | "versions" => {
            finish(tokio::task::block_in_place(|| {
                crate::client::run(&command, rest)
            }))
        }
        "plan" | "apply" => finish(crate::deploy::run(&command, rest).await),
        "secret" => finish(crate::secret::run(rest).await),
        "logs" => finish(crate::logs::run(rest).await),
        "version" => {
            println!("{}", innos::VERSION);
            ExitCode::SUCCESS
        }
        command if ON_MACHINE.contains(&command) => on_machine(&args),
        _ => {
            eprint!("{OS_HELP}");
            ExitCode::FAILURE
        }
    }
}

fn on_machine(args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    if !Path::new(INNOS).exists() {
        eprintln!(
            "error: innaticalOS isn't installed on this machine. Run this on the server, or use inn os connect <server>."
        );
        return ExitCode::FAILURE;
    }
    let error = std::process::Command::new(INNOS).args(args).exec();
    eprintln!("error: couldn't run {INNOS}: {error}");
    ExitCode::FAILURE
}

fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
