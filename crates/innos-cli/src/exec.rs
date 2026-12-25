use std::io::{self, IsTerminal, Write};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use innos_ui_client::{Container, Service, message};
use serde_json::{Value, json};
use tokio::{
    io::AsyncReadExt,
    signal::unix::{SignalKind, signal},
};
use tokio_tungstenite::tungstenite::Message;

use crate::{logs::part, server::Server, show, web::Socket};

const STDERR: u8 = 2;
const LOST: i32 = 255;

#[derive(clap::Args)]
pub struct Exec {
    service: String,
    /// The server to run it on, when several run the service
    #[arg(long)]
    on: Option<String>,
    /// Which copy to use, starting at 1
    #[arg(long, value_name = "NUMBER")]
    copy: Option<usize>,
    /// Which of the service's containers to use, when it has several
    #[arg(long)]
    part: Option<String>,
    /// The command, or a shell if there's none
    #[arg(last = true)]
    command: Vec<String>,
}

struct Copy<'a> {
    server: Option<&'a str>,
    server_name: &'a str,
    part: String,
    index: usize,
    container: &'a Container,
}

impl Copy<'_> {
    fn well(&self) -> bool {
        let status = &self.container.status;
        self.container.ready != Some(false)
            && !status.contains("(unhealthy)")
            && !status.contains("(health: starting)")
    }

    /// The number of a copy that has one of its own.
    fn number(&self, service: &str) -> Option<usize> {
        let rest = self.part.strip_prefix(service)?.strip_prefix('-')?;
        rest.split('.').next()?.parse().ok()
    }

    fn is_part(&self, wanted: &str) -> bool {
        let beside = self.container.beside.as_ref();
        self.part == wanted
            || beside.is_some_and(|main| self.part.strip_prefix(main.as_str()) == Some(&format!(".{wanted}")))
    }
}

fn copies<'a>(services: &'a [Service], service: &str, here: &'a str) -> Vec<Copy<'a>> {
    let mut copies: Vec<Copy> = services
        .iter()
        .filter(|found| found.name == service)
        .flat_map(|found| found.containers.iter().map(move |c| (found, c)))
        .filter(|(_, container)| container.state == "running")
        .map(|(found, container)| {
            let name = container.names.first().map_or("", String::as_str);
            let name = name.trim_start_matches('/');
            Copy {
                server: found.server.as_deref(),
                server_name: found.server_name.as_deref().unwrap_or(here),
                part: part(service, name),
                index: name
                    .rsplit_once('-')
                    .and_then(|(_, n)| n.parse().ok())
                    .unwrap_or_default(),
                container,
            }
        })
        .collect();
    copies.sort_by(|a, b| {
        (a.server_name, &a.part, a.index).cmp(&(b.server_name, &b.part, b.index))
    });
    copies
}

fn main_part(services: &[Service], service: &str, copies: &[Copy]) -> Result<String> {
    let mut parts: Vec<&str> = copies.iter().map(|copy| copy.part.as_str()).collect();
    parts.sort_unstable();
    parts.dedup();
    if let [only] = parts[..] {
        return Ok(only.to_owned());
    }
    let web = services
        .iter()
        .filter(|found| found.name == service)
        .filter_map(|found| found.port)
        .find_map(|port| {
            copies
                .iter()
                .find(|copy| copy.container.ports.iter().any(|p| p.public == Some(port)))
        });
    web.map(|copy| copy.part.clone()).with_context(|| {
        format!(
            "{service} has several containers. Pick one with --part: {}",
            parts.join(", ")
        )
    })
}

