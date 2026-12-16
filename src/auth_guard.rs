//! Connection-level auth hardening (Tier 1.2 of the production-readiness
//! roadmap): per-source-IP **rate-limiting**, escalating auto-expiring
//! **failed-attempt lockout**, and a greppable **auth audit log**.
//!
//! This sits in front of macrdp's existing NLA/CredSSP pre-auth gate. It does
//! NOT replace authentication — it bounds how fast and how often a remote peer
//! may *attempt* to connect, and records who connected from where.
//!
//! ## Design
//! - [`AuthGuardCore`] is a **pure, platform-independent** decision core
//!   (`IpAddr`/`Instant`/`Duration` only — no macOS deps), so it unit-tests on
//!   Linux CI exactly like [`crate::reaper`]. It holds per-IP state and answers
//!   two questions: [`AuthGuardCore::decide`] (accept this attempt?) and
//!   [`AuthGuardCore::record_outcome`] (was the finished connection a success or
//!   a failure?). Time is passed in as `now: Instant` so tests time-travel
//!   deterministically.
//! - [`AuthGuardHandler`] is the thin `ironrdp_server::ConnectionHandler` adapter
//!   that wires [`AuthGuardCore`] into the server's per-connection
//!   pre-handshake / post-disconnect seam.
//!
//! ## Lockout from the CredSSP verdict
//! The lockout counts refused CredSSP logons, reported by the server's
//! `on_authenticated_from` hook with the client's address, including preemption
//! candidates that negotiate while another session is live. Only an accepted
//! logon clears the count. How an unauthenticated connection ended (cleanly,
//! slowly, before or after TLS) doesn't touch it: that is the client's to
//! choose, so letting it reset the count let a brute-forcer clear it between
//! guesses. Such connections still count toward the rate limit.
//!
//! [`classify_outcome`] still labels each disconnect for the audit log, with
//! the fail-fast heuristic it always used.
//!
//! ## Scope
//! Loopback (`127.0.0.1`/`::1`, incl. IPv4-mapped) is **exempt only when the
//! server is bound to loopback and `--relay-socket` is off** (the default `BIND`
//! is `127.0.0.1:3390`, so the operator can't lock themselves out locally).
//! Bound to any other address, a loopback connection may come through a local
//! tunnel (`ssh -L`, cloudflared) from anywhere, so it counts like any other;
//! with the relay socket on, the relay may name 127.0.0.1 as the client of a
//! connection that came from anywhere (HAProxy does for a local tunnel's), so
//! the same applies. `MACRDP_GUARD_EXEMPT_LOOPBACK` overrides either way.
//! Counts are kept per IPv4 address and per IPv6 /64 ([`guard_key`]), and an
//! address may have at most `MACRDP_GUARD_MAX_PENDING`
//! connections waiting for a login verdict at once. The auxiliary **UDP multitransport** listener is out of scope for this
//! guard. Binding a UDP tunnel to a session needs a cookie that only an
//! authenticated TCP session receives, but the RDPEUDP handshake and the
//! TLS/DTLS handshake before that bind are open to anyone who can reach the UDP
//! port. The listener protects those itself: a peer counts as connected only once
//! it has acknowledged the server's random ISN (so a spoofed source can't make it
//! send anything but one SYN+ACK), and its buffers are bounded.
//!
//! Everything is **on by default** with conservative thresholds, tunable via
//! `MACRDP_*` env vars and fully disable-able (see [`GuardConfig::from_env`]).

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Hard cap on distinct tracked IPs, to bound memory under a spoofed-source-IP
/// flood. When exceeded, the entries with the oldest `last_touch` are evicted.
const MAX_TRACKED_IPS: usize = 50_000;

/// Interpret an on/off env toggle by *value*, not mere presence. `true` unless
/// set to a falsey spelling. Mirrors `crate::multitransport::env_truthy`; kept
/// local so this module stays self-contained and platform-independent.
fn env_on(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        ),
        Err(_) => default,
    }
}

/// Parse a `u64` env var, falling back to `default` on unset/garbage. `0` is a
/// legal value (it disables the corresponding lever), so it is NOT filtered out.
fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// Canonicalize an IP for keying + loopback checks: fold IPv4-mapped IPv6
/// (`::ffff:a.b.c.d`) down to its IPv4 form so a mapped address isn't tracked
/// under two keys and a mapped loopback is still recognized as loopback.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// The address the guard keeps its counts under: IPv4 (and IPv4-mapped IPv6)
/// as is, other IPv6 folded to its /64. A host usually holds a whole /64 and
/// can pick any address in it, so counting per address would let it rotate
/// past the rate limit and the lockout. Loopback is never folded (`::1` masked
/// to /64 would stop being loopback).
fn guard_key(ip: IpAddr) -> IpAddr {
    match canonical_ip(ip) {
        IpAddr::V6(v6) if !v6.is_loopback() => {
            let bits = u128::from(v6) & !((1u128 << 64) - 1);
            IpAddr::V6(std::net::Ipv6Addr::from(bits))
        }
        other => other,
    }
}

/// How long a connection may stay pending: the server gives a takeover
/// candidate at most 10 s to negotiate (`CANDIDATE_NEGOTIATION_TIMEOUT` in the
/// IronRDP fork), so a connection older than this holds no candidate slot.
const PENDING_WINDOW: Duration = Duration::from_secs(10);

/// Resolved thresholds (read once at startup from the environment).
#[derive(Debug, Clone, Copy)]
pub struct GuardConfig {
    /// Sliding window over which connection attempts are counted.
    window: Duration,
    /// Max attempts per `window` per IP before rate-limiting kicks in.
    /// `0` disables rate-limiting.
    max_attempts: usize,
    /// Consecutive failures before the first lockout. `0` disables lockout.
    failure_threshold: u32,
    /// Fail-fast window: an unauthenticated connection that errored within it
    /// is audited as a `failure`, otherwise as a `success` (see
    /// [`classify_outcome`]). It no longer affects the lockout, which counts
    /// CredSSP refusals.
    failfast_window: Duration,
    /// First lockout length; doubles per failure past the threshold.
    base_cooldown: Duration,
    /// Cap on the escalated cooldown.
    max_cooldown: Duration,
    /// Most connections an address may have pending at once: accepted less
    /// than [`PENDING_WINDOW`] ago and without a login verdict yet. The server
    /// negotiates at most eight takeover candidates at a time, so without this
    /// one address could fill them all with stalled handshakes. `0` disables.
    max_pending: usize,
    /// Whether loopback connections bypass the guard. Only safe when nothing
    /// but local programs can reach the server: bound to another address, a
    /// local tunnel (`ssh -L`, cloudflared) turns remote attempts into
    /// unthrottled loopback ones, and a relay can name 127.0.0.1 as a remote
    /// client.
    exempt_loopback: bool,
}

