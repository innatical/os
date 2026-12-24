use std::{
    io::{Read, stdin},
    net::IpAddr,
    ops::Deref,
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, bail};
use http::{Request, StatusCode};
use innos_ui_client::{Api, Status};
use innterm::{Progress, Table, accent, bold, dim, done, green, next, note, prompt};
use serde_json::json;

use crate::{
    cloud,
    saved::{Access, Saved, Servers, host},
    web::{Line, Untrusted, Web},
};

const PORT: u16 = 8090;

/// Which server a command is for.
#[derive(clap::Args, Clone, Default)]
pub struct Pick {
    /// The server to manage, by name or address, instead of the current one
    #[arg(
        id = "picked",
        long = "server",
        value_name = "SERVER",
        global = true,
        env = "INNOS_SERVER",
        hide_env = true
    )]
    pub server: Option<String>,
    /// The fingerprint of its certificate, with INNOS_TOKEN
    #[arg(long, global = true, env = "INNOS_FINGERPRINT", hide = true)]
    pub fingerprint: Option<String>,
}

/// The server a command manages.
pub struct Server {
    pub name: String,
    pub address: String,
    pub fingerprint: Option<String>,
    pub developer: bool,
    pub line: Arc<Line>,
    api: Api,
}

impl Deref for Server {
    type Target = Api;

    fn deref(&self) -> &Api {
        &self.api
    }
}

impl Server {
    pub fn new(saved: Saved, keep: bool) -> Result<Self> {
        let line = Arc::new(Line::new(saved.clone(), keep)?);
        let api = Api::over(&saved.address, line.clone());
        match &saved.access {
            Access::Session { token, .. } | Access::Developer { token } => {
                api.set_token(Some(token.clone()))
            }
            Access::Cloud { .. } => {}
        }
        Ok(Self {
            name: saved.name,
            address: saved.address,
            fingerprint: saved.fingerprint,
            developer: matches!(saved.access, Access::Developer { .. }),
            line,
            api,
        })
    }

    pub async fn open(pick: &Pick) -> Result<Self> {
        let token = std::env::var("INNOS_TOKEN")
            .ok()
            .filter(|token| !token.is_empty());
        let servers = Servers::load()?;
        let Some(wanted) = pick.server.as_deref().filter(|wanted| !wanted.is_empty()) else {
            let current = servers.current().ok_or_else(|| match cloud::available() {
                true => {
                    anyhow!("pick a server first, with: inn cloud use, or inn os connect <address>")
                }
                false => anyhow!("connect to a server first, with: inn os connect <address>"),
            })?;
            return Self::saved(current.clone()).await;
        };
        let named = servers
            .servers
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(wanted));
        if let (None, Some(token)) = (named, token) {
            return Self::new(
                Saved {
                    name: host(wanted).to_owned(),
                    address: address(wanted)?,
                    fingerprint: pick.fingerprint.clone(),
                    access: Access::Developer { token },
                },
                false,
            );
        }
        if let Some(found) = servers.find(wanted) {
            return Self::saved(found.clone()).await;
        }
        let found = on_cloud(wanted).await?.ok_or_else(|| unknown(wanted))?;
        Self::new(found, false)
    }

    async fn saved(mut saved: Saved) -> Result<Self> {
        if let Access::Cloud { visit, .. } = &mut saved.access
            && let Some(kept) = visit
            && cloud::email().await.as_ref() != Some(&kept.account)
        {
            *visit = None;
        }
        if let Access::Cloud { visit, .. } = &mut saved.access {
            visit.take_if(|visit| visit.cookie.is_empty());
        } else if saved.access.lost() {
            bail!(
                "the keychain doesn't have the sign-in for {} anymore. Connect again with: inn os connect {}",
                saved.name,
                saved.address
            );
        }
        Self::new(saved, true)
    }
}

fn unknown(wanted: &str) -> anyhow::Error {
    anyhow!("there's no server called {wanted:?}. See yours with: inn os servers")
}

