mod boot;
mod disks;
mod eventlog;
mod image;
mod install;
mod luks;
mod merge;
mod passwords;
mod prompt;
mod recovery;
mod repair;
mod run;
mod setup;
mod unlock;
mod update;

use std::{
    io::{BufRead, BufReader, Write},
    os::{fd::FromRawFd, unix::net::{UnixListener, UnixStream}},
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Probe,
    Install {
        disk: String,
        how: install::How,
        #[serde(default)]
        password: Option<luks::Secret>,
        #[serde(default)]
        keyboard: Option<String>,
    },
    Unlock { partition: String, passphrase: luks::Secret },
    Inspect { partition: String, #[serde(default)] recovery_key: Option<luks::Secret> },
    Repair { partition: String, #[serde(default)] recovery_key: Option<luks::Secret>, #[serde(default)] reset: bool },
    Status,
    Reboot,
    Mode { mode: String },
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let (Some(command @ ("apply" | "apply-layer" | "apply-staged")), file) = (args.get(1).map(String::as_str), args.get(2)) {
        let Some(file) = file else {
            eprintln!("usage: innos-diskd apply <image.iso> | apply-layer <layer.squashfs> | apply-staged <dir>");
            std::process::exit(2);
        };
        let applied = match command {
            "apply" => update::apply(file),
            "apply-layer" => update::apply_layer(file),
            _ => update::apply_staged(file),
        };
        match applied {
            Ok(version) => println!("installed {version}; restart to switch to it"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let (Some("merge-state"), Some(disk), Some(version)) = (args.get(1).map(String::as_str), args.get(2), args.get(3)) {
        if let Err(error) = merge::after_switch(disk, version) {
            eprintln!("innos: keeping system settings as they were: {error}");
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("unlock") {
        if let Err(error) = unlock::unlock() {
            eprintln!("innos: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("bless") {
        if let Some(failed) = update::current().and_then(|current| boot::gave_up_on("/boot", &current)) {
            let _ = std::fs::create_dir_all("/run/innos");
            let _ = std::fs::write("/run/innos/update-didnt-start", format!("{failed}\n"));
        }
        if let Err(error) = boot::bless("/boot") {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("recovery-key") {
        let Some(out) = args.get(2) else {
            eprintln!("usage: innos-diskd recovery-key <reply file> [request file]");
            std::process::exit(2);
        };
        if !recovery::change_into(out, args.get(3).map(String::as_str)) {
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("password") {
        let (Some(request), Some(reply)) = (args.get(2), args.get(3)) else {
            eprintln!("usage: innos-diskd password <request file> <reply file>");
            std::process::exit(2);
        };
        if !passwords::sync_from(request, reply) {
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("reclaim") {
        if let Err(error) = setup::reclaim() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let listener = if std::env::var("LISTEN_FDS").as_deref() == Ok("1") {
        unsafe { UnixListener::from_raw_fd(3) }
    } else {
        let path = std::env::args().nth(1).unwrap_or_else(|| "/run/innos/diskd.sock".into());
        let _ = std::fs::remove_file(&path);
        UnixListener::bind(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    let status = Arc::new(Mutex::new(install::Status::default()));
    for stream in listener.incoming().flatten() {
        let status = status.clone();
        thread::spawn(move || serve(stream, &status));
    }
}

fn serve(stream: UnixStream, status: &Arc<Mutex<install::Status>>) {
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    while matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
        let reply = match serde_json::from_str::<Request>(&line) {
            Ok(request) => handle(request, status),
            Err(e) => Err(e.to_string()),
        };
        let message = match reply {
            Ok(ok) => json!({ "ok": ok }),
            Err(error) => json!({ "error": error }),
        };
        if writeln!(&stream, "{message}").is_err() {
            return;
        }
        line.clear();
    }
}

fn handle(request: Request, status: &Arc<Mutex<install::Status>>) -> Result<Value, String> {
    match request {
        Request::Probe => serde_json::to_value(disks::probe()?).map_err(|e| e.to_string()),
        Request::Install { disk, how, password, keyboard } => {
            eprintln!("install to {disk}: {how:?}");
            install::start(disk, how, install::Typing { password, keyboard }, status.clone()).map(|()| Value::Null)
        }
        Request::Unlock { partition, passphrase } => {
            if status.lock().unwrap().state == install::State::Running {
                return Err("still installing".into());
            }
            serde_json::to_value(luks::measure(&partition, &passphrase)?).map_err(|e| e.to_string())
        }
        Request::Inspect { partition, recovery_key } => {
            if status.lock().unwrap().state == install::State::Running {
                return Err("still working".into());
            }
            serde_json::to_value(repair::inspect(&partition, recovery_key.as_ref())?).map_err(|e| e.to_string())
        }
        Request::Repair { partition, recovery_key, reset } => {
            eprintln!("repair {partition} (reset: {reset})");
            repair::start(partition, recovery_key, reset, status.clone()).map(|()| Value::Null)
        }
        Request::Status => {
            let mut now = serde_json::to_value(status.lock().unwrap().clone()).map_err(|e| e.to_string())?;
            now["setup"] = json!(setup::current().is_some());
            Ok(now)
        }
        Request::Mode { mode } => {
            if mode != "install" && mode != "try" {
                return Err("unknown mode".into());
            }
            std::fs::write("/run/innos/mode", &mode).map_err(|e| e.to_string())?;
            Command::new("systemctl").args(["restart", "innos-desktop.service"]).spawn().map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        Request::Reboot => {
            if status.lock().unwrap().state == install::State::Running {
                return Err("still installing".into());
            }
            Command::new("systemctl").arg("reboot").spawn().map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
    }
}
