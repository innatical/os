use std::{process::ExitCode, sync::Arc};

use innos::{
    api::Extra,
    daemon::{self, Base, Failure},
};
use innos_desktop::{bluetooth, disk, network, power, revoked, role, vault::CloudLink};

#[tokio::main]
async fn main() -> ExitCode {
    daemon::main(run).await
}

async fn run(args: Vec<String>) -> Result<(), Failure> {
    let mut base = Base::start(daemon::config(args)?).await?;
    base.vaults.use_link(CloudLink::new(base.cloud.clone()));
    base.revocations.watch(|list| revoked::tell_the_ui(std::path::Path::new(revoked::UPDATES), list));
    let server = base.server(Arc::new(role::Desktop));
    let extra = Extra {
        api: role::routes(server.clone())
            .merge(bluetooth::routes(server.clone()))
            .merge(disk::routes(server.clone()))
            .merge(network::routes(server.clone()))
            .merge(power::routes(server.clone())),
        ..Extra::default()
    };
    base.serve(server, extra, |_, _| Ok(None)).await
}