async fn on_cloud(wanted: &str) -> Result<Option<Saved>> {
    if cloud::email().await.is_none() {
        return Ok(None);
    }
    let wanted = host(wanted.trim_end_matches('/'));
    let mut found: Vec<Saved> = cloud::Account::open()
        .await?
        .servers()
        .await?
        .into_iter()
        .filter(|s| {
            let address = host(&s.address);
            s.name.eq_ignore_ascii_case(wanted)
                || address.eq_ignore_ascii_case(wanted)
                || address.split('.').next() == Some(wanted)
        })
        .collect();
    if found.len() > 1 {
        bail!("more than one server is called {wanted:?}. Use its address instead");
    }
    Ok(found.pop())
}

/// An address with its scheme, which only this computer may use without encryption.
fn address(typed: &str) -> Result<String> {
    let typed = typed.trim().trim_end_matches('/');
    let (scheme, rest) = typed.split_once("://").unwrap_or(("https", typed));
    let rest = rest.split('/').next().unwrap_or_default();
    let here = ["localhost", "127.0.0.1"].contains(&rest.split(':').next().unwrap_or_default());
    match scheme {
        "https" => {}
        "http" if here => {}
        "http" => bail!("that connection wouldn't be encrypted. Use the server's https:// address"),
        _ => bail!("{typed:?} isn't a server's address"),
    }
    if rest.is_empty() || rest.contains(char::is_whitespace) {
        bail!("{typed:?} isn't a server's address");
    }
    Ok(format!("{scheme}://{rest}"))
}

fn without_port(host: &str) -> &str {
    host.rsplit_once(':')
        .filter(|(_, port)| port.parse::<u16>().is_ok())
        .map_or(host, |(host, _)| host)
}

/// Servers answer on 8090 of their own, and on 443 behind innaticalCloud or a proxy.
fn addresses(typed: &str) -> Result<Vec<String>> {
    let base = address(typed)?;
    let bare = host(&base);
    if bare.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok(vec![format!("https://[{bare}]:{PORT}")]);
    }
    let port = bare
        .rsplit_once(':')
        .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
    if port {
        return Ok(vec![base]);
    }
    let own = format!("{base}:{PORT}");
    let local = bare.parse::<IpAddr>().is_ok()
        || bare.starts_with('[')
        || !bare.contains('.')
        || bare.ends_with(".local");
    Ok(if local {
        vec![own, base]
    } else {
        vec![base, own]
    })
}

#[derive(clap::Args, Default)]
pub struct Connect {
    /// The server's address, like 192.168.1.20 or tower.local
    pub address: String,
    /// What to call it, instead of its hostname
    #[arg(long)]
    pub name: Option<String>,
    /// Your username on the server
    #[arg(long, short)]
    pub user: Option<String>,
    /// Reads the password, or the token with --token, from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Uses a developer token, which can only deploy, read logs and install apps
    #[arg(long)]
    pub token: bool,
}

async fn reach(
    addresses: &[String],
    fingerprint: Option<&str>,
) -> Result<(String, Option<String>, StatusCode, Vec<u8>)> {
    let mut problem = None;
    for address in addresses {
        let look = async |fingerprint: Option<String>| {
            let request = Request::get(format!("{address}/api/status")).body(Vec::new())?;
            let web = Web::new(fingerprint)?;
            let _looking = Progress::start(format!("Looking for {}", host(address)));
            web.send(request).await
        };
        let mut pinned = fingerprint.map(str::to_owned);
        let reply = match look(pinned.clone()).await {
            Err(error) => match error.downcast::<Untrusted>() {
                Ok(Untrusted(found)) => {
                    trust(address, &found)?;
                    pinned = Some(found);
                    look(pinned.clone()).await?
                }
                Err(error) => {
                    problem.get_or_insert(error);
                    continue;
                }
            },
            Ok(reply) => reply,
        };
        let (parts, body) = reply.into_parts();
        return Ok((address.clone(), pinned, parts.status, body));
    }
    Err(problem.unwrap_or_else(|| anyhow!("couldn't reach the server")))
}

fn trust(address: &str, fingerprint: &str) -> Result<()> {
    note(format!(
        "{} made its own certificate, which is usual for a server on your network. Its fingerprint is:\n\n  {}\n",
        host(address),
        bold(fingerprint)
    ));
    note(format!(
        "Check that it matches what {} prints on the server.",
        accent("sudo inn os fingerprint")
    ));
    if !prompt::interactive() {
        bail!("pass the fingerprint with --fingerprint to trust it");
    }
    if !prompt::confirm("Does it match?", false)? {
        bail!("not connected");
    }
    Ok(())
}

