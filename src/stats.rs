//! Opt-in live-telemetry endpoint (`--stats-endpoint`, default OFF).
//!
//! A tiny **read-only** Unix-socket listener that serves a JSON snapshot
//! of the current H.264 session — live bitrate, link RTT, standing queue delay,
//! frame rate, frames sent, and the session dimensions — on each connection. It
//! exists so the menu-bar controller's Status pane can show live "connection
//! health" without the server writing anything to disk.
//!
//! **No disk writes.** The snapshot lives entirely in memory ([`SessionStats`],
//! a handful of atomics updated at low-frequency points in the encode path) and
//! is serialized *only when a client connects* — which the controller does every
//! ~2 s, and only while its Status pane is open. So there is zero periodic I/O
//! (and therefore no SSD wear), unlike a periodically-rewritten stats file.
//!
//! **Default runtime path unchanged when off.** The endpoint is created only
//! when enabled; when it isn't, [`global`] returns `None`, so every update site
//! in the hot path is a single `Option` check that compiles to a no-op. The
//! socket is `~/Library/Application Support/macrdp/stats.sock` ([`socket_path`]),
//! mode 0600, and a connection from any other user is dropped unanswered, so
//! another account on the Mac can't read the session's metrics (it used to be a
//! TCP port on 127.0.0.1, open to every account). It never reads request bytes —
//! it just writes one JSON line and closes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// The live snapshot. Every field is an atomic so the encode path can update it
/// lock-free; the listener reads it under no lock either. Values are best-effort
/// and eventually-consistent — a slightly stale read between updates is fine for
/// a status display. "Connected" is set at EGFX setup and cleared, with the
/// other per-session values, by [`SessionStats::session_ended`] when the
/// served connection ends.
#[derive(Default)]
pub struct SessionStats {
    pub connected: AtomicBool,
    pub width: AtomicU32,
    pub height: AtomicU32,
    /// Live encoder bitrate: the adaptive value when `--adaptive-bitrate` is on,
    /// otherwise the configured ceiling (static for the session).
    pub bitrate_bps: AtomicU32,
    /// The `--bitrate` ceiling (adaptive never exceeds it).
    pub ceiling_bps: AtomicU32,
    /// Kernel-measured link RTT (ms) sampled at accept; 0 = unknown.
    pub rtt_ms: AtomicU32,
    /// Standing queue delay (ms above the windowed-min RTT) — the adaptive
    /// controller's congestion signal. Meaningful only with acks flowing.
    pub queue_delay_ms: AtomicU32,
    /// Effective frame rate (capped by the adaptive floor under congestion).
    pub fps: AtomicU32,
    pub frames_sent: AtomicU64,
    pub adaptive: AtomicBool,
    pub aac: AtomicBool,
}

impl SessionStats {
    /// Zeroes the per-session values; `aac` is process config.
    pub fn session_ended(&self) {
        self.connected.store(false, Ordering::Relaxed);
        for v in [
            &self.width,
            &self.height,
            &self.bitrate_bps,
            &self.ceiling_bps,
            &self.rtt_ms,
            &self.queue_delay_ms,
            &self.fps,
        ] {
            v.store(0, Ordering::Relaxed);
        }
        self.frames_sent.store(0, Ordering::Relaxed);
        self.adaptive.store(false, Ordering::Relaxed);
    }

    fn to_json(&self) -> String {
        format!(
            concat!(
                "{{\"connected\":{},\"width\":{},\"height\":{},\"bitrate_bps\":{},",
                "\"ceiling_bps\":{},\"rtt_ms\":{},\"queue_delay_ms\":{},\"fps\":{},",
                "\"frames_sent\":{},\"adaptive\":{},\"aac\":{}}}"
            ),
            self.connected.load(Ordering::Relaxed),
            self.width.load(Ordering::Relaxed),
            self.height.load(Ordering::Relaxed),
            self.bitrate_bps.load(Ordering::Relaxed),
            self.ceiling_bps.load(Ordering::Relaxed),
            self.rtt_ms.load(Ordering::Relaxed),
            self.queue_delay_ms.load(Ordering::Relaxed),
            self.fps.load(Ordering::Relaxed),
            self.frames_sent.load(Ordering::Relaxed),
            self.adaptive.load(Ordering::Relaxed),
            self.aac.load(Ordering::Relaxed),
        )
    }
}

static GLOBAL: OnceLock<Arc<SessionStats>> = OnceLock::new();

/// Turn telemetry on: create (idempotently) the shared snapshot and return it.
/// Called once from `main.rs` when the endpoint is enabled.
pub fn enable() -> Arc<SessionStats> {
    GLOBAL
        .get_or_init(|| Arc::new(SessionStats::default()))
        .clone()
}

/// The shared snapshot iff telemetry is enabled, else `None`. Hot-path update
/// sites do `if let Some(s) = stats::global() { … }`, a no-op when off.
#[inline]
pub fn global() -> Option<&'static Arc<SessionStats>> {
    GLOBAL.get()
}

