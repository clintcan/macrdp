//! A cap on refused logons arriving through the relay socket
//! (`--relay-socket`), counted across every client address.
//!
//! The login lockout ([`crate::auth_guard`]) counts per address, and a relayed
//! connection's address is whatever the relay's PROXY header says. A relay that
//! passed on a dishonest address (one compromised, or fed by something that
//! is) could give every password guess a fresh address and never reach a
//! lockout. This cap doesn't depend on the addresses: once
//! `MACRDP_RELAY_MAX_FAILURES` relayed logons have been refused within
//! `MACRDP_RELAY_FAILURE_WINDOW_SECS`, new relayed connections are closed until
//! the oldest refusal falls out of the window. Direct TCP connections are not
//! affected, and neither are sessions already connected.
//!
//! The trade-off: while the cap holds, an honest client can't connect through
//! the relay either, so guessing through the relay costs everyone using it
//! some availability rather than costing nothing.
//!
//! [`RelayLimit`] is shared by the relay socket, which asks it to admit each
//! relayed connection, and [`RelayLimitHook`], which reports the login verdict
//! and the end of each connection. Only relayed connections are tracked, by
//! the address the server knows them by, and two live relayed connections
//! never share one: the second is closed, so each verdict belongs to exactly
//! one connection.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ironrdp_server::{ConnectionHandler, PostConnectionAction, ServerError};
use tracing::warn;

/// Relayed connections tracked at once, at most; more are closed. Entries
/// leave at disconnect, or after [`UNANSWERED_EXPIRY`] without a verdict.
const MAX_TRACKED: usize = 1024;

/// A relayed connection that got no login verdict within this was rejected
/// before negotiating (by the login lockout, say), and the server reports no
/// disconnect for it. Forgotten after this so it can't fill the table.
const UNANSWERED_EXPIRY: Duration = Duration::from_secs(10 * 60);

/// Why a relayed connection was closed instead of served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Too many relayed logons were refused within the window.
    Capped,
    /// A live relayed connection already has this client address.
    Duplicate,
    /// Too many relayed connections are being tracked.
    Full,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::Capped => "too many refused logons through the relay recently",
            Refusal::Duplicate => "another relayed connection has the same client address",
            Refusal::Full => "too many relayed connections tracked",
        })
    }
}

struct Tracked {
    admitted: Instant,
    verdict: bool,
}

/// The decisions, with time passed in so tests can step through it.
pub struct RelayLimitCore {
    max_failures: usize,
    window: Duration,
    failures: VecDeque<Instant>,
    live: HashMap<SocketAddr, Tracked>,
    /// Whether the cap has been reported since it last opened, so a held cap
    /// logs once rather than per closed connection.
    reported: bool,
}

impl RelayLimitCore {
    /// `max_failures == 0` turns the cap off; connections are still tracked
    /// (and duplicates closed), which costs nothing that matters.
    pub fn new(max_failures: usize, window: Duration) -> Self {
        Self {
            max_failures,
            window,
            failures: VecDeque::new(),
            live: HashMap::new(),
            reported: false,
        }
    }

