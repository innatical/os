use std::process::ExitCode;

#[cfg(feature = "desktop")]
use std::{
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use innos::{client, inn::Route};
#[cfg(feature = "desktop")]
use innos::{
    api::{self, Server},
    auth::{self, Auth},
    cloud::Cloud,
    config::Config,
    desktop::Desktop,
    files::Files,
    front::{self, Front},
    native::Native,
    ratelimit::Limiter,
    store::{Mode, Store},
};
#[cfg(feature = "server")]
use innos::{
    apps::Apps, cluster::Cluster, docker::Docker, gate::Gate, local::Local, remote::Remote,
    tls::Tls, tunnel::Tunnel,
};
#[cfg(feature = "desktop")]
use tokio::{
    net::{TcpListener, UnixListener},
    signal::unix::{SignalKind, signal},
};
#[cfg(feature = "desktop")]
use tracing_subscriber::EnvFilter;

const USAGE: &str = innos::inn::OS_HELP;

#[tokio::main]
async fn main() -> ExitCode {
    let mut argv = std::env::args();
    let program = argv.next();
    let mut all: Vec<String> = argv.collect();
    if innos::inn::invoked(program.as_deref()) {
        match innos::inn::route(all) {
            Route::Innos(args) => all = args,
            Route::Sdk(args) => {
                return match tokio::task::block_in_place(|| innos::sdk::run(&args)) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("error: {error}");
                        ExitCode::FAILURE
                    }
                };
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
    let mut args = all.clone().into_iter();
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
        Some(command @ ("plan" | "apply")) => {
            let command = command.to_owned();
            return match innos::deploy::cli::run(&command, args).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("error: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        #[cfg(feature = "desktop")]
        Some("secret") => {
            return match innos::vault::cli::run(args).await {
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
    daemon(all).await
}

#[cfg(not(feature = "desktop"))]
async fn daemon(_: Vec<String>) -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::FAILURE
}

#[cfg(feature = "desktop")]
async fn daemon(all: Vec<String>) -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    match run(all).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(feature = "desktop")]
async fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut config_path = PathBuf::from("/etc/innos/config.json");
    let mut command = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config_path = args.next().ok_or(USAGE)?.into(),
            "setup-code" | "fingerprint" | "use-local" | "use-cloud" | "connect-info" => {
                command = Some(arg)
            }
            #[cfg(feature = "server")]
            "join" => {
                let token = args.next().ok_or(USAGE)?;
                let config = Config::load(&config_path)?;
                return join(&config, &token).await;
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

#[cfg(feature = "desktop")]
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
                "dial": config.listen.map(dial),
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
            if let Some(listen) = config.listen {
                println!(
                    "Open https://<this server>:{} on your network.",
                    listen.port()
                );
            }
        }
        #[cfg(feature = "server")]
        "use-cloud" => {
            if let Some(link) = store.link().await? {
                store.set_mode(Mode::Cloud).await?;
                store.set_access(true).await?;
                nudge(&data_dir);
                println!("Open https://{}", link.address);
            } else {
                let code = auth::new_setup_code(&data_dir)?;
                store.set_mode(Mode::Setup).await?;
                println!("Setup code:  {code}");
                if let Some(listen) = config.listen {
                    println!(
                        "Open http://<this server>:{} on your network and choose innatical Cloud.",
                        listen.port()
                    );
                }
            }
        }
        _ => match auth::setup_code(&data_dir)? {
            Some(code) => println!("{code}"),
            None => return Err("this server is already set up, or has not started yet".into()),
        },
    }
    Ok(())
}

#[cfg(feature = "server")]
async fn join(config: &Config, token: &str) -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = config.data_dir.canonicalize()?;
    let cluster = Cluster::new(
        &data_dir,
        config.cluster_listen,
        config.cluster_advertise.clone(),
    );
    if cluster.view().await?.is_some() || data_dir.join("cluster/identity.json").exists() {
        return Err("this server is already in a cluster".into());
    }
    let identity = innos::cluster::request_join(token, |ip| {
        let ip = ip
            .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
            .unwrap_or(config.cluster_listen.ip());
        config
            .cluster_advertise
            .clone()
            .unwrap_or_else(|| SocketAddr::new(ip, config.cluster_listen.port()).to_string())
    })
    .await
    .map_err(|error| match error {
        innos::error::AppError::Api(_, "invalid_token") => {
            "that join token isn't right; copy a fresh one from Settings > Servers".to_owned()
        }
        innos::error::AppError::Api(_, "server_unreachable") => {
            "couldn't reach the cluster; check that port 8091 is open between the servers"
                .to_owned()
        }
        innos::error::AppError::Api(_, code) => code.replace('_', " "),
        error => error.to_string(),
    })?;
    identity.save(&data_dir.join("cluster"))?;
    innos::edition::save(&data_dir, innos::edition::Edition::Pro)?;
    nudge(&data_dir);
    println!("Joined. This server connects to the cluster within a few seconds.");
    Ok(())
}

#[cfg(feature = "server")]
fn nudge(data_dir: &Path) {
    let Some(pid) = fs::read_to_string(data_dir.join("innos.pid"))
        .ok()
        .and_then(|pid| pid.trim().parse::<i32>().ok())
    else {
        return;
    };
    let ours =
        fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|name| name.trim() == "innos");
    if ours {
        unsafe { libc::kill(pid, libc::SIGUSR1) };
    }
}