impl GuardConfig {
    /// Resolve thresholds from `MACRDP_GUARD_*` env vars, falling back to the
    /// conservative defaults documented in `docs/cli.md` / `config.env.example`.
    /// `local_only`: only local programs can reach the server (it listens
    /// only on loopback and takes no relayed connections), which makes
    /// exempting loopback connections safe (overridable with
    /// `MACRDP_GUARD_EXEMPT_LOOPBACK`).
    pub fn from_env(local_only: bool) -> Self {
        Self {
            window: Duration::from_secs(env_u64("MACRDP_GUARD_RL_WINDOW_SECS", 60)),
            max_attempts: env_u64("MACRDP_GUARD_RL_MAX", 10) as usize,
            failure_threshold: env_u64("MACRDP_GUARD_FAIL_THRESHOLD", 5) as u32,
            failfast_window: Duration::from_secs(env_u64("MACRDP_GUARD_FAILFAST_SECS", 3)),
            base_cooldown: Duration::from_secs(env_u64("MACRDP_GUARD_COOLDOWN_BASE_SECS", 30)),
            max_cooldown: Duration::from_secs(env_u64("MACRDP_GUARD_COOLDOWN_MAX_SECS", 900)),
            max_pending: env_u64("MACRDP_GUARD_MAX_PENDING", 3) as usize,
            exempt_loopback: env_on("MACRDP_GUARD_EXEMPT_LOOPBACK", local_only),
        }
    }

    /// Whether `ip` bypasses the guard.
    fn exempt(&self, ip: IpAddr) -> bool {
        self.exempt_loopback && canonical_ip(ip).is_loopback()
    }

    fn rate_limit_enabled(&self) -> bool {
        self.max_attempts > 0
    }

    fn lockout_enabled(&self) -> bool {
        self.failure_threshold > 0
    }
}

/// Per-IP tracking state.
#[derive(Debug)]
struct PerIp {
    /// Attempt timestamps within the sliding window (oldest first).
    attempts: VecDeque<Instant>,
    /// Consecutive failures; reset to 0 on a successful outcome.
    consecutive_failures: u32,
    /// Active lockout expiry, if any (auto-expires when `now >= cooldown_until`).
    cooldown_until: Option<Instant>,
    /// Last time this entry was touched, for stale-entry eviction.
    last_touch: Instant,
    /// Connections accepted without a login verdict yet, with when.
    pending: VecDeque<(Instant, std::net::SocketAddr)>,
}

impl PerIp {
    fn new(now: Instant) -> Self {
        Self {
            attempts: VecDeque::new(),
            consecutive_failures: 0,
            cooldown_until: None,
            last_touch: now,
            pending: VecDeque::new(),
        }
    }

    /// Drop pending connections older than [`PENDING_WINDOW`].
    fn prune_pending(&mut self, now: Instant) {
        while let Some(&(at, _)) = self.pending.front() {
            if now.saturating_duration_since(at) >= PENDING_WINDOW {
                self.pending.pop_front();
            } else {
                break;
            }
        }
    }

    /// True once this entry carries no useful state and may be evicted.
    fn is_idle(&self, now: Instant) -> bool {
        self.attempts.is_empty()
            && self.pending.is_empty()
            && self.consecutive_failures == 0
            && self.cooldown_until.is_none_or(|t| now >= t)
    }
}

/// The decision returned by [`AuthGuardCore::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Allow the connection to proceed to the handshake.
    Accept,
    /// Reject: too many attempts within the sliding window.
    RejectRateLimit { window_attempts: usize },
    /// Reject: the IP is in an active lockout cooldown.
    RejectCooldown { retry_after: Duration },
    /// Reject: the IP already has the most connections pending a login verdict.
    RejectPending { pending: usize },
}

/// The classified result of a finished connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Failure,
    /// The client authenticated and the server then failed the session: no
    /// lockout strike, and the attempt is refunded from the rate-limit window.
    ServerError,
    /// The client authenticated and the session ended cleanly: a success whose
    /// attempt is refunded too. Only a password holder can produce one, so the
    /// refund gives a brute-forcer nothing, while a user who reconnects often
    /// (a flaky link, takeovers between devices) isn't rate-limited out
    /// (#311). Audited as "success".
    Authenticated,
}

/// Classify a finished connection for the audit log and the rate-limit refund.
/// Only [`Outcome::ServerError`] and [`Outcome::Authenticated`] (both after an
/// accepted logon) reset the lockout; [`Outcome::Success`] and
/// [`Outcome::Failure`] are labels only (see [`AuthGuardCore::record_outcome`]).
///
/// A [`Outcome::Failure`] (which accrues toward a lockout) is recorded **only**
/// when the connection both errored *and* ended within `failfast_window` — i.e.
/// it never got past the TLS/CredSSP handshake, the brute-force / port-scan
/// signature. Anything else is a [`Outcome::Success`] that resets the counter:
/// a clean disconnect, or — crucially — a connection that ran *longer* than the
/// window before erroring, which is a legitimate client that authenticated and
/// then hit session trouble (e.g. the mstsc reconnect-blank or a flaky link),
/// not a login attack. This is what stops a reconnecting real client from being
/// locked out (the pre-fix heuristic counted any errored connection as a
/// failure, which locked out legit clients — observed in a soak 2026-07-01).
///
/// `errored` is the error signal from the connection's `on_disconnected`
/// (`Some(err)` ⇒ the connection ended with an error). `authenticated` is true
/// once CredSSP accepted the client's credentials: an error after that is the
/// server's, however fast it came, and is [`Outcome::ServerError`].
pub fn classify_outcome(
    errored: bool,
    authenticated: bool,
    duration: Duration,
    failfast_window: Duration,
) -> Outcome {
    if authenticated {
        if errored {
            Outcome::ServerError
        } else {
            Outcome::Authenticated
        }
    } else if errored && duration < failfast_window {
        Outcome::Failure
    } else {
        Outcome::Success
    }
}

/// Pure per-IP rate-limit + lockout decision core. See the module docs.
pub struct AuthGuardCore {
    ips: HashMap<IpAddr, PerIp>,
    cfg: GuardConfig,
}

impl AuthGuardCore {
    /// Build a core from the environment, or `None` if the master switch
    /// (`MACRDP_CONN_GUARD`) is off — callers then skip the guard entirely
    /// (zero overhead, vendored default accept-all path).
    pub fn from_env(local_only: bool) -> Option<Self> {
        if !env_on("MACRDP_CONN_GUARD", true) {
            return None;
        }
        Some(Self::with_config(GuardConfig::from_env(local_only)))
    }

    fn with_config(cfg: GuardConfig) -> Self {
        Self {
            ips: HashMap::new(),
            cfg,
        }
    }

    /// The fail-fast window used to classify outcomes (see [`classify_outcome`]).
    pub fn failfast_window(&self) -> Duration {
        self.cfg.failfast_window
    }

    /// Decide whether to accept a fresh attempt from `ip` at `now`.
    pub fn decide(&mut self, now: Instant, ip: IpAddr) -> Decision {
        if self.cfg.exempt(ip) {
            return Decision::Accept;
        }
        let ip = guard_key(ip);

        self.evict_stale(now);

        let window = self.cfg.window;
        let cfg = self.cfg;
        let entry = self.ips.entry(ip).or_insert_with(|| PerIp::new(now));
        entry.last_touch = now;

        // Drop attempts that have aged out of the sliding window.
        let cutoff = now.checked_sub(window);
        while let Some(&front) = entry.attempts.front() {
            match cutoff {
                Some(c) if front < c => {
                    entry.attempts.pop_front();
                }
                _ => break,
            }
        }

        // Active lockout?
        if cfg.lockout_enabled() {
            if let Some(until) = entry.cooldown_until {
                if now < until {
                    return Decision::RejectCooldown {
                        retry_after: until.saturating_duration_since(now),
                    };
                }
                // Expired — clear it so a later success/failure starts fresh.
                entry.cooldown_until = None;
            }
        }

        // Rate-limit: a rejected attempt is NOT pushed, so a reject can't
        // self-extend the window.
        if cfg.rate_limit_enabled() && entry.attempts.len() >= cfg.max_attempts {
            return Decision::RejectRateLimit {
                window_attempts: entry.attempts.len(),
            };
        }

        // evict_stale (above) already dropped pending connections past PENDING_WINDOW.
        if cfg.max_pending > 0 && entry.pending.len() >= cfg.max_pending {
            return Decision::RejectPending {
                pending: entry.pending.len(),
            };
        }

        entry.attempts.push_back(now);
        Decision::Accept
    }