fn from_stdin() -> Result<String> {
    let mut text = String::new();
    stdin().read_to_string(&mut text)?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

pub async fn connect(args: Connect, fingerprint: Option<&str>) -> Result<()> {
    if args.address.contains('@') {
        bail!(
            "this takes an address, not an ssh login. To set a server up over ssh, use: inn os setup {}",
            args.address
        );
    }
    let addresses = addresses(&args.address)?;
    let (address, fingerprint, status, body) = reach(&addresses, fingerprint).await?;
    if status == StatusCode::UNAUTHORIZED && !args.token {
        if let Some(found) = on_cloud(host(&address)).await? {
            return select(found).await;
        }
        bail!(
            "that server is reached through innaticalCloud. Sign in with inn login, then pick it with: inn cloud use"
        );
    }
    let unready = || {
        anyhow!(
            "that server isn't set up yet. Set it up with: inn os setup <user>@{}",
            without_port(host(&args.address))
        )
    };
    if !args.token {
        // Servers that aren't set up only talk plain HTTP, and turn everything else away.
        if status == StatusCode::FORBIDDEN && body.is_empty() {
            return Err(unready());
        }
        let status: Status = serde_json::from_slice(&body)
            .ok()
            .filter(|_| status.is_success())
            .with_context(|| {
                format!("{} doesn't look like an innaticalOS server", host(&address))
            })?;
        if status.setup_required {
            return Err(unready());
        }
    }
    let mut saved = Saved {
        name: String::new(),
        address,
        fingerprint,
        access: Access::Session {
            username: String::new(),
            token: String::new(),
        },
    };
    let mut hostname = None;
    if args.token {
        let token = match args.stdin {
            true => from_stdin()?,
            false => prompt::hidden("Developer token:")?,
        };
        saved.access = Access::Developer {
            token: token.trim().to_owned(),
        };
        let server = Server::new(saved.clone(), false)?;
        server.get::<serde_json::Value>("/dev/check").await?;
    } else {
        let username = match args.user {
            Some(user) => user,
            None => prompt::ask("Username:", None)?,
        };
        let password = match args.stdin {
            true => from_stdin()?,
            false => prompt::hidden("Password:")?,
        };
        let server = Server::new(saved.clone(), false)?;
        server.set_token(None);
        let token = server.sign_in(&username, &password).await?;
        hostname = server
            .system()
            .await
            .ok()
            .and_then(|system| system.hostname);
        saved.access = Access::Session { username, token };
    }
    let fallback = without_port(host(&saved.address)).to_owned();
    let old = Servers::change(|servers| {
        let old = servers
            .servers
            .iter()
            .find(|s| s.address == saved.address)
            .cloned();
        let name = args
            .name
            .or_else(|| old.as_ref().map(|old| old.name.clone()))
            .or(hostname)
            .unwrap_or(fallback);
        saved.name = servers.free_name(&name, &saved.address);
        servers.current = Some(saved.address.clone());
        servers.put(saved.clone());
        old
    })?;
    if let Some(old) = old.filter(|old| matches!(old.access, Access::Session { .. })) {
        sign_out(old).await;
    }
    using(&saved.name);
    Ok(())
}

async fn sign_out(saved: Saved) {
    if let (Access::Session { .. }, Ok(server)) = (&saved.access, Server::new(saved.clone(), false))
    {
        server
            .post::<serde_json::Value>("/logout", json!({}))
            .await
            .ok();
    }
}

fn using(name: &str) {
    done(format!("Now managing {}", accent(name)));
    next(format!(
        "See how it's doing with {}",
        accent("inn os status")
    ));
}

async fn select(mut saved: Saved) -> Result<()> {
    let opening = Progress::start(format!("Opening {}", saved.name));
    if let Some(kept) = Servers::load()?
        .servers
        .into_iter()
        .find(|s| s.address == saved.address)
    {
        saved = kept;
    }
    Servers::change(|servers| {
        saved.name = servers.free_name(&saved.name, &saved.address);
        servers.put(saved.clone());
    })?;
    let server = Server::saved(saved.clone()).await?;
    if !server.developer {
        server.status().await?;
    }
    drop(opening);
    Servers::change(|servers| servers.current = Some(saved.address.clone()))?;
    using(&saved.name);
    Ok(())
}

async fn everything() -> Result<(Servers, Vec<Saved>)> {
    let servers = Servers::load()?;
    let mut all = servers.servers.clone();
    if cloud::email().await.is_some() {
        let listed = async { cloud::Account::open().await?.servers().await }.await;
        match listed {
            Ok(listed) => {
                let new = listed
                    .into_iter()
                    .filter(|s| !servers.servers.iter().any(|k| k.address == s.address));
                all.extend(new);
            }
            Err(error) => innterm::warn(format!(
                "Couldn't list your innaticalCloud servers: {error}"
            )),
        }
    }
    Ok((servers, all))
}

pub async fn select_named(wanted: Option<&str>) -> Result<()> {
    let found = match wanted {
        Some(wanted) => match Servers::load()?.find(wanted).cloned() {
            Some(saved) => saved,
            None => on_cloud(wanted).await?.ok_or_else(|| unknown(wanted))?,
        },
        None => {
            let (_, all) = everything().await?;
            if all.is_empty() {
                bail!(
                    "there are no servers yet. Sign in with inn login, or use: inn os connect <address>"
                );
            }
            let options: Vec<_> = all
                .iter()
                .map(|s| (s.name.as_str(), host(&s.address)))
                .collect();
            all[prompt::choose("Which server?", &options)?].clone()
        }
    };
    select(found).await
}

pub async fn list(json: bool) -> Result<()> {
    let (servers, all) = everything().await?;
    let through = |saved: &Saved| match &saved.access {
        Access::Session { username, .. } => format!("signed in as {username}"),
        Access::Developer { .. } => "developer token".into(),
        Access::Cloud { .. } => "innaticalCloud".into(),
    };
    let current = |saved: &Saved| servers.current.as_ref() == Some(&saved.address);
    if json {
        let list: Vec<_> = all
            .iter()
            .map(|s| json!({ "name": s.name, "address": s.address, "access": through(s), "current": current(s) }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    if all.is_empty() {
        note("There are no servers yet");
        match cloud::available() {
            true => next(format!(
                "Sign in with {}, or use {}",
                accent("inn login"),
                accent("inn os connect <address>")
            )),
            false => next(format!(
                "Add one with {}",
                accent("inn os connect <address>")
            )),
        }
        return Ok(());
    }
    let mut table = Table::new(["", "Server", "Address", "Access"]);
    for saved in &all {
        let mark = if current(saved) {
            green("●").to_string()
        } else {
            String::new()
        };
        table.row([
            &mark,
            &accent(&saved.name),
            &host(&saved.address),
            &dim(through(saved)),
        ]);
    }
    table.print();
    Ok(())
}

pub async fn forget(wanted: &str) -> Result<()> {
    let saved = Servers::load()?
        .find(wanted)
        .cloned()
        .ok_or_else(|| unknown(wanted))?;
    sign_out(saved.clone()).await;
    Servers::change(|servers| {
        servers.servers.retain(|s| s.address != saved.address);
        servers.current.take_if(|current| *current == saved.address);
    })?;
    done(format!("Forgot {}", saved.name));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses() {
        assert_eq!(
            addresses("192.168.1.20").unwrap()[0],
            "https://192.168.1.20:8090"
        );
        assert_eq!(
            addresses("tower.local").unwrap()[0],
            "https://tower.local:8090"
        );
        assert_eq!(
            addresses("acme.innatical.cloud/").unwrap()[0],
            "https://acme.innatical.cloud"
        );
        assert_eq!(
            addresses("https://10.0.0.1:9000/x").unwrap(),
            ["https://10.0.0.1:9000"]
        );
        assert_eq!(addresses("fd00::1").unwrap(), ["https://[fd00::1]:8090"]);
        assert!(addresses("http://localhost:3000").is_ok());
        for bad in ["http://192.168.1.20", "ftp://x", "", "a b"] {
            assert!(addresses(bad).is_err(), "{bad}");
        }
    }
}