    fn prune(&mut self, now: Instant) {
        while self
            .failures
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.window)
        {
            self.failures.pop_front();
        }
        self.live
            .retain(|_, t| t.verdict || now.duration_since(t.admitted) < UNANSWERED_EXPIRY);
    }

    fn capped(&self) -> bool {
        self.max_failures > 0 && self.failures.len() >= self.max_failures
    }

    /// Whether to serve a relayed connection from `client`; if so, it is
    /// tracked until it disconnects.
    pub fn admit(&mut self, now: Instant, client: SocketAddr) -> Result<(), Refusal> {
        self.prune(now);
        if self.capped() {
            return Err(Refusal::Capped);
        }
        self.reported = false;
        if self.live.contains_key(&client) {
            return Err(Refusal::Duplicate);
        }
        if self.live.len() >= MAX_TRACKED {
            return Err(Refusal::Full);
        }
        self.live.insert(
            client,
            Tracked {
                admitted: now,
                verdict: false,
            },
        );
        Ok(())
    }

    /// Takes back an admission whose connection never reached the server.
    pub fn withdraw(&mut self, client: SocketAddr) {
        self.live.remove(&client);
    }

    /// The login verdict for `peer`. Counted only for a tracked (relayed)
    /// connection, and only its first verdict. Returns true when this refusal
    /// closed the cap.
    pub fn verdict(&mut self, now: Instant, peer: SocketAddr, success: bool) -> bool {
        let Some(tracked) = self.live.get_mut(&peer) else {
            return false;
        };
        if tracked.verdict {
            return false;
        }
        tracked.verdict = true;
        if success {
            return false;
        }
        self.prune(now);
        let was_capped = self.capped();
        self.failures.push_back(now);
        !was_capped && self.capped()
    }

    /// `peer`'s connection ended.
    pub fn disconnected(&mut self, peer: SocketAddr) {
        self.live.remove(&peer);
    }

    /// Whether a refusal for being capped should be logged (once per closing).
    fn report_cap(&mut self) -> bool {
        !std::mem::replace(&mut self.reported, true)
    }
}

/// Shared between the relay socket and [`RelayLimitHook`].
pub struct RelayLimit {
    core: Mutex<RelayLimitCore>,
}

impl RelayLimit {
    pub fn from_env() -> Arc<Self> {
        let max = env_u64("MACRDP_RELAY_MAX_FAILURES", 20) as usize;
        let window = Duration::from_secs(env_u64("MACRDP_RELAY_FAILURE_WINDOW_SECS", 3600).max(1));
        Arc::new(Self::new(RelayLimitCore::new(max, window)))
    }

    #[cfg(test)]
    pub fn for_tests(max_failures: usize) -> Self {
        Self::new(RelayLimitCore::new(max_failures, Duration::from_secs(3600)))
    }

    fn new(core: RelayLimitCore) -> Self {
        Self {
            core: Mutex::new(core),
        }
    }

    fn core(&self) -> std::sync::MutexGuard<'_, RelayLimitCore> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// See [`RelayLimitCore::admit`]; logs the refusal.
    pub fn admit(&self, client: SocketAddr) -> bool {
        let mut core = self.core();
        match core.admit(Instant::now(), client) {
            Ok(()) => true,
            Err(Refusal::Capped) => {
                if core.report_cap() {
                    warn!(
                        "relay socket: closing relayed connections, {} refused logons through the relay \
                         within {:?} (MACRDP_RELAY_MAX_FAILURES); direct connections are unaffected",
                        core.max_failures, core.window
                    );
                }
                false
            }
            Err(refusal) => {
                warn!(%client, %refusal, "relay socket: closed a relayed connection");
                false
            }
        }
    }

    pub fn withdraw(&self, client: SocketAddr) {
        self.core().withdraw(client);
    }
}

/// Reports login verdicts and disconnects to the shared [`RelayLimit`].
pub struct RelayLimitHook(pub Arc<RelayLimit>);

impl ConnectionHandler for RelayLimitHook {
    fn on_authenticated_from(
        &mut self,
        peer: Option<SocketAddr>,
        success: bool,
        _reason: Option<&str>,
    ) {
        let Some(peer) = peer else { return };
        let mut core = self.0.core();
        if core.verdict(Instant::now(), peer, success) {
            core.reported = true;
            warn!(
                "relay socket: {} logons through the relay were refused within {:?}; closing new \
                 relayed connections until the oldest refusal is that old (MACRDP_RELAY_MAX_FAILURES). \
                 Direct connections are unaffected",
                core.max_failures, core.window
            );
        }
    }