    /// Record the classified outcome of a finished connection from `ip`.
    pub fn record_outcome(&mut self, now: Instant, ip: IpAddr, outcome: Outcome) {
        if self.cfg.exempt(ip) {
            return;
        }
        let ip = guard_key(ip);
        let entry = self.ips.entry(ip).or_insert_with(|| PerIp::new(now));
        entry.last_touch = now;

        match outcome {
            // Neutral for the lockout, which only the CredSSP verdict drives
            // ([`Self::record_auth`]): how an unauthenticated connection ended
            // is the client's to choose. Letting a clean or slow end reset the
            // counter let a brute-forcer clear it between guesses (a garbage
            // ClientHello, or a stall before NTLM AUTHENTICATE); and the
            // refused guesses themselves are already counted by the verdict.
            Outcome::Success | Outcome::Failure => {}
            Outcome::ServerError | Outcome::Authenticated => {
                entry.consecutive_failures = 0;
                entry.cooldown_until = None;
                // The newest attempt may be another connection's behind the same NAT; the count is what matters.
                entry.attempts.pop_back();
            }
        }
    }

    /// Record a CredSSP verdict for `ip`: a refusal is a strike toward a
    /// lockout, and only an accepted logon clears the strikes. Preemption
    /// candidates report one too, so attempts made while a session is live
    /// count like any other.
    pub fn record_auth(&mut self, now: Instant, ip: IpAddr, success: bool) {
        if self.cfg.exempt(ip) {
            return;
        }
        let ip = guard_key(ip);
        let cfg = self.cfg;
        let entry = self.ips.entry(ip).or_insert_with(|| PerIp::new(now));
        entry.last_touch = now;
        if success {
            entry.consecutive_failures = 0;
            entry.cooldown_until = None;
            return;
        }
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        if cfg.lockout_enabled() && entry.consecutive_failures >= cfg.failure_threshold {
            let cooldown = escalated_cooldown(
                entry.consecutive_failures,
                cfg.failure_threshold,
                cfg.base_cooldown,
                cfg.max_cooldown,
            );
            entry.cooldown_until = Some(now + cooldown);
        }
    }

    /// Count `peer` as pending a login verdict (call after an accepted decision).
    pub fn add_pending(&mut self, now: Instant, peer: std::net::SocketAddr) {
        if self.cfg.exempt(peer.ip()) {
            return;
        }
        let entry = self
            .ips
            .entry(guard_key(peer.ip()))
            .or_insert_with(|| PerIp::new(now));
        entry.last_touch = now;
        entry.pending.push_back((now, peer));
    }

    /// `peer` has its verdict, or is gone: it no longer counts as pending.
    pub fn pending_done(&mut self, peer: std::net::SocketAddr) {
        if let Some(entry) = self.ips.get_mut(&guard_key(peer.ip())) {
            entry.pending.retain(|&(_, p)| p != peer);
        }
    }

    /// Lazily drop fully-idle entries, and hard-cap total tracked IPs.
    fn evict_stale(&mut self, now: Instant) {
        // Prune every entry's window first (the per-decision prune only touches
        // the IP being decided), so an IP whose attempts have all aged out — and
        // which carries no failure/cooldown state — becomes idle and is dropped.
        let cutoff = now.checked_sub(self.cfg.window);
        self.ips.retain(|_, v| {
            v.prune_pending(now);
            if let Some(c) = cutoff {
                while let Some(&front) = v.attempts.front() {
                    if front < c {
                        v.attempts.pop_front();
                    } else {
                        break;
                    }
                }
            }
            !v.is_idle(now)
        });

        if self.ips.len() >= MAX_TRACKED_IPS {
            // Evict ~10% of the oldest-touched entries so this doesn't run every
            // call once at the cap.
            let to_drop = self.ips.len() / 10 + 1;
            let mut by_age: Vec<(IpAddr, Instant)> =
                self.ips.iter().map(|(k, v)| (*k, v.last_touch)).collect();
            by_age.sort_by_key(|(_, t)| *t);
            for (ip, _) in by_age.into_iter().take(to_drop) {
                self.ips.remove(&ip);
            }
        }
    }

    #[cfg(test)]
    fn tracks(&self, ip: IpAddr) -> bool {
        self.ips.contains_key(&canonical_ip(ip))
    }
}

/// `base << (n - threshold)`, saturating, capped at `max`.
fn escalated_cooldown(n: u32, threshold: u32, base: Duration, max: Duration) -> Duration {
    let steps = n.saturating_sub(threshold);
    // Saturate the shift so a huge failure count doesn't overflow.
    let factor = 1u64.checked_shl(steps).unwrap_or(u64::MAX);
    let scaled = base
        .checked_mul(factor.min(u32::MAX as u64) as u32)
        .unwrap_or(max);
    scaled.min(max)
}

// ---------------------------------------------------------------------------
// Audit log
// ---------------------------------------------------------------------------

/// Version of the audit-event **field schema** (the `macrdp::audit` records). It
/// is stamped on every audit line so a SIEM/collector can pin a stable contract;
/// **bump it only on a breaking field change** (a rename/removal/semantic shift),
/// not for additive fields. See `docs/siem-forwarding.md`.
pub const AUDIT_SCHEMA_VERSION: u32 = 1;

/// The host's name, cached once, for the audit records (so the JSON stream is
/// self-describing even before a collector adds its own host field). Best-effort:
/// `"unknown"` if `gethostname` fails. Cross-platform (POSIX `gethostname`).
fn host() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(|| {
        // `c_char` is `i8` on x86_64 but `u8` on aarch64 (Linux) — use the alias
        // so this compiles on every target, not just the CI host.
        let mut buf = [0 as libc::c_char; 256];
        // SAFETY: `buf` is a valid, correctly-sized writable buffer; gethostname
        // writes at most `len` bytes and NUL-terminates on success.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len()) };
        if rc != 0 {
            return "unknown".to_string();
        }
        // Read up to the first NUL. `c as u8` is an identity on u8 targets and a
        // bit-reinterpret on i8 targets — correct for the raw byte either way.
        let bytes: Vec<u8> = buf
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    })
    .as_str()
}

/// Whether the audit log is enabled (`MACRDP_AUDIT_LOG`, default on). Independent
/// of the guard so audit lines flow even with enforcement disabled.
pub fn audit_enabled() -> bool {
    env_on("MACRDP_AUDIT_LOG", true)
}

/// Audit-log an accepted connection.
pub fn audit_accept(ip: IpAddr, port: u16) {
    if audit_enabled() {
        tracing::info!(
            target: "macrdp::audit",
            schema_version = AUDIT_SCHEMA_VERSION,
            macrdp_version = env!("CARGO_PKG_VERSION"),
            host = host(),
            event = "accept",
            src_ip = %ip,
            src_port = port,
        );
    }
}

