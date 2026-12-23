use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
    time::{MissedTickBehavior, interval},
};

use crate::{cluster::LEASE, node::Node};

pub const HOLD: Duration = Duration::from_secs(30);
const RENEW_EVERY: Duration = Duration::from_secs(1);
const READY_WITHIN: Duration = Duration::from_secs(10);
const OFF_GRACE: Duration = Duration::from_secs(10);

#[derive(Clone, Default)]
struct View {
    ready: bool,
    leased: BTreeSet<String>,
    until: BTreeMap<String, Instant>,
}

impl View {
    fn open(&self, service: &str) -> bool {
        self.ready
            && (!self.leased.contains(service)
                || self
                    .until
                    .get(service)
                    .is_some_and(|until| Instant::now() < *until))
    }
}

pub struct Leases(watch::Sender<View>);

impl Default for Leases {
    fn default() -> Self {
        Self(watch::Sender::new(View::default()))
    }
}

impl Leases {
    pub fn open(&self, service: &str) -> bool {
        self.0.borrow().open(service)
    }

    pub fn leased(&self, service: &str) -> bool {
        self.0.borrow().leased.contains(service)
    }

    pub async fn ready(&self) -> bool {
        let mut view = self.0.subscribe();
        tokio::time::timeout(READY_WITHIN, view.wait_for(|view| view.ready))
            .await
            .is_ok_and(|waited| waited.is_ok())
    }

    pub fn guard<S>(&self, service: &str, inner: S) -> Guarded<S> {
        Guarded {
            inner,
            service: service.to_owned(),
            view: self.0.subscribe(),
        }
    }
}

pub struct Guarded<S> {
    inner: S,
    service: String,
    view: watch::Receiver<View>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Guarded<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guarded<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if !self.view.borrow().open(&self.service) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "this server's lease on the database lapsed",
            )));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub async fn keep_leases(server: Node) {
    let mut tick = interval(RENEW_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut off_since: Option<Instant> = None;
    loop {
        tick.tick().await;
        let leases = &server.services.leases;
        if !server.cluster.in_cluster() {
            leases.0.send_replace(View {
                ready: true,
                ..View::default()
            });
            continue;
        }
        let (Some(me), Some(state)) = (
            server.cluster.me().await,
            server.cluster.deploy_state().await,
        ) else {
            continue;
        };
        let on = server.cluster.leases_on().await;
        if on {
            off_since = None;
        } else {
            let off = *off_since.get_or_insert_with(Instant::now);
            if off.elapsed() >= OFF_GRACE || leases.0.borrow().leased.is_empty() {
                leases.0.send_replace(View {
                    ready: true,
                    ..View::default()
                });
                continue;
            }
        }
        let leased: BTreeSet<String> = state
            .writers
            .keys()
            .filter(|service| state.placed.get(*service).is_some_and(|on| on.len() > 1))
            .cloned()
            .collect();
        let mine: Vec<String> = state
            .writers
            .iter()
            .filter(|(service, writer)| writer.server == me && leased.contains(*service))
            .map(|(service, _)| service.clone())
            .collect();
        let renewed = join_all(mine.iter().filter(|_| on).map(|service| async {
            let asked = Instant::now();
            server
                .cluster
                .renew_lease(service)
                .await
                .then_some((service.clone(), asked + LEASE))
        }))
        .await;
        let before = leases.0.borrow().clone();
        let mut until: BTreeMap<String, Instant> = before
            .until
            .iter()
            .filter(|(service, _)| mine.contains(*service))
            .map(|(service, until)| (service.clone(), *until))
            .collect();
        until.extend(renewed.into_iter().flatten());
        let view = View {
            ready: true,
            leased,
            until,
        };
        for service in &mine {
            if before.open(service) && !view.open(service) {
                tracing::warn!(
                    service,
                    "this server's lease on the database lapsed, so it stopped passing writes to it"
                );
                server.services.cut(service);
            }
        }
        leases.0.send_replace(view);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn only_a_live_lease_opens_a_leased_database() {
        let mut view = View {
            ready: true,
            leased: ["main".to_owned()].into(),
            until: BTreeMap::new(),
        };
        assert!(!view.open("main"));
        assert!(view.open("web"));
        view.until
            .insert("main".into(), Instant::now() + Duration::from_secs(5));
        assert!(view.open("main"));
        view.until.insert("main".into(), Instant::now());
        assert!(!view.open("main"));
        view.ready = false;
        assert!(!view.open("web"));
    }

    #[tokio::test]
    async fn nothing_reaches_the_database_after_the_lease_lapses() {
        let leases = Leases::default();
        leases.0.send_replace(View {
            ready: true,
            leased: ["main".to_owned()].into(),
            until: [("main".to_owned(), Instant::now() + Duration::from_secs(60))].into(),
        });
        let mut guarded = leases.guard("main", Vec::new());
        guarded.write_all(b"insert").await.unwrap();
        leases.0.send_modify(|view| {
            view.until.insert("main".into(), Instant::now());
        });
        assert!(guarded.write_all(b"insert").await.is_err());
        assert_eq!(guarded.inner, b"insert");
    }
}
