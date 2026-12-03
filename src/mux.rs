use std::{
    future::poll_fn,
    task::{Context, Poll},
};

use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Config, Connection, Mode};

pub type Stream = Compat<yamux::Stream>;

#[derive(Clone)]
pub struct Opener(mpsc::Sender<oneshot::Sender<Stream>>);

impl Opener {
    pub async fn open(&self) -> Option<Stream> {
        let (reply, stream) = oneshot::channel();
        self.0.send(reply).await.ok()?;
        stream.await.ok()
    }
}

pub fn start<T>(
    socket: T,
    mode: Mode,
    max_streams: usize,
) -> (Opener, mpsc::Receiver<Stream>, impl Future<Output = ()>)
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let mut config = Config::default();
    config.set_max_num_streams(max_streams);
    config.set_max_connection_receive_window(Some(max_streams * 256 * 1024));
    let mut connection = Connection::new(socket.compat(), config, mode);
    let (opener, mut opens) = mpsc::channel::<oneshot::Sender<Stream>>(64);
    let (arrived, inbound) = mpsc::channel(64);

    let drive = async move {
        let mut waiting: Option<oneshot::Sender<Stream>> = None;
        poll_fn(|cx: &mut Context<'_>| {
            loop {
                if waiting.is_none()
                    && let Poll::Ready(request) = opens.poll_recv(cx)
                {
                    match request {
                        Some(reply) => waiting = Some(reply),
                        None => return Poll::Ready(()),
                    }
                }
                if waiting.is_some()
                    && let Poll::Ready(opened) = connection.poll_new_outbound(cx)
                {
                    let Ok(stream) = opened else {
                        return Poll::Ready(());
                    };
                    if let Some(reply) = waiting.take() {
                        let _ = reply.send(stream.compat());
                    }
                    continue;
                }
                match connection.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(stream))) => {
                        let _ = arrived.try_send(stream.compat());
                    }
                    Poll::Ready(_) => return Poll::Ready(()),
                    Poll::Pending => return Poll::Pending,
                }
            }
        })
        .await;
        let _ = poll_fn(|cx| connection.poll_close(cx)).await;
    };
    (Opener(opener), inbound, drive)
}