/// Audit-log a rejected connection (the `Decision` carries the reason).
pub fn audit_reject(ip: IpAddr, decision: Decision) {
    if !audit_enabled() {
        return;
    }
    match decision {
        Decision::RejectRateLimit { window_attempts } => {
            tracing::warn!(
                target: "macrdp::audit",
                schema_version = AUDIT_SCHEMA_VERSION,
                macrdp_version = env!("CARGO_PKG_VERSION"),
                host = host(),
                event = "reject",
                reason = "rate_limit",
                src_ip = %ip,
                window_attempts,
            );
        }
        Decision::RejectCooldown { retry_after } => {
            tracing::warn!(
                target: "macrdp::audit",
                schema_version = AUDIT_SCHEMA_VERSION,
                macrdp_version = env!("CARGO_PKG_VERSION"),
                host = host(),
                event = "reject",
                reason = "lockout",
                src_ip = %ip,
                retry_after_secs = retry_after.as_secs(),
            );
        }
        Decision::RejectPending { pending } => {
            tracing::warn!(
                target: "macrdp::audit",
                schema_version = AUDIT_SCHEMA_VERSION,
                macrdp_version = env!("CARGO_PKG_VERSION"),
                host = host(),
                event = "reject",
                reason = "pending",
                src_ip = %ip,
                pending,
            );
        }
        Decision::Accept => {}
    }
}

/// Audit-log a finished connection and its classified outcome. `port` is the
/// peer's source port, carried so a collector can correlate this `disconnect`
/// with its matching `accept` on the `(src_ip, src_port)` tuple.
pub fn audit_disconnect(ip: IpAddr, port: u16, duration: Duration, outcome: Outcome) {
    if audit_enabled() {
        tracing::info!(
            target: "macrdp::audit",
            schema_version = AUDIT_SCHEMA_VERSION,
            macrdp_version = env!("CARGO_PKG_VERSION"),
            host = host(),
            event = "disconnect",
            src_ip = %ip,
            src_port = port,
            duration_ms = duration.as_millis() as u64,
            outcome = match outcome {
                Outcome::Success | Outcome::Authenticated => "success",
                Outcome::Failure => "failure",
                Outcome::ServerError => "server_error",
            },
        );
    }
}

/// Cap on the auth-failure `reason` length (chars). The reason is an sspi error
/// description (error kind + a generic message like "logon denied") — never the
/// client's NTLM response or password — but bound it as defense-in-depth against
/// an unexpectedly verbose error chain landing in the audit stream.
const MAX_AUDIT_REASON: usize = 200;

/// Sanitize (and default/bound) the auth-failure reason for the audit record.
/// The reason derives from `accept_credssp`'s error string — i.e. content
/// produced while handling an *unauthenticated* client's CredSSP/NTLM exchange —
/// so it must be treated as untrusted for the log sink. Two hardening steps:
///  - **Strip control characters** (newlines, CR, tab, ANSI ESC, …). The JSON
///    audit sink escapes them (serde), but the human-readable logfmt `macrdp.log`
///    sink writes a display-recorded field verbatim, so an embedded `\n` could
///    forge/split an audit line (log injection into a security log) and an ESC
///    could smuggle ANSI into a terminal viewing it. Replace each with a space so
///    the field stays a single printable token in both sinks.
///  - **Cap the length** at [`MAX_AUDIT_REASON`] chars (char boundary, never
///    mid-UTF-8) against an unexpectedly verbose error chain.
///
/// `None` becomes `"unknown"`. Returns borrowed when the input is already clean
/// and short (the common case), owned only when it had to be rewritten.
fn bound_reason(reason: Option<&str>) -> std::borrow::Cow<'_, str> {
    let r = match reason {
        None => return std::borrow::Cow::Borrowed("unknown"),
        Some(r) => r,
    };
    // Fast path: already a single short printable token — borrow it unchanged.
    if r.chars().take(MAX_AUDIT_REASON + 1).count() <= MAX_AUDIT_REASON
        && !r.chars().any(|c| c.is_control())
    {
        return std::borrow::Cow::Borrowed(r);
    }
    std::borrow::Cow::Owned(
        r.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(MAX_AUDIT_REASON)
            .collect(),
    )
}

/// Audit-log the CredSSP/NLA authentication verdict for a connection, emitted once
/// per connection when the exchange resolves. `success` is whether the client's
/// credentials validated; `reason` is a short failure description (only used when
/// `success` is false — auth did not complete). Correlates with the preceding
/// `accept` on the `(src_ip, src_port)` tuple.
pub fn audit_auth(ip: IpAddr, port: u16, success: bool, reason: Option<&str>) {
    if !audit_enabled() {
        return;
    }
    if success {
        tracing::info!(
            target: "macrdp::audit",
            schema_version = AUDIT_SCHEMA_VERSION,
            macrdp_version = env!("CARGO_PKG_VERSION"),
            host = host(),
            event = "auth",
            src_ip = %ip,
            src_port = port,
            outcome = "success",
        );
    } else {
        // "did_not_complete" (not "failure"): an Err is dominated by bad
        // credentials but also covers a client aborting the credential dialog or
        // a rare mid-CredSSP transport error — the `reason` disambiguates.
        tracing::warn!(
            target: "macrdp::audit",
            schema_version = AUDIT_SCHEMA_VERSION,
            macrdp_version = env!("CARGO_PKG_VERSION"),
            host = host(),
            event = "auth",
            src_ip = %ip,
            src_port = port,
            outcome = "did_not_complete",
            reason = %bound_reason(reason),
        );
    }
}

/// Audit-log the client fingerprint for a connection, emitted once per
/// connection when the capability exchange completes (after `auth`). The
/// identity fields come from the client's GCC Client Core Data + General capset
/// and are **informational fingerprinting only** — a client can claim anything.
/// Known signatures (see `docs/audit-log.md`): mstsc = the real Windows build
/// (e.g. 26100 = Win11 24H2) + platform `WINDOWS/WINDOWS_NT`; FreeRDP family =
/// build 2600; Thincast = build 18363 + platform `UNSPECIFIED/UNSPECIFIED`.
/// `client_name` is client-controlled → control-char-stripped + length-bounded
/// (same log-injection defense as the auth `reason`). `platform` is
/// server-formatted (safe).
pub fn audit_fingerprint(
    ip: IpAddr,
    port: u16,
    client_name: &str,
    rdp_version: u32,
    client_build: u32,
    platform: &str,
) {
    if !audit_enabled() {
        return;
    }
    tracing::info!(
        target: "macrdp::audit",
        schema_version = AUDIT_SCHEMA_VERSION,
        macrdp_version = env!("CARGO_PKG_VERSION"),
        host = host(),
        event = "fingerprint",
        src_ip = %ip,
        src_port = port,
        client_name = %bound_reason(Some(client_name)),
        rdp_version = format_args!("{rdp_version:#x}"),
        client_build,
        platform = %platform,
    );
}

// ---------------------------------------------------------------------------
// Single-process ConnectionHandler adapter
// ---------------------------------------------------------------------------

/// `ironrdp_server::ConnectionHandler` adapter wrapping an [`AuthGuardCore`], for
/// the single-process server path. Constructed via [`AuthGuardHandler::from_env`].
pub struct AuthGuardHandler {
    core: AuthGuardCore,
    /// The most recently accepted peer: a fallback for the hooks when the
    /// server reports no address. Not reliable on its own, since preemption
    /// candidates negotiate concurrently.
    last_peer: Option<std::net::SocketAddr>,
    /// Peers whose CredSSP exchange succeeded, until they disconnect.
    authenticated: std::collections::HashSet<std::net::SocketAddr>,
}

/// Bounds `authenticated` against peers that never reach `on_disconnected`.
const MAX_AUTHENTICATED_PEERS: usize = 64;

