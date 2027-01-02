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

use innos_desktop_protocol::{Envelope, Pick, Picked, PortalRequest, PortalState};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
};

const ENV: &str = "INNOS_DESKTOP_FD";

#[derive(Deserialize)]
#[serde(untagged)]
enum Incoming {
    Ok { seq: u64, ok: Value },
    Error { seq: u64, error: String },
    State { event: PortalState },
}

type Answer = Result<Value, String>;

pub struct Link {
    requests: mpsc::UnboundedSender<Envelope>,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    next: AtomicU64,
    state: watch::Sender<PortalState>,
}

/// Closes the window if whoever asked for it stops waiting.
struct Asked<'a> {
    link: &'a Link,
    seq: u64,
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        if self.link.take(self.seq).is_some() {
            self.link.send(
                self.link.seq(),
                &PortalRequest::Cancel { request: self.seq },
            );
        }
    }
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

impl Link {
    /// Also gives a future that finishes when the compositor goes away.
    pub fn new(stream: StdStream) -> io::Result<(Arc<Self>, impl Future<Output = ()>)> {
        stream.set_nonblocking(true)?;
        let (read, mut write) = UnixStream::from_std(stream)?.into_split();
        let (requests, mut queued) = mpsc::unbounded_channel::<Envelope>();
        let link = Arc::new(Self {
            requests,
            waiting: Mutex::default(),
            next: AtomicU64::new(1),
            state: watch::Sender::default(),
        });
        let writing = async move {
            while let Some(request) = queued.recv().await {
                let mut line = serde_json::to_vec(&request).expect("requests serialize");
                line.push(b'\n');
                if write.write_all(&line).await.is_err() {
                    break;
                }
            }
        };
        let answers = link.clone();
        let reading = async move {
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let (seq, answer) = match serde_json::from_str(&line) {
                    Ok(Incoming::Ok { seq, ok }) => (seq, Ok(ok)),
                    Ok(Incoming::Error { seq, error }) => (seq, Err(error)),
                    Ok(Incoming::State { event }) => {
                        answers.state.send_replace(event);
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "the desktop answered oddly");
                        continue;
                    }
                };
                if let Some(waiting) = answers.take(seq) {
                    let _ = waiting.send(answer);
                }
            }
        };
        let running = async move {
            tokio::select! {
                () = writing => {}
                () = reading => {}
            }
        };
        Ok((link, running))
    }

    pub fn state(&self) -> watch::Receiver<PortalState> {
        self.state.subscribe()
    }

    fn seq(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn take(&self, seq: u64) -> Option<oneshot::Sender<Answer>> {
        self.waiting.lock().unwrap().remove(&seq)
    }

    fn send(&self, seq: u64, request: &PortalRequest) {
        let body = serde_json::to_value(request).expect("requests serialize");
        let _ = self.requests.send(Envelope {
            seq,
            view: None,
            body,
        });
    }

    async fn ask<T: DeserializeOwned>(&self, request: &PortalRequest) -> Result<T, String> {
        let seq = self.seq();
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().unwrap().insert(seq, answer);
        let _asked = Asked { link: self, seq };
        self.send(seq, request);
        let answer = answered
            .await
            .map_err(|_| "the desktop went away".to_owned())??;
        serde_json::from_value(answer).map_err(|e| e.to_string())
    }

    pub async fn pick(&self, pick: Pick) -> Result<Option<Picked>, String> {
        self.ask(&PortalRequest::PickFiles(pick)).await
    }

    pub async fn confirm(&self, app: Option<String>, reason: String) -> Result<bool, String> {
        self.ask(&PortalRequest::Confirm { app, reason }).await
    }

    pub async fn open(&self, app: String, link: String) -> Result<(), String> {
        let seq = self.seq();
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().unwrap().insert(seq, answer);
        self.send(seq, &PortalRequest::OpenLink { app, link });
        let answer = answered.await;
        answer
            .map_err(|_| "the desktop went away".to_owned())?
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::Lines;

    use super::*;

    type Requests = Lines<BufReader<tokio::net::unix::OwnedReadHalf>>;

    fn desktop() -> (Arc<Link>, Requests, tokio::net::unix::OwnedWriteHalf) {
        let (ours, theirs) = StdStream::pair().unwrap();
        let (link, running) = Link::new(ours).unwrap();
        tokio::spawn(running);
        theirs.set_nonblocking(true).unwrap();
        let (read, write) = UnixStream::from_std(theirs).unwrap().into_split();
        (link, BufReader::new(read).lines(), write)
    }

    async fn next(requests: &mut Requests) -> Envelope {
        serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap()
    }

    fn ask(link: &Arc<Link>) -> tokio::task::JoinHandle<Result<Option<Picked>, String>> {
        let link = link.clone();
        tokio::spawn(async move { link.pick(Pick::default()).await })
    }

    #[tokio::test]
    async fn answers_reach_whoever_asked() {
        let (link, mut requests, mut write) = desktop();
        let first = ask(&link);
        let one = next(&mut requests).await;
        let second = ask(&link);
        let two = next(&mut requests).await;
        assert_eq!(one.body["type"], "pick_files");
        let replies = format!(
            "{}\n{}\n",
            json!({ "seq": two.seq, "ok": { "paths": ["~/b"] } }),
            json!({ "seq": one.seq, "ok": null })
        );
        write.write_all(replies.as_bytes()).await.unwrap();
        assert_eq!(first.await.unwrap(), Ok(None));
        assert_eq!(second.await.unwrap().unwrap().unwrap().paths, ["~/b"]);
    }

    #[tokio::test]
    async fn giving_up_closes_the_picker() {
        let (link, mut requests, _write) = desktop();
        let asked = ask(&link);
        let opened = next(&mut requests).await;
        asked.abort();
        let cancel = next(&mut requests).await;
        assert_eq!(
            cancel.body,
            json!({ "type": "cancel", "request": opened.seq })
        );
        assert!(link.waiting.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_password_question_answers_yes_or_no() {
        let (link, mut requests, mut write) = desktop();
        let asked = tokio::spawn(async move { link.confirm(None, "Show it?".into()).await });
        let request = next(&mut requests).await;
        assert_eq!(
            request.body,
            json!({ "type": "confirm", "app": null, "reason": "Show it?" })
        );
        let reply = format!("{}\n", json!({ "seq": request.seq, "ok": true }));
        write.write_all(reply.as_bytes()).await.unwrap();
        assert_eq!(asked.await.unwrap(), Ok(true));
    }
}
