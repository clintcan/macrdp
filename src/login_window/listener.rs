//! The login-window listener: bind with retry, accept, and reset every
//! connection on the way out.
//!
//! **Bind retry**. The user's agent may not have let go of the port yet at a
//! log out, so a busy port is retried for the window [`retry_window`] gives:
//! 30 s normally, 120 s when the Mac booted less than 5 minutes ago. If it stays busy, or a user takes the
//! console meanwhile, the caller exits 0. The socket is set up the way
//! `RdpServer::run` sets up its own (SO_REUSEADDR, same backlog), so two macrdp
//! processes on the same wildcard address still collide.
//!
//! **Abrupt close**. A clean RDP disconnect makes mstsc stop with "session
//! ended"; a reset looks like a dropped link and the client reconnects. Each accepted socket is recorded (fd and peer). Just before the
//! process exits, [`arm_reset`] sets `SO_LINGER {on, 0}` on each one still
//! open, so the kernel's close at exit sends RST instead of FIN, and the
//! listener closes with the process.

use std::net::SocketAddr;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use ironrdp_server::{ConnectionSource, IncomingConnection, TransportTls};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tracing::{info, warn};

/// Bind retry window for a busy port.
const RETRY_WINDOW: Duration = Duration::from_secs(30);
/// Bind retry window right after boot, when the other agent may be slow to
/// start and stop.
const RETRY_WINDOW_AT_BOOT: Duration = Duration::from_secs(120);
/// "Right after boot".
const BOOT_GRACE: Duration = Duration::from_secs(5 * 60);
/// Pause between bind attempts.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Same backlog as `RdpServer::run`.
const LISTENER_BACKLOG: u32 = 1024;
/// Pause after a failed accept, as the server's own TCP source does.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

/// How [`bind_with_retry`] ended.
#[derive(Debug)]
pub enum BindOutcome {
    Bound(TcpListener),
    /// The port stayed busy for the whole window (how long it waited).
    GaveUp(Duration),
    /// A user took the console while waiting.
    UserOwnsConsole,
}

/// The bind retry window for a given system uptime.
pub fn retry_window(uptime: Option<Duration>) -> Duration {
    match uptime {
        Some(up) if up < BOOT_GRACE => RETRY_WINDOW_AT_BOOT,
        _ => RETRY_WINDOW,
    }
}

/// Bind `addr`, retrying while the port is in use.
pub async fn bind_with_retry(addr: SocketAddr) -> Result<BindOutcome> {
    let window = retry_window(system_uptime());
    bind_with_retry_for(addr, window, RETRY_INTERVAL, || {
        matches!(super::console::owner(), super::console::Owner::User(_))
    })
    .await
}

/// [`bind_with_retry`] with its timing and console check passed in (tests).
/// Time is tokio's clock, which tests pause and advance.
async fn bind_with_retry_for(
    addr: SocketAddr,
    window: Duration,
    interval: Duration,
    user_owns_console: impl Fn() -> bool,
) -> Result<BindOutcome> {
    let began = tokio::time::Instant::now();
    let mut logged = false;
    let mut streak = super::console::UserStreak::default();
    loop {
        // Before every bind: a user who logged in meanwhile gets the port.
        // A user read never binds; it ends the wait once it holds steadily.
        if user_owns_console() {
            let now = tokio::time::Instant::now().into_std();
            if streak
                .observe(super::console::Owner::User(0), now)
                .is_some()
            {
                return Ok(BindOutcome::UserOwnsConsole);
            }
            tokio::time::sleep(interval).await;
            continue;
        }
        streak = super::console::UserStreak::default();
        match bind_once(addr) {
            Ok(bound) => return Ok(BindOutcome::Bound(bound)),
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                if !logged {
                    info!(
                        addr = %addr,
                        retry_s = window.as_secs(),
                        "the port is in use (the user's macrdp may still be stopping); retrying"
                    );
                    logged = true;
                }
            }
            Err(err) => return Err(err).with_context(|| format!("binding {addr}")),
        }
        let waited = began.elapsed();
        if waited >= window {
            return Ok(BindOutcome::GaveUp(waited));
        }
        tokio::time::sleep(interval.min(window - waited)).await;
    }
}

