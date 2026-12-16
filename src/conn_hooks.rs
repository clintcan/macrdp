//! The server takes one [`ConnectionHandler`]; macrdp has several independent ones
//! (the auth guard, `--lock-on-disconnect`'s activity record, the keyboard-layout
//! and desktop-scale publishers, and with `--stats-endpoint` the session-stats reset). [`ConnectionHooks`]
//! runs them as one.
//!
//! Composing beats wrapping: a wrapper must forward every hook by hand, and a hook
//! it doesn't forward is silently swallowed by the trait's default no-op. That's a
//! real hazard here, since upstream adds hooks (`on_connection_info` arrived at the
//! e258f6a0 pin bump). This is the one place a new hook needs adding.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_server::{ConnectionHandler, ConnectionInfo, PostConnectionAction, ServerError};

use std::sync::Arc;

use crate::input::SharedKeyboardLayout;
use crate::stats::SessionStats;

/// Several handlers run in order, as one.
pub struct ConnectionHooks(Vec<Box<dyn ConnectionHandler>>);

impl ConnectionHooks {
    pub fn new(hooks: Vec<Box<dyn ConnectionHandler>>) -> Self {
        Self(hooks)
    }
}

impl ConnectionHandler for ConnectionHooks {
    /// Stops at the first rejection, so a later hook never sees a connection an
    /// earlier one refused (put the auth guard first).
    fn on_accept(&mut self, peer: SocketAddr) -> bool {
        self.0.iter_mut().all(|h| h.on_accept(peer))
    }

    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        for h in &mut self.0 {
            h.on_connection_info(info);
        }
    }

    /// Every hook runs; the server stops if any asks it to.
    fn on_disconnected(
        &mut self,
        peer: SocketAddr,
        duration: Duration,
        error: Option<&ServerError>,
    ) -> PostConnectionAction {
        let mut action = PostConnectionAction::Continue;
        for h in &mut self.0 {
            if h.on_disconnected(peer, duration, error) == PostConnectionAction::Stop {
                action = PostConnectionAction::Stop;
            }
        }
        action
    }

    /// The server reports the CredSSP outcome through this method; a hook
    /// that implements only `on_authenticated` still gets it, through the
    /// trait's default. Forwarding `on_authenticated` here instead would drop
    /// the address the auth guard keys its lockout by.
    fn on_authenticated_from(
        &mut self,
        peer: Option<SocketAddr>,
        success: bool,
        reason: Option<&str>,
    ) {
        for h in &mut self.0 {
            h.on_authenticated_from(peer, success, reason);
        }
    }
}

/// The client's platform from its General capability set, formatted as the
/// fingerprint log and the audit event have always shown it
/// (`MajorPlatformType(0x06-OSX)/MinorPlatformType(0x00-UNSPECIFIED)`), or
/// `unknown` when the client sent none.
pub fn client_platform(info: &ConnectionInfo) -> String {
    info.client_general_capabilities.as_ref().map_or_else(
        || "unknown".to_owned(),
        |g| format!("{:?}/{:?}", g.major_platform_type, g.minor_platform_type),
    )
}

/// Logs which client connected, once per connection (not on a reactivation):
/// the name, RDP version and build from its GCC Client Core Data and the platform
/// from its General capability set. Informational: a client can claim anything.
/// mstsc sends the real Windows build; FreeRDP hardcodes build 2600.
pub struct FingerprintLogHook;

impl ConnectionHandler for FingerprintLogHook {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        tracing::info!(
            client_name = %info.client_name,
            rdp_version = format_args!("{:#x}", info.client_version.0),
            client_build = info.client_build,
            platform = %client_platform(info),
            "client fingerprint"
        );
    }
}

/// Asks the input handler to reset its per-connection state (held modifiers and
/// buttons) once per served connection. The server calls `on_connection_info`
/// once per connection, after validation and before the session loop, and not
/// on a Deactivation-Reactivation or for a preemption candidate that loses. See
/// `input::modifier_reset_handle` for why the display `updates()` path and
/// `on_accept` are the wrong places.
pub struct InputResetHook(pub Arc<AtomicBool>);

impl ConnectionHandler for InputResetHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Releases the keys, buttons and modifiers a connection left pressed on the
/// Mac, when it ends. A dropped link or a killed client sends no key-up, so
/// without this a held key stays down on the Mac, for the local user too,
/// until the same key is pressed again. Windows, as an RDP server, also
/// releases held keys when the connection drops. `InputResetHook` releases
/// the same state again on the next connection.
pub struct InputReleaseHook(pub crate::input::InputRelease);

