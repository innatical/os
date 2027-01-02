//! The private connection to the compositor, which it hands over when it starts this program.

use std::{
    collections::HashMap,
    io,
    os::{
        fd::{FromRawFd, RawFd},
        unix::net::UnixStream as StdStream,
    },
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use innos_desktop_protocol::{CompanionEvent, CompanionRequest, Envelope};
use serde::Deserialize;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
};

const ENV: &str = "INNOS_DESKTOP_FD";

#[derive(Deserialize)]
#[serde(untagged)]
enum Incoming {
    Ok { seq: u64, ok: Value },
    Error { seq: u64, error: String },
    Event { event: CompanionEvent },
}

type Answer = Result<Value, String>;

pub struct Desktop {
    requests: mpsc::UnboundedSender<Envelope>,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    next: AtomicU64,
}

pub fn passed() -> io::Result<StdStream> {
    let fd: RawFd = std::env::var(ENV)
        .ok()
        .and_then(|fd| fd.parse().ok())
        .ok_or_else(|| {
            io::Error::other("the desktop starts this program, and it can't run alone")
        })?;
    unsafe { std::env::remove_var(ENV) };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { StdStream::from_raw_fd(fd) })
}

/// The events stop when the compositor goes away.
pub fn connect(
    stream: StdStream,
) -> io::Result<(Arc<Desktop>, mpsc::UnboundedReceiver<CompanionEvent>)> {
    stream.set_nonblocking(true)?;
    let (read, mut write) = UnixStream::from_std(stream)?.into_split();
    let (requests, mut queued) = mpsc::unbounded_channel::<Envelope>();
    let (told, events) = mpsc::unbounded_channel();
    let desktop = Arc::new(Desktop {
        requests,
        waiting: Mutex::default(),
        next: AtomicU64::new(1),
    });
    tokio::spawn(async move {
        while let Some(request) = queued.recv().await {
            let mut line = serde_json::to_vec(&request).expect("requests serialize");
            line.push(b'\n');
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
    });
    let answers = desktop.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let (seq, answer) = match serde_json::from_str(&line) {
                Ok(Incoming::Ok { seq, ok }) => (seq, Ok(ok)),
                Ok(Incoming::Error { seq, error }) => (seq, Err(error)),
                Ok(Incoming::Event { event }) => {
                    if told.send(event).is_err() {
                        break;
                    }
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "the desktop answered oddly");
                    continue;
                }
            };
            if let Some(waiting) = answers.waiting.lock().unwrap().remove(&seq) {
                let _ = waiting.send(answer);
            }
        }
        answers.waiting.lock().unwrap().clear();
    });
    Ok((desktop, events))
}

impl Desktop {
    pub fn tell(&self, request: &CompanionRequest) -> u64 {
        let seq = self.next.fetch_add(1, Ordering::Relaxed);
        self.send(seq, request);
        seq
    }

    fn send(&self, seq: u64, request: &CompanionRequest) {
        let body = serde_json::to_value(request).expect("requests serialize");
        let _ = self.requests.send(Envelope {
            seq,
            view: None,
            body,
        });
    }

    pub async fn ask(&self, request: &CompanionRequest) -> Answer {
        let seq = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().unwrap().insert(seq, answer);
        self.send(seq, request);
        answered
            .await
            .map_err(|_| "the desktop went away".to_owned())?
    }
}