fn bind_once(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(LISTENER_BACKLOG)
}

/// Time since boot, if the OS says.
#[cfg(target_os = "macos")]
fn system_uptime() -> Option<Duration> {
    let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::timeval>();
    // SAFETY: the name is NUL-terminated; `tv` and `len` describe a
    // writable buffer of the size kern.boottime returns.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&mut tv as *mut libc::timeval).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || tv.tv_sec <= 0 {
        return None;
    }
    let boot =
        std::time::UNIX_EPOCH + Duration::new(tv.tv_sec as u64, (tv.tv_usec.max(0) as u32) * 1000);
    std::time::SystemTime::now().duration_since(boot).ok()
}

#[cfg(not(target_os = "macos"))]
fn system_uptime() -> Option<Duration> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    Some(Duration::from_secs_f64(secs))
}

/// Every connection accepted in this mode: (fd, peer).
static CONNECTIONS: Mutex<Vec<(RawFd, SocketAddr)>> = Mutex::new(Vec::new());

fn register(fd: RawFd, peer: SocketAddr) {
    let mut conns = CONNECTIONS.lock().unwrap_or_else(|p| p.into_inner());
    // Forget connections that have closed (their fd is gone or reused).
    conns.retain(|&(old_fd, old_peer)| peer_of(old_fd).is_some_and(|now| same_peer(now, old_peer)));
    conns.push((fd, peer));
}

/// Set `SO_LINGER {on, 0}` on every recorded connection that is still open,
/// so it is reset when the process exits. Call only right before exit.
pub fn arm_reset() -> usize {
    let conns = CONNECTIONS.lock().unwrap_or_else(|p| p.into_inner());
    let mut armed = 0;
    for &(fd, peer) in conns.iter() {
        // Only an fd that still belongs to the same connection: a closed fd
        // number may have been reused by something else.
        if peer_of(fd).is_some_and(|now| same_peer(now, peer)) && set_linger_zero(fd) {
            armed += 1;
        }
    }
    armed
}

/// Set by the first caller of [`reset_all_and_exit`].
static EXITING: AtomicBool = AtomicBool::new(false);