    fn on_disconnected(
        &mut self,
        peer: SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.core().disconnected(peer);
        PostConnectionAction::Continue
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn addr(n: u8, port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(198, 51, 100, n), port))
    }

    const HOUR: Duration = Duration::from_secs(3600);

    /// A relay inventing a new address per guess still hits the cap.
    #[test]
    fn refusals_from_ever_new_addresses_reach_the_cap() {
        let mut core = RelayLimitCore::new(3, HOUR);
        let t0 = Instant::now();
        for n in 0..3u8 {
            let client = addr(n, 50_000);
            assert_eq!(core.admit(t0, client), Ok(()));
            let closed = core.verdict(t0, client, false);
            assert_eq!(closed, n == 2, "the third refusal closes the cap");
            core.disconnected(client);
        }
        assert_eq!(core.admit(t0, addr(9, 1)), Err(Refusal::Capped));
        // It opens once the oldest refusal has left the window.
        assert_eq!(core.admit(t0 + HOUR, addr(9, 1)), Ok(()));
    }

    #[test]
    fn accepted_logons_and_unrelayed_peers_are_not_counted() {
        let mut core = RelayLimitCore::new(1, HOUR);
        let t0 = Instant::now();
        let ok = addr(1, 1);
        core.admit(t0, ok).unwrap();
        assert!(!core.verdict(t0, ok, true));
        // A refusal for an address the relay never admitted is a TCP client's.
        assert!(!core.verdict(t0, addr(2, 2), false));
        assert_eq!(core.admit(t0, addr(3, 3)), Ok(()));
    }

    /// Each connection's verdict counts once, and a second live connection
    /// can't claim the same address to have its refusal go uncounted.
    #[test]
    fn one_verdict_per_connection_and_no_shared_addresses() {
        let mut core = RelayLimitCore::new(2, HOUR);
        let t0 = Instant::now();
        let client = addr(1, 1);
        core.admit(t0, client).unwrap();
        assert_eq!(core.admit(t0, client), Err(Refusal::Duplicate));
        core.verdict(t0, client, false);
        core.verdict(t0, client, false);
        assert_eq!(core.failures.len(), 1);
        core.disconnected(client);
        assert_eq!(core.admit(t0, client), Ok(()));
    }

    #[test]
    fn a_connection_with_no_verdict_or_disconnect_is_forgotten() {
        let mut core = RelayLimitCore::new(1, HOUR);
        let t0 = Instant::now();
        let client = addr(1, 1);
        core.admit(t0, client).unwrap();
        assert_eq!(core.admit(t0, client), Err(Refusal::Duplicate));
        assert_eq!(core.admit(t0 + UNANSWERED_EXPIRY, client), Ok(()));
    }

    #[test]
    fn a_full_table_closes_new_connections() {
        let mut core = RelayLimitCore::new(0, HOUR);
        let t0 = Instant::now();
        for i in 0..MAX_TRACKED {
            core.admit(t0, addr((i / 60_000) as u8, (i % 60_000) as u16 + 1))
                .unwrap();
        }
        assert_eq!(core.admit(t0, addr(250, 1)), Err(Refusal::Full));
    }

    #[test]
    fn zero_turns_the_cap_off() {
        let mut core = RelayLimitCore::new(0, HOUR);
        let t0 = Instant::now();
        for n in 0..50u8 {
            let client = addr(n, 1);
            core.admit(t0, client).unwrap();
            assert!(!core.verdict(t0, client, false));
            core.disconnected(client);
        }
    }

    #[test]
    fn the_hook_reports_verdicts_and_disconnects() {
        let limit = Arc::new(RelayLimit::new(RelayLimitCore::new(1, HOUR)));
        let mut hook = RelayLimitHook(Arc::clone(&limit));
        let client = addr(1, 1);
        assert!(limit.admit(client));
        hook.on_authenticated_from(Some(client), false, Some("bad password"));
        hook.on_disconnected(client, Duration::from_secs(1), None);
        assert!(!limit.admit(addr(2, 2)), "capped after one refusal");
    }
}