#[cfg(feature = "desktop")]
fn dial(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

#[cfg(feature = "desktop")]
fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(feature = "server")]
struct Hosting {
    docker: Arc<Docker>,
    remote: Arc<Remote>,
    apps: Arc<Apps>,
    cluster: Arc<Cluster>,
    embeds: Arc<innos::embeds::Embeds>,
    sync: Arc<innos::sync::Syncer>,
}

#[cfg(feature = "server")]
async fn host(
    config: &Config,
    data_dir: &Path,
    store: &Store,
    cloud: &Arc<Cloud>,
) -> Result<Hosting, Box<dyn std::error::Error>> {
    let docker = Arc::new(Docker {
        socket: config.docker_socket.clone(),
    });
    if let Err(error) = docker.ping().await {
        tracing::warn!(%error, "apps won't work until docker is reachable");
    }
    let remote = Remote::new(cloud.clone(), store.clone(), data_dir);
    tokio::spawn(remote.clone().keep_checking());
    let apps = Arc::new(Apps::new(
        data_dir.join("apps"),
        docker.clone(),
        store.clone(),
        "docker".into(),
    ));
    if let Err(error) = apps.recover().await {
        tracing::warn!(%error, "finishing interrupted updates");
    }
    apps.clean_partial_backups().await;
    tokio::spawn(apps.clone().keep_reconciled());
    tokio::spawn(apps.clone().keep_backed_up());
    let cluster = Cluster::new(
        data_dir,
        config.cluster_listen,
        config.cluster_advertise.clone(),
    );
    cluster.serve_apps(apps.clone());
    cluster.watch_cloud(remote.clone());
    let embeds = Arc::new(innos::embeds::Embeds::new(
        apps.clone(),
        cluster.clone(),
        store.clone(),
        front::local_tls(data_dir)?,
        config
            .listen
            .unwrap_or_else(|| ([127, 0, 0, 1], 8090).into()),
    ));
    cluster.replicate(store, Some(innos::accounts::Accounts::system()));
    cluster.resume().await;
    cluster.join_when_made();
    let sync = Arc::new(innos::sync::Syncer::new(
        data_dir,
        &config.files_root,
        apps.clone(),
    )?);
    tokio::spawn(innos::sync::keep_folders(
        cluster.clone(),
        sync.clone(),
        config.files_root.clone(),
        innos::accounts::Accounts::system(),
    ));
    Ok(Hosting {
        docker,
        remote,
        apps,
        cluster,
        embeds,
        sync,
    })
}

