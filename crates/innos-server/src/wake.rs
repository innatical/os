use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{
    cluster::{Cluster, DeployChange, DeployState},
    mesh::Io,
};
use innos::error::Result;

/// How long a connection waits for the first copy to start.
pub const WITHIN: Duration = Duration::from_secs(90);
const LOOK: Duration = Duration::from_millis(150);
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// When each service that sleeps was last used through this server.
pub struct Uses {
    started: Instant,
    last: Mutex<HashMap<String, Arc<AtomicU64>>>,
    asked: Mutex<HashMap<String, Instant>>,
    /// Since when no copy has answered, for services that aren't asleep.
    failing: Mutex<HashMap<String, Instant>>,
}

impl Default for Uses {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            last: Mutex::default(),
            asked: Mutex::default(),
            failing: Mutex::default(),
        }
    }
}

impl Uses {
    fn mark(&self, service: &str) -> Mark {
        let last = self.last.lock().unwrap().entry(service.to_owned()).or_default().clone();
        let mark = Mark { started: self.started, last };
        mark.now();
        mark
    }

    /// Seconds since anything went through this server to a service, counting from when innos started.
    pub fn quiet(&self, service: &str) -> u64 {
        let last = self.last.lock().unwrap().get(service).map_or(0, |last| last.load(Ordering::Relaxed));
        self.started.elapsed().as_secs().saturating_sub(last)
    }

    /// A service that is broken instead of asleep shouldn't keep every visitor waiting.
    fn still_starting(&self, service: &str) -> bool {
        let mut failing = self.failing.lock().unwrap();
        failing.entry(service.to_owned()).or_insert_with(Instant::now).elapsed() < WITHIN
    }

    fn not_failing(&self, service: &str) {
        self.failing.lock().unwrap().remove(service);
    }

    /// Hundreds of connections may wait for the same service, and one of them asking is enough.
    fn may_ask(&self, service: &str) -> bool {
        let mut asked = self.asked.lock().unwrap();
        let now = Instant::now();
        asked.retain(|_, at| now.duration_since(*at) < ASK_AGAIN);
        match asked.contains_key(service) {
            true => false,
            false => asked.insert(service.to_owned(), now).is_none(),
        }
    }
}

struct Mark {
    started: Instant,
    last: Arc<AtomicU64>,
}

impl Mark {
    fn now(&self) {
        self.last.fetch_max(self.started.elapsed().as_secs(), Ordering::Relaxed);
    }
}

/// A connection that keeps its service awake for as long as something goes through it.
struct Used {
    inner: Box<dyn Io>,
    mark: Mark,
}

impl AsyncRead for Used {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.mark.now();
        }
        read
    }
}

impl AsyncWrite for Used {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.mark.now();
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Whether a service may have no copies at all until something needs it.
pub fn sleeps(cluster: &Cluster, state: &DeployState, service: &str) -> bool {
    let reading = cluster.read_deploy(state);
    let scale = reading.spec().and_then(|spec| spec.services.get(service)?.scale.as_ref());
    scale.is_some_and(|scale| scale.min == 0)
}

/// Opens a connection to a service that may be asleep, and wakes it if it is.
pub async fn open<F>(cluster: &Cluster, uses: &Uses, service: &str, mut connect: impl FnMut(DeployState) -> F) -> Result<Box<dyn Io>>
where
    F: Future<Output = Result<Box<dyn Io>>>,
{
    let mark = uses.mark(service);
    let began = Instant::now();
    loop {
        let state = cluster.deploy_state().await.unwrap_or_default();
        let error = if state.scaled.get(service) == Some(&0) {
            uses.not_failing(service);
            if uses.may_ask(service) {
                tracing::info!(service, "waking a service, because something needs it");
                let wake = DeployChange::Scale { service: service.to_owned(), copies: Some(1) };
                cluster.deploy_change(wake).await.err()
            } else {
                None
            }
        } else {
            match connect(state).await {
                Ok(inner) => {
                    mark.now();
                    uses.not_failing(service);
                    return Ok(Box::new(Used { inner, mark }));
                }
                Err(error) if !uses.still_starting(service) => return Err(error),
                Err(error) => Some(error),
            }
        };
        mark.now();
        if began.elapsed() >= WITHIN {
            return Err(error.unwrap_or_else(|| innos::error::AppError::internal(format!("{service} didn't wake up"))));
        }
        tokio::time::sleep(LOOK).await;
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn a_connection_only_counts_while_something_goes_through() {
        let uses = Uses { started: Instant::now() - Duration::from_secs(100), ..Default::default() };
        assert_eq!(uses.quiet("web"), 100);
        let mark = uses.mark("web");
        assert_eq!(uses.quiet("web"), 0);
        mark.last.store(40, Ordering::Relaxed);
        assert_eq!(uses.quiet("web"), 60);

        let (near, mut far) = tokio::io::duplex(64);
        let last = mark.last.clone();
        let mut used = Used { inner: Box::new(near), mark };
        used.write_all(b"hi").await.unwrap();
        assert_eq!(uses.quiet("web"), 0);
        last.store(40, Ordering::Relaxed);
        far.write_all(b"yo").await.unwrap();
        used.read_exact(&mut [0; 2]).await.unwrap();
        assert_eq!(uses.quiet("web"), 0);
        assert_eq!(uses.quiet("other"), 100);
    }

    #[test]
    fn a_broken_service_fails_right_away() {
        let uses = Uses::default();
        assert!(uses.still_starting("web"));
        uses.failing.lock().unwrap().insert("web".into(), Instant::now() - WITHIN);
        assert!(!uses.still_starting("web"));
        uses.not_failing("web");
        assert!(uses.still_starting("web"));
    }

    #[test]
    fn one_of_many_asks() {
        let uses = Uses::default();
        assert!(uses.may_ask("web"));
        assert!(!uses.may_ask("web"));
        assert!(uses.may_ask("api"));
    }
}