fn choose<'a>(services: &'a [Service], args: &Exec, here: &'a str) -> Result<Copy<'a>> {
    let service = args.service.as_str();
    if !services.iter().any(|found| found.name == service) {
        bail!("there's no service called {service:?}. See them with: inn os services");
    }
    let mut copies = copies(services, service, here);
    if copies.is_empty() {
        bail!("{service} isn't running");
    }
    if args.part.is_none() {
        copies.retain(|copy| copy.container.beside.is_none());
    }
    let numbered = copies.iter().all(|copy| copy.number(service).is_some());
    if numbered && args.part.is_none() {
        if let Some(wanted) = args.copy {
            copies.retain(|copy| copy.number(service) == Some(wanted));
        }
    } else {
        let wanted = match &args.part {
            Some(part) => part.clone(),
            None => main_part(services, service, &copies)?,
        };
        copies.retain(|copy| copy.is_part(&wanted));
        if copies.is_empty() {
            bail!("{service} has no running container called {wanted:?}");
        }
    }
    if let Some(on) = &args.on {
        copies.retain(|copy| copy.server_name.eq_ignore_ascii_case(on) || copy.server == Some(on.as_str()));
        if copies.is_empty() {
            bail!("that copy of {service} isn't running on {on}");
        }
    }
    let at = match args.copy {
        Some(wanted) if !numbered || args.part.is_some() => wanted.checked_sub(1),
        _ => Some(copies.iter().position(Copy::well).unwrap_or_default()),
    };
    at.filter(|at| *at < copies.len())
        .map(|at| copies.swap_remove(at))
        .with_context(|| {
            format!(
                "{service} has no running copy {}",
                args.copy.unwrap_or_default()
            )
        })
}

/// Hands every key to the other side, and puts the terminal back when it's dropped.
struct Raw(libc::termios);

impl Raw {
    fn start() -> io::Result<Self> {
        unsafe {
            let mut before = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut before) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut raw = before;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(before))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0) };
    }
}

fn size() -> Option<Value> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let read = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    (read == 0 && size.ws_col > 0).then(|| json!({ "cols": size.ws_col, "rows": size.ws_row }))
}

pub async fn run(server: &Server, mut args: Exec) -> Result<()> {
    if server.developer {
        bail!("developer tokens can't run commands in services. Sign in as an admin instead");
    }
    crate::names::meant(server, [&mut args.service]).await?;
    let services = server.services().await?;
    let copy = choose(&services, &args, &server.name)?;
    let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
    let term = std::env::var("TERM").unwrap_or_else(|_| "xterm-256color".into());
    let command = match args.command.is_empty() {
        true => vec!["sh".to_owned()],
        false => args.command.clone(),
    };
    let first = json!({
        "service": args.service,
        "container": copy.container.id,
        "command": command,
        "terminal": terminal.then_some(term),
        "size": size().filter(|_| terminal),
    });
    let url = server.exec_socket(copy.server).await?;
    let mut socket = server.line.socket(&url).await?;
    socket.send(Message::text(first.to_string())).await?;
    let raw = terminal.then(Raw::start).transpose()?;
    let ended = pass(socket, terminal).await;
    drop(raw);
    // Something may still be waiting for a key, and would keep a normal exit from finishing.
    std::process::exit(match ended {
        Ok(code) => code,
        Err(error) => {
            innterm::error(&show::explain(error));
            LOST
        }
    })
}