impl AuthGuardHandler {
    /// Build the boxed handler, or `None` when the guard is disabled (so the
    /// builder gets `None` and the vendored default accept-all path runs).
    /// `local_only`: only local programs can reach the server (see
    /// [`GuardConfig::from_env`]).
    pub fn from_env(local_only: bool) -> Option<Box<dyn ironrdp_server::ConnectionHandler>> {
        AuthGuardCore::from_env(local_only).map(|core| {
            Box::new(Self {
                core,
                last_peer: None,
                authenticated: Default::default(),
            }) as Box<dyn ironrdp_server::ConnectionHandler>
        })
    }
}

impl ironrdp_server::ConnectionHandler for AuthGuardHandler {
    fn on_accept(&mut self, peer: std::net::SocketAddr) -> bool {
        self.last_peer = Some(peer);
        self.authenticated.remove(&peer);
        let now = Instant::now();
        match self.core.decide(now, peer.ip()) {
            Decision::Accept => {
                self.core.add_pending(now, peer);
                audit_accept(peer.ip(), peer.port());
                true
            }
            reject => {
                audit_reject(peer.ip(), reject);
                false
            }
        }
    }

    fn on_authenticated_from(
        &mut self,
        peer: Option<std::net::SocketAddr>,
        success: bool,
        reason: Option<&str>,
    ) {
        // The server reports the address on every path macrdp uses. Without
        // one, the verdict changes no state: the latest accepted peer may be
        // another client (preemption candidates negotiate concurrently), and
        // charging it a strike, or clearing its strikes, would be wrong.
        let Some(peer) = peer else {
            if let Some(last) = self.last_peer {
                audit_auth(last.ip(), last.port(), success, reason);
            }
            return;
        };
        self.core.pending_done(peer);
        if success {
            if self.authenticated.len() >= MAX_AUTHENTICATED_PEERS {
                self.authenticated.clear();
            }
            self.authenticated.insert(peer);
        }
        self.core.record_auth(Instant::now(), peer.ip(), success);
        audit_auth(peer.ip(), peer.port(), success, reason);
    }

    /// The client fingerprint, once per served connection (not on a
    /// reactivation), from the identity the server reports in `ConnectionInfo`.
    fn on_connection_info(&mut self, info: &ironrdp_server::ConnectionInfo) {
        if let Some(peer) = info.peer_addr.or(self.last_peer) {
            audit_fingerprint(
                peer.ip(),
                peer.port(),
                &info.client_name,
                info.client_version.0,
                info.client_build,
                &crate::conn_hooks::client_platform(info),
            );
        }
    }

    fn on_disconnected(
        &mut self,
        peer: std::net::SocketAddr,
        duration: Duration,
        error: Option<&ironrdp_server::ServerError>,
    ) -> ironrdp_server::PostConnectionAction {
        self.core.pending_done(peer);
        let authenticated = self.authenticated.remove(&peer);
        let outcome = classify_outcome(
            error.is_some(),
            authenticated,
            duration,
            self.core.failfast_window(),
        );
        self.core.record_outcome(Instant::now(), peer.ip(), outcome);
        audit_disconnect(peer.ip(), peer.port(), duration, outcome);
        // The guard must never halt the server.
        ironrdp_server::PostConnectionAction::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn test_cfg() -> GuardConfig {
        GuardConfig {
            window: Duration::from_secs(60),
            max_attempts: 10,
            failure_threshold: 5,
            failfast_window: Duration::from_secs(3),
            base_cooldown: Duration::from_secs(30),
            max_cooldown: Duration::from_secs(900),
            max_pending: 0,
            exempt_loopback: true,
        }
    }

    #[test]
    fn classify_outcome_only_counts_fast_errored_connections() {
        let w = Duration::from_secs(3);
        // Fast + errored = the brute-force/scan signature → Failure.
        assert_eq!(
            classify_outcome(true, false, Duration::from_millis(1), w),
            Outcome::Failure
        );
        assert_eq!(
            classify_outcome(true, false, Duration::from_millis(900), w),
            Outcome::Failure
        );
        // Errored but ran past the window = a client that authenticated then hit
        // session trouble (the soak false-lockout case) → Success (resets).
        assert_eq!(
            classify_outcome(true, false, Duration::from_secs(7), w),
            Outcome::Success
        );
        assert_eq!(
            classify_outcome(true, false, Duration::from_millis(3001), w),
            Outcome::Success
        );
        // Clean disconnects never count, short or long.
        assert_eq!(
            classify_outcome(false, false, Duration::from_millis(1), w),
            Outcome::Success
        );
        assert_eq!(
            classify_outcome(false, false, Duration::from_secs(3600), w),
            Outcome::Success
        );
    }

    #[test]
    fn classify_outcome_blames_the_server_after_authentication() {
        let w = Duration::from_secs(3);
        assert_eq!(
            classify_outcome(true, true, Duration::from_millis(400), w),
            Outcome::ServerError
        );
        assert_eq!(
            classify_outcome(true, true, Duration::from_secs(60), w),
            Outcome::ServerError
        );
        // A clean end after authenticating refunds its attempt too (#311).
        assert_eq!(
            classify_outcome(false, true, Duration::from_millis(400), w),
            Outcome::Authenticated
        );
    }

    #[test]
    fn server_errors_neither_lock_out_nor_rate_limit() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(21);
        for k in 0..50 {
            let t = t0 + Duration::from_millis(k * 500);
            assert_eq!(c.decide(t, peer), Decision::Accept, "attempt {k}");
            c.record_outcome(t, peer, Outcome::ServerError);
        }
    }

    #[test]
    fn handler_counts_a_fast_failure_after_auth_as_server_error() {
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::{ConnectionHandler, ServerError, ServerErrorExt};
        let mut handler = AuthGuardHandler {
            core: AuthGuardCore::with_config(test_cfg()),
            last_peer: None,
            authenticated: Default::default(),
        };
        let peer = std::net::SocketAddr::from((Ipv4Addr::new(203, 0, 113, 22), 51000));
        let err = ServerError::reason("client loop", "failure");
        for k in 0..30u16 {
            let peer = std::net::SocketAddr::new(peer.ip(), 51000 + k);
            assert!(handler.on_accept(peer), "attempt {k} rejected");
            handler.on_authenticated_from(Some(peer), true, None);
            handler.on_disconnected(peer, Duration::from_millis(300), Some(&err));
        }
        // Refused logons with the same pattern lock out at the threshold (5),
        // well before the rate limit (10) could reject anything.
        let mut rejected_at = None;
        for k in 0..30u16 {
            let peer = std::net::SocketAddr::new(peer.ip(), 52000 + k);
            if !handler.on_accept(peer) {
                rejected_at = Some(k);
                break;
            }
            handler.on_authenticated_from(Some(peer), false, Some("logon denied"));
            handler.on_disconnected(peer, Duration::from_millis(300), Some(&err));
        }
        assert_eq!(rejected_at, Some(5));
    }

