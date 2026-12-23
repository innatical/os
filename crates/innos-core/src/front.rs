use std::{net::SocketAddr, os::fd::AsRawFd, pin::Pin, sync::Arc, time::Duration};

use axum::{Router, body::Body, extract::ConnectInfo, http::Request, response::Response};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use tower::ServiceExt;

use crate::seats::{self, Opened, Seat};

const PATIENCE: Duration = Duration::from_secs(10);
pub const ADMIN_SOCKET: &str = "/run/innos/admin.sock";

fn from_root(socket: &UnixStream) -> bool {
    socket.peer_cred().is_ok_and(|cred| cred.uid() == 0)
}

async fn revocation(revoked: Option<watch::Receiver<bool>>) {
    match revoked {
        Some(mut revoked) => {
            let _ = revoked.wait_for(|revoked| *revoked).await;
        }
        None => std::future::pending().await,
    }
}

pub struct Front {
    pub dashboard: Router,
}

impl Front {
    pub async fn serve_admin(self: Arc<Self>, listener: UnixListener) {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            if !from_root(&socket) {
                continue;
            }
            tokio::spawn(self.clone().serve_unix(socket, None, None));
        }
    }

    pub async fn serve_seats(self: Arc<Self>, mut opened: mpsc::UnboundedReceiver<Opened>) {
        while let Some(opened) = opened.recv().await {
            let once = opened.once();
            let Opened {
                seat,
                listener,
                revoked,
                socket: path,
            } = opened;
            let front = self.clone();
            tokio::spawn(async move {
                let mut closed = revoked.clone();
                loop {
                    let accepted = tokio::select! {
                        accepted = listener.accept() => accepted,
                        _ = closed.wait_for(|revoked| *revoked) => return,
                    };
                    let Ok((socket, _)) = accepted else {
                        sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    if !from_root(&socket) {
                        tracing::warn!("refused a seat connection that didn't come from systemd");
                        continue;
                    }
                    tokio::spawn(front.clone().channel(socket, seat.clone(), revoked.clone()));
                    if once {
                        path.remove();
                        return;
                    }
                }
            });
        }
    }

    fn channel(
        self: Arc<Self>,
        socket: UnixStream,
        seat: Seat,
        revoked: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.serve_channel(socket, seat, revoked))
    }

    async fn serve_channel(
        self: Arc<Self>,
        socket: UnixStream,
        seat: Seat,
        revoked: watch::Receiver<bool>,
    ) {
        let mut closed = revoked.clone();
        let mut socket = socket;
        loop {
            let op = tokio::select! {
                op = socket.read_u8() => op,
                _ = closed.wait_for(|revoked| *revoked) => return,
            };
            let Ok(op) = op else { return };
            let Ok((kept, given)) = seats::pair() else {
                return;
            };
            if seats::send_fd(&socket, given.as_raw_fd()).await.is_err() {
                return;
            }
            drop(given);
            match op {
                seats::NEW_CHANNEL => {
                    tokio::spawn(self.clone().channel(kept, seat.clone(), revoked.clone()));
                }
                seats::NEW_HTTP => {
                    tokio::spawn(self.clone().serve_unix(
                        kept,
                        Some(seat.clone()),
                        Some(revoked.clone()),
                    ));
                }
                seats::NEW_PROGRAM => {
                    let Seat::User(person) = &seat else { return };
                    if let Err(error) = crate::seat::start_program(person, kept) {
                        tracing::warn!(%error, "couldn't start a program for the desktop");
                    }
                }
                _ => return,
            }
        }
    }

    async fn serve_unix(
        self: Arc<Self>,
        socket: UnixStream,
        seat: Option<Seat>,
        revoked: Option<watch::Receiver<bool>>,
    ) {
        let front = self.clone();
        let service = service_fn(move |request: Request<Incoming>| {
            let front = front.clone();
            let seat = seat.clone();
            async move {
                let reply = front.answer_local(request.map(Body::new), seat).await;
                Ok::<_, std::convert::Infallible>(reply)
            }
        });
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(60))
            .serve_connection(TokioIo::new(socket), service);
        let mut connection = std::pin::pin!(connection);
        tokio::select! {
            served = connection.as_mut() => {
                if let Err(error) = served {
                    tracing::debug!(%error, "local connection");
                }
                return;
            }
            () = revocation(revoked) => {}
        }
        connection.as_mut().graceful_shutdown();
        let _ = timeout(PATIENCE, connection).await;
    }

    async fn answer_local(&self, mut request: Request<Body>, seat: Option<Seat>) -> Response {
        let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
        request.extensions_mut().insert(ConnectInfo(loopback));
        if let Some(seat) = seat {
            request.extensions_mut().insert(seat);
        }
        match self.dashboard.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }
}

