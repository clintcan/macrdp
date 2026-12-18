//! Drops an RDP connection soon after its network goes away.
//!
//! By default macOS keeps retransmitting unacknowledged data for a long time
//! before it fails a connection, and never notices a dead peer on an idle one.
//! Until it does, macrdp still counts the client as connected, so the shield
//! stays up and lock-on-disconnect doesn't start. Seen live 2026-12-18: the
//! Mac lost its network and a write hung for 48 s before "Broken pipe", so the
//! shield came down over a minute after the network did.
//!
//! Each accepted TCP connection gets two socket options, both bounded by
//! `TCP_DROP_SECS` (default 10; 0 = macOS's defaults):
//! - `TCP_RXT_CONNDROPTIME`: drop the connection once data has gone
//!   unacknowledged that long (the case above);
//! - TCP keepalive: probe an idle connection, so a connection with nothing to
//!   send is dropped in about the same time.
//!
//! The cost: a network outage longer than the timeout ends the session
//! instead of riding it out. The client reconnects on its own, and with
//! `--auto-unlock` a lock-on-disconnect in between is undone.

use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

use ironrdp_server::{ConnectionSource, IncomingConnection, TcpConnectionSource};
use tokio::net::TcpStream;
use tracing::{debug, info};

/// Default drop time when `MACRDP_TCP_DROP_SECS` / config `TCP_DROP_SECS` is unset.
const DEFAULT_SECS: u64 = 10;

/// The drop time from `MACRDP_TCP_DROP_SECS`; `None` when it is 0 (off).
pub fn configured() -> Option<Duration> {
    parse(std::env::var("MACRDP_TCP_DROP_SECS").ok().as_deref())
}

fn parse(value: Option<&str>) -> Option<Duration> {
    let secs = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SECS);
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// Keepalive timing for a drop time: (idle before the first probe, interval
/// between probes, probes). Roughly half the time idle, the rest probing.
fn keepalive_timing(drop: Duration) -> (u32, u32, u32) {
    const PROBES: u32 = 3;
    let total = drop.as_secs().clamp(2, u64::from(u32::MAX / 2)) as u32;
    let idle = (total / 2).max(1);
    let interval = ((total - idle) / PROBES).max(1);
    (idle, interval, PROBES)
}

fn set_int(fd: i32, level: i32, name: i32, value: u32) -> io::Result<()> {
    let value = value as libc::c_int;
    // SAFETY: `fd` is a live socket owned by the caller; the option value is a
    // c_int on the stack whose size we pass.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            name,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `TCP_RXT_CONNDROPTIME` from `<netinet/tcp.h>`; the libc crate lacks it.
#[cfg(target_os = "macos")]
const TCP_RXT_CONNDROPTIME: i32 = 0x80;

/// Applies the drop time to `stream`. Best effort: a failure is logged and
/// the connection keeps macOS's defaults.
pub fn apply(stream: &TcpStream, drop: Duration) {
    let fd = stream.as_raw_fd();
    let (idle, interval, probes) = keepalive_timing(drop);
    let mut result = set_int(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1)
        .and_then(|()| set_int(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, interval))
        .and_then(|()| set_int(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, probes));
    #[cfg(target_os = "macos")]
    {
        result = result
            .and_then(|()| set_int(fd, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, idle))
            .and_then(|()| {
                set_int(
                    fd,
                    libc::IPPROTO_TCP,
                    TCP_RXT_CONNDROPTIME,
                    drop.as_secs() as u32,
                )
            });
    }
    #[cfg(not(target_os = "macos"))]
    {
        result = result.and_then(|()| set_int(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, idle));
    }
    match result {
        Ok(()) => debug!(
            ?drop,
            idle, interval, probes, "set the connection's drop time"
        ),
        Err(error) => {
            info!(%error, "couldn't set the connection's drop time; keeping the system's")
        }
    }
}

/// macrdp's TCP listener: [`TcpConnectionSource`] with [`apply`] on each
/// accepted connection.
pub struct TcpDropSource {
    inner: TcpConnectionSource,
    drop: Option<Duration>,
}

impl TcpDropSource {
    pub fn new(inner: TcpConnectionSource, drop: Option<Duration>) -> Self {
        Self { inner, drop }
    }

    /// The address the listener is bound to.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.inner.local_addr()
    }
}

#[async_trait::async_trait]
impl ConnectionSource for TcpDropSource {
    type Stream = TcpStream;

    // Cancel safe: the TCP source's accept is, and nothing awaits after it.
    async fn accept(&mut self) -> io::Result<Option<IncomingConnection<TcpStream>>> {
        let drop = self.drop;
        Ok(self.inner.accept().await?.map(|incoming| {
            incoming.map_stream(|stream| {
                if let Some(drop) = drop {
                    apply(&stream, drop);
                }
                stream
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_defaults_and_off() {
        assert_eq!(parse(None), Some(Duration::from_secs(10)));
        assert_eq!(parse(Some("garbage")), Some(Duration::from_secs(10)));
        assert_eq!(parse(Some(" 20 ")), Some(Duration::from_secs(20)));
        assert_eq!(parse(Some("0")), None);
    }

    #[test]
    fn keepalive_fits_the_drop_time() {
        for secs in [1, 2, 5, 10, 30, 600] {
            let (idle, interval, probes) = keepalive_timing(Duration::from_secs(secs));
            assert!(idle >= 1 && interval >= 1);
            let total = u64::from(idle + interval * probes);
            assert!(total <= secs.max(4), "secs={secs} total={total}");
        }
        assert_eq!(keepalive_timing(Duration::from_secs(10)), (5, 1, 3));
    }

    /// The options really land on a socket.
    #[tokio::test]
    async fn apply_sets_the_options() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        apply(&client, Duration::from_secs(10));
        let fd = client.as_raw_fd();
        let get = |level, name| {
            let mut v: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: live socket, out-params on the stack.
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    level,
                    name,
                    (&mut v as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            assert_eq!(rc, 0);
            v
        };
        assert_ne!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 0);
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPCNT), 3);
        #[cfg(target_os = "macos")]
        {
            assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPALIVE), 5);
            assert_eq!(get(libc::IPPROTO_TCP, TCP_RXT_CONNDROPTIME), 10);
        }
    }
}
