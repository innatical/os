use std::{io, net::Ipv4Addr, str::FromStr, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use innos_ui_client::message;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::tungstenite::Message;

use crate::{server::Server, show, web::Socket};

const EOF: &str = r#"{"eof":true}"#;

#[derive(clap::Args)]
pub struct Forward {
    service: String,
    /// A port of the service, or two like 8080:3000 to use another one on this computer
    #[arg(required = true)]
    ports: Vec<Ports>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Ports {
    here: u16,
    there: u16,
}

impl FromStr for Ports {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (here, there) = text.split_once(':').unwrap_or((text, text));
        let port = |text: &str| text.parse().ok();
        match (port(here), port(there)) {
            (Some(here), Some(there)) if there > 0 => Ok(Self { here, there }),
            _ => Err("write it like 3000 or 8080:3000".into()),
        }
    }
}

/// Connects to the service, and waits until it answers.
async fn open(server: &Server, service: &str, port: u16) -> Result<Socket> {
    let mut socket = server.line.socket(&server.forward_socket().await?).await?;
    let first = json!({ "service": service, "port": port });
    socket.send(Message::text(first.to_string())).await?;
    while let Some(message) = socket.next().await {
        if let Message::Text(text) = message? {
            let reply: Value = serde_json::from_str(&text)?;
            return match reply["error"].as_str() {
                Some(code) => Err(anyhow!("{}", message_for(code))),
                None => Ok(socket),
            };
        }
    }
    bail!("the server closed the connection")
}

fn message_for(code: &str) -> &str {
    message(code).unwrap_or(code)
}

async fn carry(mut local: TcpStream, socket: Socket) -> Result<()> {
    let _ = local.set_nodelay(true);
    let (mut sink, mut stream) = socket.split();
    let (mut output, mut input) = local.split();
    let up = async {
        let mut buffer = vec![0; 32 * 1024];
        loop {
            let read = output.read(&mut buffer).await?;
            let message = match read {
                0 => Message::text(EOF),
                n => Message::binary(buffer[..n].to_vec()),
            };
            sink.send(message).await?;
            if read == 0 {
                return anyhow::Ok(());
            }
        }
    };
    let down = async {
        while let Some(message) = stream.next().await {
            match message? {
                Message::Binary(data) => input.write_all(&data).await?,
                Message::Text(text) if text.as_str() == EOF => return Ok(input.shutdown().await?),
                Message::Close(_) => break,
                _ => {}
            }
        }
        bail!("the connection to the service was lost")
    };
    tokio::try_join!(up, down).map(drop)
}

async fn listen(server: &Server, service: &str, listener: TcpListener, port: u16) -> Result<()> {
    let mut open_now = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((local, _)) => open_now.push(async move {
                    match open(server, service, port).await {
                        // Programs hang up in the middle all the time, so only failing to connect is worth telling.
                        Ok(socket) => drop(carry(local, socket).await),
                        Err(error) => innterm::error(&show::explain(error)),
                    }
                }),
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(()) = open_now.next() => {}
        }
    }
}

pub async fn run(server: &Server, mut args: Forward) -> Result<()> {
    if server.developer {
        bail!("developer tokens can't reach services' ports. Sign in as an admin instead");
    }
    let shown = args.service.clone();
    crate::names::meant(server, [&mut args.service]).await?;
    let service = args.service.as_str();
    let mut listening = Vec::new();
    for Ports { here, there } in args.ports {
        open(server, service, there).await?.close(None).await?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, here)).await.map_err(|error| match error.kind() {
            io::ErrorKind::AddrInUse => {
                anyhow!("something else uses port {here} on this computer. Pick another one, like 18080:{there}")
            }
            _ => anyhow!(error),
        })?;
        let here = listener.local_addr().context("reading the port")?.port();
        println!("localhost:{here} leads to port {there} of {shown}");
        listening.push(listen(server, service, listener, there));
    }
    println!("Press Ctrl+C to stop.");
    futures_util::future::try_join_all(listening).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_one_port_or_two() {
        assert_eq!("3000".parse(), Ok(Ports { here: 3000, there: 3000 }));
        assert_eq!("8080:3000".parse(), Ok(Ports { here: 8080, there: 3000 }));
        assert_eq!("0:3000".parse(), Ok(Ports { here: 0, there: 3000 }));
        for wrong in ["", "a", "80:", ":80", "80:0", "1:2:3", "70000"] {
            assert!(wrong.parse::<Ports>().is_err(), "{wrong}");
        }
    }
}
