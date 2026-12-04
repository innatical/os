use std::{
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use innos::{
    api::{self, Server},
    apps::Apps,
    auth::{self, Auth},
    client,
    config::Config,
    desktop::Desktop,
    docker::Docker,
    files::Files,
    front::{self, Front},
    gate::Gate,
    local::Local,
    native::Native,
    ratelimit::Limiter,
    remote::Remote,
    store::{Mode, Store},
    tls::Tls,
    tunnel::Tunnel,
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};
use tracing_subscriber::EnvFilter;

const USAGE: &str =
    "usage: innos [--config <file>] [setup-code | fingerprint | use-local | use-cloud | connect-info]
       innos connect <server>
       innos install [--beta | --version <version> | --archive <file>] <server>
       innos update [--beta | --version <version> | --archive <file>] [--force] [<server>]
       innos versions [--beta]
       innos version";

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some(command @ ("connect" | "install" | "update" | "versions")) => {
            let command = command.to_owned();
            return match tokio::task::block_in_place(|| client::run(&command, args)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("version") => {
            println!("{}", innos::VERSION);
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut config_path = PathBuf::from("/etc/innos/config.json");
    let mut command = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config_path = args.next().ok_or(USAGE)?.into(),
            "setup-code" | "fingerprint" | "use-local" | "use-cloud" | "connect-info" => {
                command = Some(arg)
            }
            _ => return Err(USAGE.into()),
        }
    }
    let config = Config::load(&config_path)?;

    if let Some(command) = command {
        return run_command(&command, &config).await;
    }
    serve(config).await
}

async fn run_command(command: &str, config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = config.data_dir.canonicalize()?;
    let store = Store::open(&data_dir.join("innos.db")).await?;
    let fingerprint = || -> Result<String, Box<dyn std::error::Error>> {
        Ok(front::fingerprint(&front::local_certificate(&data_dir)?.0))
    };
    match command {
        "fingerprint" => println!("{}", fingerprint()?),
        "connect-info" => {
            let info = serde_json::json!({
                "mode": store.mode().await?,
                "dial": dial(config.listen),
                "setup_code": auth::setup_code(&data_dir)?,
                "fingerprint": fingerprint()?,
                "address": store.link().await?.map(|link| link.address),
            });
            println!("{info}");
        }
        "use-local" => {
            if !store.has_users().await? {
                println!("Setup code:  {}", auth::new_setup_code(&data_dir)?);
            }
            store.set_mode(Mode::Local).await?;
            println!("Fingerprint: {}", fingerprint()?);
            println!(
                "Open https://<this server>:{} on your network.",
                config.listen.port()
            );
        }
        "use-cloud" => {
            if let Some(link) = store.link().await? {
                store.set_mode(Mode::Cloud).await?;
                println!("Open https://{}", link.address);
            } else {
                let code = auth::new_setup_code(&data_dir)?;
                store.set_mode(Mode::Setup).await?;
                println!("Setup code:  {code}");
                println!(
                    "Open http://<this server>:{} on your network and choose innatical Cloud.",
                    config.listen.port()
                );
            }
        }
        _ => match auth::setup_code(&data_dir)? {
            Some(code) => println!("{code}"),
            None => return Err("this server is already set up, or has not started yet".into()),
        },
    }
    Ok(())
}

fn dial(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    private_dir(&config.data_dir)?;
    let data_dir = config.data_dir.canonicalize()?;
    let store = Store::open(&data_dir.join("innos.db")).await?;
    let auth = Auth::new(
        store.clone(),
        &data_dir,
        innos::accounts::Accounts::system(),
    )
    .await?;
    let docker = Arc::new(Docker {
        socket: config.docker_socket,
    });
    if let Err(error) = docker.ping().await {
        tracing::warn!(%error, "apps won't work until docker is reachable");
    }
    if auth.setup_required().await? {
        tracing::info!("run `innos setup-code` to get the code for setting up this server");
    }

    let tunnel_store = store.clone();
    let remote = Remote::new(&config.api_url, store.clone(), &data_dir)?;
    tokio::spawn(remote.clone().keep_checking());
    let desktop = Desktop::new(&config.desktop_url, store.clone(), &data_dir)?;
    tokio::spawn(desktop.clone().keep_fresh());
    tokio::spawn(async move {
        let mut hourly = tokio::time::interval(Duration::from_secs(3600));
        loop {
            hourly.tick().await;
            if let Err(error) = store.prune_sessions().await {
                tracing::warn!(%error, "pruning sessions");
            }
        }
    });

    let apps = Arc::new(Apps::new(
        data_dir.join("apps"),
        docker.clone(),
        tunnel_store.clone(),
        "docker".into(),
    ));
    if let Err(error) = apps.recover().await {
        tracing::warn!(%error, "finishing interrupted updates");
    }
    apps.clean_partial_backups().await;
    tokio::spawn(apps.clone().keep_reconciled());
    tokio::spawn(apps.clone().keep_backed_up());
    let tls = Arc::new(Tls::new(&data_dir));
    let native = Arc::new(Native::new(
        data_dir.join("native"),
        data_dir.join("native-data"),
    )?);
    native.load_all().await;
    let files = Files::new(config.files_root.clone(), data_dir.join("trash"))?;
    tokio::spawn(files.clone().keep_trash_tidy());
    let server = Arc::new(Server {
        auth,
        native,
        apps: apps.clone(),
        docker,
        limiter: Limiter::default(),
        remote: remote.clone(),
        files,
        updater: innos::update::Updater::new(&data_dir),
        data_dir: data_dir.clone(),
    });
    let app = api::router(server.clone());
    let front = Arc::new(Front {
        store: tunnel_store.clone(),
        setup: api::setup_router(server),
        dashboard: app.clone(),
        desktop,
        tls: front::local_tls(&data_dir)?,
    });
    let gate = Arc::new(Gate {
        store: tunnel_store,
        remote: remote.clone(),
        apps,
        dashboard: app.clone(),
    });
    let local = Local {
        remote: remote.clone(),
        tls: tls.clone(),
        gate: gate.clone(),
        listen: config.listen_local,
        lan_ip: config.lan_ip,
        ready: remote.local.clone(),
    };
    tokio::spawn(local.run());
    let tunnel = Tunnel {
        state: remote.tunnel.clone(),
        remote,
        tls,
        gate,
        relay_ca: config.relay_ca.map(fs::read).transpose()?,
        relay_connect: config.relay_connect,
    };
    tokio::spawn(tunnel.run());
    let listener = TcpListener::bind(config.listen).await?;
    tracing::info!(address = %config.listen, "listening");
    tokio::select! {
        () = front.serve(listener) => {}
        () = shutdown() => {}
    }
    Ok(())
}

async fn shutdown() {
    let mut term = signal(SignalKind::terminate()).expect("signal handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
