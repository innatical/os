use std::{process::Stdio, time::Duration};

use tokio::process::Command;

const EVERY: Duration = Duration::from_secs(30);
/// Only port 80, because Google answers DNS at the same address.
const RULE: [&str; 9] = [
    "DOCKER-USER",
    "-d",
    "169.254.169.254/32",
    "-p",
    "tcp",
    "--dport",
    "80",
    "-j",
    "REJECT",
];

/// Keeps containers from the cloud's metadata, where the first-boot script has the cluster's secret in it.
pub async fn keep_closed() {
    let mut warned = false;
    loop {
        let closed = close().await;
        if let Err(error) = &closed
            && !warned
        {
            tracing::warn!(error, "keeping services away from the cloud's metadata");
        }
        warned = closed.is_err();
        tokio::time::sleep(EVERY).await;
    }
}

async fn close() -> Result<(), String> {
    match iptables("-C").await {
        Ok(()) => Ok(()),
        Err(_) => iptables("-I").await,
    }
}

async fn iptables(action: &str) -> Result<(), String> {
    let output = Command::new("iptables")
        .args(["-w", "5", action])
        .args(RULE)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| format!("iptables: {error}"))?;
    match output.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}