async fn pass(socket: Socket, terminal: bool) -> Result<i32> {
    let (mut sink, mut stream) = socket.split();
    let mut resized = signal(SignalKind::window_change())?;
    let sent = async {
        let mut keys = tokio::io::stdin();
        let mut buffer = vec![0; 32 * 1024];
        let mut open = true;
        loop {
            let message = tokio::select! {
                read = keys.read(&mut buffer), if open => match read {
                    Ok(n) if n > 0 => Message::binary(buffer[..n].to_vec()),
                    _ => {
                        open = false;
                        Message::text(r#"{"eof":true}"#)
                    }
                },
                Some(()) = resized.recv(), if terminal => match size() {
                    Some(size) => Message::text(size.to_string()),
                    None => continue,
                },
                else => std::future::pending().await,
            };
            if sink.send(message).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    let received = async {
        while let Some(message) = stream.next().await {
            match message? {
                Message::Binary(data) => {
                    let Some((from, data)) = data.split_first() else {
                        continue;
                    };
                    match *from {
                        STDERR => {
                            let mut err = io::stderr().lock();
                            err.write_all(data)?;
                            err.flush()?;
                        }
                        _ => {
                            let mut out = io::stdout().lock();
                            out.write_all(data)?;
                            out.flush()?;
                        }
                    }
                }
                Message::Text(text) => {
                    let last: Value = serde_json::from_str(&text)?;
                    if let Some(code) = last["exit"].as_i64() {
                        return Ok(i32::try_from(code).unwrap_or(LOST));
                    }
                    if let Some(code) = last["error"].as_str() {
                        return Err(anyhow!("{}", message_for(code)));
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        bail!("the connection to the service was lost")
    };
    tokio::select! {
        ended = received => ended,
        () = sent => bail!("the connection to the service was lost"),
    }
}

fn message_for(code: &str) -> &str {
    message(code).unwrap_or(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(server: &str, port: u32, containers: Value) -> Service {
        let mut service: Service = serde_json::from_value(json!({
            "name": "web", "status": "running", "port": port, "version": null, "containers": containers,
        }))
        .unwrap();
        service.server = Some(server.to_owned());
        service.server_name = Some(format!("server-{server}"));
        service
    }

    fn container(id: &str, name: &str, status: &str) -> Value {
        json!({
            "id": id, "names": [format!("/innos-web-{name}")], "state": "running", "status": status,
            "ports": [{ "public": 9000, "private": 80, "protocol": "tcp" }],
        })
    }

    fn picked(services: &[Service], on: Option<&str>, copy: Option<usize>, part: Option<&str>) -> Result<String> {
        let args = Exec {
            service: "web".into(),
            on: on.map(str::to_owned),
            copy,
            part: part.map(str::to_owned),
            command: Vec::new(),
        };
        choose(services, &args, "here").map(|copy| copy.container.id.clone())
    }

    #[test]
    fn picks_a_healthy_copy_unless_told_otherwise() {
        let services = [
            service("1", 9000, json!([container("a", "web-1", "Up 1 minute (unhealthy)")])),
            service("2", 9000, json!([
                container("b", "web-1", "Up 1 minute (healthy)"),
                container("c", "web-2", "Up 1 minute (healthy)"),
            ])),
        ];
        assert_eq!(picked(&services, None, None, None).unwrap(), "b");
        assert_eq!(picked(&services, None, Some(1), None).unwrap(), "a");
        assert_eq!(picked(&services, None, Some(3), None).unwrap(), "c");
        assert_eq!(picked(&services, Some("server-1"), None, None).unwrap(), "a");
        assert_eq!(picked(&services, Some("2"), Some(2), None).unwrap(), "c");
        assert!(picked(&services, None, Some(0), None).is_err());
        assert!(picked(&services, None, Some(4), None).is_err());
        assert!(picked(&services, Some("server-3"), None, None).is_err());
    }

    #[test]
    fn numbered_copies_go_by_their_own_number() {
        let services = [
            service("1", 9000, json!([container("a", "web-1-1", "Up 1 minute")])),
            service("2", 9000, json!([container("b", "web-3-1", "Up 1 minute")])),
        ];
        assert_eq!(picked(&services, None, None, None).unwrap(), "a");
        assert_eq!(picked(&services, None, Some(3), None).unwrap(), "b");
        assert!(picked(&services, None, Some(2), None).is_err());
    }

    #[test]
    fn a_container_beside_a_copy_is_only_picked_by_name() {
        let beside = |id: &str, name: &str, main: &str| {
            let mut container = container(id, name, "Up 1 minute");
            container["beside"] = json!(main);
            container["ports"] = json!([]);
            container
        };
        let services = [service("1", 9000, json!([
            beside("p3", "web-3.proxy-1", "web-3"),
            container("w3", "web-3-1", "Up 1 minute"),
            container("w4", "web-4-1", "Up 1 minute"),
            beside("p4", "web-4.proxy-1", "web-4"),
        ]))];
        assert_eq!(picked(&services, None, None, None).unwrap(), "w3");
        assert_eq!(picked(&services, None, Some(4), None).unwrap(), "w4");
        assert_eq!(picked(&services, None, None, Some("proxy")).unwrap(), "p3");
        assert_eq!(picked(&services, None, Some(2), Some("proxy")).unwrap(), "p4");
        assert_eq!(picked(&services, None, None, Some("web-4.proxy")).unwrap(), "p4");
    }

    #[test]
    fn services_with_several_containers_use_the_one_people_open() {
        let mut database = container("db", "database-1", "Up 1 minute");
        database["ports"] = json!([]);
        let app = container("app", "server-1", "Up 1 minute");
        let services = [service("1", 9000, json!([database.clone(), app.clone()]))];
        assert_eq!(picked(&services, None, None, None).unwrap(), "app");
        assert_eq!(picked(&services, None, None, Some("database")).unwrap(), "db");
        assert!(picked(&services, None, None, Some("cache")).is_err());
        let closed = [service("1", 1, json!([database, app]))];
        let problem = picked(&closed, None, None, None).unwrap_err().to_string();
        assert!(problem.contains("database, server"), "{problem}");
    }
}
