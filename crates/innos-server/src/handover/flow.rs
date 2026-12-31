use std::{
    future::poll_fn,
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const ROOM: usize = 16 * 1024;

/// One direction of a connection. It can stop between any two bytes and be picked up elsewhere.
#[derive(Default, Serialize, Deserialize)]
pub struct Flow {
    waiting: Vec<u8>,
    #[serde(skip)]
    sent: usize,
    #[serde(skip)]
    unflushed: bool,
    ended: bool,
    closed: bool,
}

impl Flow {
    pub fn pause(&mut self) {
        self.waiting.drain(..self.sent);
        self.sent = 0;
    }

    fn poll<A, B>(&mut self, from: &mut A, to: &mut B, cx: &mut Context<'_>) -> Poll<io::Result<()>>
    where
        A: AsyncRead + Unpin + ?Sized,
        B: AsyncWrite + Unpin + ?Sized,
    {
        while !self.closed {
            if self.sent < self.waiting.len() {
                let sent = ready!(Pin::new(&mut *to).poll_write(cx, &self.waiting[self.sent..]))?;
                if sent == 0 {
                    return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
                }
                self.sent += sent;
                self.unflushed = true;
                continue;
            }
            if self.ended {
                ready!(Pin::new(&mut *to).poll_shutdown(cx))?;
                self.closed = true;
                continue;
            }
            self.waiting.resize(ROOM, 0);
            let mut room = ReadBuf::new(&mut self.waiting);
            let read = Pin::new(&mut *from).poll_read(cx, &mut room);
            let filled = room.filled().len();
            self.waiting.truncate(filled);
            self.sent = 0;
            match read {
                Poll::Ready(read) => {
                    read?;
                    self.ended = filled == 0;
                }
                Poll::Pending => {
                    if self.unflushed {
                        ready!(Pin::new(&mut *to).poll_flush(cx))?;
                        self.unflushed = false;
                    }
                    return Poll::Pending;
                }
            }
        }
        Poll::Ready(Ok(()))
    }
}

/// Carries both ways until both have ended. Nothing is lost when it's dropped halfway.
pub async fn both_ways<A, B>(a: &mut A, b: &mut B, there: &mut Flow, back: &mut Flow) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin + ?Sized,
    B: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    poll_fn(|cx| {
        let there = there.poll(a, b, cx)?;
        let back = back.poll(b, a, cx)?;
        match there.is_ready() && back.is_ready() {
            true => Poll::Ready(Ok(())),
            false => Poll::Pending,
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, duplex},
        time::timeout,
    };

    use super::*;

    #[tokio::test]
    async fn stops_anywhere_without_losing_a_byte() {
        let sent: Vec<u8> = (0..400_000u32).map(|n| (n % 251) as u8).collect();
        let (mut caller, mut a) = duplex(700);
        let (mut b, mut service) = duplex(300);
        let wanted = sent.clone();
        let writes = tokio::spawn(async move {
            caller.write_all(&wanted).await.unwrap();
            caller.shutdown().await.unwrap();
            let mut answer = Vec::new();
            caller.read_to_end(&mut answer).await.unwrap();
            answer
        });
        let reads = tokio::spawn(async move {
            let mut got = Vec::new();
            service.read_to_end(&mut got).await.unwrap();
            service.write_all(b"done").await.unwrap();
            service.shutdown().await.unwrap();
            got
        });
        let (mut there, mut back) = (Flow::default(), Flow::default());
        let mut stops = 0;
        while timeout(Duration::from_micros(50), both_ways(&mut a, &mut b, &mut there, &mut back)).await.is_err() {
            there.pause();
            back.pause();
            let saved = serde_json::to_string(&(&there, &back)).unwrap();
            (there, back) = serde_json::from_str(&saved).unwrap();
            stops += 1;
        }
        assert!(stops > 0);
        assert_eq!(reads.await.unwrap(), sent);
        assert_eq!(writes.await.unwrap(), b"done");
    }
}