    #[test]
    fn authenticated_reconnects_are_not_rate_limited() {
        // #311: a user reconnecting often (a flaky link, takeovers between
        // devices) used to spend the 10-per-minute budget even though every
        // session authenticated and ended cleanly.
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::ConnectionHandler;
        let mut handler = AuthGuardHandler {
            core: AuthGuardCore::with_config(test_cfg()),
            last_peer: None,
            authenticated: Default::default(),
        };
        let ip = Ipv4Addr::new(203, 0, 113, 23);
        for k in 0..30u16 {
            let peer = std::net::SocketAddr::from((ip, 51000 + k));
            assert!(
                handler.on_accept(peer),
                "authenticated reconnect {k} was rate-limited"
            );
            handler.on_authenticated_from(Some(peer), true, None);
            handler.on_disconnected(peer, Duration::from_secs(20), None);
        }
        // Connections that never authenticate still spend it.
        let mut limited = false;
        for k in 0..30u16 {
            let peer = std::net::SocketAddr::from((ip, 52000 + k));
            if !handler.on_accept(peer) {
                limited = true;
                break;
            }
            handler.on_disconnected(peer, Duration::from_secs(20), None);
        }
        assert!(
            limited,
            "unauthenticated connections were never rate-limited"
        );
    }

    fn lockout_only_handler() -> AuthGuardHandler {
        AuthGuardHandler {
            core: AuthGuardCore::with_config(GuardConfig {
                max_attempts: 0, // rate limit off: only the lockout can reject
                ..test_cfg()
            }),
            last_peer: None,
            authenticated: Default::default(),
        }
    }

    #[test]
    fn unauthenticated_disconnects_do_not_reset_the_lockout() {
        // A brute-forcer used to clear its strikes between guesses with a
        // connection that ended cleanly or slowly without authenticating (a
        // garbage ClientHello, or a stall before NTLM AUTHENTICATE).
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::{ConnectionHandler, ServerError, ServerErrorExt};
        let mut handler = lockout_only_handler();
        let ip = Ipv4Addr::new(203, 0, 113, 30);
        let err = ServerError::reason("accept", "bad ClientHello");
        let mut port = 50000u16;
        let mut next = || {
            port += 1;
            std::net::SocketAddr::from((ip, port))
        };
        for guess in 0..4 {
            let peer = next();
            assert!(handler.on_accept(peer), "guess {guess}");
            handler.on_authenticated_from(Some(peer), false, Some("logon denied"));
            handler.on_disconnected(peer, Duration::from_millis(200), Some(&err));
            // The resets the old heuristic allowed: a clean end, and a slow error.
            let peer = next();
            assert!(handler.on_accept(peer));
            handler.on_disconnected(peer, Duration::from_secs(5), None);
            let peer = next();
            assert!(handler.on_accept(peer));
            handler.on_disconnected(peer, Duration::from_secs(5), Some(&err));
        }
        let peer = next();
        assert!(handler.on_accept(peer));
        handler.on_authenticated_from(Some(peer), false, Some("logon denied"));
        assert!(!handler.on_accept(next()), "the fifth refusal locks out");
    }

    #[test]
    fn the_guard_behind_the_hook_chain_counts_refusals() {
        // The server reports the verdict to the chain with `on_authenticated_from`;
        // the chain must hand that call (and the address) to the guard.
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::ConnectionHandler;
        let mut chain =
            crate::conn_hooks::ConnectionHooks::new(vec![Box::new(lockout_only_handler())]);
        let ip = Ipv4Addr::new(203, 0, 113, 33);
        for k in 0..5u16 {
            let peer = std::net::SocketAddr::from((ip, 43000 + k));
            assert!(chain.on_accept(peer), "attempt {k}");
            chain.on_authenticated_from(Some(peer), false, Some("logon denied"));
        }
        assert!(!chain.on_accept(std::net::SocketAddr::from((ip, 43100))));
    }

    #[test]
    fn a_verdict_without_an_address_changes_no_lockout_state() {
        // It must not land on the latest accepted peer, which may be another client.
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::ConnectionHandler;
        let mut handler = lockout_only_handler();
        let peer = std::net::SocketAddr::from((Ipv4Addr::new(203, 0, 113, 34), 44000));
        for _ in 0..10 {
            assert!(handler.on_accept(peer));
            handler.on_authenticated_from(None, false, Some("logon denied"));
        }
        assert!(handler.on_accept(peer), "no strike without an address");
        assert!(handler.authenticated.is_empty());
    }

    #[test]
    fn refused_preemption_candidates_lock_out_their_own_address() {
        // A candidate negotiating while a session is live never reaches
        // `on_disconnected`, and `last_peer` may be another client's.
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::ConnectionHandler;
        let mut handler = lockout_only_handler();
        let live = std::net::SocketAddr::from((Ipv4Addr::new(203, 0, 113, 31), 40000));
        let attacker = Ipv4Addr::new(203, 0, 113, 32);
        assert!(handler.on_accept(live));
        handler.on_authenticated_from(Some(live), true, None);
        for k in 0..5u16 {
            let cand = std::net::SocketAddr::from((attacker, 41000 + k));
            assert!(handler.on_accept(cand), "candidate {k}");
            // Another connection is accepted before the candidate's verdict.
            assert!(handler.on_accept(std::net::SocketAddr::from((live.ip(), 40001 + k))));
            handler.on_authenticated_from(Some(cand), false, Some("logon denied"));
        }
        assert!(
            !handler.on_accept(std::net::SocketAddr::from((attacker, 42000))),
            "five refused candidates lock the attacker out"
        );
        assert!(
            handler.on_accept(std::net::SocketAddr::from((live.ip(), 40100))),
            "the strikes went to the candidate, not the latest accepted peer"
        );
    }

