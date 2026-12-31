use std::{
    io::{self, Read},
    os::fd::OwnedFd,
    pin::Pin,
    task::{Context, Poll, ready},
};

use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use rustls::{
    ConnectionTrafficSecrets, ContentType, ProtocolVersion, SupportedCipherSuite,
    crypto::{
        aws_lc_rs,
        cipher::{
            AeadKey, InboundOpaqueMessage, Iv, MessageDecrypter, MessageEncrypter, OutboundChunks,
            OutboundPlainMessage,
        },
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{TlsStream, client, server};

use crate::mesh::Io;

const HEAD: usize = 5;
const MOST_IN_A_RECORD: usize = 16 * 1024;
const NEW_SESSION_TICKET: u8 = 4;
/// AES-GCM isn't safe for more records than this with one key, and the key can't be changed here.
const MOST_RECORDS: u64 = 1 << 24;

/// Gives out one whole TLS record at a time, so nothing half read is left inside rustls.
pub struct Records {
    socket: TcpStream,
    buffer: Vec<u8>,
    at: usize,
    left: usize,
}

impl Records {
    pub fn new(socket: TcpStream) -> Self {
        Self { socket, buffer: Vec::new(), at: 0, left: 0 }
    }

    /// How long the record at `at` is, once all of it has arrived. 0 is the end.
    fn poll_record(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        loop {
            let have = &self.buffer[self.at..];
            if have.len() >= HEAD {
                let whole = HEAD + usize::from(u16::from_be_bytes([have[3], have[4]]));
                if have.len() >= whole {
                    return Poll::Ready(Ok(whole));
                }
            }
            self.buffer.drain(..self.at);
            self.at = 0;
            let mut room = [0; MOST_IN_A_RECORD];
            let mut room = ReadBuf::new(&mut room);
            ready!(Pin::new(&mut self.socket).poll_read(cx, &mut room))?;
            if room.filled().is_empty() {
                return Poll::Ready(Ok(0));
            }
            self.buffer.extend_from_slice(room.filled());
        }
    }
}

impl AsyncRead for Records {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.left == 0 {
            self.left = ready!(self.poll_record(cx))?;
        }
        let now = self.left.min(buf.remaining());
        buf.put_slice(&self.buffer[self.at..self.at + now]);
        self.at += now;
        self.left -= now;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Records {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.socket.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Keys {
    key: [u8; 32],
    iv: [u8; 12],
    records: u64,
}

impl Keys {
    fn new((records, secrets): (u64, ConnectionTrafficSecrets)) -> Option<Self> {
        let (key, iv) = match secrets {
            ConnectionTrafficSecrets::Aes256Gcm { key, iv } | ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv } => (key, iv),
            _ => return None,
        };
        Some(Self {
            key: key.as_ref().try_into().ok()?,
            iv: iv.as_ref().try_into().ok()?,
            records,
        })
    }
}

/// Everything needed to go on with an encrypted connection. It holds keys, so it never goes to a disk.
#[derive(Serialize, Deserialize)]
pub struct Saved {
    suite: u16,
    opens: Keys,
    seals: Keys,
    arrived: Vec<u8>,
    opened: Vec<u8>,
    ended: bool,
    pub(super) server: Option<u64>,
}

/// An encrypted connection with another server, which can move to another process.
pub enum Link {
    Fresh {
        stream: Box<TlsStream<Records>>,
        opened: Vec<u8>,
        server: Option<u64>,
    },
    Resumed(Box<Resumed>),
}

impl Link {
    /// `server` is who was dialed.
    pub fn over(upgraded: Upgraded, server: Option<u64>) -> Box<dyn Io> {
        let upgraded = match upgraded.downcast::<TokioIo<client::TlsStream<Records>>>() {
            Ok(parts) => {
                let stream = Box::new(TlsStream::Client(parts.io.into_inner()));
                return Box::new(Self::Fresh { stream, opened: parts.read_buf.to_vec(), server });
            }
            Err(upgraded) => upgraded,
        };
        match upgraded.downcast::<TokioIo<server::TlsStream<Records>>>() {
            Ok(parts) => {
                let stream = Box::new(TlsStream::Server(parts.io.into_inner()));
                Box::new(Self::Fresh { stream, opened: parts.read_buf.to_vec(), server })
            }
            Err(upgraded) => Box::new(TokioIo::new(upgraded)),
        }
    }

    pub fn server(&self) -> Option<u64> {
        match self {
            Self::Fresh { server, .. } => *server,
            Self::Resumed(resumed) => resumed.server,
        }
    }

    /// Only works once everything written has been flushed.
    pub fn save(self) -> Option<(OwnedFd, Saved)> {
        let (records, saved) = match self {
            Self::Resumed(resumed) => (*resumed).save()?,
            Self::Fresh { stream, mut opened, server } => {
                let (records, mut tls) = match *stream {
                    TlsStream::Client(stream) => {
                        let (records, tls) = stream.into_inner();
                        (records, rustls::Connection::Client(tls))
                    }
                    TlsStream::Server(stream) => {
                        let (records, tls) = stream.into_inner();
                        (records, rustls::Connection::Server(tls))
                    }
                };
                let ended = match tls.reader().read_to_end(&mut opened) {
                    Ok(_) => true,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
                    Err(_) => return None,
                };
                if records.left > 0 || tls.wants_write() || tls.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
                    return None;
                }
                let suite = tls.negotiated_cipher_suite()?.suite().into();
                let secrets = tls.dangerous_extract_secrets().ok()?;
                let saved = Saved {
                    suite,
                    opens: Keys::new(secrets.rx)?,
                    seals: Keys::new(secrets.tx)?,
                    arrived: records.buffer[records.at..].to_vec(),
                    opened,
                    ended,
                    server,
                };
                (records, saved)
            }
        };
        Some((records.socket.into_std().ok()?.into(), saved))
    }

    pub fn resume(socket: TcpStream, saved: Saved) -> Option<Self> {
        Resumed::new(socket, saved).map(|resumed| Self::Resumed(Box::new(resumed)))
    }
}

macro_rules! either {
    ($self:ident, $io:ident => $done:expr) => {
        match $self.get_mut() {
            Self::Fresh { stream, .. } => {
                let $io = Pin::new(&mut **stream);
                $done
            }
            Self::Resumed(resumed) => {
                let $io = Pin::new(&mut **resumed);
                $done
            }
        }
    };
}

fn give(waiting: &mut Vec<u8>, buf: &mut ReadBuf<'_>) {
    let now = waiting.len().min(buf.remaining());
    buf.put_slice(&waiting[..now]);
    waiting.drain(..now);
}

impl AsyncRead for Link {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if let Self::Fresh { opened, .. } = &mut *self
            && !opened.is_empty()
        {
            give(opened, buf);
            return Poll::Ready(Ok(()));
        }
        either!(self, io => io.poll_read(cx, buf))
    }
}

impl AsyncWrite for Link {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        either!(self, io => io.poll_write(cx, buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        either!(self, io => io.poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        either!(self, io => io.poll_shutdown(cx))
    }
}

pub struct Resumed {
    records: Records,
    suite: u16,
    opens: Keys,
    seals: Keys,
    opener: Box<dyn MessageDecrypter>,
    sealer: Box<dyn MessageEncrypter>,
    opened: Vec<u8>,
    sending: Vec<u8>,
    ended: bool,
    said_goodbye: bool,
    server: Option<u64>,
}

fn broken(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

fn plain(kind: ContentType, text: &[u8]) -> OutboundPlainMessage<'_> {
    OutboundPlainMessage {
        typ: kind,
        version: ProtocolVersion::TLSv1_2,
        payload: OutboundChunks::Single(text),
    }
}

impl Resumed {
    fn new(socket: TcpStream, saved: Saved) -> Option<Self> {
        let suites = aws_lc_rs::ALL_CIPHER_SUITES.iter();
        let aead = suites
            .filter(|suite| u16::from(suite.suite()) == saved.suite)
            .find_map(|suite| match suite {
                SupportedCipherSuite::Tls13(suite) => Some(suite.aead_alg),
                _ => None,
            })?;
        let parts = |keys: &Keys| (AeadKey::from(keys.key), Iv::from(keys.iv));
        let ((open, open_iv), (seal, seal_iv)) = (parts(&saved.opens), parts(&saved.seals));
        let mut sealer = aead.encrypter(seal, seal_iv);
        if saved.seals.records > 0 {
            // AWS-LC takes the first record it seals for number 0 and refuses later ones otherwise. This one isn't sent.
            sealer.encrypt(plain(ContentType::ApplicationData, &[]), 0).ok()?;
        }
        Some(Self {
            records: Records { buffer: saved.arrived, ..Records::new(socket) },
            suite: saved.suite,
            opener: aead.decrypter(open, open_iv),
            sealer,
            opens: saved.opens,
            seals: saved.seals,
            opened: saved.opened,
            sending: Vec::new(),
            ended: saved.ended,
            said_goodbye: false,
            server: saved.server,
        })
    }

    fn save(self) -> Option<(Records, Saved)> {
        if !self.sending.is_empty() || self.said_goodbye {
            return None;
        }
        let saved = Saved {
            suite: self.suite,
            opens: self.opens,
            seals: self.seals,
            arrived: self.records.buffer[self.records.at..].to_vec(),
            opened: self.opened,
            ended: self.ended,
            server: self.server,
        };
        Some((self.records, saved))
    }

    fn seal(&mut self, kind: ContentType, text: &[u8]) -> io::Result<()> {
        if self.seals.records >= MOST_RECORDS {
            return Err(broken("this connection has used its key for as long as it can"));
        }
        let sealed = self.sealer.encrypt(plain(kind, text), self.seals.records).map_err(broken)?;
        self.seals.records += 1;
        self.sending.extend(sealed.encode());
        Ok(())
    }

    fn poll_send(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while !self.sending.is_empty() {
            let sent = ready!(Pin::new(&mut self.records.socket).poll_write(cx, &self.sending))?;
            if sent == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.sending.drain(..sent);
        }
        Poll::Ready(Ok(()))
    }

    fn open(&mut self, length: usize) -> io::Result<()> {
        let at = self.records.at;
        self.records.at += length;
        let record = &mut self.records.buffer[at..at + length];
        let (head, sealed) = record.split_at_mut(HEAD);
        let kind = ContentType::from(head[0]);
        if kind != ContentType::ApplicationData {
            return Err(broken("a record that isn't encrypted"));
        }
        let message = InboundOpaqueMessage::new(kind, ProtocolVersion::TLSv1_2, sealed);
        let message = self.opener.decrypt(message, self.opens.records).map_err(broken)?;
        self.opens.records += 1;
        match message.typ {
            ContentType::ApplicationData => self.opened.extend_from_slice(message.payload),
            ContentType::Alert if message.payload.get(1) == Some(&0) => self.ended = true,
            ContentType::Handshake if message.payload.first() == Some(&NEW_SESSION_TICKET) => {}
            kind => return Err(broken(format!("{kind:?} in a connection that was resumed"))),
        }
        Ok(())
    }
}

impl AsyncRead for Resumed {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        while self.opened.is_empty() && !self.ended {
            let length = ready!(self.records.poll_record(cx))?;
            if length == 0 {
                return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
            }
            self.open(length)?;
        }
        give(&mut self.opened, buf);
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Resumed {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(self.poll_send(cx))?;
        let now = buf.len().min(MOST_IN_A_RECORD);
        self.seal(ContentType::ApplicationData, &buf[..now])?;
        match self.poll_send(cx) {
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            _ => Poll::Ready(Ok(now)),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_send(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.said_goodbye {
            self.seal(ContentType::Alert, &[1, 0])?;
            self.said_goodbye = true;
        }
        ready!(self.poll_send(cx))?;
        Pin::new(&mut self.records.socket).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustls::{ClientConfig, RootCertStore, ServerConfig};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::*;

    async fn pair() -> (Link, Link) {
        let made = rcgen::generate_simple_self_signed(vec!["node".into()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(made.cert.der().clone()).unwrap();
        let provider = Arc::new(aws_lc_rs::default_provider());
        let mut server = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![made.cert.der().clone()],
                rustls_pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap(),
            )
            .unwrap();
        server.enable_secret_extraction = true;
        let mut client = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client.enable_secret_extraction = true;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (dialed, answered) = tokio::join!(
            async {
                let socket = Records::new(TcpStream::connect(address).await.unwrap());
                let connector = TlsConnector::from(Arc::new(client));
                connector.connect("node".try_into().unwrap(), socket).await.unwrap()
            },
            async {
                let socket = Records::new(listener.accept().await.unwrap().0);
                TlsAcceptor::from(Arc::new(server)).accept(socket).await.unwrap()
            }
        );
        let fresh = |stream, server| Link::Fresh { stream: Box::new(stream), opened: Vec::new(), server };
        (fresh(TlsStream::Client(dialed), Some(2)), fresh(TlsStream::Server(answered), None))
    }

    async fn moved(mut link: Link) -> Link {
        link.flush().await.unwrap();
        let server = link.server();
        let (socket, saved) = link.save().unwrap();
        let saved = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        let socket = TcpStream::from_std(socket.into()).unwrap();
        let link = Link::resume(socket, saved).unwrap();
        assert_eq!(link.server(), server);
        link
    }

    async fn say(from: &mut Link, to: &mut Link, text: &[u8]) {
        let mut heard = vec![0; text.len()];
        let said = async {
            from.write_all(text).await?;
            from.flush().await
        };
        tokio::try_join!(said, to.read_exact(&mut heard)).unwrap();
        assert!(heard == text);
    }

    #[tokio::test]
    async fn moves_either_end_again_and_again() {
        let (mut a, mut b) = pair().await;
        let long: Vec<u8> = (0..200_000u32).map(|n| (n % 241) as u8).collect();
        for round in 0..6 {
            say(&mut a, &mut b, b"hello").await;
            say(&mut b, &mut a, &long).await;
            if round % 2 == 0 {
                a = moved(a).await;
            }
            if round % 3 == 0 {
                b = moved(b).await;
            }
            say(&mut a, &mut b, &long).await;
            say(&mut b, &mut a, b"bye").await;
        }
        a.shutdown().await.unwrap();
        assert_eq!(b.read(&mut [0; 8]).await.unwrap(), 0);
        b.shutdown().await.unwrap();
        assert_eq!(a.read(&mut [0; 8]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn keeps_what_arrived_but_was_not_read() {
        let (mut a, mut b) = pair().await;
        a.write_all(&[7; 40_000]).await.unwrap();
        a.flush().await.unwrap();
        b.read_exact(&mut [0; 10]).await.unwrap();
        b = moved(b).await;
        a.write_all(b"after").await.unwrap();
        a.flush().await.unwrap();
        b = moved(b).await;
        let mut rest = vec![0; 39_995];
        b.read_exact(&mut rest).await.unwrap();
        assert!(rest[..39_990].iter().all(|byte| *byte == 7));
        assert_eq!(&rest[39_990..], b"after");
    }

    #[tokio::test]
    async fn refuses_a_record_that_was_changed() {
        let (a, mut b) = pair().await;
        let mut a = moved(a).await;
        a.write_all(b"one").await.unwrap();
        a.flush().await.unwrap();
        b.read_exact(&mut [0; 3]).await.unwrap();
        b = moved(b).await;
        let Link::Resumed(resumed) = &mut a else { unreachable!() };
        resumed.seal(ContentType::ApplicationData, b"two").unwrap();
        *resumed.sending.last_mut().unwrap() ^= 1;
        a.flush().await.unwrap();
        assert!(b.read(&mut [0; 8]).await.is_err());
    }
}
