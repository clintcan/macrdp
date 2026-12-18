//! A local relay socket (`--relay-socket`): connections a relay running on
//! this Mac forwards to macrdp, each starting with a PROXY protocol v2 header
//! that names the client it came from.
//!
//! A relay (a tunnel, a reverse proxy) that forwarded to macrdp's TCP port
//! would make every session come from 127.0.0.1, so the login lockout, the
//! rate limit and the audit log would all see one address. Through this socket
//! the relay says who the client is, and macrdp serves the connection as if it
//! had arrived from there. TLS and NLA still run end to end with the client.
//!
//! Trust: the PROXY header decides which address the lockout counts, so it is
//! read only here, never on the TCP listener, and the socket is private to the
//! user macrdp runs as (mode 0600, and each peer's user is checked, see
//! [`crate::local_socket`]). Another account can't connect, and nothing on the
//! network can claim an address. A process of the same user can, which is the
//! same trust every local endpoint of macrdp's gives that user.
//!
//! Because the lockout counts per address and the relay names the address, a
//! relay passing on dishonest addresses could spread password guesses over
//! invented ones; [`crate::relay_limit`] caps refused relayed logons across
//! all addresses for that case.
//!
//! Off by default; with it off, macrdp serves TCP exactly as before.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::Context as _;
use ironrdp_server::{ConnectionSource, IncomingConnection, TcpConnectionSource, TransportTls};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, ReadBuf};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::sync::{mpsc, Semaphore};
use tracing::{info, warn};

use crate::proxy_v2;
use crate::relay_limit::{Admission, RelayLimit};

/// File name of the socket, next to config.env.
pub const SOCKET_NAME: &str = "relay.sock";

/// How long a relay has to send the PROXY header after connecting.
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);

/// Relayed connections whose header is still being read, at most. More are
/// closed at once, so a stuck relay can't hold an unbounded number open.
const MAX_PENDING_HEADERS: usize = 16;

/// Relayed connections waiting for the server to take them, at most.
const MAX_QUEUED: usize = 16;

/// A connection from either source.
pub enum Conn {
    Tcp(TcpStream),
    Relay(RelayedStream),
}

/// A relayed connection's stream, holding its place in the [`RelayLimit`]
/// until the server drops it.
pub struct RelayedStream {
    pub stream: UnixStream,
    admission: Admission,
}

impl AsyncRead for Conn {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            Conn::Relay(s) => Pin::new(&mut s.stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            Conn::Relay(s) => Pin::new(&mut s.stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_flush(cx),
            Conn::Relay(s) => Pin::new(&mut s.stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_shutdown(cx),
            Conn::Relay(s) => Pin::new(&mut s.stream).poll_shutdown(cx),
        }
    }
}

/// macrdp's TCP listener plus the relay socket, served as one source.
pub struct RelaySource {
    tcp: crate::tcp_drop::TcpDropSource,
    relayed: mpsc::Receiver<RelayedStream>,
}

impl RelaySource {
    /// Binds the TCP listener at `tcp_addr` (as `RdpServer::run` would) and
    /// the relay socket at `socket_path`. Must run inside a tokio runtime.
    pub fn bind(
        tcp_addr: SocketAddr,
        socket_path: &Path,
        limit: Arc<RelayLimit>,
        tcp_drop: Option<Duration>,
    ) -> anyhow::Result<Self> {
        let tcp = crate::tcp_drop::TcpDropSource::new(
            TcpConnectionSource::bind(tcp_addr).with_context(|| format!("bind {tcp_addr}"))?,
            tcp_drop,
        );
        let listener = crate::local_socket::bind_private(socket_path)
            .with_context(|| format!("bind the relay socket {}", socket_path.display()))?;
        let (tx, relayed) = mpsc::channel(MAX_QUEUED);
        tokio::spawn(listen(listener, tx, limit));
        info!(
            path = %socket_path.display(),
            "relay socket: accepting connections that start with a PROXY v2 header (--relay-socket)"
        );
        Ok(Self { tcp, relayed })
    }
}

#[async_trait::async_trait]
impl ConnectionSource for RelaySource {
    type Stream = Conn;

