//! Drops an RDP connection soon after its network goes away.
//!
//! By default macOS keeps retransmitting unacknowledged data for a long time
//! before it fails a connection, and never notices a dead peer on an idle one.
//! Until it does, macrdp still counts the client as connected, so the shield
//! stays up and lock-on-disconnect doesn't start. Seen live 2026-12-18: the
//! Mac lost its network and a write hung for 48 s before "Broken pipe", so the
//! shield came down over a minute after the network did.
//!
//! With a drop time (`TCP_DROP_SECS`), each accepted TCP connection gets two
//! socket options, so it ends after about that long without hearing from the
//! client:
//! - TCP keepalive: probes a silent connection, and drops it when no probe is
//!   answered;
//! - `TCP_RXT_CONNDROPTIME`: drops a connection whose data has gone
//!   unacknowledged that long. It is checked at a retransmit timeout, so it
//!   can take a few seconds longer.
//!
//! Whichever ends first drops the connection. A client that is alive but not
//! reading still answers, so it is not dropped.
//!
//! The cost: a network outage longer than the drop time ends the session
//! instead of riding it out (a VPN changing paths, a mobile dead zone), and
//! not every client reconnects by itself, and in a mode that blanks the Mac's
//! screen the shield comes down, showing the desktop until the client
//! reconnects. So it is on by default only with `--lock-on-disconnect` in
//! effect, where a dead connection keeps the Mac from locking.

use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

use ironrdp_server::{ConnectionSource, IncomingConnection, TcpConnectionSource};
use tokio::net::TcpStream;
use tracing::{debug, info, warn};

/// The drop time when `TCP_DROP_SECS` is unset and the mode wants one.
const DEFAULT_SECS: u64 = 10;

/// The longest drop time. The kernel takes these as 32-bit values and rejects
/// very large ones; an hour is past any use of this setting.
const MAX_SECS: u64 = 3600;

/// The drop time from `MACRDP_TCP_DROP_SECS` (config `TCP_DROP_SECS`); `None`
/// is macOS's own timing. Unset: [`DEFAULT_SECS`] if `on_by_default`, else
/// `None`. A value that can't be used as given is logged.
pub fn configured(on_by_default: bool) -> Option<Duration> {
    let (drop, problem) = parse(
        std::env::var("MACRDP_TCP_DROP_SECS").ok().as_deref(),
        on_by_default,
    );
    if let Some(problem) = problem {
        warn!(using_secs = drop.map_or(0, |d| d.as_secs()), "{problem}");
    }
    drop
}

/// The drop time, and what was wrong with `value` if anything.
fn parse(value: Option<&str>, on_by_default: bool) -> (Option<Duration>, Option<String>) {
    let default = on_by_default.then(|| Duration::from_secs(DEFAULT_SECS));
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return (default, None);
    };
    match value.parse::<u64>() {
        Ok(0) => (None, None),
        Ok(secs) if secs > MAX_SECS => (
            Some(Duration::from_secs(MAX_SECS)),
            Some(format!(
                "TCP_DROP_SECS={value} is above the maximum of {MAX_SECS}"
            )),
        ),
        Ok(secs) => (Some(Duration::from_secs(secs)), None),
        Err(_) => (
            default,
            Some(format!(
                "TCP_DROP_SECS={value} is not a whole number of seconds; ignoring it"
            )),
        ),
    }
}