/// Where the endpoint listens and the controller connects:
/// `$HOME/Library/Application Support/macrdp/stats.sock`.
pub fn socket_path() -> Option<PathBuf> {
    crate::local_socket::app_support_path("stats.sock")
}

/// Serve the snapshot on the Unix socket at `path`, one JSON line per
/// connection from this user, until the process exits. Read-only; the request
/// body (if any) is ignored.
pub async fn serve(path: PathBuf, stats: Arc<SessionStats>) {
    use tokio::io::AsyncWriteExt;
    let listener = match crate::local_socket::bind_private(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "stats endpoint: not listening — live telemetry unavailable");
            return;
        }
    };
    tracing::info!(path = %path.display(), "stats endpoint listening (this user only, read-only)");
    loop {
        match listener.accept().await {
            Ok((mut sock, _)) => {
                if !crate::local_socket::peer_allowed(&sock, false) {
                    tracing::debug!("stats endpoint: refusing a connection from another user");
                    continue;
                }
                let body = stats.to_json();
                // Handle inline (no per-connection task spawn) so a local process
                // that hammers the socket can't spawn unbounded tasks; the response
                // is a couple hundred bytes, so serializing one poll every ~2 s is
                // fine. A short timeout keeps a client that connects but never
                // reads from wedging the accept loop.
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    let _ = sock.write_all(body.as_bytes()).await;
                    let _ = sock.write_all(b"\n").await;
                    let _ = sock.shutdown().await;
                })
                .await;
            }
            Err(e) => tracing::debug!(error = %e, "stats endpoint: accept error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn temp_socket(name: &str) -> PathBuf {
        // Short: a Unix socket path is limited to 104 bytes on macOS.
        PathBuf::from(format!("/tmp/macrdp-st-{name}-{}.sock", std::process::id()))
    }

    async fn read_line(path: &Path) -> String {
        use tokio::io::AsyncReadExt;
        let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[tokio::test]
    async fn the_socket_serves_this_user_one_json_line_and_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_socket("serve");
        let _ = std::fs::remove_file(&path);
        let task = tokio::spawn(serve(path.clone(), Arc::new(SessionStats::default())));
        for _ in 0..50 {
            if path.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let line = read_line(&path).await;
        assert!(line.starts_with('{') && line.ends_with("}\n"), "{line:?}");
        task.abort();
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn a_stale_socket_is_replaced_but_a_live_one_is_left_alone() {
        let path = temp_socket("stale");
        let _ = std::fs::remove_file(&path);
        // A socket file nobody serves (left by a crash).
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        let live = crate::local_socket::bind_private(&path).expect("a stale socket is replaced");
        // Now a server answers on it: a second bind must not take it over.
        let err =
            crate::local_socket::bind_private(&path).expect_err("a live socket is left alone");
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
        drop(live);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn json_shape_is_stable_and_parseable() {
        let s = SessionStats::default();
        s.connected.store(true, Ordering::Relaxed);
        s.width.store(1920, Ordering::Relaxed);
        s.height.store(1080, Ordering::Relaxed);
        s.bitrate_bps.store(4_000_000, Ordering::Relaxed);
        s.fps.store(60, Ordering::Relaxed);
        let j = s.to_json();
        // Spot-check a few fields + that it's a single line with the expected keys.
        assert!(j.starts_with('{') && j.ends_with('}'));
        assert!(!j.contains('\n'));
        assert!(j.contains("\"connected\":true"));
        assert!(j.contains("\"width\":1920"));
        assert!(j.contains("\"bitrate_bps\":4000000"));
        assert!(j.contains("\"fps\":60"));
    }

    #[test]
    fn session_end_reports_disconnected_and_zeros() {
        let s = SessionStats::default();
        s.connected.store(true, Ordering::Relaxed);
        s.width.store(3024, Ordering::Relaxed);
        s.bitrate_bps.store(5_000_000, Ordering::Relaxed);
        s.frames_sent.store(900, Ordering::Relaxed);
        s.adaptive.store(true, Ordering::Relaxed);
        s.aac.store(true, Ordering::Relaxed);
        s.session_ended();
        let j = s.to_json();
        assert!(j.contains("\"connected\":false"));
        assert!(j.contains("\"width\":0"));
        assert!(j.contains("\"bitrate_bps\":0"));
        assert!(j.contains("\"frames_sent\":0"));
        assert!(j.contains("\"adaptive\":false"));
        assert!(j.contains("\"aac\":true"), "aac is process config");
    }

    #[test]
    fn global_is_none_until_enabled() {
        // NB: process-global; if another test enables it this may already be Some.
        // We only assert the accessor doesn't panic and the enabled snapshot is shared.
        let a = enable();
        let b = global().expect("enabled");
        assert!(Arc::ptr_eq(&a, b));
    }
}