    // Cancel safe: the TCP source's accept is, and so is `Receiver::recv`; a
    // relayed connection's header is read in a task of its own (`listen`), so
    // nothing is lost when the server drops this future.
    async fn accept(&mut self) -> io::Result<Option<IncomingConnection<Conn>>> {
        tokio::select! {
            accepted = self.tcp.accept() => Ok(accepted?.map(|incoming| incoming.map_stream(Conn::Tcp))),
            Some(relayed) = self.relayed.recv() => {
                let client = relayed.admission.client();
                Ok(Some(IncomingConnection::new(Conn::Relay(relayed), TransportTls::Managed, Some(client))))
            }
        }
    }
}

/// Accepts on the relay socket and hands each connection whose peer is
/// allowed and whose PROXY header is valid to the server, attributed to the
/// header's client.
async fn listen(listener: UnixListener, tx: mpsc::Sender<RelayedStream>, limit: Arc<RelayLimit>) {
    let pending = Arc::new(Semaphore::new(MAX_PENDING_HEADERS));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                warn!(%error, "relay socket: accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !crate::local_socket::peer_allowed(&stream, false) {
            warn!("relay socket: refused a connection from another user");
            continue;
        }
        let Ok(permit) = Arc::clone(&pending).try_acquire_owned() else {
            warn!("relay socket: too many connections still sending their header; closed one");
            continue;
        };
        let tx = tx.clone();
        let limit = Arc::clone(&limit);
        tokio::spawn(async move {
            let _permit = permit;
            let mut stream = stream;
            match tokio::time::timeout(HEADER_TIMEOUT, read_header(&mut stream)).await {
                Ok(Ok(client)) => {
                    // Closed here (and logged by the limit) when refused.
                    let Some(admission) = limit.admit(client) else {
                        return;
                    };
                    let relayed = RelayedStream { stream, admission };
                    // Dropping a connection that can't be queued releases
                    // its admission too.
                    if tx.try_send(relayed).is_err() {
                        warn!(%client, "relay socket: too many relayed connections waiting; closed one");
                    }
                }
                Ok(Err(error)) => {
                    warn!(%error, "relay socket: refused a connection with a bad PROXY header")
                }
                Err(_) => warn!("relay socket: no PROXY header within {HEADER_TIMEOUT:?}; closed"),
            }
        });
    }
}

