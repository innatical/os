use std::{fs, net::SocketAddr, path::Path, process::ExitCode, sync::Arc};

use innos::{
    auth,
    config::Config,
    daemon::{self, Base, Failure, Listening},
    store::{Mode, Store},
};
use innos_server::{
    api,
    cluster::Cluster,
    commands::{self, Command},
    docker::Docker,
    gate::Gate,
    local::Local,
    node::{Hooks, Hosted, Node, VaultLink},
    port::{self, Port},
    remote::Remote,
    server_ui::{self, ServerUi},
    services::Services,
    store::Hosting as _,
    tls::Tls,
    tunnel::Tunnel,
};
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    daemon::main(run).await
}

async fn run(args: Vec<String>) -> Result<(), Failure> {
    if let [command, data_dir] = &args[..]
        && command == "hold"
    {
        return Ok(innos_server::services::boot::hold(Path::new(data_dir))?);
    }
    match commands::parse(args)? {
        (Command::Serve, config) => serve(config).await,
        (Command::Cloud(true), config) => cloud_on(&config).await,
        (Command::Cloud(false), config) => commands::cloud_off(&config).await,
        (Command::Run(command), config) => commands::run(&command, &config).await,
        (Command::Join(token), config) => join(&config, &token).await,
    }
}

async fn cloud_on(config: &Config) -> Result<(), Failure> {
    let data_dir = config.data_dir.canonicalize()?;
    let store = innos_server::store::open(&data_dir.join("innos.db")).await?;
    if store.mode().await? == Mode::Local {
        commands::confirm(
            "This changes how the server is set up. People will sign in with their innaticalID, \
             and passwords on this server stop working.\n\
             To only add access from innaticalCloud, use Settings > Cloud, or Set up in \
             Settings > Account if the server isn't linked yet.",
        )?;
    }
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
                "Open http://<this server>:{} on your network and choose innaticalCloud.",
                listen.port()
            );
        }
    }
    Ok(())
}