    #[test]
    fn ipv6_addresses_in_one_64_share_the_lockout() {
        // A host can pick any address in its /64: rotating must not reset the count.
        let mut c = core();
        let t0 = Instant::now();
        let net = |host: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, host));
        for host in 1..=5 {
            assert_eq!(c.decide(t0, net(host)), Decision::Accept);
            c.record_auth(t0, net(host), false);
        }
        assert!(matches!(
            c.decide(t0, net(99)),
            Decision::RejectCooldown { .. }
        ));
        // Another /64 is a different client.
        let other = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 3, 0, 0, 0, 1));
        assert_eq!(c.decide(t0, other), Decision::Accept);
        // ::1 stays loopback (exempt here), not folded into ::/64.
        assert_eq!(
            guard_key(IpAddr::V6(Ipv6Addr::LOCALHOST)),
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        );
    }

    #[test]
    fn loopback_counts_when_not_exempt() {
        // Bound to a LAN address, a loopback connection may be a local tunnel.
        let mut c = AuthGuardCore::with_config(GuardConfig {
            exempt_loopback: false,
            ..test_cfg()
        });
        let t0 = Instant::now();
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        for _ in 0..5 {
            assert_eq!(c.decide(t0, lo), Decision::Accept);
            c.record_auth(t0, lo, false);
        }
        assert!(matches!(c.decide(t0, lo), Decision::RejectCooldown { .. }));
    }

    #[test]
    fn an_address_may_hold_only_a_few_pending_connections() {
        let mut c = AuthGuardCore::with_config(GuardConfig {
            max_pending: 3,
            max_attempts: 0,
            ..test_cfg()
        });
        let t0 = Instant::now();
        let ip = Ipv4Addr::new(203, 0, 113, 40);
        let peer = |port| std::net::SocketAddr::from((ip, port));
        for port in 1..=3 {
            assert_eq!(c.decide(t0, ip.into()), Decision::Accept);
            c.add_pending(t0, peer(port));
        }
        assert_eq!(
            c.decide(t0, ip.into()),
            Decision::RejectPending { pending: 3 }
        );
        // A verdict frees its slot.
        c.pending_done(peer(2));
        assert_eq!(c.decide(t0, ip.into()), Decision::Accept);
        c.add_pending(t0, peer(4));
        assert_eq!(
            c.decide(t0, ip.into()),
            Decision::RejectPending { pending: 3 }
        );
        // A connection past the server's negotiation timeout holds no slot.
        assert_eq!(c.decide(t0 + PENDING_WINDOW, ip.into()), Decision::Accept);
    }

    #[test]
    fn the_handler_frees_a_pending_slot_at_the_verdict() {
        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        use ironrdp_server::ConnectionHandler;
        let mut handler = AuthGuardHandler {
            core: AuthGuardCore::with_config(GuardConfig {
                max_pending: 2,
                max_attempts: 0,
                ..test_cfg()
            }),
            last_peer: None,
            authenticated: Default::default(),
        };
        let ip = Ipv4Addr::new(203, 0, 113, 41);
        let peer = |port| std::net::SocketAddr::from((ip, port));
        assert!(handler.on_accept(peer(1)));
        assert!(handler.on_accept(peer(2)));
        assert!(
            !handler.on_accept(peer(3)),
            "two stalled handshakes fill the cap"
        );
        handler.on_authenticated_from(Some(peer(1)), true, None);
        assert!(handler.on_accept(peer(4)), "a verdict frees a slot");
        handler.on_disconnected(peer(2), Duration::from_millis(5), None);
        assert!(handler.on_accept(peer(5)), "so does a disconnect");
    }

    #[test]
    fn reconnecting_client_with_session_errors_is_not_locked_out() {
        // Regression for the 2026-07-01 soak: a legit client whose sessions
        // establish then error at ~7s must NOT accrue toward a lockout.
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(20);
        let w = c.failfast_window();
        for k in 0..20 {
            let dur = Duration::from_secs(7); // errored after authenticating
            c.record_outcome(
                t0 + Duration::from_secs(k * 10),
                peer,
                classify_outcome(true, false, dur, w),
            );
            assert_eq!(
                c.decide(t0 + Duration::from_secs(k * 10 + 1), peer),
                Decision::Accept,
                "iteration {k}: a reconnecting client must stay accepted"
            );
        }
    }

    fn core() -> AuthGuardCore {
        AuthGuardCore::with_config(test_cfg())
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, n))
    }

    #[test]
    fn rate_limit_trips_at_cap_then_recovers_after_window() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(1);
        // First 10 attempts accepted.
        for i in 0..10 {
            assert_eq!(
                c.decide(t0 + Duration::from_secs(i), peer),
                Decision::Accept,
                "attempt {i} should be accepted"
            );
        }
        // 11th within the window is rate-limited.
        assert_eq!(
            c.decide(t0 + Duration::from_secs(10), peer),
            Decision::RejectRateLimit {
                window_attempts: 10
            }
        );
        // After the window has fully elapsed, accepted again.
        assert_eq!(
            c.decide(t0 + Duration::from_secs(61), peer),
            Decision::Accept
        );
    }

    #[test]
    fn rejected_attempt_not_counted_in_window() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(2);
        // 10 accepts spread 1s apart (t0..t0+9) so timestamps age out one at a time.
        for i in 0..10 {
            assert_eq!(
                c.decide(t0 + Duration::from_secs(i), peer),
                Decision::Accept
            );
        }
        // Several rejects at t0+9 — if any of these pushed a timestamp the window
        // would hold 11+ entries and the recovery check below would still reject.
        for _ in 0..5 {
            assert!(matches!(
                c.decide(t0 + Duration::from_secs(9), peer),
                Decision::RejectRateLimit { .. }
            ));
        }
        // At t0+61 only the t0 attempt has aged out (t0 < t0+1), freeing exactly
        // ONE slot → exactly one accept, then reject again. This only holds if the
        // rejects above were NOT counted.
        assert_eq!(
            c.decide(t0 + Duration::from_secs(61), peer),
            Decision::Accept
        );
        assert!(matches!(
            c.decide(t0 + Duration::from_secs(61), peer),
            Decision::RejectRateLimit { .. }
        ));
    }

    #[test]
    fn cooldown_escalates_and_auto_expires() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(3);
        // 5 consecutive failures → first lockout (base = 30s).
        for _ in 0..5 {
            c.record_auth(t0, peer, false);
        }
        match c.decide(t0, peer) {
            Decision::RejectCooldown { retry_after } => {
                assert_eq!(retry_after, Duration::from_secs(30));
            }
            other => panic!("expected cooldown, got {other:?}"),
        }
        // One more failure → escalate to 60s (measured from the new failure time).
        c.record_auth(t0, peer, false);
        match c.decide(t0, peer) {
            Decision::RejectCooldown { retry_after } => {
                assert_eq!(retry_after, Duration::from_secs(60));
            }
            other => panic!("expected escalated cooldown, got {other:?}"),
        }
        // After it expires, accepted again.
        assert_eq!(
            c.decide(t0 + Duration::from_secs(61), peer),
            Decision::Accept
        );
    }

    #[test]
    fn cooldown_is_capped() {
        // 5 + 20 extra failures would be base << 20 ≈ 30s * 1M, far over the cap.
        let dur = escalated_cooldown(25, 5, Duration::from_secs(30), Duration::from_secs(900));
        assert_eq!(dur, Duration::from_secs(900));
    }

    #[test]
    fn success_resets_failures() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(4);
        // 4 failures (below threshold), then a success.
        for _ in 0..4 {
            c.record_auth(t0, peer, false);
        }
        c.record_auth(t0, peer, true);
        // 4 more failures still below threshold → no lockout.
        for _ in 0..4 {
            c.record_auth(t0, peer, false);
        }
        assert_eq!(c.decide(t0, peer), Decision::Accept);
    }

    #[test]
    fn benign_single_error_then_success_never_locks() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(5);
        // The documented mstsc pattern: one broken-pipe failure, then a clean
        // session, repeated many times. Must never reach lockout.
        for k in 0..50 {
            let t = t0 + Duration::from_secs(k * 20);
            c.record_auth(t, peer, false);
            c.record_auth(t + Duration::from_secs(1), peer, true);
            assert_eq!(
                c.decide(t + Duration::from_secs(2), peer),
                Decision::Accept,
                "iteration {k} must stay accepted"
            );
        }
    }

    #[test]
    fn loopback_is_exempt_and_untracked() {
        let mut c = core();
        let t0 = Instant::now();
        for lo in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            // IPv4-mapped loopback.
            IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
        ] {
            for _ in 0..100 {
                c.record_auth(t0, lo, false);
            }
            for _ in 0..100 {
                assert_eq!(c.decide(t0, lo), Decision::Accept);
            }
            assert!(!c.tracks(lo), "loopback must never be tracked: {lo}");
        }
    }

    #[test]
    fn ipv4_mapped_keys_to_v4() {
        let mut c = core();
        let t0 = Instant::now();
        let v4 = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
        let mapped = IpAddr::V6(Ipv4Addr::new(198, 51, 100, 7).to_ipv6_mapped());
        // Failures recorded under the mapped form must count toward the V4 key.
        for _ in 0..5 {
            c.record_auth(t0, mapped, false);
        }
        assert!(matches!(c.decide(t0, v4), Decision::RejectCooldown { .. }));
    }

    #[test]
    fn stale_entries_are_evicted() {
        let mut c = core();
        let t0 = Instant::now();
        let peer = ip(6);
        assert_eq!(c.decide(t0, peer), Decision::Accept);
        assert!(c.tracks(peer));
        // Decide for a different IP well after the window → the first entry is
        // now idle (attempt aged out, no failures, no cooldown) and evicted.
        let _ = c.decide(t0 + Duration::from_secs(120), ip(7));
        assert!(!c.tracks(peer), "idle entry should have been evicted");
    }

    #[test]
    fn disabled_lockout_threshold_zero() {
        let mut cfg = test_cfg();
        cfg.failure_threshold = 0;
        let mut c = AuthGuardCore::with_config(cfg);
        let t0 = Instant::now();
        let peer = ip(8);
        for _ in 0..50 {
            c.record_auth(t0, peer, false);
        }
        assert_eq!(c.decide(t0, peer), Decision::Accept);
    }

    #[test]
    fn disabled_rate_limit_max_zero() {
        let mut cfg = test_cfg();
        cfg.max_attempts = 0;
        let mut c = AuthGuardCore::with_config(cfg);
        let t0 = Instant::now();
        let peer = ip(9);
        for _ in 0..1000 {
            assert_eq!(c.decide(t0, peer), Decision::Accept);
        }
    }

    #[test]
    fn bound_reason_caps_and_defaults() {
        assert_eq!(bound_reason(None), "unknown");
        assert_eq!(bound_reason(Some("logon denied")), "logon denied");
        // Over-long ASCII truncates to the cap.
        let long = "x".repeat(500);
        assert_eq!(bound_reason(Some(&long)).chars().count(), MAX_AUDIT_REASON);
        // Truncation lands on a char boundary (multi-byte input, no panic).
        let multibyte = "é".repeat(500);
        assert_eq!(
            bound_reason(Some(&multibyte)).chars().count(),
            MAX_AUDIT_REASON
        );
    }

    #[test]
    fn bound_reason_length_boundary() {
        // Exactly at the cap: unchanged, still MAX chars.
        let at = "a".repeat(MAX_AUDIT_REASON);
        assert_eq!(bound_reason(Some(&at)), at.as_str());
        // One over: truncated to the cap.
        let over = "a".repeat(MAX_AUDIT_REASON + 1);
        assert_eq!(bound_reason(Some(&over)).chars().count(), MAX_AUDIT_REASON);
        // A control char past the cap is truncated away; the output has none, and
        // truncation never panics on a char boundary.
        let mut long = "a".repeat(MAX_AUDIT_REASON + 50);
        long.push('\n');
        let out = bound_reason(Some(&long));
        assert_eq!(out.chars().count(), MAX_AUDIT_REASON);
        assert!(!out.chars().any(|c| c.is_control()));
    }

    #[test]
    fn bound_reason_strips_control_chars_log_injection() {
        // A newline/CR/tab in the (untrusted) error string must not survive into
        // the log — otherwise it could forge/split an audit line in the logfmt
        // sink. Each control char becomes a space; the field stays single-line.
        assert_eq!(
            bound_reason(Some("logon denied\n2026 INFO forged event=\"auth\"")),
            "logon denied 2026 INFO forged event=\"auth\""
        );
        assert_eq!(bound_reason(Some("a\r\n\tb")), "a   b");
        // ANSI ESC (0x1b) is a control char → neutralized.
        assert_eq!(bound_reason(Some("x\u{1b}[31mred")), "x [31mred");
        // The sanitized result contains no control characters at all.
        let cleaned = bound_reason(Some("m\u{0}i\u{7}x\u{1b}ed\nline"));
        assert!(!cleaned.chars().any(|c| c.is_control()));
    }

    /// Held by the tests that capture audit events with a scoped subscriber and
    /// by the tests that emit them without one. tracing caches each callsite's
    /// enabled state process-wide, and an emitter registering a callsite on
    /// another thread while a capture is running can leave it cached as disabled
    /// for the capture (about 1 run in 40 lost the `success` event).
    static AUDIT_EVENTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A cloneable `MakeWriter` that captures emitted log lines into a shared
    /// buffer, so we can assert the auth audit event's fields.
    #[derive(Clone, Default)]
    struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedBuf {
        type Writer = SharedBuf;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn on_authenticated_emits_auth_audit_event() {
        use ironrdp_server::ConnectionHandler;

        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_ansi(false)
            .finish();

        let peer = std::net::SocketAddr::from((Ipv4Addr::new(203, 0, 113, 5), 51000));
        tracing::subscriber::with_default(subscriber, || {
            let mut handler = AuthGuardHandler {
                core: AuthGuardCore::with_config(test_cfg()),
                last_peer: None,
                authenticated: Default::default(),
            };
            // on_accept stashes the peer for on_authenticated to correlate.
            assert!(handler.on_accept(peer));
            handler.on_authenticated_from(None, true, None);
            handler.on_authenticated_from(None, false, Some("logon denied"));
        });

        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        // Success event, correlated to the accepted peer.
        assert!(out.contains("event=\"auth\""), "no auth event:\n{out}");
        assert!(out.contains("outcome=\"success\""), "{out}");
        assert!(out.contains("src_ip=203.0.113.5"), "{out}");
        assert!(out.contains("src_port=51000"), "{out}");
        // Failure event carries the (bounded) reason.
        assert!(out.contains("outcome=\"did_not_complete\""), "{out}");
        assert!(out.contains("reason=logon denied"), "{out}");
    }

    #[test]
    fn on_connection_info_emits_fingerprint_event() {
        use ironrdp_server::ConnectionHandler;

        let _audit = AUDIT_EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        let buf = SharedBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_ansi(false)
            .finish();

        let peer = std::net::SocketAddr::from((Ipv4Addr::new(203, 0, 113, 5), 51000));
        tracing::subscriber::with_default(subscriber, || {
            let mut handler = AuthGuardHandler {
                core: AuthGuardCore::with_config(test_cfg()),
                last_peer: None,
                authenticated: Default::default(),
            };
            assert!(handler.on_accept(peer));
            // A hostile client name with a control char (log-injection attempt)
            // must come out stripped.
            let mut info = ironrdp_server::ConnectionInfo::new(
                0x0409,
                ironrdp_pdu::gcc::KeyboardType::IBM_ENHANCED,
                String::new(),
            );
            info.client_name = "GENMACWIN\nevil".to_owned();
            info.client_version = ironrdp_pdu::gcc::RdpVersion(0x80011);
            info.client_build = 26100;
            info.client_general_capabilities = Some(crate::conn_hooks::tests_support::general(
                ironrdp_pdu::rdp::capability_sets::MajorPlatformType::WINDOWS,
            ));
            handler.on_connection_info(&info);
        });

        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(
            out.contains("event=\"fingerprint\""),
            "no fingerprint event:\n{out}"
        );
        assert!(out.contains("src_ip=203.0.113.5"), "{out}");
        assert!(out.contains("client_build=26100"), "{out}");
        assert!(out.contains("rdp_version=0x80011"), "{out}");
        assert!(
            out.contains("platform=MajorPlatformType(0x01-WINDOWS)"),
            "{out}"
        );
        // Control char stripped, name still present.
        assert!(
            out.contains("GENMACWIN evil"),
            "control char not stripped:\n{out}"
        );
        assert!(
            !out.contains("GENMACWIN\nevil"),
            "raw control char leaked:\n{out}"
        );
    }

    #[test]
    fn on_authenticated_without_accept_does_not_panic() {
        use ironrdp_server::ConnectionHandler;
        let mut handler = AuthGuardHandler {
            core: AuthGuardCore::with_config(test_cfg()),
            last_peer: None,
            authenticated: Default::default(),
        };
        // No preceding on_accept → last_peer is None; must be a graceful no-op.
        handler.on_authenticated_from(None, true, None);
        handler.on_authenticated_from(None, false, Some("x"));
    }
}