impl ConnectionHandler for InputReleaseHook {
    fn on_disconnected(
        &mut self,
        _peer: SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.release_all("connection ended");
        PostConnectionAction::Continue
    }
}

/// Clears `CaptureDisplay::suppress_next_adopt` once per served connection.
/// The capture loop arms that flag right before a reactivation it triggers, and
/// `request_initial_size` consumes it. If the client disconnects after the flag
/// is armed but before that reactivation reaches Confirm Active, the flag would
/// otherwise survive into the next connection, which would then skip both the
/// stale-resize cleanup and the adopt of its own size. The server calls
/// `on_connection_info` in `client_accepted`, before `request_initial_size`,
/// and not on a reactivation, so this never clears a flag armed for the live
/// session.
pub struct AdoptResetHook(pub Arc<AtomicBool>);

impl ConnectionHandler for AdoptResetHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        if self.0.swap(false, Ordering::Relaxed) {
            tracing::debug!("cleared a reactivation flag left by the previous connection");
        }
    }
}

/// Publishes the client's keyboard-layout id (KLID, from its GCC Client Core Data)
/// and whether the client runs on macOS, so the input handler can auto-select a
/// matching non-US layout when `--keyboard-layout` isn't given. Both come from
/// `on_connection_info`, once per served connection and not on a reactivation.
pub struct KeyboardLayoutHook(pub SharedKeyboardLayout);

/// Whether the client's General capability set says macOS.
fn is_mac_client(info: &ConnectionInfo) -> bool {
    info.client_general_capabilities
        .as_ref()
        .is_some_and(|g| g.major_platform_type == MajorPlatformType::OSX)
}

/// Whether the client's General capability set says Windows.
fn is_windows_client(info: &ConnectionInfo) -> bool {
    info.client_general_capabilities
        .as_ref()
        .is_some_and(|g| g.major_platform_type == MajorPlatformType::WINDOWS)
}

/// First Windows 11 24H2 build whose built-in `mstsc.exe` reports zero QoE
/// decode+render time after the first frame while presenting normally (same
/// signature as Windows App on Windows, #269), even though it still advertises
/// EGFX up to V10.6 only.
const WIN11_24H2_BUILD: u32 = 26100;

/// Publishes whether the connecting client is known to report zero QoE
/// decode+render time while presenting normally (Windows 11 24H2+ `mstsc`),
/// so the EGFX blank-recovery detector disarms for that connection instead of
/// dropping a working session.
pub struct ZeroQoeClientHook(pub Arc<AtomicBool>);

impl ConnectionHandler for ZeroQoeClientHook {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        let zero_qoe = is_windows_client(info) && info.client_build >= WIN11_24H2_BUILD;
        self.0.store(zero_qoe, Ordering::Relaxed);
    }
}

impl ConnectionHandler for KeyboardLayoutHook {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        self.0
            .mac_client
            .store(is_mac_client(info), Ordering::Relaxed);
        self.0.klid.store(info.keyboard_layout, Ordering::Relaxed);
        tracing::debug!(
            klid = info.keyboard_layout,
            "client keyboard layout announced"
        );
    }
}

/// With `--virtual-display-hidpi=auto`, publishes the client's desktop scale
/// factor (percent, from its GCC Client Core Data; 0 when it sent none or an
/// invalid pair) so the virtual display can pick the UI scale for this
/// connection. The server reports it on the initial accept only, so a
/// reactivation never overwrites a newer scale the client announced
/// mid-session in a monitor layout (`HidpiPolicy::observe_client_scale` writes
/// the same cell).
pub struct DesktopScaleHook(pub Arc<AtomicU32>);

impl ConnectionHandler for DesktopScaleHook {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        let scale = info.desktop_scale_factor.unwrap_or(0);
        self.0.store(scale, Ordering::Relaxed);
        tracing::debug!(scale, "client desktop scale factor announced");
    }
}

/// With `--multi-monitor`, records the monitor layout the connection adopted
/// (`ConnectionInfo::monitor_layout`, from acceptor divergence 8), or `None`
/// for a single-monitor client, for the display to serve each monitor. Runs at
/// `client_accepted`, before the display's `updates()`.
pub struct MonitorLayoutHook(pub crate::multi_monitor::SessionLayout);