/// Release held input, reset every connection and exit 0 (console watch and
/// SIGTERM paths). Runs once: a later caller (the other path) parks until
/// the first one's `exit` ends the process.
pub fn reset_all_and_exit() -> ! {
    if EXITING.swap(true, Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
    super::input::release_for_exit("login-window hand-off");
    let count = arm_reset();
    info!(
        connections = count,
        "login-window server exiting; connections reset"
    );
    std::process::exit(0);
}

fn same_peer(one: SocketAddr, two: SocketAddr) -> bool {
    one.ip() == two.ip() && one.port() == two.port()
}

fn set_linger_zero(fd: RawFd) -> bool {
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: `linger` is a valid linger struct for the given length; a bad
    // fd just returns an error.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&linger as *const libc::linger).cast(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    rc == 0
}

/// The peer address of socket `fd`, or `None` if it isn't a connected
/// IPv4/IPv6 socket.
fn peer_of(fd: RawFd) -> Option<SocketAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let mut ss: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `ss` is large enough for any socket address and `len` says so.
    let rc = unsafe {
        libc::getpeername(
            fd,
            (&mut ss as *mut libc::sockaddr_storage).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    match i32::from(ss.ss_family) {
        libc::AF_INET => {
            // SAFETY: the family says the storage holds a sockaddr_in.
            let sin =
                unsafe { &*(&ss as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>() };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            Some(SocketAddr::new(ip.into(), u16::from_be(sin.sin_port)))
        }
        libc::AF_INET6 => {
            // SAFETY: the family says the storage holds a sockaddr_in6.
            let sin6 =
                unsafe { &*(&ss as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>() };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            Some(SocketAddr::new(ip.into(), u16::from_be(sin6.sin6_port)))
        }
        _ => None,
    }
}

/// The pre-bound listener as the server's connection source. Like the
/// server's own TCP source, minus the per-connection RTT sample (that field
/// is private to the vendored server, so the RTT reads as unknown).
pub struct LoginWindowSource {
    listener: TcpListener,
}

impl LoginWindowSource {
    pub fn new(listener: TcpListener) -> Self {
        Self { listener }
    }
}

#[async_trait::async_trait]
impl ConnectionSource for LoginWindowSource {
    type Stream = TcpStream;

    async fn accept(&mut self) -> std::io::Result<Option<IncomingConnection<TcpStream>>> {
        let (stream, peer) = match self.listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                // A failure such as running out of fds repeats at once.
                tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                return Err(err);
            }
        };
        if let Err(err) = stream.set_nodelay(true) {
            warn!(peer = ?peer, error = %err, "could not set TCP_NODELAY");
        }
        register(stream.as_raw_fd(), peer);
        let mut incoming = IncomingConnection::new(stream, TransportTls::Managed, Some(peer));
        if let Ok(local) = incoming.stream.local_addr() {
            incoming = incoming.with_local_addr(local);
        }
        Ok(Some(incoming))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[test]
    fn longer_window_right_after_boot() {
        assert_eq!(
            retry_window(Some(Duration::from_secs(60))),
            RETRY_WINDOW_AT_BOOT
        );
        assert_eq!(retry_window(Some(Duration::from_secs(600))), RETRY_WINDOW);
        assert_eq!(retry_window(None), RETRY_WINDOW);
    }

    #[tokio::test(start_paused = true)]
    async fn busy_port_gives_up_after_the_window() {
        let held = bind_once("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = held.local_addr().unwrap();
        let out = bind_with_retry_for(addr, RETRY_WINDOW, RETRY_INTERVAL, || false)
            .await
            .unwrap();
        assert!(
            matches!(out, BindOutcome::GaveUp(w) if w == RETRY_WINDOW),
            "{out:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn busy_port_stops_when_a_user_logs_in() {
        let held = bind_once("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = held.local_addr().unwrap();
        let out = bind_with_retry_for(addr, RETRY_WINDOW, RETRY_INTERVAL, || true)
            .await
            .unwrap();
        assert!(matches!(out, BindOutcome::UserOwnsConsole), "{out:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn free_port_is_not_taken_once_a_user_logged_in() {
        let held = bind_once("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = held.local_addr().unwrap();
        drop(held);
        let out = bind_with_retry_for(addr, RETRY_WINDOW, RETRY_INTERVAL, || true)
            .await
            .unwrap();
        assert!(matches!(out, BindOutcome::UserOwnsConsole), "{out:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn port_freed_during_the_window_binds() {
        let held = bind_once("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = held.local_addr().unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(held);
        });
        let out = bind_with_retry_for(addr, RETRY_WINDOW, RETRY_INTERVAL, || false)
            .await
            .unwrap();
        release.await.unwrap();
        assert!(matches!(out, BindOutcome::Bound(_)), "{out:?}");
    }

    #[tokio::test]
    async fn armed_connection_is_reset_not_closed() {
        let bound = bind_once("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = bound.local_addr().unwrap();
        let mut source = LoginWindowSource::new(bound);
        let mut client = TcpStream::connect(addr).await.unwrap();
        let incoming = source.accept().await.unwrap().unwrap();
        let client_addr = client.local_addr().unwrap();
        assert_eq!(peer_of(incoming.stream.as_raw_fd()), Some(client_addr));
        assert!(arm_reset() >= 1);
        drop(incoming); // what process exit does to the fd
        let mut buf = [0u8; 8];
        let err = client.read(&mut buf).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionReset);
    }
}