/// Keepalive timing for a drop time: (idle before the first probe, interval
/// between probes, probes). They add up to the drop time (4 s at least). The
/// probes are spread over more than half of it, so one answer to any of them
/// keeps a connection on a slow or lossy link.
fn keepalive_timing(drop: Duration) -> (u32, u32, u32) {
    const PROBES: u32 = 3;
    let total = drop.as_secs().min(MAX_SECS) as u32;
    let interval = (total / 5).max(1);
    let idle = total.saturating_sub(interval * PROBES).max(1);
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
    fn unset_follows_the_mode() {
        for unset in [None, Some(""), Some("  ")] {
            assert_eq!(parse(unset, true), (Some(Duration::from_secs(10)), None));
            assert_eq!(parse(unset, false), (None, None));
        }
    }

    #[test]
    fn a_set_value_wins_over_the_mode() {
        for on_by_default in [true, false] {
            assert_eq!(
                parse(Some(" 20 "), on_by_default),
                (Some(Duration::from_secs(20)), None)
            );
            assert_eq!(parse(Some("0"), on_by_default), (None, None));
            assert_eq!(
                parse(Some("3600"), on_by_default),
                (Some(Duration::from_secs(3600)), None)
            );
        }
    }

    #[test]
    fn unusable_values_are_reported() {
        for bad in ["garbage", "-5", "1.5", "99999999999999999999999"] {
            let (drop, problem) = parse(Some(bad), true);
            assert_eq!(drop, Some(Duration::from_secs(10)), "{bad}");
            assert!(problem.unwrap().contains(bad));
            let (drop, problem) = parse(Some(bad), false);
            assert_eq!(drop, None, "{bad}");
            assert!(problem.is_some());
        }
        for huge in ["3601", "4294967297"] {
            let (drop, problem) = parse(Some(huge), false);
            assert_eq!(drop, Some(Duration::from_secs(MAX_SECS)), "{huge}");
            assert!(problem.unwrap().contains(huge));
        }
    }

    #[test]
    fn keepalive_fits_the_drop_time() {
        for secs in [1, 2, 5, 10, 30, 600, MAX_SECS] {
            let (idle, interval, probes) = keepalive_timing(Duration::from_secs(secs));
            assert!(idle >= 1 && interval >= 1);
            let total = u64::from(idle + interval * probes);
            assert!(total <= secs.max(4), "secs={secs} total={total}");
        }
        assert_eq!(keepalive_timing(Duration::from_secs(10)), (4, 2, 3));
    }

    fn option(stream: &TcpStream, level: i32, name: i32) -> i32 {
        let mut v: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: live socket, out-params on the stack.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                level,
                name,
                (&mut v as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        assert_eq!(rc, 0);
        v
    }

    /// (keepalive on, idle, interval, probes, retransmit drop time)
    fn options(stream: &TcpStream) -> (bool, i32, i32, i32, i32) {
        #[cfg(target_os = "macos")]
        let (idle, rxt) = (libc::TCP_KEEPALIVE, TCP_RXT_CONNDROPTIME);
        #[cfg(not(target_os = "macos"))]
        let idle = libc::TCP_KEEPIDLE;
        (
            option(stream, libc::SOL_SOCKET, libc::SO_KEEPALIVE) != 0,
            option(stream, libc::IPPROTO_TCP, idle),
            option(stream, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL),
            option(stream, libc::IPPROTO_TCP, libc::TCP_KEEPCNT),
            #[cfg(target_os = "macos")]
            option(stream, libc::IPPROTO_TCP, rxt),
            #[cfg(not(target_os = "macos"))]
            0,
        )
    }

    /// The options of a connection accepted through a source with `drop`.
    async fn accepted_options(drop: Option<Duration>) -> (bool, i32, i32, i32, i32) {
        let bind = "127.0.0.1:0".parse().unwrap();
        let mut source = TcpDropSource::new(TcpConnectionSource::bind(bind).unwrap(), drop);
        let _client = TcpStream::connect(source.local_addr().unwrap())
            .await
            .unwrap();
        let incoming = source.accept().await.unwrap().unwrap();
        let mut seen = None;
        let _incoming = incoming.map_stream(|stream| {
            seen = Some(options(&stream));
            stream
        });
        seen.unwrap()
    }

    #[tokio::test]
    async fn accept_sets_the_options() {
        let rxt = if cfg!(target_os = "macos") { 10 } else { 0 };
        assert_eq!(
            accepted_options(Some(Duration::from_secs(10))).await,
            (true, 4, 2, 3, rxt)
        );
        // The longest time is one the kernel takes.
        let rxt = if cfg!(target_os = "macos") { 3600 } else { 0 };
        assert_eq!(
            accepted_options(Some(Duration::from_secs(MAX_SECS))).await,
            (true, 1440, 720, 3, rxt)
        );
    }

    /// Off: exactly what a plain listener's connection has.
    #[tokio::test]
    async fn accept_without_a_drop_time_changes_nothing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (plain, _) = listener.accept().await.unwrap();
        let plain = options(&plain);
        assert!(!plain.0);
        assert_eq!(accepted_options(None).await, plain);
    }
}