impl ConnectionHandler for MonitorLayoutHook {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        let layout = info
            .monitor_layout
            .as_deref()
            .and_then(crate::monitor_layout::Layout::from_client);
        match &layout {
            Some(l) => tracing::info!(
                monitors = l.monitors().len(),
                desktop = ?l.desktop(),
                layout = ?info.monitor_layout,
                "multi-monitor: the client's monitor layout was adopted"
            ),
            None if info.client_monitors.len() > 1 => tracing::info!(
                monitors = ?info.client_monitors,
                "multi-monitor: the client sent several monitors, but not a layout we can serve; one monitor"
            ),
            None => {}
        }
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = layout;
    }
}

/// With `--stats-endpoint`, clears the per-session stats when a connection ends,
/// so the endpoint reports `connected:false` instead of the last session's numbers.
/// Connections are served one at a time, and a preempting client is served only
/// after the session it replaced has reported its disconnect, so this never clears
/// a live session.
pub struct StatsHook(pub Arc<SessionStats>);

impl ConnectionHandler for StatsHook {
    fn on_disconnected(
        &mut self,
        _peer: SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.session_ended();
        PostConnectionAction::Continue
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use super::*;

    /// Counts the hooks it sees; accepts unless told otherwise.
    struct Probe {
        accept: bool,
        stop: bool,
        calls: Arc<AtomicUsize>,
    }

    impl ConnectionHandler for Probe {
        fn on_accept(&mut self, _peer: SocketAddr) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.accept
        }

        fn on_connection_info(&mut self, _info: &ConnectionInfo) {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }

        fn on_disconnected(
            &mut self,
            _peer: SocketAddr,
            _duration: Duration,
            _error: Option<&ServerError>,
        ) -> PostConnectionAction {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.stop {
                PostConnectionAction::Stop
            } else {
                PostConnectionAction::Continue
            }
        }

        fn on_authenticated(&mut self, _success: bool, _reason: Option<&str>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn probe(accept: bool, stop: bool) -> (Box<dyn ConnectionHandler>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Box::new(Probe {
                accept,
                stop,
                calls: calls.clone(),
            }),
            calls,
        )
    }

    fn info(klid: u32) -> ConnectionInfo {
        ConnectionInfo::new(
            klid,
            ironrdp_pdu::gcc::KeyboardType::IBM_ENHANCED,
            String::new(),
        )
    }

    const PEER: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(
        std::net::Ipv4Addr::new(203, 0, 113, 5),
        51000,
    ));

    #[test]
    fn the_adopt_reset_hook_clears_a_flag_left_by_the_previous_connection() {
        let flag = Arc::new(AtomicBool::new(true));
        let mut hooks = ConnectionHooks::new(vec![Box::new(AdoptResetHook(Arc::clone(&flag)))]);
        hooks.on_connection_info(&info(0x0409));
        assert!(!flag.load(Ordering::Relaxed));
    }

