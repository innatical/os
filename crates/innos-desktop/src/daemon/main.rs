use std::{process::ExitCode, sync::Arc};

use innos::{
    api::Extra,
    daemon::{self, Base, Failure},
};
use innos_desktop::{bluetooth, companion, disk, follow, network, power, role, sandbox, ui, vault::CloudLink};

#[tokio::main]
async fn main() -> ExitCode {
    daemon::main(run).await
}

async fn run(args: Vec<String>) -> Result<(), Failure> {
    let mut base = Base::start(daemon::config(args)?).await?;
    base.vaults.use_link(CloudLink::new(base.cloud.clone()));
    base.vaults.seal_people();
    tokio::spawn(ui::keep_updated(base.data_dir.clone(), ui::UPDATES.into()));
    follow::start();
    sandbox::open_service();
    let server = base.server(Arc::new(role::Desktop::new()));
    let extra = Extra {
        api: role::routes(server.clone())
            .merge(bluetooth::routes(server.clone()))
            .merge(companion::routes(server.clone()))
            .merge(disk::routes(server.clone()))
            .merge(network::routes(server.clone()))
            .merge(power::routes(server.clone())),
        ..Extra::default()
    };
    base.serve(server, extra, |_, _| Ok(None)).await
}