async fn join(config: &Config, token: &str) -> Result<(), Failure> {
    let data_dir = config.data_dir.canonicalize()?;
    let cluster = Cluster::new(
        &data_dir,
        config.cluster_listen,
        config.cluster_advertise.clone(),
    );
    if cluster.view().await?.is_some() || data_dir.join("cluster/identity.json").exists() {
        return Err("this server is already in a cluster".into());
    }
    let identity = innos_server::cluster::request_join(token, |ip| {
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

async fn serve(config: Config) -> Result<(), Failure> {
    let handover = innos_server::handover::Handover::default();
    handover.take_over();
    let mut base = Base::start(config).await?;
    let config = &base.config;
    let data_dir = base.data_dir.clone();
    let store = base.store.clone();
    innos_server::store::migrate(&store).await?;
    if config.desktop_user.is_none() {
        tokio::spawn(innos_server::reserve::keep_reserved());
    }
    let applied = data_dir.join("setup-code-from-config");
    if let Some(code) = &config.setup_code
        && fs::read_to_string(&applied).ok().as_deref() != Some(code.trim())
        && auth::setup_code(&data_dir)?.is_some()
    {
        innos::write_private(&data_dir.join("setup-code"), &format!("{}\n", code.trim()))?;
        innos::write_private(&applied, code.trim())?;
    }
    if auth::setup_code(&data_dir)?.is_some() {
        tracing::info!("run `sudo inn os setup` to get the code for setting up this server");
    }
    let ui = ServerUi::new(
        config.desktop_local.as_deref(),
        &data_dir,
        Some(Path::new(server_ui::BUNDLED)),
    )?;
    if config.listen.is_some() {
        tokio::spawn(ui.clone().keep_fresh());
    }
    let docker = Arc::new(Docker::new(config.docker_socket.clone()));
    tokio::spawn(innos_server::probe::keep_probing(docker.clone(), "docker".into()));
    if let Err(error) = docker.ping().await {
        tracing::warn!(%error, "services won't work until docker is reachable");
    }
    if !config.metadata_for_services && config.desktop_user.is_none() {
        tokio::spawn(innos_server::metadata::keep_closed());
    }
    let remote = Remote::new(base.cloud.clone(), store.clone(), &data_dir);
    remote.use_accounts(innos::accounts::Accounts::system());
    tokio::spawn(remote.clone().keep_checking());
    if let Some(cloud) = &config.cloud {
        remote.claim_for(cloud.owner.clone(), cloud.address.clone());
    }
    if let Some(token) = &config.developer_token
        && let Err(error) = innos_server::access::keep_dev_token(&store, "Terraform", token).await
    {
        tracing::warn!(%error, "adding the developer token from the config");
    }
    if config.developer_token.is_some()
        && config.cloud.is_none()
        && store.mode().await? == Mode::Setup
    {
        store.set_mode(Mode::Local).await?;
    }
    let pruned = store.clone();
    tokio::spawn(async move {
        let mut hourly = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            hourly.tick().await;
            if let Err(error) = pruned.prune_visits().await {
                tracing::warn!(%error, "pruning visits");
            }
        }
    });
    let services = Services::new(
        data_dir.join("services"),
        docker.clone(),
        store.clone(),
        "docker".into(),
    );
    let services = Arc::new(services.taking_over(handover));
    if let Err(error) = services.recover().await {
        tracing::warn!(%error, "finishing interrupted updates");
    }
    services.clean_partial_backups().await;
    tokio::spawn(services.clone().keep_reconciled());
    tokio::spawn(services.clone().keep_backed_up());
    let cluster = Cluster::new(
        &data_dir,
        config.cluster_listen,
        config.cluster_advertise.clone(),
    );
    if config.desktop_user.is_none() {
        match config.server_ports_for_services {
            true => innos_server::container_ports::open().await,
            false => {
                let ports = config.listen.iter().chain([&config.cluster_listen]).map(|at| at.port());
                tokio::spawn(innos_server::container_ports::keep_closed(cluster.clone(), ports.collect()));
            }
        }
    }
    if config.witness {
        cluster.be_witness();
    }
    if let Err(problem) = innos_server::cluster::declare(config.zone.clone(), config.labels.clone()) {
        tracing::warn!(problem, "using the zone and labels from the config");
    }
    cluster.serve_services(services.clone());
    cluster.watch_cloud(remote.clone());
    remote.use_cluster(&cluster);
    tokio::spawn(remote.clone().keep_named());
    let embeds = Arc::new(innos_server::embeds::Embeds::new(
        services.clone(),
        cluster.clone(),
        store.clone(),
        port::local_tls(&data_dir)?,
        config
            .listen
            .unwrap_or_else(|| ([127, 0, 0, 1], 8090).into()),
    ));
    cluster.replicate(&store, Some(innos::accounts::Accounts::system()));
    cluster.resume().await;
    cluster.join_when_made();
    if let Some(setup) = &config.cluster {
        cluster.bootstrap(setup.name.clone(), setup.secret.clone(), setup.join.clone());
    }
    let sync = Arc::new(innos_server::sync::Syncer::new(
        &data_dir,
        &config.files_root,
        services.clone(),
    )?);
    tokio::spawn(innos_server::sync::keep_folders(
        cluster.clone(),
        sync.clone(),
        config.files_root.clone(),
        innos::accounts::Accounts::system(),
    ));
    base.vaults.use_link(Arc::new(VaultLink {
        remote: remote.clone(),
        cluster: cluster.clone(),
    }));
    let tailscale = Arc::new(innos_server::tailscale::Tailscale::new(
        &data_dir,
        services.clone(),
        cluster.clone(),
        base.vaults.clone(),
        Arc::new(Tls::new(&data_dir)),
        config.listen_tailnet,
    ));
    let core = base.server(Arc::new(Hooks {
        docker: docker.clone(),
        remote: remote.clone(),
        cluster: cluster.clone(),
    }));
    let node = Node::new(Hosted {
        core,
        packages: Arc::new(innos_server::packages::Packages::new(
            &data_dir,
            store.clone(),
        )),
        deployer: Default::default(),
        services,
        docker,
        remote,
        embeds,
        cluster,
        sync,
        tailscale,
        terminals: Default::default(),
    });
    let desktop_local = ui.local();
    let published: innos_server::gate::Published = {
        let ui = ui.clone();
        Arc::new(move || ui.published())
    };
    let setup = api::setup_router(node.clone(), ui.clone());
    base.serve(
        node.core.clone(),
        api::extra(node.clone(), ui),
        |config, service| {
            hosting(
                config,
                &data_dir,
                &store,
                &node,
                service,
                setup.clone(),
                desktop_local,
                published.clone(),
            )?;
            let tailnet = node.tailscale.snapshot.subscribe();
            listen(config, &data_dir, &store, setup, service, tailnet)
        },
    )
    .await?;
    node.services.handover.hand_over().await;
    Ok(())
}

fn listen(
    config: &Config,
    data_dir: &Path,
    store: &Store,
    setup: axum::Router,
    service: &axum::Router,
    tailnet: tokio::sync::watch::Receiver<innos_server::tailscale::Snapshot>,
) -> Result<Option<Listening>, Failure> {
    let Some(address) = config.listen else {
        return Ok(None);
    };
    let listener = std::net::TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    tracing::info!(%address, "listening");
    let port = Arc::new(Port {
        store: store.clone(),
        setup,
        dashboard: service.clone(),
        tls: port::local_tls(data_dir)?,
        tailnet,
    });
    Ok(Some(Box::pin(port.serve(listener))))
}

fn hosting(
    config: &Config,
    data_dir: &Path,
    store: &Store,
    node: &Node,
    service: &axum::Router,
    setup: axum::Router,
    desktop_local: bool,
    published: innos_server::gate::Published,
) -> Result<(), Failure> {
    node.cluster.serve_api(service.clone());
    tokio::spawn(innos_server::copies::keep_copies(node.clone()));
    tokio::spawn(innos_server::fence::keep_fenced(node.clone()));
    tokio::spawn(innos_server::lease::keep_leases(node.clone()));
    innos_server::handover::resume(node);
    tokio::spawn(innos_server::services::boot::keep_released(node.clone()));
    tokio::spawn(node.services.clone().keep_healthy());
    tokio::spawn(node.services.clone().keep_watching());
    tokio::spawn({
        let cluster = node.cluster.clone();
        async move { cluster.keep_telling_health().await }
    });
    tokio::spawn(innos_server::space::keep_space(node.clone()));
    tokio::spawn(innos_server::emptying::keep_emptying(node.clone()));
    tokio::spawn(innos_server::alerts::keep_sending(node.clone()));
    tokio::spawn(innos_server::events::keep_noting(node.clone()));
    tokio::spawn(innos_server::events::keep_sending(node.clone()));
    tokio::spawn(innos_server::offsite::keep_offsite(node.clone()));
    tokio::spawn(innos_server::deploy::run::keep_deployed(node.clone()));
    tokio::spawn(innos_server::deploy::run::keep_databases(node.clone()));
    tokio::spawn(innos_server::deploy::jobs::keep_jobs(node.clone()));
    tokio::spawn(innos_server::logbook::keep_collecting(node.clone()));
    tokio::spawn(innos_server::logbook::keep_shipping(node.clone()));
    tokio::spawn(innos_server::logbook::keep_sending(node.clone()));
    tokio::spawn(innos_server::traces::keep_sending(node.clone()));
    if config.desktop_user.is_none() {
        tokio::spawn(innos_server::packages::keep_checked(node.clone()));
        tokio::spawn(innos_server::packages::keep_updated(node.clone()));
        tokio::spawn(innos_server::fleet::keep_updated(node.clone()));
    }
    tokio::spawn(innos_server::mesh::keep_meshed(node.clone()));
    tokio::spawn(innos_server::outside::keep_outside(node.clone()));
    tokio::spawn(innos_server::kept::keep_kept(node.clone()));
    tokio::spawn(innos_server::entry::keep_entry(node.clone()));
    tokio::spawn(innos_server::provision::keep_provisioned(
        node.clone(),
        innos_server::provision::Provision {
            tailscale_auth_key: config.tailscale_auth_key.clone(),
            entry: (config.entry || config.entry_ports).then_some(innos_server::cluster::EntryRole {
                ports: config.entry_ports,
                only: false,
            }),
            backups: config.backups.clone(),
            alert_webhook: config.alert_webhook.clone(),
            secrets: config.secrets.clone(),
            clustered: config.cluster.is_some(),
        },
    ));
    let remote = node.remote.clone();
    let tls = node.tailscale.tls.clone();
    tokio::spawn(node.tailscale.clone().run());
    let gate = Arc::new(Gate {
        store: store.clone(),
        accounts: innos::accounts::Accounts::system(),
        remote: remote.clone(),
        services: node.services.clone(),
        cluster: node.cluster.clone(),
        dashboard: service.clone(),
        desktop_local,
        published,
        data_dir: data_dir.to_path_buf(),
        tickets: Default::default(),
        tailnet: node.tailscale.snapshot.subscribe(),
        direct: config
            .direct_connections
            .then(|| innos_server::direct::Direct::new(config.stun.clone(), config.lan_ip)),
    });
    let port = Arc::new(Port {
        store: store.clone(),
        setup,
        dashboard: service.clone(),
        tls: port::local_tls(data_dir)?,
        tailnet: node.tailscale.snapshot.subscribe(),
    });
    tokio::spawn(innos_server::local::serve_tailnet_services(
        innos_server::local::TailnetServices {
            gate: gate.clone(),
            port: port.clone(),
            store: store.clone(),
            listen: config.listen_tailnet,
            services: node.services.clone(),
            cluster: node.cluster.clone(),
            tailnet: node.tailscale.snapshot.subscribe(),
        },
    ));
    let local = Local {
        remote: remote.clone(),
        tls: tls.clone(),
        gate: gate.clone(),
        port,
        store: store.clone(),
        listen: config.listen_local,
        lan_ip: config.lan_ip,
        ready: remote.local.clone(),
        problem: remote.local_problem.clone(),
        tailnet: node.tailscale.snapshot.subscribe(),
        tailnet_problem: node.tailscale.port_problem.clone(),
    };
    tokio::spawn(local.run());
    let tunnel = Tunnel {
        state: remote.tunnel.clone(),
        remote,
        tls,
        gate,
        relay_ca: config.relay_ca.as_ref().map(fs::read).transpose()?,
        relay_connect: config.relay_connect.clone(),
        allowed: node.cluster.tunnel_gate(),
    };
    tokio::spawn(tunnel.run());
    let nudged = node.cluster.clone();
    let nudged_store = store.clone();
    tokio::spawn(async move {
        let Ok(mut nudges) = signal(SignalKind::user_defined1()) else {
            return;
        };
        while nudges.recv().await.is_some() {
            nudged.resume().await;
            innos_server::cluster::rows::touch_everything(&nudged_store);
        }
    });
    Ok(())
}