    #[test]
    fn the_stats_hook_reports_a_disconnect() {
        let stats = Arc::new(SessionStats::default());
        stats.connected.store(true, Ordering::Relaxed);
        stats.frames_sent.store(900, Ordering::Relaxed);
        let mut hooks = ConnectionHooks::new(vec![Box::new(StatsHook(Arc::clone(&stats)))]);
        assert_eq!(
            hooks.on_disconnected(PEER, Duration::from_secs(1), None),
            PostConnectionAction::Continue
        );
        assert!(!stats.connected.load(Ordering::Relaxed));
        assert_eq!(stats.frames_sent.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn every_hook_reaches_every_handler() {
        let (a, a_calls) = probe(true, false);
        let (b, b_calls) = probe(true, false);
        let mut hooks = ConnectionHooks::new(vec![a, b]);
        assert!(hooks.on_accept(PEER));
        hooks.on_connection_info(&info(0x0409));
        hooks.on_authenticated_from(Some(PEER), true, None);
        assert_eq!(
            hooks.on_disconnected(PEER, Duration::from_secs(1), None),
            PostConnectionAction::Continue
        );
        assert_eq!(a_calls.load(Ordering::SeqCst), 4);
        assert_eq!(b_calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn a_rejection_stops_later_handlers_seeing_the_connection() {
        let (guard, _) = probe(false, false);
        let (later, later_calls) = probe(true, false);
        let mut hooks = ConnectionHooks::new(vec![guard, later]);
        assert!(!hooks.on_accept(PEER));
        assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn any_stop_stops_the_server_but_every_handler_still_runs() {
        let (stopper, _) = probe(true, true);
        let (later, later_calls) = probe(true, false);
        let mut hooks = ConnectionHooks::new(vec![stopper, later]);
        assert_eq!(
            hooks.on_disconnected(PEER, Duration::from_secs(1), None),
            PostConnectionAction::Stop
        );
        assert_eq!(later_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_keyboard_layout_reaches_the_shared_cell() {
        let cell: SharedKeyboardLayout = Arc::default();
        let mut hooks = ConnectionHooks::new(vec![Box::new(KeyboardLayoutHook(cell.clone()))]);
        let mut mac = info(0x0809);
        mac.client_general_capabilities = Some(tests_support::general(MajorPlatformType::OSX));
        hooks.on_connection_info(&mac);
        assert_eq!(cell.klid.load(Ordering::SeqCst), 0x0809);
        assert!(cell.mac_client.load(Ordering::SeqCst));
        // The next connection is from a Linux client.
        let mut linux = info(0x040C);
        linux.client_general_capabilities = Some(tests_support::general(MajorPlatformType::UNIX));
        hooks.on_connection_info(&linux);
        assert_eq!(cell.klid.load(Ordering::SeqCst), 0x040C);
        assert!(!cell.mac_client.load(Ordering::SeqCst));
    }

    #[test]
    fn the_desktop_scale_factor_reaches_the_shared_cell() {
        let cell = Arc::new(AtomicU32::new(0));
        let mut hooks = ConnectionHooks::new(vec![Box::new(DesktopScaleHook(cell.clone()))]);
        let mut retina = info(0x0409);
        retina.desktop_scale_factor = Some(200);
        retina.device_scale_factor = Some(100);
        hooks.on_connection_info(&retina);
        assert_eq!(cell.load(Ordering::SeqCst), 200);
        // A later client that sends no scale clears the previous one.
        hooks.on_connection_info(&info(0x0409));
        assert_eq!(cell.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn zero_qoe_client_hook_flags_win11_24h2_and_clears_for_others() {
        let cell = Arc::new(AtomicBool::new(false));
        let mut hooks = ConnectionHooks::new(vec![Box::new(ZeroQoeClientHook(cell.clone()))]);
        let mut win11_24h2 = info(0x0409);
        win11_24h2.client_build = 26100;
        win11_24h2.client_general_capabilities =
            Some(tests_support::general(MajorPlatformType::WINDOWS));
        hooks.on_connection_info(&win11_24h2);
        assert!(cell.load(Ordering::SeqCst));
        // Earlier Windows builds (e.g. Win11 23H2 / Win10) keep blank recovery armed.
        let mut win11_23h2 = info(0x0409);
        win11_23h2.client_build = 22631;
        win11_23h2.client_general_capabilities =
            Some(tests_support::general(MajorPlatformType::WINDOWS));
        hooks.on_connection_info(&win11_23h2);
        assert!(!cell.load(Ordering::SeqCst));
        // Non-Windows clients with large build numbers (e.g. macOS Windows App) stay armed.
        let mut mac = info(0x0409);
        mac.client_build = 68687;
        mac.client_general_capabilities = Some(tests_support::general(MajorPlatformType::OSX));
        hooks.on_connection_info(&mac);
        assert!(!cell.load(Ordering::SeqCst));
    }

    #[test]
    fn the_client_platform_keeps_the_logged_format() {
        let mut mac = info(0x0409);
        assert_eq!(client_platform(&mac), "unknown");
        mac.client_general_capabilities = Some(tests_support::general(MajorPlatformType::OSX));
        assert_eq!(
            client_platform(&mac),
            "MajorPlatformType(0x06-OSX)/MinorPlatformType(0x00-UNSPECIFIED)"
        );
    }
}

/// Test helpers shared with other modules' tests.
#[cfg(test)]
pub mod tests_support {
    use ironrdp_pdu::rdp::capability_sets::{
        General, GeneralExtraFlags, MajorPlatformType, MinorPlatformType,
    };

    /// A client General capability set announcing `major`.
    pub fn general(major: MajorPlatformType) -> General {
        General {
            major_platform_type: major,
            minor_platform_type: MinorPlatformType::UNSPECIFIED,
            protocol_version: 0x0200,
            extra_flags: GeneralExtraFlags::empty(),
            refresh_rect_support: false,
            suppress_output_support: false,
        }
    }
}
