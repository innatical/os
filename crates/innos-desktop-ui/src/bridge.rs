use std::{
    io::{BufRead, BufReader, Write},
    os::{fd::FromRawFd, unix::net::UnixStream},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use innos_desktop_protocol::{Envelope, Outgoing, Request};

pub struct Bridge {
    stream: Mutex<UnixStream>,
    seq: AtomicU64,
}

impl Bridge {
    pub fn from_env() -> Result<(Self, async_channel::Receiver<Outgoing>)> {
        let fd: i32 = std::env::var("INNOS_DESKTOP_FD")
            .context("INNOS_DESKTOP_FD must name the bridge socket")?
            .parse()
            .context("INNOS_DESKTOP_FD isn't a file descriptor")?;
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        let reader = stream.try_clone()?;
        let (send, receive) = async_channel::unbounded();
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<Outgoing>(&line) {
                    Ok(message) => {
                        if send.send_blocking(message).is_err() {
                            break;
                        }
                    }
                    Err(error) => log::warn!("bad bridge message: {error}"),
                }
            }
            log::error!("the compositor closed the bridge");
            std::process::exit(0);
        });
        Ok((
            Self {
                stream: Mutex::new(stream),
                seq: AtomicU64::new(1),
            },
            receive,
        ))
    }

    pub fn send(&self, view: Option<u32>, request: Request) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let body = serde_json::to_value(&request).expect("requests serialize");
        let mut line =
            serde_json::to_vec(&Envelope { seq, view, body }).expect("envelopes serialize");
        line.push(b'\n');
        if let Err(error) = self.stream.lock().unwrap().write_all(&line) {
            log::error!("bridge write failed: {error}");
        }
        seq
    }
}
