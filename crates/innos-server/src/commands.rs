use crate::store::Hosting as _;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
};

use innos::{
    auth,
    config::Config,
    daemon::{CONFIG, Failure},
    store::Mode,
};

use crate::port as front;

pub const USAGE: &str = "usage: innos [--config <file>] [setup | fingerprint | use-local | use-cloud | connect-info | join <token> | version]

Without a command, innos runs the server. Use inn for everything else.";

pub enum Command {
    Serve,
    Run(String),
    Join(String),
}

pub fn parse(args: Vec<String>) -> Result<(Command, Config), Failure> {
    let mut config_path = PathBuf::from(CONFIG);
    let mut command = Command::Serve;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => config_path = args.next().ok_or(USAGE)?.into(),
            "setup" | "setup-code" | "fingerprint" | "use-local" | "use-cloud" | "connect-info" => {
                command = Command::Run(arg)
            }
            "join" => command = Command::Join(args.next().ok_or(USAGE)?),
            _ => return Err(USAGE.into()),
        }
    }
    Ok((command, Config::load(&config_path)?))
}

pub async fn run(command: &str, config: &Config) -> Result<(), Failure> {
    let data_dir = config.data_dir.canonicalize()?;
    let store = crate::store::open(&data_dir.join("innos.db")).await?;
    let fingerprint = || -> Result<String, Failure> {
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
