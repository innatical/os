//! Stands in for a desktop, to work on the phone app without one: prints a code to pair with, and what the
//! phone does. Give it a file to remember the phone in, and where to put files. A third folder stands in for an
//! innaticalID: the computer's key goes in `computers.json`, and the phones in `phones.json` are on it too.

use std::{fs, os::unix::net::UnixStream as StdStream, path::PathBuf};

use innos_companion::{desktop, run};
use innos_desktop_protocol::{CompanionEvent, CompanionRequest, Envelope};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1).map(PathBuf::from);
    let (Some(kept), Some(downloads)) = (args.next(), args.next()) else {
        eprintln!("usage: computer <file> <downloads> [account]");
        std::process::exit(1);
    };
    let account = args.next();
    let (ours, theirs) = StdStream::pair()?;
    let (desktop, events) = desktop::connect(theirs)?;
    let running = tokio::spawn(run(desktop, events, downloads));
    ours.set_nonblocking(true)?;
    let (read, mut write) = UnixStream::from_std(ours)?.into_split();
    let saved: Option<Value> = fs::read(&kept)
        .ok()
        .and_then(|s| serde_json::from_slice(&s).ok());
    let mut told = vec![
        json!({ "event": CompanionEvent::Start { saved } }),
        json!({ "event": CompanionEvent::Pair { on: true } }),
    ];
    let mut clipboard = Some("Copied on the computer".to_owned());
    let mut lines = BufReader::new(read).lines();
    loop {
        for message in told.drain(..) {
            write.write_all(format!("{message}\n").as_bytes()).await?;
        }
        let Some(line) = lines.next_line().await? else {
            break;
        };
        let Envelope { seq, body, .. } = serde_json::from_str(&line)?;
        let mut ok = Value::Null;
        match serde_json::from_value(body)? {
            CompanionRequest::Save { saved } => fs::write(&kept, saved.to_string())?,
            CompanionRequest::Phones(phones) => {
                for phone in &phones.phones {
                    if phone.asking {
                        println!("{} may read what's copied from now on", phone.name);
                        let id = phone.id.clone();
                        told.push(json!({ "event": CompanionEvent::Allow { id, reads: true } }));
                    }
                    println!(
                        "{} is {}{}",
                        phone.name,
                        if phone.connected { "connected" } else { "away" },
                        if phone.new { " and new" } else { "" }
                    );
                }
                if let Some(code) = phones.code {
                    println!("{code}");
                }
            }
            CompanionRequest::Lock => {
                println!("locked");
                told.push(json!({ "event": CompanionEvent::Locked { locked: true } }));
            }
            CompanionRequest::Copy { text } => {
                println!("copied: {text}");
                clipboard = Some(text);
            }
            CompanionRequest::Copied => ok = json!(clipboard),
            CompanionRequest::Account { key, name, .. } => {
                if let Some(account) = &account {
                    let computers = json!({ "computers": [{ "key": key, "name": name }] });
                    fs::write(account.join("computers.json"), computers.to_string())?;
                    let phones = fs::read(account.join("phones.json"));
                    ok = phones.map_or(json!({ "phones": [] }), |p| {
                        serde_json::from_slice(&p).unwrap_or_default()
                    });
                }
            }
        }
        told.push(json!({ "seq": seq, "ok": ok }));
    }
    running.await?
}
