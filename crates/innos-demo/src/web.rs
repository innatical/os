use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::Arc,
};

use anyhow::{Context as _, Result};
use futures::AsyncReadExt;
use http_client::{AsyncBody, HttpClient, Request};

use crate::{fake::Fake, scene::Scene};

const DIST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../innos-server-ui/dist");
const ICONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../innos-server/assets");
const APP: &str = r##"{"id":"/","name":"innaticalOS","start_url":"/","scope":"/","display":"standalone",
"background_color":"#0b0c0f","theme_color":"#0b0c0f","icons":[{"src":"/_innos/app-icon-512.png","sizes":"512x512","type":"image/png"}]}"##;
const PORT: u16 = 9797;

/// Serves the built web interface on this machine, answered with made-up data.
pub fn run(scene: Scene) -> Result<()> {
    let fake = Fake::new(&scene, false)?;
    let listener = TcpListener::bind(("127.0.0.1", PORT)).with_context(|| format!("port {PORT} is in use"))?;
    println!("http://localhost:{PORT}");
    for stream in listener.incoming().flatten() {
        let fake = fake.clone();
        std::thread::spawn(move || {
            if let Err(error) = answer(stream, fake) {
                eprintln!("{error:#}");
            }
        });
    }
    Ok(())
}

fn answer(mut stream: TcpStream, fake: Arc<Fake>) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else { return Ok(()) };
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let (status, kind, bytes) = if target.starts_with("/api/") {
        let request = Request::builder()
            .method(method)
            .uri(format!("http://demo.innos{target}"))
            .body(AsyncBody::from(body))?;
        // Sent outside the executor, since `send` starts one of its own to read the request.
        let response = fake.send(request);
        futures::executor::block_on(async {
            let mut response = response.await?;
            let mut bytes = Vec::new();
            response.body_mut().read_to_end(&mut bytes).await?;
            anyhow::Ok((response.status().as_u16(), "application/json", bytes))
        })?
    } else if let Some(name) = target.strip_prefix("/_innos/") {
        match name {
            "app.webmanifest" => (200, "application/manifest+json", APP.into()),
            _ if name.contains("..") => (404, "text/plain", Vec::new()),
            _ => std::fs::read(Path::new(ICONS).join(name))
                .map_or((404, "text/plain", Vec::new()), |bytes| (200, "image/png", bytes)),
        }
    } else {
        let name = target.split(['?', '#']).next().unwrap_or_default().trim_start_matches('/');
        let name = if name.is_empty() { "index.html" } else { name };
        let kind = match name.rsplit('.').next() {
            Some("html") => "text/html; charset=utf-8",
            Some("js") => "text/javascript",
            Some("wasm") => "application/wasm",
            _ => "application/octet-stream",
        };
        match std::fs::read(Path::new(DIST).join(name)) {
            Ok(bytes) if !name.contains('/') => (200, kind, bytes),
            _ => (404, "text/plain", Vec::new()),
        }
    };
    write!(
        stream,
        "HTTP/1.1 {status} \r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: require-corp\r\nConnection: close\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    Ok(())
}