#[cfg(feature = "server")]
fn serve_hosting(
    config: &Config,
    data_dir: &Path,
    store: &Store,
    server: &Arc<Server>,
    app: &axum::Router,
    desktop_dev: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    server.cluster.serve_api(app.clone());
    tokio::spawn(innos::copies::keep_copies(server.clone()));
    tokio::spawn(innos::offsite::keep_offsite(server.clone()));
    tokio::spawn(innos::deploy::run::keep_deployed(server.clone()));
    if config.desktop_user.is_none() {
        tokio::spawn(innos::packages::keep_checked(server.clone()));
        tokio::spawn(innos::packages::keep_updated(server.clone()));
    }
    tokio::spawn(innos::mesh::keep_meshed(server.clone()));
    tokio::spawn(innos::entry::keep_entry(server.clone()));
    let remote = server.remote.clone();
    let tls = Arc::new(Tls::new(data_dir));
    let gate = Arc::new(Gate {
        store: store.clone(),
        remote: remote.clone(),
        apps: server.apps.clone(),
        cluster: server.cluster.clone(),
        dashboard: app.clone(),
        desktop_dev,
        data_dir: data_dir.to_path_buf(),
        tickets: Default::default(),
    });
    let local = Local {
        remote: remote.clone(),
        tls: tls.clone(),
        gate: gate.clone(),
        listen: config.listen_local,
        lan_ip: config.lan_ip,
        ready: remote.local.clone(),
        problem: remote.local_problem.clone(),
    };
    tokio::spawn(local.run());
    let tunnel = Tunnel {
        state: remote.tunnel.clone(),
        remote,
        tls,
        gate,
        relay_ca: config.relay_ca.as_ref().map(fs::read).transpose()?,
        relay_connect: config.relay_connect.clone(),
        allowed: server.cluster.tunnel_gate(),
    };
    tokio::spawn(tunnel.run());
    let nudged = server.cluster.clone();
    let nudged_store = store.clone();
    tokio::spawn(async move {
        let Ok(mut nudges) = signal(SignalKind::user_defined1()) else {
            return;
        };
        while nudges.recv().await.is_some() {
            nudged.resume().await;
            nudged_store.touch_everything();
        }
    });
    Ok(())
}

