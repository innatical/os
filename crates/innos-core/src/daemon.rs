use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use axum::Router;
use tokio::{
    net::UnixListener,
    signal::unix::{SignalKind, signal},
};
use tracing_subscriber::EnvFilter;

use crate::{
    api::{self, Extra, Server},
    auth::Auth,
    cloud::Cloud,
    config::Config,
    files::Files,
    front::Front,
    native::Native,
    release::Flavor,
    seats::{Opened, Seats},
    store::{Mode, Store},
    vault::Vaults,
};

pub type Failure = Box<dyn std::error::Error>;

pub type Listening = Pin<Box<dyn Future<Output = ()> + Send>>;

pub const CONFIG: &str = "/etc/innos/config.json";

pub const USAGE: &str = "usage: innos [--config <file>] | version

Use inn for everything else.";

pub async fn main(daemon: impl AsyncFnOnce(Vec<String>) -> Result<(), Failure>) -> ExitCode {
    let all: Vec<String> = std::env::args().skip(1).collect();
    if matches!(all.first().map(String::as_str), Some("version" | "--version")) {
        println!("{}", crate::VERSION);
        return ExitCode::SUCCESS;
    }
    if let [command, folder, name] = all.as_slice()
        && command == crate::native::COMPILE
    {
        return match crate::native::compile(Path::new(folder), name) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:?}");
                ExitCode::FAILURE
            }
        };
    }
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    match daemon(all).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

pub fn config(args: Vec<String>) -> Result<Config, Failure> {
    let mut config_path = PathBuf::from(CONFIG);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config_path = args.next().ok_or(USAGE)?.into(),
            _ => return Err(USAGE.into()),
        }
    }
    Ok(Config::load(&config_path)?)
}

pub(crate) fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

pub struct Base {
    pub config: Config,
    pub data_dir: PathBuf,
    pub store: Store,
    auth: Option<Auth>,
    pub cloud: Arc<Cloud>,
    pub native: Arc<Native>,
    pub files: Files,
    pub vaults: Arc<Vaults>,
    pub seats: Arc<Seats>,
    opened_seats: Option<tokio::sync::mpsc::UnboundedReceiver<Opened>>,
}

impl Base {
    pub async fn start(config: Config) -> Result<Self, Failure> {
        private_dir(&config.data_dir)?;
        let data_dir = config.data_dir.canonicalize()?;
        crate::stats::start(&data_dir);
        let store = Store::open(&data_dir.join("innos.db")).await?;
        let auth = Auth::new(
            store.clone(),
            &data_dir,
            crate::accounts::Accounts::system(),
        )
        .await?;
        if config.desktop_user.is_some() && store.mode().await? == Mode::Setup {
            store.set_mode(Mode::Local).await?;
        }
        let dev_ca = config.dev_ca.as_ref().map(fs::read).transpose()?;
        let cloud = Cloud::new(&config.api_url, dev_ca.as_deref(), store.clone())?;
        tokio::spawn(cloud.clone().keep_signed_in());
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
        let native = Arc::new(
            Native::new(data_dir.join("native"), data_dir.join("native-data"))?
                .compile_with("/proc/self/exe".into()),
        );
        native.load_all().await;
        native.install_builtin().await;
        let files = Files::new(config.files_root.clone(), data_dir.join("trash"))?;
        tokio::spawn(files.clone().keep_trash_tidy());
        let vaults = Vaults::new(store.clone(), &data_dir);
        let (seats, opened_seats) = Seats::new(&config.seat_dir);
        Ok(Self {
            config,
            data_dir,
            store,
            auth: Some(auth),
            cloud,
            native,
            files,
            vaults,
            seats: Arc::new(seats),
            opened_seats: Some(opened_seats),
        })
    }

    pub fn server(&mut self, role: Arc<dyn api::Role>) -> Arc<Server> {
        let flavor = if role.server() {
            Flavor::Server
        } else {
            Flavor::Desktop
        };
        Arc::new(Server {
            role,
            seats: self.seats.clone(),
            vaults: self.vaults.clone(),
            linux: crate::linux::Linux::new(self.cloud.clone()),
            auth: self.auth.take().expect("the server is made once"),
            native: self.native.clone(),
            limiter: Default::default(),
            cloud: self.cloud.clone(),
            files: self.files.clone(),
            search: crate::search::Search::new(&self.data_dir),
            updater: crate::update::Updater::new(&self.data_dir, flavor),
            data_dir: self.data_dir.clone(),
        })
    }

    pub async fn serve(
        self,
        server: Arc<Server>,
        extra: Extra,
        started: impl FnOnce(&Config, &Router) -> Result<Option<Listening>, Failure>,
    ) -> Result<(), Failure> {
        if let Err(error) = self.vaults.start().await {
            tracing::error!(%error, "secrets won't work until the vault key can be loaded");
        }
        if let Err(error) =
            crate::vault::socket::listen(server.clone(), &self.config.control_socket)
        {
            tracing::warn!(%error, "the inn os secret command and desktop keyring won't work");
        }
        let app = api::router(server.clone(), extra);
        let listening = started(&self.config, &app)?;
        let front = Arc::new(Front { dashboard: app });
        fs::write(
            self.data_dir.join("innos.pid"),
            std::process::id().to_string(),
        )?;
        let config = self.config;
        if config.desktop_user.is_some() {
            match admin_listener(&config.admin_socket) {
                Ok(listener) => {
                    tracing::info!(socket = %config.admin_socket.display(), "listening for root on this machine");
                    tokio::spawn(front.clone().serve_admin(listener));
                }
                Err(error) => tracing::error!(%error, "the admin socket is unavailable"),
            }
            tokio::spawn(crate::app_services::start_all());
            if let Some(opened) = self.opened_seats {
                tokio::spawn(front.clone().serve_seats(opened));
            }
            if let Err(error) = self.seats.open(crate::seats::Seat::Greeter) {
                tracing::error!(%error, "the sign-in screen can't reach innos");
            }
            if crate::auth::live_boot()
                && let Err(error) = server.auth.live_user().await
            {
                tracing::error!(%error, "couldn't make the live USB's account");
            }
        }
        ready();
        let served = async {
            match listening {
                Some(listening) => listening.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = served => {}
            () = shutdown() => {}
        }
        Ok(())
    }
}

fn ready() {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let sent = (|| {
        let socket = std::os::unix::net::UnixDatagram::unbound()?;
        #[cfg(target_os = "linux")]
        if let Some(name) = path.as_encoded_bytes().strip_prefix(b"@") {
            use std::os::linux::net::SocketAddrExt;
            let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
            return socket.send_to_addr(b"READY=1", &addr);
        }
        socket.send_to(b"READY=1", &path)
    })();
    if let Err(error) = sent {
        tracing::warn!(%error, "couldn't tell systemd innos is ready");
    }
}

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

async fn shutdown() {
    let mut term = signal(SignalKind::terminate()).expect("signal handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
