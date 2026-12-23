use std::{io::ErrorKind, process::Stdio, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::{Instant, sleep},
};

const SETTLE: Duration = Duration::from_millis(250);
const RESTART: Duration = Duration::from_secs(5);

/// Tells clients about network, Bluetooth and power changes as the system reports them.
pub fn start() {
    tokio::spawn(follow(&["network"], "nmcli", &["monitor"]));
    tokio::spawn(follow(
        &["bluetooth"],
        "busctl",
        &["monitor", "--system", "--json=short", "--match=type='signal',sender='org.bluez'"],
    ));
    tokio::spawn(follow(
        &["power"],
        "udevadm",
        &["monitor", "--udev", "--subsystem-match=power_supply"],
    ));
}

async fn follow(areas: &'static [&'static str], program: &'static str, args: &'static [&'static str]) {
    loop {
        let child = Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Err(error) => {
                tracing::debug!(%error, program, "following system changes");
                sleep(RESTART).await;
                continue;
            }
        };
        if let Some(stdout) = child.stdout.take() {
            let mut lines = BufReader::new(stdout).lines();
            let mut told: Option<Instant> = None;
            while let Ok(Some(_)) = lines.next_line().await {
                if told.is_some_and(|at| at.elapsed() < SETTLE) {
                    continue;
                }
                told = Some(Instant::now());
                let areas = areas;
                tokio::spawn(async move {
                    sleep(SETTLE).await;
                    innos::changes::emit(areas);
                });
            }
        }
        let _ = child.wait().await;
        sleep(RESTART).await;
    }
}