/// Reads exactly the PROXY v2 header, leaving the RDP bytes after it unread.
async fn read_header(stream: &mut UnixStream) -> io::Result<SocketAddr> {
    let mut fixed = [0u8; proxy_v2::FIXED_LEN];
    stream.read_exact(&mut fixed).await?;
    let len = proxy_v2::variable_len(&fixed)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut variable = vec![0u8; len];
    stream.read_exact(&mut variable).await?;
    proxy_v2::source_addr(&fixed, &variable)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::io::AsyncWriteExt as _;

    use super::*;

    fn dir() -> tempfile_dir::Dir {
        tempfile_dir::Dir::new()
    }

    /// A temporary directory removed on drop, without a crate for it.
    mod tempfile_dir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                // A counter, not the clock: macOS clocks tick in microseconds,
                // so tests running in parallel got the same directory.
                static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!(
                    "macrdp-relay-test-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn no_cap() -> Arc<RelayLimit> {
        Arc::new(RelayLimit::for_tests(0))
    }

    fn local() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
    }

    async fn next(source: &mut RelaySource) -> Option<IncomingConnection<Conn>> {
        tokio::time::timeout(Duration::from_millis(500), source.accept())
            .await
            .ok()
            .map(|r| r.expect("accept").expect("a connection"))
    }

    #[tokio::test]
    async fn a_relayed_connection_comes_from_the_headers_client() {
        let dir = dir();
        let path = dir.0.join(SOCKET_NAME);
        let mut source = RelaySource::bind(local(), &path, no_cap(), None).unwrap();

        let client = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 50), 49_152));
        let mut relay = UnixStream::connect(&path).await.unwrap();
        relay
            .write_all(&proxy_v2::encode(
                client,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 3390)),
            ))
            .await
            .unwrap();
        relay.write_all(b"\x03\x00rdp").await.unwrap();

        let incoming = next(&mut source).await.expect("the relayed connection");
        assert_eq!(incoming.peer, Some(client));
        let Conn::Relay(mut relayed) = incoming.stream else {
            panic!("expected the relayed stream");
        };
        // The RDP bytes after the header are left for the server.
        let mut buf = [0u8; 5];
        relayed.stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"\x03\x00rdp");
    }

    #[tokio::test]
    async fn a_connection_without_a_valid_header_never_reaches_the_server() {
        let dir = dir();
        let path = dir.0.join(SOCKET_NAME);
        let mut source = RelaySource::bind(local(), &path, no_cap(), None).unwrap();

        // RDP straight away (an X.224 connection request), no PROXY header.
        let mut relay = UnixStream::connect(&path).await.unwrap();
        relay
            .write_all(&[
                0x03, 0x00, 0x00, 0x13, 0x0e, 0xe0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
            .await
            .unwrap();
        // A LOCAL command: well formed, but with no client.
        let mut local_cmd = UnixStream::connect(&path).await.unwrap();
        let mut header = proxy_v2::encode(
            SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 1)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 3390)),
        );
        header[12] = 0x20;
        local_cmd.write_all(&header).await.unwrap();

        assert!(
            next(&mut source).await.is_none(),
            "no connection may be handed to the server"
        );
    }

    #[tokio::test]
    async fn tcp_connections_are_served_as_before_with_their_own_address() {
        let dir = dir();
        let path = dir.0.join(SOCKET_NAME);
        let mut source = RelaySource::bind(local(), &path, no_cap(), None).unwrap();
        let addr = source.tcp.local_addr().unwrap();

        // A PROXY header sent over TCP is just bytes: the peer stays the real one.
        let mut tcp = TcpStream::connect(addr).await.unwrap();
        tcp.write_all(&proxy_v2::encode(
            SocketAddr::from((Ipv4Addr::new(203, 0, 113, 99), 1)),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 3390)),
        ))
        .await
        .unwrap();

        let incoming = next(&mut source).await.expect("the TCP connection");
        assert_eq!(incoming.peer, Some(tcp.local_addr().unwrap()));
        assert!(matches!(incoming.stream, Conn::Tcp(_)));
    }

    /// Once the relay's refused logons reach the cap, relayed connections are
    /// closed before the server sees them; TCP ones are still served.
    #[tokio::test]
    async fn a_capped_relay_closes_relayed_connections_only() {
        use crate::relay_limit::RelayLimitHook;
        use ironrdp_server::ConnectionHandler as _;

        let dir = dir();
        let path = dir.0.join(SOCKET_NAME);
        let limit = Arc::new(RelayLimit::for_tests(1));
        let mut source = RelaySource::bind(local(), &path, Arc::clone(&limit), None).unwrap();
        let mut hook = RelayLimitHook(Arc::clone(&limit));
        let server_side = SocketAddr::from((Ipv4Addr::LOCALHOST, 3390));

        let guesser = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 1), 40_000));
        let mut relay = UnixStream::connect(&path).await.unwrap();
        relay
            .write_all(&proxy_v2::encode(guesser, server_side))
            .await
            .unwrap();
        let first = next(&mut source).await.expect("served before the cap");
        assert_eq!(first.peer, Some(guesser));
        hook.on_authenticated_from(Some(guesser), false, Some("bad password"));

        // A new client address doesn't get around it.
        let other = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 2), 40_001));
        let mut relay2 = UnixStream::connect(&path).await.unwrap();
        relay2
            .write_all(&proxy_v2::encode(other, server_side))
            .await
            .unwrap();
        assert!(
            next(&mut source).await.is_none(),
            "relayed connection closed"
        );

        let addr = source.tcp.local_addr().unwrap();
        let _tcp = TcpStream::connect(addr).await.unwrap();
        let incoming = next(&mut source).await.expect("TCP still served");
        assert!(matches!(incoming.stream, Conn::Tcp(_)));
    }

    #[tokio::test]
    async fn the_socket_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = dir();
        let path = dir.0.join(SOCKET_NAME);
        let _source = RelaySource::bind(local(), &path, no_cap(), None).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