#[cfg(feature = "desktop")]
async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    private_dir(&config.data_dir)?;
    let data_dir = config.data_dir.canonicalize()?;
    innos::stats::start(&data_dir);
    let store = Store::open(&data_dir.join("innos.db")).await?;
    let auth = Auth::new(
        store.clone(),
        &data_dir,
        innos::accounts::Accounts::system(),
    )
    .await?;
    if auth.setup_required().await? {
        tracing::info!("run `sudo inn os setup-code` to get the code for setting up this server");
    }
    if config.desktop_user.is_some() && store.mode().await? == Mode::Setup {
        store.set_mode(Mode::Local).await?;
    }
    let dev_ca = config.dev_ca.as_ref().map(fs::read).transpose()?;
    let cloud = Cloud::new(&config.api_url, dev_ca.as_deref(), store.clone())?;
    tokio::spawn(cloud.clone().keep_signed_in());
    #[cfg(feature = "server")]
    let hosting = host(&config, &data_dir, &store, &cloud).await?;
    let revocations = innos::revoke::Revocations::new(Some(&data_dir))?;
    let desktop = Desktop::new(
        &config.desktop_url,
        config.desktop_dev.as_deref(),
        dev_ca.as_deref(),
        store.clone(),
        &data_dir,
        revocations.clone(),
    )?;
    if config.listen.is_some() {
        tokio::spawn(desktop.clone().keep_fresh());
    }
    let pruned = store.clone();
    tokio::spawn(async move {
        let mut hourly = tokio::time::interval(Duration::from_secs(3600));
        loop {
            hourly.tick().await;
            if let Err(error) = pruned.prune_sessions().await {
                tracing::warn!(%error, "pruning sessions");
            }
        }
    });
    let native = Arc::new(Native::new(
        data_dir.join("native"),
        data_dir.join("native-data"),
    )?);
    native.load_all().await;
    native.install_builtin().await;
    let files = Files::new(config.files_root.clone(), data_dir.join("trash"))?;
    tokio::spawn(files.clone().keep_trash_tidy());
    let vaults = innos::vault::Vaults::new(store.clone(), &data_dir);
    #[cfg(feature = "server")]
    {
        vaults.use_remote(hosting.remote.clone());
        vaults.use_cluster(hosting.cluster.clone());
    }
    #[cfg(not(feature = "server"))]
    vaults.use_cloud(cloud.clone());
    if let Err(error) = vaults.start().await {
        tracing::error!(%error, "secrets won't work until the vault key can be loaded");
    }
    let (seats, opened_seats) = innos::seats::Seats::new(&config.seat_dir);
    let seats = Arc::new(seats);
    let server = Arc::new(Server {
        seats: seats.clone(),
        vaults,
        linux: Default::default(),
        #[cfg(feature = "server")]
        deployer: Default::default(),
        #[cfg(feature = "server")]
        packages: Arc::new(innos::packages::Packages::new(
            &data_dir,
            store.clone(),
            revocations.clone(),
        )),
        #[cfg(feature = "server")]
        sync: hosting.sync,
        #[cfg(feature = "server")]
        cluster: hosting.cluster,
        #[cfg(feature = "server")]
        embeds: hosting.embeds,
        auth,
        native,
        #[cfg(feature = "server")]
        apps: hosting.apps,
        #[cfg(feature = "server")]
        docker: hosting.docker,
        limiter: Limiter::default(),
        cloud,
        #[cfg(feature = "server")]
        remote: hosting.remote,
        files,
        updater: innos::update::Updater::new(&data_dir, revocations),
        data_dir: data_dir.clone(),
    });
    if let Err(error) = innos::vault::socket::listen(server.clone(), &config.control_socket) {
        tracing::warn!(%error, "the inn os secret command and desktop keyring won't work");
    }
    let app = api::router(server.clone());
    #[cfg(feature = "server")]
    serve_hosting(
        &config,
        &data_dir,
        &store,
        &server,
        &app,
        desktop.dev().map(str::to_owned),
    )?;
    let front = Arc::new(Front {
        store,
        setup: api::setup_router(server),
        dashboard: app,
        desktop,
        tls: front::local_tls(&data_dir)?,
    });
    fs::write(data_dir.join("innos.pid"), std::process::id().to_string())?;
    if config.desktop_user.is_some() {
        match admin_listener(&config.admin_socket) {
            Ok(listener) => {
                tracing::info!(socket = %config.admin_socket.display(), "listening for root on this machine");
                tokio::spawn(front.clone().serve_admin(listener));
            }
            Err(error) => tracing::error!(%error, "first boot setup can't reach innos"),
        }
        tokio::spawn(front.clone().serve_seats(opened_seats));
        if let Err(error) = seats.open(innos::seats::Seat::Greeter) {
            tracing::error!(%error, "the sign-in screen can't reach innos");
        }
    }
    let tcp = match config.listen {
        Some(address) => {
            let listener = TcpListener::bind(address).await?;
            tracing::info!(%address, "listening");
            Some(listener)
        }
        None => None,
    };
    let served = async {
        match tcp {
            Some(listener) => front.serve(listener).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = served => {}
        () = shutdown() => {}
    }
    Ok(())
}

#[cfg(feature = "desktop")]
fn admin_listener(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(feature = "desktop")]
async fn shutdown() {
    let mut term = signal(SignalKind::terminate()).expect("signal handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
