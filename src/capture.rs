//! Screen capture for the RDP display layer.
//!
//! macOS uses ScreenCaptureKit via the `screencapturekit` crate. Other targets
//! get a static-rectangle stub so the protocol layer still builds and can be
//! exercised on Linux CI.

use std::num::{NonZeroU16, NonZeroUsize};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

use anyhow::Result;
use bytes::Bytes;
use ironrdp_server::{
    BitmapUpdate, DesktopSize, DisplayContext, DisplayUpdate, PixelFormat, RdpServerDisplay,
    RdpServerDisplayUpdates, ServerError, ServerResult,
};

/// A plain EOF looks like network loss and makes clients auto-reconnect
/// into a failing setup. Send an explicit server-side disconnect instead.
fn setup_disconnect(error: &anyhow::Error) -> ironrdp_pdu::rdp::server_error_info::ErrorInfo {
    use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
    ErrorInfo::ProtocolIndependentCode(if error.is::<ScreenRecordingDenied>() {
        ProtocolIndependentCode::ServerInsufficientPrivileges
    } else {
        ProtocolIndependentCode::RpcInitiatedDisconnect
    })
}

pub(crate) fn display_error(error: anyhow::Error) -> ServerError {
    ServerError::new(
        "display capture",
        ironrdp_server::ServerErrorKind::ErrorInfo(setup_disconnect(&error)),
    )
    .with_source(std::io::Error::other(format!("{error:#}")))
}

/// Context on a capture start error when the Mac has no Screen Recording
/// permission for macrdp (see `display_error`).
///
/// Ported from macrdp-v1 d42dbd0, relicensed to MIT OR Apache-2.0 by the
/// author.
#[derive(Debug)]
struct ScreenRecordingDenied;

impl std::fmt::Display for ScreenRecordingDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Screen Recording permission is not granted")
    }
}

/// Whether a capture start error comes from a missing Screen Recording
/// permission. `preflight()` alone is not enough: after the permission is
/// removed from a running macrdp it still returns true (seen on macOS 15.7),
/// while ScreenCaptureKit fails with "The user declined TCCs for application,
/// window, display capture". NoShareableContent can carry only localized text.
#[cfg(target_os = "macos")]
pub(crate) fn screen_recording_denied(error: anyhow::Error) -> anyhow::Error {
    if let Some(definite) = declined_tcc(&error) {
        crate::permissions::record_capture_rejection(definite);
    }
    with_start_reason(error, crate::permissions::screen_allowed())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn declined_tcc(error: &anyhow::Error) -> Option<bool> {
    // A domain-qualified code takes precedence over localized wrapper text.
    for cause in error.chain() {
        let text = cause.to_string();
        // SCStreamErrorUserDeclined, when the underlying NSError survives.
        // Never interpret another domain's code or a generic SCK failure as a denial.
        for prefix in [
            "Domain=com.apple.ScreenCaptureKit.SCStreamErrorDomain Code=",
            "Domain=SCStreamErrorDomain Code=",
        ] {
            if let Some((_, code)) = text.split_once(prefix) {
                return (code.split_whitespace().next() == Some("-3801")).then_some(true);
            }
        }
    }
    error
        .chain()
        .any(|cause| {
            let text = cause.to_string();
            // macOS localizes SCK messages independently of the controller language.
            // Match the user declining TCC in the same cause, not our outer hint
            // about a possible permission issue or an unrelated capture failure.
            text.contains("TCC")
                && (text.contains("declined TCC")
                    || text.contains("denied TCC")
                    || text.contains("用户拒绝")
                    || text.contains("用户已拒绝")
                    || text.contains("使用者拒絕")
                    || text.contains("使用者已拒絕")
                    || text.contains("用戶拒絕")
                    || text.contains("用戶已拒絕")
                    || text.contains("TCCを拒否")
                    || text.contains("TCCが拒否")
                    || text.contains("ユーザによって拒否"))
        })
        .then_some(false)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn with_start_reason(error: anyhow::Error, screen_recording_granted: bool) -> anyhow::Error {
    if screen_recording_granted {
        return error;
    }
    tracing::warn!(
        "Screen Recording permission is not granted: the client is told \
         (insufficient privileges). Enable macrdp in System Settings → \
         Privacy & Security → Screen Recording, then restart macrdp."
    );
    error.context(ScreenRecordingDenied)
}
use tokio::sync::Notify;

use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use crate::cursor::CursorState;
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};

/// Tuning for the H.264 on-demand-keyframe feature (`--keyframe-on-change`).
/// Built from CLI flags in `main.rs`; all percentages are of the full frame.
#[derive(Clone, Copy, Debug)]
pub struct KeyframeOnChange {
    /// Master switch (`--keyframe-on-change` / `--no-keyframe-on-change`).
    pub enabled: bool,
    /// Dirty-area threshold at or above which an immediate keyframe is forced.
    /// A change this large (window raised to front, scroll, app launch) renders
    /// as a big P-frame that some clients resolve cleanly only on the next
    /// periodic IDR; an on-demand IDR lands it at once. Typing/caret changes are
    /// a few percent and stay below this. Fired only on the rising edge (see
    /// `kf_armed`), so this is "a large change *began*", not "is ongoing".
    pub change_pct: u64,
    /// Lowered threshold used briefly after a mouse click. A click often drives a
    /// moderate change (dropdown, dialog, button repaint) below the normal bar;
    /// the IDR still only fires if a real change follows, so no-op clicks cost
    /// nothing.
    pub click_pct: u64,
    /// How long after a click the lowered `click_pct` threshold applies.
    pub click_window: Duration,
}

/// Shared click→keyframe hint. `input.rs` records a mouse-down timestamp; the
/// H.264 capture path lowers its keyframe dirty-area threshold for a short
/// window afterward (see [`KEYFRAME_CHANGE_PCT_POST_CLICK`]). Cheap to clone
/// (one `Arc`); the timestamp is a relaxed atomic since exact ordering doesn't
/// matter for a heuristic.
#[derive(Clone)]
pub struct ClickSignal {
    inner: Arc<ClickInner>,
}

struct ClickInner {
    epoch: Instant,
    /// Milliseconds since `epoch` of the last click; 0 means "never clicked".
    last_click_ms: AtomicU64,
}

impl ClickSignal {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ClickInner {
                epoch: Instant::now(),
                last_click_ms: AtomicU64::new(0),
            }),
        }
    }

    /// Record a click "now". Called from the input handler on mouse-button down.
    pub fn record_click(&self) {
        let ms = self.inner.epoch.elapsed().as_millis() as u64;
        // max(1) so a click at t≈0 isn't mistaken for "never".
        self.inner.last_click_ms.store(ms.max(1), Ordering::Relaxed);
    }

    /// True if the last click was within `window` of now.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn within(&self, window: Duration) -> bool {
        let last = self.inner.last_click_ms.load(Ordering::Relaxed);
        if last == 0 {
            return false;
        }
        let now = self.inner.epoch.elapsed().as_millis() as u64;
        now.saturating_sub(last) <= window.as_millis() as u64
    }
}

impl Default for ClickSignal {
    fn default() -> Self {
        Self::new()
    }
}

fn pack_size(width: u16, height: u16) -> u32 {
    (u32::from(width) << 16) | u32::from(height)
}

fn unpack_size(packed: u32) -> (u16, u16) {
    ((packed >> 16) as u16, (packed & 0xFFFF) as u16)
}

/// Debounce window for a client-driven live resize (MS-RDPEDISP monitor-layout
/// PDU, sent by the client when its window is resized mid-session). A drag can
/// emit several layout PDUs a second; applying one is a full RDP core
/// deactivation-reactivation (fresh SCK stream, resized framebuffer), so we
/// wait for the drag to settle rather than resizing on every tick.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(400);

/// A client-driven live-resize request (MS-RDPEDISP), debounced.
/// `CaptureDisplay::request_layout` calls [`PendingResize::request`] on every
/// monitor-layout PDU the client sends; the capture loop calls
/// [`PendingResize::take_settled`] each iteration and only acts once
/// [`RESIZE_DEBOUNCE`] has passed since the *last* PDU, so a multi-tick drag
/// produces one resize, not one per tick. Same epoch+millis pattern as
/// [`ClickSignal`] — one `Arc`, lock-free.
#[derive(Clone)]
pub struct PendingResize {
    inner: Arc<PendingResizeInner>,
}

struct PendingResizeInner {
    epoch: Instant,
    /// Packed size of the most recently requested resize. Meaningless while
    /// `last_update_ms == 0`.
    size: AtomicU32,
    /// Milliseconds since `epoch` of the last `request()` call; 0 = no
    /// pending request (never requested, or already consumed).
    last_update_ms: AtomicU64,
    /// --multi-monitor: the session layout that goes with the queued size
    /// (`Some(None)` = a single-monitor session). Moved to `layout_ready` when
    /// the size is consumed, for the reactivation's `updates()` to apply.
    layout_queued: std::sync::Mutex<Option<Option<crate::monitor_layout::Layout>>>,
    layout_ready: std::sync::Mutex<Option<Option<crate::monitor_layout::Layout>>>,
}

impl PendingResize {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(PendingResizeInner {
                epoch: Instant::now(),
                size: AtomicU32::new(0),
                last_update_ms: AtomicU64::new(0),
                layout_queued: std::sync::Mutex::new(None),
                layout_ready: std::sync::Mutex::new(None),
            }),
        }
    }

    fn now_ms(&self) -> u64 {
        self.inner.epoch.elapsed().as_millis() as u64
    }

    /// Record a resize request "now", superseding any not-yet-settled
    /// request — only the most recent size in a drag matters.
    pub fn request(&self, width: u16, height: u16) {
        self.inner
            .size
            .store(pack_size(width, height), Ordering::Relaxed);
        // max(1) so a request at t≈0 isn't mistaken for "none pending".
        self.inner
            .last_update_ms
            .store(self.now_ms().max(1), Ordering::Relaxed);
    }

    /// Like [`request`](Self::request), with the session layout that goes
    /// with the size (`None` = a single-monitor session). It reaches
    /// [`take_layout`](Self::take_layout) once the size has been consumed.
    pub fn request_with_layout(
        &self,
        width: u16,
        height: u16,
        layout: Option<crate::monitor_layout::Layout>,
    ) {
        *self
            .inner
            .layout_queued
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(layout);
        self.request(width, height);
    }

    /// What [`take_layout`](Self::take_layout) would return, left in place.
    pub fn peek_layout(&self) -> Option<Option<crate::monitor_layout::Layout>> {
        self.inner
            .layout_ready
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The layout of the last consumed request, if it carried one. `Some(None)`
    /// means the session became single-monitor.
    pub fn take_layout(&self) -> Option<Option<crate::monitor_layout::Layout>> {
        self.inner
            .layout_ready
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    /// True if a request is outstanding (settled or not yet). The capture
    /// loop uses this to decide whether to poll on a bounded timeout instead
    /// of blocking indefinitely on the next camera sample.
    pub fn has_pending(&self) -> bool {
        self.inner.last_update_ms.load(Ordering::Relaxed) != 0
    }

    /// If a request has been outstanding for at least `debounce` with no
    /// newer request superseding it, consume and return it. Returns `None`
    /// if nothing is pending or it hasn't settled yet.
    pub fn take_settled(&self, debounce: Duration) -> Option<(u16, u16)> {
        let last_ms = self.inner.last_update_ms.load(Ordering::Relaxed);
        if last_ms == 0 {
            return None;
        }
        if self.now_ms().saturating_sub(last_ms) < debounce.as_millis() as u64 {
            return None;
        }
        // Only consume if nothing newer raced in since we read `last_ms`.
        if self
            .inner
            .last_update_ms
            .compare_exchange(last_ms, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return None;
        }
        let queued = self
            .inner
            .layout_queued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        *self
            .inner
            .layout_ready
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = queued;
        Some(unpack_size(self.inner.size.load(Ordering::Relaxed)))
    }

    /// Drop any outstanding request, settled or not, and return the size it
    /// carried. Called when a new connection negotiates its size: a request
    /// queued by the previous connection (a resize less than
    /// [`RESIZE_DEBOUNCE`] before it disconnected) belongs to a client that is
    /// gone, and applying it would override the size the new client asked for.
    pub fn clear(&self) -> Option<(u16, u16)> {
        for slot in [&self.inner.layout_queued, &self.inner.layout_ready] {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        if self.inner.last_update_ms.swap(0, Ordering::Relaxed) == 0 {
            return None;
        }
        Some(unpack_size(self.inner.size.load(Ordering::Relaxed)))
    }
}

impl Default for PendingResize {
    fn default() -> Self {
        Self::new()
    }
}

/// Live session desktop size, shared by every component that must agree on
/// it: `CaptureDisplay` (SCK capture size + `RdpServerDisplay::size`),
/// `MacInputHandler` (mouse-coordinate scaling), and the H.264 `Gfx`
/// pipeline (EGFX surface + encoder dimensions). Starts at the size resolved
/// in `main.rs`; mutated only by `request_initial_size` when the
/// client-resolution auto-adopt is active. Packed into one `AtomicU32`
/// (width << 16 | height) so readers on the per-event input path get a
/// coherent pair without a lock.
#[derive(Clone)]
pub struct SharedDesktopSize {
    packed: Arc<AtomicU32>,
    /// True when capture is letterboxing/pillarboxing (preserving the Mac's
    /// aspect ratio inside a differently-shaped client frame) rather than
    /// stretching to fill. `input.rs` reads this so mouse coords map into the
    /// centered content sub-rect instead of the whole frame.
    letterbox: Arc<AtomicBool>,
}

impl SharedDesktopSize {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            packed: Arc::new(AtomicU32::new(pack_size(width, height))),
            letterbox: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn get(&self) -> (u16, u16) {
        unpack_size(self.packed.load(Ordering::Relaxed))
    }

    pub fn set(&self, width: u16, height: u16) {
        self.packed
            .store(pack_size(width, height), Ordering::Relaxed);
    }

    pub fn set_letterbox(&self, on: bool) {
        self.letterbox.store(on, Ordering::Relaxed);
    }

    pub fn letterbox(&self) -> bool {
        self.letterbox.load(Ordering::Relaxed)
    }
}

/// The display lifetime follows the stream of an accepted session, including
/// transports for which the server has no peer address to report on disconnect.
/// A resize hands the live desktop to the replacement stream.
#[derive(Clone, Default)]
pub struct SessionTracker {
    pub follow_windows: bool,
    pub restore_windows: bool,
    pub release_display_after_lock: bool,
    /// Configured pixels and scale for an idle, mirrored desktop in a hiding mode.
    pub idle_size: Option<(u16, u16, u32)>,
    // Only accessed under the display gate. A parked display owns its
    // windows, never an input target, capture stream or physical barrier.
    pub parked: Arc<std::sync::Mutex<Option<crate::virtual_display::AttachedDisplays>>>,
    pub privacy: Option<Arc<crate::privacy::Privacy>>,
    // Only a fully protected desktop may cross a short transport gap.
    pub resumable: Arc<AtomicBool>,
    // A display can survive several authenticated connections. Publish
    // one unlock opportunity per ready transport, never per display poll.
    unlock_pending: Arc<AtomicBool>,
    abort: Arc<Notify>,
    aborted: Arc<AtomicBool>,
    pub count: Arc<AtomicUsize>,
    /// Connections whose capture is being set up, not in `count` yet.
    starting: Arc<AtomicUsize>,
    /// Notified whenever `count` changes. `tokio::sync::Notify` is
    /// edge-triggered; we wake one waiter per state transition, which
    /// is what the watchdog needs.
    pub notify: Arc<Notify>,
    /// A new connection must wait for the preceding teardown, even if
    /// the two notifications would coalesce in the watcher's queue.
    pub released: Arc<Notify>,
    /// One session is served at a time. A timer can only expire its own hold.
    hold: Arc<std::sync::Mutex<Option<Arc<()>>>>,
    /// Serialize setup, re-layout and teardown. The server's long-lived
    /// CaptureDisplay itself never holds a display handle.
    pub displays: Arc<tokio::sync::Mutex<Option<crate::virtual_display::AttachedDisplays>>>,
    pub target: crate::virtual_display::DisplayTarget,
}

/// How long a reactivation hold lasts if no new display stream takes it over
/// (the client left during the reactivation).
const REACTIVATION_HOLD_MAX: Duration = Duration::from_secs(15);

/// Marks a connection's capture as being set up until dropped.
struct Starting(Arc<AtomicUsize>);

impl Drop for Starting {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// The timeout covers a client that never responds to a Resize. Once
// updates() is called, the setup future owns the hold, even while queued
// behind a lock transition. Cancellation releases only this exact hold.
struct ReactivationSetup {
    tracker: SessionTracker,
    token: Arc<()>,
}

impl Drop for ReactivationSetup {
    fn drop(&mut self) {
        if self.tracker.take_hold(Some(&self.token)) {
            self.tracker.leave();
        }
    }
}

impl SessionTracker {
    /// Take before touching the virtual display for a connection, and hold
    /// until it is counted.
    fn starting(&self) -> Starting {
        self.starting.fetch_add(1, Ordering::SeqCst);
        Starting(Arc::clone(&self.starting))
    }

    /// Whether a client is connected or its capture is being set up. Idle-time
    /// display changes check this, holding the virtual display's lock: setup
    /// takes seconds after a re-mode, and `count` is still 0 then.
    pub fn in_use(&self) -> bool {
        // This order: a connection is counted before it stops starting.
        self.starting.load(Ordering::SeqCst) > 0 || self.count.load(Ordering::SeqCst) > 0
    }

    /// After the overlays are gone, a built-in panel can mirror the retained
    /// desktop. Resize only under the same gate as setup and manual removal.
    pub fn restore_parked_size(&self) {
        let Some((width, height, scale)) = self.idle_size else {
            return;
        };
        let tracker = self.clone();
        tokio::task::spawn_blocking(move || {
            let live = tracker.displays.blocking_lock();
            if live.is_some() || tracker.in_use() {
                return;
            }
            let parked = tracker.parked.lock().unwrap_or_else(|e| e.into_inner());
            let Some(display) = parked.as_ref() else {
                return;
            };
            let mut vd = display.primary.lock().unwrap_or_else(|e| e.into_inner());
            match vd.restore_idle_size(u32::from(width), u32::from(height), scale) {
                Ok(true) => tracing::info!(
                    width,
                    height,
                    scale,
                    "restored the idle virtual display size"
                ),
                Ok(false) => {}
                Err(e) => tracing::warn!(
                    error = format!("{e:#}"),
                    "couldn't restore the idle virtual display size"
                ),
            }
        });
    }

    fn claim_reactivation(&self) -> Option<ReactivationSetup> {
        let mut hold = self.hold.lock().unwrap_or_else(|e| e.into_inner());
        let slot = hold.as_mut()?;
        let token = Arc::new(());
        *slot = token.clone();
        Some(ReactivationSetup {
            tracker: self.clone(),
            token,
        })
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    pub fn abort_private_session(&self) {
        if !self.aborted.swap(true, Ordering::SeqCst) {
            self.target.clear();
            self.abort.notify_waiters();
            tracing::error!("lost physical protection; stopping session");
        }
    }

    /// Consume the previous readiness under the display gate. If setup
    /// is cancelled at any await, the watcher must take the failure path.
    /// Only a server-driven resize may keep the previous unlock state.
    fn begin_protected_setup(&self) -> bool {
        self.resumable.store(false, Ordering::SeqCst);
        self.notify.notify_one();
        let handoff = self
            .hold
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none();
        if handoff {
            self.unlock_pending.store(false, Ordering::SeqCst);
        }
        handoff
    }

    fn protected_ready(&self, new_connection: bool) {
        self.resumable.store(true, Ordering::SeqCst);
        if new_connection {
            self.unlock_pending.store(true, Ordering::SeqCst);
        }
        self.notify.notify_one();
    }

    pub fn take_unlock_request(&self) -> bool {
        self.unlock_pending.swap(false, Ordering::SeqCst)
            && self.resumable.load(Ordering::SeqCst)
            && !self.is_aborted()
            && self.count.load(Ordering::SeqCst) != 0
    }

    async fn display_for_setup(
        &self,
    ) -> tokio::sync::MutexGuard<'_, Option<crate::virtual_display::AttachedDisplays>> {
        loop {
            let released = self.released.notified();
            let slot = self.displays.lock().await;
            // A protected reconnect keeps its physical guard. Ordinary
            // desktops never cross connections, only resize reactivations.
            if slot.is_none()
                || (self.resumable.load(Ordering::SeqCst)
                    && !self.is_aborted()
                    && self.count.load(Ordering::SeqCst) == 0)
                || self
                    .hold
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
            {
                return slot;
            }
            drop(slot);
            self.notify.notify_one();
            released.await;
        }
    }

    /// Keeps the session counted across a reactivation macrdp triggered: the
    /// old display stream ends before the new one starts, and a multi-monitor
    /// re-layout takes 2-4 s in between (re-moding and arranging displays).
    /// The old polling grace could mistake this for a disconnect and
    /// reconnect (window-follow swept the windows away and back, live
    /// 2026-11-25). The next `enter` takes the hold over; if none comes within
    /// `max`, the hold is released as a leave.
    fn hold_for_reactivation(&self, max: Duration) {
        let token = Arc::new(());
        {
            let mut hold = self.hold.lock().unwrap_or_else(|e| e.into_inner());
            if hold.replace(token.clone()).is_none() {
                self.count.fetch_add(1, Ordering::SeqCst);
            }
        }
        let tracker = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(max);
            if tracker.take_hold(Some(&token)) {
                tracing::warn!("no display stream after a reactivation — releasing its hold");
                tracker.leave();
            }
        });
    }

    fn take_hold(&self, token: Option<&Arc<()>>) -> bool {
        let mut hold = self.hold.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(token) = token {
            if !hold.as_ref().is_some_and(|h| Arc::ptr_eq(h, token)) {
                return false;
            }
        }
        hold.take().is_some()
    }

    fn enter(&self) {
        if self.take_hold(None) {
            tracing::info!(
                now = self.count.load(Ordering::SeqCst),
                "SessionTracker::enter (takes over the reactivation hold)"
            );
            return;
        }
        let prev = self.count.fetch_add(1, Ordering::SeqCst);
        tracing::info!(prev, now = prev + 1, "SessionTracker::enter");
        self.notify.notify_one();
    }
    fn leave(&self) {
        let prev = self.count.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 {
            self.unlock_pending.store(false, Ordering::SeqCst);
            // No input to an old desktop while its overlay is being restored.
            self.target.clear();
            self.released.notify_waiters();
        }
        tracing::info!(prev, now = prev.saturating_sub(1), "SessionTracker::leave");
        self.notify.notify_one();
    }
}

/// A real disconnect in the middle of a resize can release its hold
/// immediately. A reactivation does not call this hook.
impl ironrdp_server::ConnectionHandler for SessionTracker {
    fn on_connection_info(&mut self, _info: &ironrdp_server::ConnectionInfo) {
        self.unlock_pending.store(false, Ordering::SeqCst);
        self.target.clear();
        // A prior transport without a peer address might have left a
        // reactivation hold. IronRDP calls this only on a fresh connection.
        if self.take_hold(None) {
            self.leave();
        }
    }

    fn on_disconnected(
        &mut self,
        _peer: std::net::SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> ironrdp_server::PostConnectionAction {
        if self.take_hold(None) {
            self.leave();
        }
        ironrdp_server::PostConnectionAction::Continue
    }
}

/// Wraps an `RdpServerDisplayUpdates` so its lifetime drives a
/// `SessionTracker`. The inner trait is what ironrdp_server polls;
/// our wrapper just forwards `next_update` and bumps the counter on
/// new/drop. Zero overhead per frame — only construction and drop touch
/// the atomic.
struct CountedUpdates {
    // `+ Send` so `next_update`'s async future is Send (ironrdp_server uses
    // it under tokio::select!). The concrete inner types satisfy Send;
    // the trait object would otherwise lose it.
    inner: Box<dyn RdpServerDisplayUpdates + Send>,
    // Fields drop in declaration order: stop capture before waking teardown.
    lease: DisplayLease,
}

struct DisplayLease(SessionTracker);

impl CountedUpdates {
    fn new(inner: Box<dyn RdpServerDisplayUpdates + Send>, tracker: SessionTracker) -> Self {
        tracker.enter();
        Self {
            inner,
            lease: DisplayLease(tracker),
        }
    }
}

impl Drop for DisplayLease {
    fn drop(&mut self) {
        self.0.leave();
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for CountedUpdates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        let tracker = &self.lease.0;
        let abort = tracker.abort.notified();
        if tracker.aborted.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let update = tokio::select! {
            biased;
            _=abort=>return Ok(None),
            update=self.inner.next_update()=>update,
        };
        // The server reactivates on a Resize and then drops this stream.
        if let Ok(Some(DisplayUpdate::Resize(_))) = &update {
            self.lease.0.hold_for_reactivation(REACTIVATION_HOLD_MAX);
        }
        update
    }
}

/// The current connection's "client minimized" flag.
///
/// ironrdp-server makes a new flag for each connection and hands it to
/// [`CaptureDisplay::updates`] in its `DisplayContext`. `updates` puts it here, so
/// readers that live for the whole server (the audio capture) see the current
/// connection's flag.
#[derive(Clone, Debug, Default)]
pub struct SuppressedFlag(Arc<std::sync::Mutex<Arc<AtomicBool>>>);

impl SuppressedFlag {
    /// Makes `flag` the current connection's flag.
    pub fn set(&self, flag: Arc<AtomicBool>) {
        *self.0.lock().unwrap() = flag;
    }

    pub fn load(&self) -> bool {
        self.0.lock().unwrap().load(Ordering::Relaxed)
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().store(false, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct CaptureDisplay {
    /// Session desktop size — shared with the input handler and the H.264
    /// pipeline so all three stay in sync when `auto_size` adopts the
    /// client's requested resolution.
    pub desktop_size: SharedDesktopSize,
    /// Adopt the resolution the client asks for (its Confirm Active bitmap
    /// capset, e.g. mstsc full-screen at 1920×1080) instead of always
    /// serving the size resolved at startup. Serving the client's exact
    /// resolution means the client never rescales the decoded video —
    /// client-side rescaling on mstsc costs typing latency and, with
    /// H.264, audio desync. Enabled by default on the
    /// mirror-primary path when no explicit `--width`/`--height`/`--hidpi`
    /// was given; `--no-client-resolution` opts out.
    ///
    /// The actual size negotiation happens in `ironrdp-acceptor`
    /// (`set_honor_client_desktop_size`, wired via the server builder's
    /// `with_honor_client_desktop_size`): the client's true
    /// request is only visible in its GCC Client Core Data, and the
    /// acceptor commits a size in Demand Active before any server code
    /// runs. This flag's job is the receiving end — adopt the negotiated
    /// size (echoed back through `request_initial_size`) into
    /// `desktop_size` so capture, input scaling, and the H.264 pipeline
    /// all serve it.
    pub auto_size: bool,
    /// Opt out of aspect-preserving letterbox on the auto-size path: stretch the
    /// Mac screen to fill the client frame (the old default) instead of adding
    /// black bars. Only relevant when `auto_size` is scaling to a non-native
    /// aspect; ignored otherwise.
    pub stretch: bool,
    pub fps: u32,
    /// `Some(CGDirectDisplayID)` captures that specific display (e.g. a
    /// `VirtualDisplay`); `None` captures the first SCK display, which
    /// is the user's primary panel. SCK's enumeration order isn't
    /// formally documented as "main first," but in practice it is —
    /// and we only fall through to it when the caller didn't ask for
    /// anything specific.
    pub display_id: Option<u32>,
    /// Target display's logical size in points (for `pointer_scale`).
    /// Caller queries it from `CGDisplay::main()` for the primary path, or
    /// from `VirtualDisplay::size_pts()`.
    pub screen_size_pts: (f64, f64),
    /// User-facing cursor size multiplier (`--cursor-scale`, default 1.0).
    /// Multiplies the automatic backing→session pointer downscale; lets the
    /// user enlarge the pointer for comfort without affecting hotspot accuracy.
    pub cursor_scale: f64,
    /// Set for every virtual desktop, including plain extended display.
    pub session_tracker: Option<SessionTracker>,
    /// Headless modes re-anchor and gather windows on a live resize.
    pub headless: bool,
    /// EGFX/H.264 frame sink (macOS-only, off with `--no-h264`). When
    /// `Some`, every captured SCK frame is submitted to the H.264 encoder; once
    /// EGFX has negotiated, the legacy BitmapUpdate path is suppressed and the
    /// display is served entirely over EGFX.
    #[cfg(target_os = "macos")]
    pub gfx: Option<crate::h264::Gfx>,
    /// On-demand-keyframe tuning (`--keyframe-on-change` and its threshold
    /// flags). When disabled, the periodic `--keyframe-interval` is the only IDR
    /// driver besides the forced first frame.
    pub keyframe_on_change: KeyframeOnChange,
    /// Shared mouse-click hint, used only when `keyframe_on_change.enabled`. Lets
    /// the H.264 path lower its keyframe threshold briefly after a click — see
    /// [`ClickSignal`].
    pub click_signal: Option<ClickSignal>,
    /// Trailing flush frames re-sent after the last change to drain mstsc's
    /// presentation buffer (`--flush-frames`; EGFX/H.264 path only). 0 disables.
    pub flush_frames: u32,
    /// `--capture-nv12` (experimental): ScreenCaptureKit delivers NV12 that the
    /// encoder takes as-is, instead of BGRA it converts on the CPU. No effect
    /// without H.264.
    pub capture_nv12: bool,
    /// Shared "client minimized" flag from the vendor server's
    /// `SuppressOutput` handler. When set, `next_update` short-circuits
    /// (no SCK pull, no encode, no ship) and waits on a short timer
    /// until the flag clears, at which point the H.264 path forces an
    /// IDR keyframe so the client can resume from a clean reference
    /// frame. `None` disables the gate entirely (single-binary builds
    /// where the server doesn't expose the handle — e.g., the non-macOS
    /// stub).
    pub display_suppressed: Option<SuppressedFlag>,
    /// Client-driven live-resize request in flight (MS-RDPEDISP monitor
    /// layout — the client resized its window mid-session). `request_layout`
    /// writes to it; the capture loop polls + debounces it into an actual
    /// `DisplayUpdate::Resize` (with an EGFX state reset first on the H.264
    /// path — see `Gfx::reset_for_live_resize`). Works on the auto-adopt
    /// path (both codec paths) and, via `virtual_display` below, on the
    /// virtual-display path.
    pub pending_resize: PendingResize,
    /// Ceiling for a live client-requested resize (`--max-client-size`, default
    /// 4096x2304), mirroring the connect-time cap the vendored acceptor applies.
    /// `None` = no cap beyond the protocol max (still enforced by
    /// `adopt_client_size`).
    pub max_client_size: Option<DesktopSize>,
    /// Set by the capture loop just before it emits a server-driven
    /// `DisplayUpdate::Resize` (blank recovery's same-size reactivate, or a
    /// settled `pending_resize`); consumed by `request_initial_size` on the
    /// very next call to skip re-adopting the client's reactivation-echo
    /// size. See `request_initial_size`'s doc comment for why this exists.
    pub suppress_next_adopt: Arc<AtomicBool>,
    /// Populated only on a setup-local clone. The connection owns the handles.
    pub virtual_display: Option<Arc<std::sync::Mutex<crate::virtual_display::VirtualDisplay>>>,
    /// When the virtual display runs HiDPI (`--virtual-display-hidpi`). With
    /// `Auto`, decided per connection from the client's desktop scale factor
    /// in `sync_virtual_display`.
    pub vd_hidpi: crate::virtual_display::HidpiPolicy,
    /// --multi-monitor: the connection's adopted monitor layout (`None` for a
    /// single-monitor client), and the extra virtual displays serving its
    /// non-primary monitors (`None` without --multi-monitor).
    pub session_layout: crate::multi_monitor::SessionLayout,
    pub multi_monitor: bool,
    /// --make-primary promotion, also restored on a shutdown signal.
    pub promotion: Option<Arc<std::sync::Mutex<Option<crate::virtual_display::PrimaryOverride>>>>,
    /// --main-display-while-connected: the session's primary display is the
    /// main display while connected (src/main_display.rs).
    pub main_display_while_connected: bool,
    pub extra_displays: Option<Arc<std::sync::Mutex<crate::multi_monitor::ExtraDisplays>>>,
    /// --multi-monitor: the monitors and displays being served, for input.
    pub active_monitors: crate::multi_monitor::ActiveMonitors,
    /// The session's UI scale for the pointer (see `pointer_scale`): set at
    /// connect and from each monitor layout, and read live by the capture
    /// loop so a scale change resends the pointer.
    pub pointer_ui_scale: Arc<std::sync::atomic::AtomicU32>,

    /// The `--capture-primary` blanking guard (shared with main.rs), so a live
    /// re-mode can **re-assert the gamma-black** after it: a display
    /// reconfiguration resets gamma tables, un-blanking the physical panel
    /// (the desktop shows through on resize). `None` unless `--capture-primary`
    /// is active. See `sync_virtual_display`.
    pub captured_primary:
        Option<Arc<std::sync::Mutex<Option<crate::virtual_display::CapturedPrimary>>>>,

    /// The `--shield-primary` blanking guard (shared with main.rs), re-fitted
    /// after a live re-mode for the same reason as `captured_primary` above —
    /// but a weaker one. A shield WINDOW survives a display reconfiguration
    /// (that's the point of the mode), so this is not required for correctness
    /// the way the gamma re-assert is. It is wired anyway because the helper's
    /// own `didChangeScreenParameters` observer cannot be trusted here: this
    /// codebase already established that the private `CGVirtualDisplay
    /// applySettings` re-mode does NOT emit a public display-reconfiguration
    /// event (a `CGDisplayRegisterReconfigurationCallback` never fired across
    /// many resizes — see the removed-callback NOTE in virtual_display/mod.rs),
    /// so the AppKit notification very likely does not fire either. Re-fitting
    /// from the capture path does not depend on any notification. `None` unless
    /// `--shield-primary` is active.
    pub shielded_primary:
        Option<Arc<std::sync::Mutex<Option<crate::virtual_display::ShieldedPrimary>>>>,
    /// Fast connect: run the slow part of `updates()` (waking the displays,
    /// re-moding and arranging them, starting capture) in a task, so the
    /// connection reads the client's PDUs meanwhile. The server reads no PDU
    /// until `updates()` returns, so the dynamic channels and the EGFX
    /// handshake used to wait for all of it (5-8 s on a two-monitor connect,
    /// 2026-11-30). `None` runs it inline (`MACRDP_FAST_CONNECT=0`).
    pub deferred_setup: Option<DeferredSetup>,
}

/// Shared state of [`CaptureDisplay::deferred_setup`].
#[derive(Clone, Default)]
pub struct DeferredSetup {
    /// Ends the connection with a reason when a deferred setup fails (set
    /// once the server is built); see [`DeferredUpdates`].
    pub disconnect: Arc<std::sync::OnceLock<ironrdp_server::ErrorInfoDisconnectHandle>>,
    /// One setup at a time: a reactivation's waits for one still running.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The display's size in points as the last deferred setup left it (it
    /// runs on a clone of the display).
    screen_size_pts: Arc<std::sync::Mutex<Option<(f64, f64)>>>,
}

/// Whether the audio stream was bound while a deferred display setup ran
/// (the count of bindings moved), so it must bind again to the settled
/// display: with fast connect the audio channel starts alongside the setup.
/// A stream bound before the setup began (a reactivation) is left alone, as
/// before. Pure, unit-tested.
fn audio_bound_during(builds_before: u64, builds_after: u64) -> bool {
    builds_after != builds_before
}

/// Whether fast connect is on (`MACRDP_FAST_CONNECT`, default on).
pub fn fast_connect_enabled() -> bool {
    !matches!(
        std::env::var("MACRDP_FAST_CONNECT").as_deref(),
        Ok("0") | Ok("false") | Ok("FALSE")
    )
}

/// The display updates of a connection whose setup runs in a task
/// ([`CaptureDisplay::deferred_setup`]): waits for it, then passes the
/// stream's updates through.
struct DeferredUpdates {
    task: Option<tokio::task::JoinHandle<anyhow::Result<Box<dyn RdpServerDisplayUpdates + Send>>>>,
    inner: Option<Box<dyn RdpServerDisplayUpdates + Send>>,
    disconnect: Arc<std::sync::OnceLock<ironrdp_server::ErrorInfoDisconnectHandle>>,
}

impl Drop for DeferredUpdates {
    fn drop(&mut self) {
        // Dropping a JoinHandle normally detaches it. A disconnected client
        // must not finish attaching displays or starting capture in the background.
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl DeferredUpdates {
    /// Use the same explicit reason as inline setup. The server only
    /// logs next_update errors, so deliver the reason through its handle.
    fn fail(&self, error: &anyhow::Error) -> bool {
        tracing::warn!(error = format!("{error:#}"), "display setup failed");
        self.disconnect
            .get()
            .is_some_and(|handle| handle.disconnect(setup_disconnect(error)).is_ok())
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for DeferredUpdates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        if let Some(task) = self.task.as_mut() {
            // Awaiting `&mut JoinHandle` is cancel safe: a dropped poll leaves
            // the task running and the handle in place.
            let result = task.await;
            self.task = None;
            let error = match result {
                Ok(Ok(inner)) => {
                    self.inner = Some(inner);
                    None
                }
                Ok(Err(error)) => Some(error),
                Err(join) => Some(anyhow::anyhow!("display setup task ended: {join}")),
            };
            if let Some(error) = error {
                if !self.fail(&error) {
                    return Ok(None); // ends the connection
                }
            }
        }
        match self.inner.as_mut() {
            Some(inner) => inner.next_update().await,
            // After a failure: the disconnect is on its way.
            None => std::future::pending().await,
        }
    }
}

/// Which of ScreenCaptureKit's displays to mirror when no virtual display is
/// set: the main display, which is the one input maps the mouse onto
/// (`CGDisplay::main()`), falling back to the first. SCK doesn't list the main
/// display first on every multi-monitor Mac, and mirroring another one put the
/// picture on one monitor and the mouse on a different one (#205). Pure, so
/// it's unit-tested on every target.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mirror_display_index(display_ids: &[u32], main_id: u32) -> Option<usize> {
    if display_ids.is_empty() {
        return None;
    }
    Some(
        display_ids
            .iter()
            .position(|&id| id == main_id)
            .unwrap_or(0),
    )
}

/// Backoff while SCK trails a display (re-)registration; `None` gives up after ~3.5 s.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn sck_retry_delay(attempt: u32) -> Option<Duration> {
    const DELAYS_MS: [u64; 6] = [100, 200, 400, 800, 1000, 1000];
    DELAYS_MS
        .get(attempt as usize)
        .map(|&ms| Duration::from_millis(ms))
}

/// SCK listed no display with the wanted id, even after retrying.
#[derive(Debug)]
struct DisplayMissing {
    id: u32,
    seen: String,
}

impl std::fmt::Display for DisplayMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SCK enumeration has no display with id={} — the virtual display didn't \
             register, or the WindowServer hasn't picked it up yet. SCK sees: [{}]",
            self.id, self.seen
        )
    }
}

impl std::error::Error for DisplayMissing {}

/// Options for display-only `SCShareableContent` queries.
///
/// Every capture and audio caller only reads `content.displays()` and discards
/// the window list. The default query (`exclude_desktop_windows = false`,
/// `on_screen_windows_only = false`) asks `replayd` to serialise every
/// off-screen window across XPC. On macOS, `WindowServer` can accumulate
/// thousands of off-screen 1×1 `"Packages Display 1..8 Shield"` windows across
/// display sleep/wake cycles (~12,264 leaked overnight on macOS 26.6.2),
/// stalling each unfiltered call for ~8.4 s (~16.6 s on connect when video and
/// audio query back-to-back). Limiting to on-screen, non-desktop windows
/// returns the same display list in ~20 ms.
#[cfg(target_os = "macos")]
pub(crate) fn display_shareable_content_options(
) -> screencapturekit::async_api::AsyncSCShareableContentOptions {
    screencapturekit::async_api::AsyncSCShareableContent::create()
        .with_exclude_desktop_windows(true)
        .with_on_screen_windows_only(true)
}

/// Fetch `SCShareableContent` for callers that only inspect `.displays()`.
#[cfg(target_os = "macos")]
pub(crate) async fn shareable_content_for_displays() -> std::result::Result<
    screencapturekit::shareable_content::SCShareableContent,
    screencapturekit::error::SCError,
> {
    display_shareable_content_options().get().await
}

/// Look up the primary display's pixel dimensions via ScreenCaptureKit.
///
/// Without Screen Recording, use the main display's logical bounds. Querying
/// SCK here could trigger another prompt and make launchd restart the server
/// on denial, before the controller could even finish guiding the user.
pub async fn primary_display_size() -> Result<Option<(u16, u16)>> {
    #[cfg(target_os = "macos")]
    {
        use anyhow::{anyhow, Context};

        let fallback = || {
            let size = core_graphics::display::CGDisplay::main().bounds().size;
            (size.width > 0.0 && size.height > 0.0)
                .then_some((size.width as u16, size.height as u16))
        };
        if !crate::permissions::screen_allowed() {
            return Ok(fallback());
        }
        let content = match shareable_content_for_displays().await {
            Ok(content) => content,
            Err(e) => {
                let error =
                    screen_recording_denied(anyhow!("AsyncSCShareableContent::get failed: {e:?}"));
                if error.is::<ScreenRecordingDenied>() {
                    return Ok(fallback());
                }
                return Err(error);
            }
        };
        let displays = content.displays();
        let ids: Vec<u32> = displays.iter().map(|d| d.display_id()).collect();
        let main_id = core_graphics::display::CGDisplay::main().id;
        let display = mirror_display_index(&ids, main_id)
            .map(|i| &displays[i])
            .context("no displays available")?;
        let w = u16::try_from(display.width()).context("display width > u16")?;
        let h = u16::try_from(display.height()).context("display height > u16")?;
        Ok(Some((w, h)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

/// Decide whether the auto-size path should adopt the client's requested
/// desktop size. Pure (no platform deps, no shared state) so it's unit-tested
/// on every target.
///
/// With `auto_size` on, the vendored acceptor has already negotiated the
/// client's requested size (from its Client Core Data) in Demand Active, and
/// the `client` size here is the client's Confirm Active echo of that. We adopt
/// it so capture, input scaling, and the H.264 pipeline all serve the
/// negotiated resolution. The `200..=8192` band is the protocol-legal desktop
/// range (MS-RDPBCGR); an echo outside it is garbage we refuse to adopt, and a
/// no-op echo (already current) needs no change.
///
/// Returns `Some(adopted)` to switch, or `None` to keep the current size.
fn adopt_client_size(
    auto_size: bool,
    current: (u16, u16),
    client: DesktopSize,
) -> Option<DesktopSize> {
    if auto_size
        && (client.width, client.height) != current
        && (200..=8192).contains(&client.width)
        && (200..=8192).contains(&client.height)
    {
        Some(client)
    } else {
        None
    }
}

/// The UI scale for the main virtual display: the HiDPI policy's (2 for a
/// Retina client under `VD_HIDPI=auto`), except 1 in a multi-monitor session.
/// Multi-monitor arranges every display in points and treats a point as a
/// pixel, and its extra displays are 1:1, so its main display is too. A HiDPI
/// display keeps its HiDPI-ness; only its point size changes.
pub(crate) fn session_ui_scale(multi_monitor: bool, policy: u32) -> u32 {
    if multi_monitor {
        1
    } else {
        policy
    }
}

/// Clamp a client-requested size to `--max-client-size`, per dimension.
///
/// The acceptor clamps the size it negotiates in Demand Active, but
/// `request_initial_size` receives the client's Confirm Active echo, which a
/// client can fill with its own requested size instead (mstsc asking for
/// 3840x2160 was observed doing so, issue #211). The echo is client-controlled,
/// so the ceiling has to be applied here too, before anything is sized from it.
fn cap_client_size(client: DesktopSize, max: Option<DesktopSize>) -> DesktopSize {
    match max {
        Some(max) => DesktopSize {
            width: client.width.min(max.width),
            height: client.height.min(max.height),
        },
        None => client,
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for CaptureDisplay {
    /// The most monitors a mid-session layout may have (MS-RDPEDISP
    /// MaxNumMonitors). 1 without --multi-monitor. With it, the session's
    /// monitor count and at least 2, unless MACRDP_MULTI_MONITOR_MAX says
    /// otherwise. Not 16 for everyone: with 16, Windows App on Windows didn't
    /// open graphics on a reconnect after a server restart (2 works, live
    /// 2026-11-25).
    async fn monitor_count(&mut self) -> u32 {
        if !self.multi_monitor {
            return 1;
        }
        if let Some(n) = std::env::var("MACRDP_MULTI_MONITOR_MAX")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&n| (1..=16).contains(&n))
        {
            return n;
        }
        let session = self
            .session_layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(0, |l| l.monitors().len());
        u32::try_from(session).unwrap_or(2).clamp(2, 16)
    }

    /// The layout the reactivation in progress will serve (IronRDP fork,
    /// server divergence (36)): a layout change the capture loop just
    /// applied, not yet moved into `session_layout` (`updates()` does that),
    /// or the current one. Without it the reactivation's Monitor Layout PDU
    /// kept the connect-time layout, and a client whose layout changed drew
    /// both monitors' pictures on one screen (live 2026-11-25).
    async fn monitor_layout(&mut self) -> Option<Vec<Monitor>> {
        let layout = match self.pending_resize.peek_layout() {
            Some(change) => change,
            None => self
                .session_layout
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        };
        layout.map(|l| l.client_monitors().to_vec())
    }

    async fn size(&mut self) -> DesktopSize {
        let (width, height) = self.desktop_size.get();
        DesktopSize { width, height }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        let (width, height) = self.desktop_size.get();

        // This call also fires on every deactivation-reactivation, not just
        // the initial connect — including one WE just triggered (blank
        // recovery's same-size reactivate, or a client-driven live resize
        // via `pending_resize`). Empirically (live Windows App test,
        // 2026-07-09), the client's Confirm Active bitmap capset during such
        // a reactivation does NOT echo the size we just told it to use in
        // Demand Active — it reports some other value (looked like its
        // original connect-time size). Treating that as a fresh client
        // request re-adopts the wrong size and immediately undoes the
        // resize we just applied. So: when we ourselves armed this
        // reactivation, trust `desktop_size` (already set by the capture
        // loop before it emitted `DisplayUpdate::Resize`) and skip the
        // adopt entirely for this one call.
        if self.suppress_next_adopt.swap(false, Ordering::Relaxed) {
            tracing::debug!(
                width,
                height,
                echoed_client_w = client_size.width,
                echoed_client_h = client_size.height,
                "reactivation we triggered ourselves — keeping the server-driven \
                 size, not re-adopting the client's capset echo"
            );
            return DesktopSize { width, height };
        }

        // A new connection (reactivations we trigger returned above). A live
        // resize the previous client queued just before it disconnected is
        // still pending (the state outlives connections); left alone, the
        // capture loop applies it right after this connection is sized, at
        // this client's scale. Seen live 2026-11-22: a 1920x1080 1x resize
        // queued 0.24 s before a disconnect re-moded the next connection
        // from 3456x2168 to 1920x1080 at 2x, 25 hours later.
        if let Some((stale_w, stale_h)) = self.pending_resize.clear() {
            tracing::info!(
                stale_w,
                stale_h,
                "dropping a live resize left over from the previous connection"
            );
        }

        // The server has just published the scale this client announced.
        self.pointer_ui_scale
            .store(self.vd_hidpi.ui_scale(), Ordering::Relaxed);

        // A multi-monitor session's size is the monitors' bounding box, which
        // the acceptor negotiated (and capped monitor by monitor). mstsc
        // confirms its primary monitor's size instead (seen live 2026-11-25:
        // Demand Active 3286x1080, Confirm Active 1920x1080), so the layout,
        // not the echo, decides.
        let layout_desktop = self
            .session_layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(crate::monitor_layout::Layout::desktop);
        let client_size = match layout_desktop {
            Some((width, height)) => DesktopSize { width, height },
            None => cap_client_size(client_size, self.max_client_size),
        };
        if let Some(adopted) = adopt_client_size(self.auto_size, (width, height), client_size) {
            tracing::info!(
                client_w = adopted.width,
                client_h = adopted.height,
                prev_w = width,
                prev_h = height,
                "serving client-requested desktop resolution \
                 (--no-client-resolution disables)"
            );
            self.desktop_size.set(adopted.width, adopted.height);
            return adopted;
        }
        DesktopSize { width, height }
    }

    /// Handle a client-driven live resize (MS-RDPEDISP monitor layout — the
    /// client resized its window). The connect-time auto-adopt path only
    /// negotiates a size once, in `request_initial_size`; this is the
    /// live-in-session counterpart, wired through the vendored server's
    /// already-unconditional `DisplayControlServer` DVC (it decodes the PDU
    /// and calls this on every layout change — the default trait impl is a
    /// no-op debug log, which is why this used to silently do nothing).
    ///
    /// Engages on the auto-adopt path, including virtual displays. A pinned
    /// --no-client-resolution desktop must also ignore mid-session resizes.
    /// Debounced by the capture loop via `pending_resize` so a window drag
    /// (many PDUs/sec) produces one resize, not one per tick. Both codec
    /// paths ride the same core deactivation-reactivation; on the EGFX
    /// (H.264) path the capture loop additionally resets the
    /// per-connection surface/encoder state first so the post-reactivation
    /// rebuild starts from scratch at the new size — see
    /// `Gfx::reset_for_live_resize`'s doc comment for why (a channel-level
    /// surface swap without the core reactivation was tried first and was
    /// visually broken on a real client).
    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        // --multi-monitor: a layout with several monitors, or one monitor in a
        // multi-monitor session, changes the session's layout.
        if self.multi_monitor && self.request_multi_monitor_layout(&layout) {
            return;
        }
        let resizable = self.auto_size;
        if !resizable {
            tracing::debug!(
                "client requested a live resize (window drag) but the session size \
                 is pinned (--no-client-resolution, or an explicit \
                 --width/--height/--hidpi without a virtual display) — ignoring"
            );
            return;
        }

        let Some(monitor) = layout
            .monitors()
            .iter()
            .find(|m| m.is_primary())
            .or_else(|| layout.monitors().first())
        else {
            tracing::debug!("client sent a monitor layout with no monitors — ignoring");
            return;
        };

        // Moving the client window between displays of different scale (a
        // Retina panel and a 1x monitor) can change the scale with or without
        // the size, so this re-modes even when the size is unchanged.
        let scale_changed = self
            .vd_hidpi
            .observe_client_scale(monitor.desktop_scale_factor());
        let layout_ui_scale = self.vd_hidpi.ui_scale();
        // Read live by the capture loop, so a change resends the pointer even
        // when this layout doesn't re-mode the display.
        self.pointer_ui_scale
            .store(layout_ui_scale, Ordering::Relaxed);

        let (w, h) = monitor.dimensions();
        let (Ok(width), Ok(height)) = (u16::try_from(w), u16::try_from(h)) else {
            tracing::warn!(
                w,
                h,
                "client-requested monitor size out of range — ignoring"
            );
            return;
        };

        let requested = cap_client_size(DesktopSize { width, height }, self.max_client_size);
        let (cur_w, cur_h) = self.desktop_size.get();
        // Mobile Confirm Active rounds to even pixels, but Display Control
        // can immediately echo the odd size. Re-activating for this difference
        // can oscillate forever, including while loginwindow is starting.
        let requested = if self.session_tracker.is_some()
            && !self.multi_monitor
            && requested.width.abs_diff(cur_w) <= 1
            && requested.height.abs_diff(cur_h) <= 1
        {
            if !scale_changed {
                let _ = self.pending_resize.clear();
                return;
            }
            DesktopSize {
                width: cur_w,
                height: cur_h,
            }
        } else {
            requested
        };
        let Some(adopted) = adopt_client_size(resizable, (cur_w, cur_h), requested) else {
            // Size unchanged (or outside the protocol-legal band): only a
            // scale change still needs a re-mode, at the current size.
            if scale_changed {
                tracing::info!(
                    ui_scale = self.vd_hidpi.ui_scale(),
                    "client display scale changed — re-moding at the same size (debounced)"
                );
                self.queue_resize(cur_w, cur_h);
            }
            return;
        };

        tracing::info!(
            client_w = adopted.width,
            client_h = adopted.height,
            prev_w = cur_w,
            prev_h = cur_h,
            desktop_scale_factor = ?monitor.desktop_scale_factor(),
            ui_scale = self.vd_hidpi.ui_scale(),
            "client resized its window — resizing the session (debounced)"
        );
        self.queue_resize(adopted.width, adopted.height);
    }

    async fn updates(
        &mut self,
        ctx: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        if let Some(slot) = self.display_suppressed.as_ref() {
            slot.set(ctx.display_suppressed);
        }
        // --multi-monitor: a layout change applied by the live resize that
        // led to this reactivation. Inline in both modes: the EGFX side reads
        // the layout as soon as its channel is ready.
        if let Some(layout) = self.pending_resize.take_layout() {
            tracing::info!(
                monitors = layout.as_ref().map_or(1, |l| l.monitors().len()),
                "multi-monitor: applying the client's new monitor layout"
            );
            *self
                .session_layout
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = layout;
        }
        let reactivation = self
            .session_tracker
            .as_ref()
            .and_then(SessionTracker::claim_reactivation);
        let Some(deferred) = self.deferred_setup.clone() else {
            let _reactivation = reactivation;
            return self
                .setup_updates()
                .await
                .map(|updates| updates as Box<dyn RdpServerDisplayUpdates>)
                .map_err(display_error);
        };
        if let Some(pts) = deferred
            .screen_size_pts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            self.screen_size_pts = pts;
        }
        let mut this = self.clone();
        let disconnect = Arc::clone(&deferred.disconnect);
        let task = tokio::spawn(async move {
            let _reactivation = reactivation;
            let _turn = Arc::clone(&deferred.turn).lock_owned().await;
            let audio_before = crate::AUDIO_STREAM_BUILDS.load(Ordering::Relaxed);
            let result = this.setup_updates().await;
            if audio_bound_during(
                audio_before,
                crate::AUDIO_STREAM_BUILDS.load(Ordering::Relaxed),
            ) {
                crate::REBIND_AUDIO.store(true, Ordering::Relaxed);
            }
            *deferred
                .screen_size_pts
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(this.screen_size_pts);
            result
        });
        Ok(Box::new(DeferredUpdates {
            task: Some(task),
            inner: None,
            disconnect,
        }))
    }
}

impl CaptureDisplay {
    pub(crate) fn attach_display(
        &self,
        tracker: &SessionTracker,
        size: (u16, u16),
        has_layout: bool,
    ) -> anyhow::Result<crate::virtual_display::AttachedDisplays> {
        crate::virtual_display::AttachedDisplays::attach(
            size,
            self.vd_hidpi.capable(),
            session_ui_scale(has_layout, self.vd_hidpi.ui_scale()),
            tracker.target.clone(),
            self.active_monitors.clone(),
            self.promotion.clone(),
            self.multi_monitor,
            self.main_display_while_connected,
        )
    }

    /// Queues a live resize. With --multi-monitor it also queues the
    /// single-monitor layout, so an earlier multi-monitor layout still
    /// waiting on the debounce can't be applied with this size.
    fn queue_resize(&self, width: u16, height: u16) {
        if self.multi_monitor {
            self.pending_resize.request_with_layout(width, height, None);
        } else {
            self.pending_resize.request(width, height);
        }
    }

    /// --multi-monitor: handles a mid-session layout that has several
    /// monitors, or one monitor in a multi-monitor session. Returns false to
    /// leave a one-monitor layout in a single-monitor session to the
    /// single-monitor resize.
    fn request_multi_monitor_layout(
        &mut self,
        layout: &ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout,
    ) -> bool {
        let current = self
            .session_layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let entries = layout.monitors();
        if entries.len() < 2 {
            if current.is_none() {
                return false;
            }
            // Back to one monitor (the client left full screen across its
            // monitors, say): a single-monitor session at that monitor's size.
            let Some(m) = entries.first() else {
                return true;
            };
            let (w, h) = m.dimensions();
            let (Ok(width), Ok(height)) = (u16::try_from(w), u16::try_from(h)) else {
                tracing::warn!(
                    w,
                    h,
                    "client-requested monitor size out of range — ignoring"
                );
                return true;
            };
            let size = cap_client_size(DesktopSize { width, height }, self.max_client_size);
            tracing::info!(
                w = size.width,
                h = size.height,
                "multi-monitor: the client went back to one monitor (debounced)"
            );
            self.pending_resize
                .request_with_layout(size.width, size.height, None);
            return true;
        }
        let monitors: Option<Vec<Monitor>> = entries
            .iter()
            .map(|e| {
                let (left, top) = e.position()?;
                let (w, h) = e.dimensions();
                let (w, h) = (i32::try_from(w).ok()?, i32::try_from(h).ok()?);
                Some(Monitor {
                    left,
                    top,
                    right: left.checked_add(w)?.checked_sub(1)?,
                    bottom: top.checked_add(h)?.checked_sub(1)?,
                    flags: if e.is_primary() {
                        MonitorFlags::PRIMARY
                    } else {
                        MonitorFlags::empty()
                    },
                })
            })
            .collect();
        let max = self
            .max_client_size
            .map_or((8192, 8192), |m| (m.width, m.height));
        let Some(new) = monitors
            .as_deref()
            .and_then(|m| crate::monitor_layout::Layout::from_mid_session(m, max))
        else {
            tracing::info!(
                layout = ?entries,
                "multi-monitor: ignoring a mid-session layout we can't serve"
            );
            return true;
        };
        if current.as_ref() == Some(&new) {
            return true;
        }
        let (width, height) = new.desktop();
        tracing::info!(
            monitors = new.monitors().len(),
            desktop = ?new.desktop(),
            layout = ?new.client_monitors(),
            "multi-monitor: the client's monitor layout changed — re-laying out the session (debounced)"
        );
        self.pending_resize
            .request_with_layout(width, height, Some(new));
        true
    }

    /// How much to enlarge the pointer on the HiDPI virtual display, whose
    /// cursor SkyLight returns as the 1× image (measured: a 28×40 arrow whose
    /// NSCursor has 28×40 points, at both UI scales).
    ///
    /// The factor is the session's pixels per point: with "Optimize for
    /// Retina displays" on, Windows App draws session pixels (pointer
    /// included) 1:1, so a 2x session needs a 2x pointer and a 1x session a
    /// 1x one. With `Auto` it comes from `pointer_ui_scale`, which follows
    /// the client's monitor layouts; `On` uses the session width over points.
    /// The pointer-scale cell for the capture loop to follow, with the
    /// `--cursor-scale` multiplier it applies on top. `Some` only for `Auto`
    /// on the HiDPI virtual display, where the pointer scale changes
    /// mid-capture.
    fn live_pointer_scale(&self) -> Option<(Arc<std::sync::atomic::AtomicU32>, f64)> {
        let hidpi = self
            .display_id
            .is_some_and(crate::virtual_display::is_hidpi_virtual_display);
        (hidpi && matches!(self.vd_hidpi, crate::virtual_display::HidpiPolicy::Auto(_)))
            .then(|| (self.pointer_ui_scale.clone(), self.cursor_scale))
    }

    fn pointer_scale(&self, width: u16) -> f64 {
        let hidpi = self
            .display_id
            .is_some_and(crate::virtual_display::is_hidpi_virtual_display);
        if !hidpi {
            return 1.0;
        }
        match self.vd_hidpi {
            crate::virtual_display::HidpiPolicy::Auto(_) => {
                f64::from(self.pointer_ui_scale.load(Ordering::Relaxed))
            }
            _ => f64::from(width) / self.screen_size_pts.0.max(1.0),
        }
    }

    /// Captures the virtual display's current id, recreating the display only
    /// when CoreGraphics no longer lists it. ScreenCaptureKit not listing it
    /// is not enough: while the Mac is locked with its displays asleep SCK
    /// lists no displays at all, and recreating then released a display that
    /// was still there (seen live 2026-11-24).
    fn resolve_virtual_display(&mut self, vd: &mut crate::virtual_display::VirtualDisplay) {
        let before = vd.display_id();
        match vd.ensure_live() {
            Ok(false) => {}
            Ok(true) => {
                tracing::info!(
                    old = before,
                    new = vd.display_id(),
                    "virtual display id changed; capturing the new one"
                );
                self.screen_size_pts = vd.size_pts();
                // A re-registered display lands where WindowServer puts it; keep it main.
                #[cfg(target_os = "macos")]
                if self.headless
                    && !(self.shielded_primary.is_some()
                        && crate::virtual_display::shield_keeps_physical_main())
                {
                    if let Err(e) = vd.reanchor_as_main() {
                        tracing::warn!(error = ?e, "re-anchoring the re-registered vd as main failed");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = ?e, display_id = before, "re-resolving the virtual display failed")
            }
        }
        self.display_id = Some(vd.display_id());
    }

    /// Keep the virtual display's mode in sync with the session size,
    /// returning the (possibly corrected) size to serve.
    /// [`RdpServerDisplay::updates`] runs at connect AND after every
    /// deactivation-reactivation — including the one a live client-driven
    /// resize just triggered. On a failed re-mode the session retains
    /// the negotiated size and SCK scales from the current display mode.
    fn sync_virtual_display(&mut self) -> (u16, u16) {
        let layout = self
            .session_layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // A multi-monitor session: the main display serves the primary monitor.
        let primary_size = layout.as_ref().map(|l| {
            let p = l.monitors()[l.primary()];
            (p.width, p.height)
        });
        // A single-monitor client: release the extra displays BEFORE re-moding
        // the main one. macOS refused the main display a size an extra display
        // still had (1366x768, seen live 2026-11-25) and allowed it once the
        // extra was gone. With a layout, the main display goes first, since
        // the extras are arranged around it.
        if layout.is_none() {
            self.sync_extra_displays(None);
        }
        let served = self.sync_primary_display(primary_size);
        if layout.is_some() {
            // With a layout the extra displays' arrangement also places the
            // main display (multi_monitor::ExtraDisplays::arrange).
            self.sync_extra_displays(layout.as_ref());
        } else if self.main_display_while_connected {
            self.make_primary_the_main_display();
        }
        served
    }

    /// --main-display-while-connected, one monitor: the virtual display to
    /// (0,0) as the main display, the Mac's own displays aside.
    fn make_primary_the_main_display(&mut self) {
        let Some(vd) = self.virtual_display.clone() else {
            return;
        };
        let mut vd = vd.lock().expect("virtual display mutex poisoned");
        match crate::main_display::arrange_as_main(&[(vd.display_id(), 0, 0)]) {
            Ok(true) => {
                vd.refresh_bounds();
                self.screen_size_pts = vd.size_pts();
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(
                error = format!("{e:#}"),
                "making the virtual display the main display failed"
            ),
        }
    }

    /// --multi-monitor: gives the session's non-primary monitors their own
    /// virtual displays (or releases them for a single-monitor client) and
    /// arranges all of them like the client's monitors.
    fn sync_extra_displays(&mut self, layout: Option<&crate::monitor_layout::Layout>) {
        let (Some(extras), Some(vd)) = (self.extra_displays.clone(), self.virtual_display.clone())
        else {
            return;
        };
        let mut extras = extras.lock().unwrap_or_else(|e| e.into_inner());
        let Some(layout) = layout else {
            extras.release_all();
            return;
        };
        let mut vd = vd.lock().expect("virtual display mutex poisoned");
        if let Err(e) = extras.sync(layout, &mut vd) {
            tracing::warn!(error = ?e, "multi-monitor: setting up the extra displays failed");
        }
        self.screen_size_pts = vd.size_pts();
    }

    /// Keeps the main virtual display's mode in sync: the session size, or
    /// with `mode` (a multi-monitor session) the primary monitor's size.
    /// Returns the size to serve.
    fn sync_primary_display(&mut self, mode: Option<(u16, u16)>) -> (u16, u16) {
        let (width, height) = self.desktop_size.get();
        let Some(vd) = self.virtual_display.clone() else {
            return (width, height);
        };
        let mut vd = vd.lock().expect("virtual display mutex poisoned");
        self.resolve_virtual_display(&mut vd);
        let ui_scale = session_ui_scale(mode.is_some(), self.vd_hidpi.ui_scale());
        let (mode_w, mode_h) = mode.unwrap_or((width, height));
        // Compare in pixels: on a HiDPI vd the points are the session size
        // divided by the UI scale.
        if vd.mode_px() == (u32::from(mode_w), u32::from(mode_h)) && vd.ui_scale() == ui_scale {
            return (width, height);
        }
        match vd.resize(u32::from(mode_w), u32::from(mode_h), ui_scale) {
            Ok(()) => {
                self.screen_size_pts = vd.size_pts();
                let vd_id = vd.display_id();
                tracing::info!(
                    width = mode_w,
                    height = mode_h,
                    ui_scale,
                    display_id = vd_id,
                    "virtual display re-moded to the client-requested session size"
                );
                // TWO post-re-mode fixes for the headless modes, with a
                // deliberate split on WHERE each runs — learned the hard way (each
                // has the OPPOSITE timing need):
                //   1. Re-anchor the vd at (0,0) as the system MAIN display,
                //      SYNCHRONOUSLY here on the capture path. A re-mode drifts the
                //      vd off (0,0) (back to its creation origin), moving the menu
                //      bar + Dock onto the blanked physical panel — they vanish
                //      over RDP. The re-anchor must be IMMEDIATE: done even a few
                //      hundred ms late (off-thread), the Dock has already settled
                //      on the physical panel and doesn't re-follow the main-display
                //      change. It's a fast CG config, so on-path is fine.
                //   2. Gather windows stranded off the re-moded display back onto
                //      it (the Ctrl+Alt+G sweep) — automatic because a resize is
                //      when the user expects their windows to follow. But the
                //      re-anchor is an arrangement change that triggers a
                //      WindowServer RELAYOUT, so the gather must run AFTER that
                //      settles (off-thread, ~0.7 s) and read the FINAL (0,0)
                //      bounds; too soon and it sweeps windows in a coordinate space
                //      that's about to shift → they land off-screen.
                // Headless-only (`headless`: --capture-primary/--detach-primary/
                // --shield-primary, where the vd is the only visible display);
                // skipped for plain --virtual-display, where a window off the vd
                // may be intentionally on the physical panel.
                #[cfg(target_os = "macos")]
                if self.headless {
                    // --shield-primary in keep-physical-main mode deliberately
                    // does NOT make the vd the system main display (so the lock
                    // screen stays on the visible physical panel). Re-anchoring
                    // it as main here would undo that on every resize, so skip it.
                    let skip_reanchor = self.shielded_primary.is_some()
                        && crate::virtual_display::shield_keeps_physical_main();
                    if !skip_reanchor {
                        if let Err(e) = vd.reanchor_as_main() {
                            tracing::warn!(error = ?e, "re-anchoring the vd as main after re-mode failed");
                        }
                    }
                    // Re-place the hidden panels for the new width. Install put
                    // them above the vd for the width at connect; a vd that
                    // shrank below a centred panel's width would leave that panel
                    // over both top corners, killing those hot corners. Runs in
                    // keep-physical-main shield mode too (the mirror-break
                    // displace moved the panel there), and before the re-blank
                    // below because a move is a reconfiguration, which resets
                    // the capture-primary gamma.
                    let repositioned = [
                        self.captured_primary.as_ref().and_then(|c| {
                            c.lock()
                                .expect("captured_primary poisoned")
                                .as_ref()
                                .map(|g| g.reposition_aside())
                        }),
                        self.shielded_primary.as_ref().and_then(|s| {
                            s.lock()
                                .expect("shielded_primary poisoned")
                                .as_ref()
                                .map(|g| g.reposition_aside())
                        }),
                    ];
                    for r in repositioned.into_iter().flatten() {
                        match r {
                            Ok(true) => tracing::info!(
                                vd_width = vd.size_pts().0,
                                "re-placed the hidden panels above the vd for its new width"
                            ),
                            Ok(false) => {}
                            Err(e) => tracing::warn!(
                                error = ?e,
                                "re-placing the hidden panels after re-mode failed"
                            ),
                        }
                    }
                    // 0. Re-assert the --capture-primary gamma blanking. The
                    //    re-mode (applySettings) and the re-anchor above are
                    //    display reconfigurations, and macOS RESETS the physical
                    //    panels' gamma tables on a reconfiguration — so the
                    //    all-black blanking installed at connect is lost and the
                    //    desktop shows through on resize. This immediate re-assert
                    //    (after the re-anchor, whose own reconfiguration would
                    //    otherwise undo an earlier one) covers the common case; the
                    //    LATE resets (capture re-engage / a final relayout after the
                    //    session re-enters, ~1 s in — the "quick blink after the
                    //    resize" a polling burst couldn't beat) are handled by the
                    //    post-sweep re-blanks in the thread below. (An event-driven
                    //    re-blank was tried and REMOVED: the private
                    //    CGVirtualDisplay applySettings resets gamma without
                    //    emitting a public reconfiguration event, so the callback
                    //    never fired — see the NOTE in virtual_display/mod.rs.)
                    //    No-op for --detach-primary (slot is None; that mode
                    //    disables the panel, not gamma).
                    if let Some(cap) = self.captured_primary.as_ref() {
                        if let Some(g) = cap.lock().expect("captured_primary poisoned").as_ref() {
                            let failed = g.reassert_blanking();
                            tracing::info!(
                                failed,
                                "re-asserted capture-primary blanking after re-mode"
                            );
                        }
                    }
                    // Same hook for --shield-primary: re-fit the shield windows to
                    // the panels' new frames. Cheap and idempotent (SHOW
                    // reconciles rather than stacking).
                    if let Some(sh) = self.shielded_primary.as_ref() {
                        if let Some(g) = sh.lock().expect("shielded_primary poisoned").as_ref() {
                            let failed = g.reassert_blanking();
                            tracing::info!(failed, "re-fitted shield windows after re-mode");
                        }
                    }
                    let follow_windows = self
                        .session_tracker
                        .as_ref()
                        .is_some_and(|t| t.follow_windows);
                    let session = self.virtual_display.as_ref().map(Arc::downgrade);
                    let captured_primary = self.captured_primary.clone();
                    let shielded_primary = self.shielded_primary.clone();
                    std::thread::spawn(move || {
                        // Re-blank after each window-gather sweep. DIAGNOSED from
                        // the callback trace: the vd re-mode resets the physical
                        // gamma WITHOUT emitting a CGDisplay reconfiguration event
                        // (it's the private CGVirtualDisplay applySettings), so an
                        // event-driven re-blank never fires — AND the sync
                        // re-assert on the capture path (before this thread) is
                        // undone ~700 ms later by the gather's own WindowServer
                        // relayout, which re-resets the gamma. That's the "quick
                        // blink a little less than a second after the resize". So
                        // the re-assert has to run AFTER each sweep, here.
                        let reblank = || {
                            if let Some(cap) = captured_primary.as_ref() {
                                if let Some(g) =
                                    cap.lock().expect("captured_primary poisoned").as_ref()
                                {
                                    g.reassert_blanking();
                                }
                            }
                            if let Some(sh) = shielded_primary.as_ref() {
                                if let Some(g) =
                                    sh.lock().expect("shielded_primary poisoned").as_ref()
                                {
                                    g.reassert_blanking();
                                }
                            }
                        };
                        // TWO sweeps. The re-anchor's WindowServer relayout can
                        // still be finishing well after the first sweep (it fires
                        // during the reactivation churn, so it's slow) and would
                        // re-strand windows the first sweep just placed — the
                        // "apps flicker then disappear" symptom. A second sweep
                        // after the relayout has fully settled sticks. Robust to
                        // however long the relayout takes; a no-op second sweep is
                        // cheap when the first already stuck.
                        std::thread::sleep(std::time::Duration::from_millis(700));
                        if session.as_ref().is_none_or(|s| s.strong_count() == 0) {
                            return;
                        }
                        // Reassert protection even when window gathering is disabled.
                        let gather = || {
                            if follow_windows {
                                crate::input::gather_windows_onto_display(vd_id)
                            } else {
                                0
                            }
                        };
                        let first = gather();
                        reblank();
                        std::thread::sleep(std::time::Duration::from_millis(1000));
                        if session.as_ref().is_none_or(|s| s.strong_count() == 0) {
                            return;
                        }
                        let second = gather();
                        reblank();
                        // One more after the relayout has fully settled, in case
                        // the second sweep's relayout also trails.
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        reblank();
                        if first > 0 || second > 0 {
                            tracing::info!(
                                first,
                                second,
                                display_id = vd_id,
                                "gathered stranded windows after live resize (two sweeps)"
                            );
                        }
                    });
                }
                (width, height)
            }
            Err(e) => {
                // Keep serving the size the client negotiated: by the time this
                // runs the client has already accepted it in Demand Active, so
                // switching to the display's old size would build the video
                // surface at a size the client isn't showing (a client at
                // 1728×1084 then sees the top-left quarter of a 3456×2170
                // surface). Capture scales from whatever mode the display is
                // in, and the next `updates()` retries the re-mode: a failed
                // `resize` clears `mode_px`, so the retry happens even when
                // the next client asks for the size that last succeeded.
                // Input maps onto the display's current points.
                self.screen_size_pts = vd.size_pts();
                tracing::warn!(
                    error = ?e,
                    requested_w = width,
                    requested_h = height,
                    "virtual display live resize failed — serving the requested size, \
                     scaled from the display's current mode"
                );
                (width, height)
            }
        }
    }

    /// The body of [`RdpServerDisplay::updates`], parameterized on the final
    /// session size so the virtual-display sync above decides it first.
    /// The multi-monitor capture, when this connection adopted a layout and
    /// its extra displays are up; `None` to capture one display as usual.
    #[cfg(target_os = "macos")]
    async fn build_multi_updates(
        &mut self,
        trial: &mut Option<crate::permissions::Trial>,
    ) -> Result<Option<Box<dyn RdpServerDisplayUpdates + Send>>> {
        let layout = self
            .session_layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (Some(layout), Some(extras), Some(vd)) = (
            layout,
            self.extra_displays.clone(),
            self.virtual_display.clone(),
        ) else {
            return Ok(None);
        };
        let main = vd
            .lock()
            .expect("virtual display mutex poisoned")
            .display_id();
        let extra_ids = extras.lock().unwrap_or_else(|e| e.into_inner()).ids();
        // Not every monitor got a display (creating one failed; see the
        // warning from sync_extra_displays). Serving the main display alone
        // would leave the surfaces and input sized for the layout, so end the
        // connection with the reason instead.
        if extra_ids.len() + 1 != layout.monitors().len() {
            return Err(anyhow::anyhow!(
                "multi-monitor: {} of the client's {} monitors have a virtual display; \
                 can't serve this layout (see the earlier warning)",
                extra_ids.len() + 1,
                layout.monitors().len()
            ));
        }
        let ids = crate::capture_multi::display_ids(&layout, main, &extra_ids);
        *self
            .active_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((layout.clone(), ids.clone()));
        let mut updates = crate::capture_multi::MultiCaptureUpdates::start(
            &layout,
            &ids,
            self.fps,
            self.gfx.clone(),
            self.cursor_scale,
            self.flush_frames,
            self.display_suppressed.clone(),
            self.desktop_size.clone(),
            self.pending_resize.clone(),
            self.suppress_next_adopt.clone(),
            crate::capture_multi::Relayout {
                session_layout: self.session_layout.clone(),
                active_monitors: self.active_monitors.clone(),
                tracker: self
                    .session_tracker
                    .clone()
                    .expect("multi-monitor uses virtual displays"),
                primary: Arc::downgrade(&vd),
            },
        )
        .await
        .map_err(screen_recording_denied)?;
        updates.trial = trial.take();
        Ok(Some(Box::new(updates)))
    }

    /// The slow part of `updates()`: wake the displays, bring the virtual
    /// display(s) to the session's layout, start capture.
    async fn setup_updates(&mut self) -> Result<Box<dyn RdpServerDisplayUpdates + Send>> {
        let _starting = self.session_tracker.as_ref().map(SessionTracker::starting);
        // Reconnecting clients must not repeatedly request permission via SCK
        // (or disturb the local layout for a session we cannot capture).
        #[cfg(target_os = "macos")]
        let trial = crate::permissions::Trial::begin()
            .map_err(|_| anyhow::anyhow!(ScreenRecordingDenied))?;
        let session_tracker = self.session_tracker.clone();
        let mut gate = match &session_tracker {
            Some(t) => Some(t.display_for_setup().await),
            None => None,
        };
        let handoff = gate.as_ref().is_some_and(|slot| slot.is_some())
            && session_tracker.as_ref().is_some_and(|tracker| {
                tracker.privacy.is_some() && tracker.begin_protected_setup()
            });
        // Lock only on a completed disconnect, never on a new transport.
        // A protected reconnect keeps the same helper and input barrier.
        // With the displays asleep ScreenCaptureKit lists none, so wake them
        // first (only when asleep). The wait polls with thread::sleep; keep it
        // off the task that also carries input and audio.
        tokio::task::spawn_blocking(|| {
            crate::virtual_display::wake_displays_and_wait(Duration::from_secs(2))
        })
        .await
        .ok();
        let Some(tracker) = self.session_tracker.clone() else {
            let (width, height) = self.desktop_size.get();
            return self
                .build_updates(
                    width,
                    height,
                    #[cfg(target_os = "macos")]
                    trial,
                )
                .await;
        };

        // IronRDP calls updates() after validation and size negotiation, and
        // again on a resize. Create once at the negotiated primary size.
        let mut slot = gate.take().expect("virtual display gate");
        let fresh = slot.is_none();

        if fresh {
            *slot = tracker.parked.lock().unwrap().take();
            if let Some(parked) = slot.as_mut() {
                parked.resume();
            }
        }
        if slot.is_none() {
            let primary = self
                .session_layout
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|layout| {
                    let p = layout.monitors()[layout.primary()];
                    (p.width, p.height)
                });
            let size = primary.unwrap_or_else(|| self.desktop_size.get());
            *slot = Some(self.attach_display(&tracker, size, primary.is_some())?);
        }
        if fresh {
            tracker.aborted.store(false, Ordering::SeqCst);
            // The watcher takes the same lock. Even if setup fails or is
            // cancelled before a CountedUpdates exists it must free the set.
            tracker.notify.notify_one();
        }
        let displays = slot.as_ref().expect("session displays attached");
        if handoff {
            anyhow::ensure!(
                !tracker.is_aborted(),
                "cannot resume an unprotected desktop"
            );
            let privacy = tracker.privacy.as_ref().unwrap();
            if privacy.reconcile()? {
                privacy.settle().await?;
            }
        }
        let mut setup = self.clone();
        setup.virtual_display = Some(displays.primary.clone());
        setup.extra_displays = displays.extras.clone();
        setup.screen_size_pts = displays
            .primary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .size_pts();
        let (width, height) = setup.sync_virtual_display();
        #[cfg(target_os = "macos")]
        if !self.headless && self.promotion.is_none() && !self.main_display_while_connected {
            displays.preserve_extended();
        }
        self.screen_size_pts = setup.screen_size_pts;
        #[cfg(target_os = "macos")]
        if self.promotion.is_some() {
            let mut vd = displays.primary.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(error) = vd.reanchor_as_main() {
                tracing::warn!(%error, "re-anchoring --make-primary after a virtual resize failed");
            }
        }
        #[cfg(target_os = "macos")]
        {
            let mut vd = displays.primary.lock().unwrap_or_else(|e| e.into_inner());
            let id = vd
                .refresh_id()
                .ok_or_else(|| anyhow::anyhow!("virtual display unavailable before capture"))?;
            anyhow::ensure!(
                setup.display_id == Some(id),
                "virtual display changed during setup"
            );
        }
        if let Some(privacy) = &tracker.privacy {
            if fresh {
                privacy.engage(displays.id()).await?;
            }
            anyhow::ensure!(
                !tracker.aborted.load(Ordering::SeqCst),
                "session protection failed"
            );
        }
        let updates = setup
            .build_updates(
                width,
                height,
                #[cfg(target_os = "macos")]
                trial,
            )
            .await?;
        if let Some(privacy) = &tracker.privacy {
            // Capture startup may span a dock wake. Check again before
            // publishing the input target or handing frames to IronRDP.
            if privacy.reconcile()? {
                privacy.settle().await?;
            }
        }
        displays.ready();
        if tracker.privacy.is_some() {
            tracker.protected_ready(fresh || handoff);
        }
        Ok(updates)
    }

    async fn build_updates(
        &mut self,
        width: u16,
        height: u16,
        #[cfg(target_os = "macos")] mut trial: Option<crate::permissions::Trial>,
    ) -> Result<Box<dyn RdpServerDisplayUpdates + Send>> {
        // --multi-monitor with an adopted layout: one stream per monitor,
        // composited (src/capture_multi.rs).
        *self
            .active_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(target_os = "macos")]
        if let Some(inner) = self.build_multi_updates(&mut trial).await? {
            return Ok(match self.session_tracker.clone() {
                Some(tracker) => Box::new(CountedUpdates::new(inner, tracker)),
                None => inner,
            });
        }
        #[cfg(target_os = "macos")]
        let inner: Box<dyn RdpServerDisplayUpdates + Send> = {
            let mut updates = macos::ScreenCaptureUpdates::start(
                width,
                height,
                self.fps,
                self.display_id,
                self.virtual_display.as_ref().map(Arc::downgrade),
                self.cursor_scale * self.pointer_scale(width),
                self.gfx.clone(),
                self.keyframe_on_change,
                self.click_signal.clone(),
                self.flush_frames,
                self.capture_nv12,
                self.display_suppressed.clone(),
                self.auto_size,
                self.stretch,
                self.desktop_size.clone(),
                self.pending_resize.clone(),
                self.suppress_next_adopt.clone(),
                self.live_pointer_scale(),
            )
            .await
            .map_err(screen_recording_denied)?;
            updates.trial = trial;
            Box::new(updates)
        };
        #[cfg(not(target_os = "macos"))]
        let inner: Box<dyn RdpServerDisplayUpdates + Send> =
            Box::new(stub::StubUpdates::new(width, height)?);
        Ok(match self.session_tracker.clone() {
            Some(tracker) => Box::new(CountedUpdates::new(inner, tracker)),
            None => inner,
        })
    }
}

mod bitmap;

/// Max pixels per emitted legacy `BitmapUpdate`. The bitmap encoder packs a
/// whole rect into one update PDU (one RLE rectangle per ~`65535/(w*4)`
/// rows); mstsc renders a single ~1280×720 (≈0.9 MP) update but DROPS a
/// 1920×1080 (≈2.1 MP) one — a per-update size/rectangle-count limit — so
/// the big initial full-frame paint of a virtual display never shows
/// (only the small ticking-clock dirty-rects render). Splitting tall rects
/// into strips at or below this proven-good size keeps every update
/// renderable. FreeRDP accepts either; it just sees more, smaller updates.
///
/// Pure rect math (no platform deps) — lives at file scope so it is
/// unit-tested on every target; `mod macos` reaches it via `use super::*`.
const MAX_BITMAP_UPDATE_PIXELS: u32 = 1280 * 720;

/// Decide the capture scaling mode from the configured session size vs the
/// display's `native` (points) and `backing` (HiDPI pixels) sizes. Pure (no
/// platform deps) so it's unit-tested on every target; complements the input
/// side ([`crate::input`]'s `map_client_to_display`, which consumes the
/// resulting letterbox flag). Returns `(scaled, letterbox)`:
///
/// - `scaled`: SCK is scaling — the configured size matches neither
///   native points NOR backing pixels — so its dirty-rects arrive in source
///   coords and misalign; compare output pixels. A 1:1 native OR backing
///   capture (the `--hidpi` path) keeps dirty-rects valid, so it's `false`.
/// - `letterbox`: preserve the Mac's aspect ratio with black bars instead of
///   stretching to fill — only when scaling on the auto-size path and `--stretch`
///   is not set. No scaling ⇒ nothing to letterbox.
fn capture_scaling_mode(
    native: (u16, u16),
    backing: (u16, u16),
    configured: (u16, u16),
    auto_size: bool,
    stretch: bool,
) -> (bool, bool) {
    let scaled = !(native == configured || backing == configured);
    let letterbox = scaled && auto_size && !stretch;
    (scaled, letterbox)
}

/// Whether SCK needs a 1/fps minimum frame interval. On a display refreshing
/// no faster than `fps` (0.5 Hz slack so 59.94 counts as 60) the cap saves no
/// frames but makes SCK hold each one back to its pacing slot, adding latency.
/// An unknown refresh rate (0) keeps the cap.
fn sck_needs_frame_cap(fps: u32, display_hz: f64) -> bool {
    !(display_hz > 0.0 && display_hz <= f64::from(fps) + 0.5)
}

/// Split a rect into horizontal strips each ≤ [`MAX_BITMAP_UPDATE_PIXELS`].
/// Returns the rect unchanged when it already fits.
pub(crate) fn split_strips(x: u16, y: u16, w: u16, h: u16) -> Vec<(u16, u16, u16, u16)> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    if u32::from(w) * u32::from(h) <= MAX_BITMAP_UPDATE_PIXELS {
        return vec![(x, y, w, h)];
    }
    let strip_rows =
        u16::try_from((MAX_BITMAP_UPDATE_PIXELS / u32::from(w)).max(1)).unwrap_or(u16::MAX);
    let mut out = Vec::new();
    let mut row = 0u16;
    while row < h {
        let sh = strip_rows.min(h - row);
        out.push((x, y + row, w, sh));
        row += sh;
    }
    out
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::*;

    use anyhow::{anyhow, Context};
    use screencapturekit::cm::CMSampleBuffer;
    use screencapturekit::cv::{CVPixelBuffer, CVPixelBufferLockFlags};
    use screencapturekit::prelude::{
        CGRect, CMTime, PixelFormat as SckPixelFormat, SCContentFilter, SCDisplay, SCError,
        SCStream, SCStreamConfiguration, SCStreamOutputType,
    };
    use screencapturekit::stream::delegate_trait::ErrorHandler;

    /// SCK's surface-pool depth: its default (3) plus one for the frame the
    /// flush burst keeps retained (`ScreenCaptureUpdates::last_frame`), so
    /// holding it doesn't shrink the headroom SCK had before.
    pub(crate) const SCK_QUEUE_DEPTH: u32 = 4;

    /// SCK's surface-pool depth in NV12 mode (its maximum). There the encoder
    /// holds capture surfaces too — VideoToolbox retains each frame until it is
    /// encoded — on top of the async buffer, the frame being handled, and the
    /// retained flush frame.
    const SCK_QUEUE_DEPTH_NV12: u32 = 8;

    /// How long the shared SuppressOutput flag must remain `true` before
    /// the gate engages. A real minimize lasts seconds-to-minutes and
    /// trips easily; backpressure flaps under heavy local CPU/IO last
    /// tens of ms and are filtered out. 1 second is comfortably between.
    pub(crate) const SUPPRESS_DEBOUNCE: Duration = Duration::from_secs(1);

    /// Samples kept for a consumer that falls behind; the oldest is dropped.
    const SAMPLE_BUFFER: usize = 4;

    struct SampleQueue<S = CMSampleBuffer> {
        samples: std::collections::VecDeque<S>,
        /// On the bitmap path keep the newest paint while the writer drains.
        latest_only: bool,
        /// What changed in samples dropped because the consumer fell behind.
        lost: LostDamage,
        stopped: bool,
    }

    impl<S> Default for SampleQueue<S> {
        fn default() -> Self {
            Self {
                samples: std::collections::VecDeque::new(),
                latest_only: false,
                lost: LostDamage::Nothing,
                stopped: false,
            }
        }
    }

    /// What `SampleQueue` needs from a sample when it has to drop one.
    trait SampleDamage {
        /// False for an idle sample, which changed nothing.
        fn changed(&self) -> bool;
        /// A content sample missing its image must not displace a usable one.
        fn has_image(&self) -> bool {
            true
        }
        /// The sample's dirty rects (`None`: unknown).
        fn damage(&self) -> Option<Vec<CGRect>>;
    }

    impl SampleDamage for CMSampleBuffer {
        fn changed(&self) -> bool {
            self.frame_status().is_none_or(|s| s.has_content())
        }
        fn has_image(&self) -> bool {
            self.image_buffer().is_some()
        }
        fn damage(&self) -> Option<Vec<CGRect>> {
            self.dirty_rects()
        }
    }

    impl<S: SampleDamage> SampleQueue<S> {
        /// Fold any backlog already present at the first legacy paint.
        fn set_latest_only(&mut self, on: bool) {
            self.latest_only = on;
            if on {
                for sample in std::mem::take(&mut self.samples) {
                    self.push(sample);
                }
            }
        }

        /// Queue a sample from SCK, dropping the oldest when the consumer has
        /// fallen behind and keeping what it changed.
        fn push(&mut self, sample: S) {
            if self.latest_only {
                // An idle notification after a final keystroke must not evict
                // that last paint. Skipping any real change forces a pixel
                // comparison against the last bitmap handed to the encoder.
                if !sample.changed() {
                    return;
                }
                if !sample.has_image() {
                    // Keep one missing-image marker *after* the last good
                    // sample. The consumer then knows to compare the next
                    // image even if it already consumed the good one.
                    if self.samples.back().is_some_and(|s| !s.has_image()) {
                        return;
                    }
                } else if !self.samples.is_empty() {
                    self.lost = LostDamage::Full;
                    self.samples.clear();
                }
            }
            if self.samples.len() >= SAMPLE_BUFFER {
                // Even before choosing a codec, idle notifications must not
                // evict the last image while a desktop has stopped changing.
                if !sample.changed() {
                    return;
                }
                if let Some(dropped) = self.samples.pop_front() {
                    // Once the next frame is checked in full, rects add nothing.
                    if dropped.changed() && !self.lost.is_full() {
                        self.lost.add(dropped.damage());
                    }
                }
            }
            self.samples.push_back(sample);
        }

        /// The oldest queued sample, with what changed in samples dropped
        /// before it.
        fn pop(&mut self) -> Option<(S, LostDamage)> {
            let sample = self.samples.pop_front()?;
            Some((sample, std::mem::take(&mut self.lost)))
        }
    }

    /// Past this many lost rects, compare the entire output for damage.
    const MAX_LOST_RECTS: usize = 64;

    /// The changed areas of samples dropped before the consumer saw them.
    /// SCK's dirty rects only describe the change from the frame before, so
    /// a dropped sample's areas must be sent with the next one, or the
    /// legacy (bitmap) path leaves those areas stale on the client until
    /// something else changes there. (EGFX sends whole frames and doesn't
    /// need this.)
    #[derive(Debug, Default, PartialEq)]
    pub(crate) enum LostDamage {
        #[default]
        Nothing,
        Rects(Vec<CGRect>),
        /// Damage is unknown. Compare the whole frame in output space.
        Full,
    }

    impl LostDamage {
        fn is_full(&self) -> bool {
            matches!(self, Self::Full)
        }

        /// Record the dirty rects of a dropped sample (`None`: unknown).
        fn add(&mut self, rects: Option<Vec<CGRect>>) {
            *self = match (std::mem::take(self), rects) {
                (Self::Full, _) | (_, None) => Self::Full,
                (Self::Nothing, Some(all)) => Self::capped(all),
                (Self::Rects(mut all), Some(r)) => {
                    all.extend(r);
                    Self::capped(all)
                }
            };
        }

        fn capped(all: Vec<CGRect>) -> Self {
            if all.len() > MAX_LOST_RECTS {
                Self::Full
            } else {
                Self::Rects(all)
            }
        }

        /// Fold in damage lost earlier.
        fn absorb(&mut self, other: LostDamage) {
            match other {
                Self::Nothing => {}
                Self::Full => self.add(None),
                Self::Rects(r) => self.add(Some(r)),
            }
        }

        /// The rects to send for a sample whose own dirty rects are
        /// `current`, adding what was lost before it. `None` means the
        /// whole frame must be checked.
        fn merge(self, current: Option<Vec<CGRect>>) -> Option<Vec<CGRect>> {
            match (self, current) {
                (Self::Full, _) | (_, None) => None,
                (Self::Nothing, current) => current,
                (Self::Rects(mut lost), Some(current)) => {
                    lost.extend(current);
                    Some(lost)
                }
            }
        }
    }

    #[derive(Default)]
    struct Samples {
        queue: std::sync::Mutex<SampleQueue>,
        ready: tokio::sync::Notify,
    }

    // Follow a re-created display without extending its session lifetime.
    type SessionDisplay = std::sync::Weak<std::sync::Mutex<crate::virtual_display::VirtualDisplay>>;

    /// An SCK display capture whose `next()` returns `None` once SCK stops it.
    /// `AsyncSCStream` has no delegate, so a stream SCK stops (its display went
    /// away, as on display sleep) would leave `next()` pending forever.
    pub(crate) struct DisplayStream {
        stream: SCStream,
        samples: Arc<Samples>,
    }

    impl DisplayStream {
        /// Stops the capture. Dropping a `DisplayStream` doesn't: the crate's
        /// `SCStream` drop only releases its reference, and a capture left
        /// running keeps its slot (leaked streams starve capture).
        pub(crate) fn stop(&self) {
            let _ = self.stream.stop_capture();
        }

        pub(crate) fn start(
            display: &SCDisplay,
            config: &SCStreamConfiguration,
        ) -> Result<Self, SCError> {
            let filter = SCContentFilter::create()
                .with_display(display)
                .with_excluding_windows(&[])
                .build();
            let samples = Arc::new(Samples::default());
            let on_stop = Arc::clone(&samples);
            let mut stream = SCStream::new_with_delegate(
                &filter,
                config,
                ErrorHandler::new(move |error| {
                    tracing::warn!(%error, "SCK stopped the capture");
                    on_stop.queue.lock().unwrap().stopped = true;
                    on_stop.ready.notify_one();
                }),
            );
            let on_sample = Arc::clone(&samples);
            stream.add_output_handler(
                move |sample, _| {
                    on_sample.queue.lock().unwrap().push(sample);
                    on_sample.ready.notify_one();
                },
                SCStreamOutputType::Screen,
            );
            stream.start_capture()?;
            Ok(Self { stream, samples })
        }

        /// The next sample, with what changed in samples dropped before it.
        pub(crate) async fn next(&self) -> Option<(CMSampleBuffer, LostDamage)> {
            loop {
                {
                    let mut q = self.samples.queue.lock().unwrap();
                    if let Some(next) = q.pop() {
                        return Some(next);
                    }
                    if q.stopped {
                        return None;
                    }
                }
                self.samples.ready.notified().await;
            }
        }
    }

    #[cfg(test)]
    mod lost_damage_tests {
        use super::*;

        fn r(x: f64) -> CGRect {
            CGRect {
                x,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            }
        }

        /// A stand-in for an SCK sample: its dirty rects, or `None` for an
        /// idle sample.
        struct Fake(Option<Option<Vec<CGRect>>>);

        impl SampleDamage for Fake {
            fn changed(&self) -> bool {
                self.0.is_some()
            }
            fn damage(&self) -> Option<Vec<CGRect>> {
                self.0.clone().flatten()
            }
        }

        fn fake(x: f64) -> Fake {
            Fake(Some(Some(vec![r(x)])))
        }

        #[test]
        fn bitmap_backlog_keeps_the_latest_paint_even_when_the_screen_goes_idle() {
            let mut q = SampleQueue::<Fake>::default();
            q.push(fake(1.0));
            q.push(fake(2.0));
            q.set_latest_only(true);
            for i in 3..=20 {
                q.push(fake(f64::from(i)));
            }
            for _ in 0..10 {
                q.push(Fake(None));
            }
            let (sample, lost) = q.pop().unwrap();
            assert_eq!(sample.damage(), Some(vec![r(20.0)]));
            assert_eq!(lost, LostDamage::Full);
            assert!(q.pop().is_none());
            q.push(fake(21.0));
            assert_eq!(q.pop().unwrap().1, LostDamage::Nothing);
            // An EGFX takeover restores the original FIFO.
            q.set_latest_only(false);
            q.push(fake(22.0));
            q.push(fake(23.0));
            assert_eq!(q.pop().unwrap().0.damage(), Some(vec![r(22.0)]));
        }

        #[test]
        fn missing_images_keep_the_last_picture_and_force_a_later_comparison() {
            struct Frame(bool);
            impl SampleDamage for Frame {
                fn changed(&self) -> bool {
                    true
                }
                fn has_image(&self) -> bool {
                    self.0
                }
                fn damage(&self) -> Option<Vec<CGRect>> {
                    None
                }
            }
            let mut q = SampleQueue::<Frame>::default();
            q.set_latest_only(true);
            q.push(Frame(true));
            for _ in 0..10 {
                q.push(Frame(false));
            }
            assert!(q.pop().unwrap().0.has_image());
            assert!(!q.pop().unwrap().0.has_image());
            assert!(q.pop().is_none());

            q.push(Frame(false));
            q.push(Frame(true));
            let (paint, lost) = q.pop().unwrap();
            assert!(paint.has_image());
            assert_eq!(lost, LostDamage::Full);
        }

        #[test]
        fn idle_samples_cannot_evict_the_last_picture_during_negotiation() {
            let mut q = SampleQueue::<Fake>::default();
            q.push(fake(3.0));
            for _ in 0..20 {
                q.push(Fake(None));
            }
            assert_eq!(q.pop().unwrap().0.damage(), Some(vec![r(3.0)]));
        }

        #[test]
        fn a_sample_dropped_from_a_full_queue_reaches_the_next_frames_update() {
            let mut q = SampleQueue::<Fake>::default();
            for x in 1..=SAMPLE_BUFFER {
                q.push(fake(x as f64));
            }
            // The consumer fell behind: the oldest (x = 1) is dropped.
            q.push(fake(9.0));

            let (sample, lost) = q.pop().unwrap();
            assert_eq!(sample.damage(), Some(vec![r(2.0)]));
            assert_eq!(lost.merge(sample.damage()), Some(vec![r(1.0), r(2.0)]));
            // Taken once: the following frames carry only their own rects.
            let (sample, lost) = q.pop().unwrap();
            assert_eq!(lost.merge(sample.damage()), Some(vec![r(3.0)]));
        }

        /// A full queue whose oldest sample is `first`, then one more push.
        fn overflow(first: Fake) -> SampleQueue<Fake> {
            let mut q = SampleQueue::<Fake>::default();
            q.push(first);
            for x in 2..=SAMPLE_BUFFER {
                q.push(fake(x as f64));
            }
            q.push(fake(9.0));
            q
        }

        #[test]
        fn dropping_an_idle_sample_loses_nothing() {
            assert_eq!(overflow(Fake(None)).lost, LostDamage::Nothing);
        }

        #[test]
        fn dropping_a_sample_with_unknown_rects_sends_the_next_frame_whole() {
            let (sample, lost) = overflow(Fake(Some(None))).pop().unwrap();
            assert_eq!(lost.merge(sample.damage()), None);
        }

        #[test]
        fn once_the_next_frame_goes_whole_further_drops_are_not_inspected() {
            struct Unread;
            impl SampleDamage for Unread {
                fn changed(&self) -> bool {
                    true
                }
                fn damage(&self) -> Option<Vec<CGRect>> {
                    panic!("rects read after the lost damage was already Full")
                }
            }
            let mut q = SampleQueue::<Unread> {
                lost: LostDamage::Full,
                ..Default::default()
            };
            for _ in 0..=SAMPLE_BUFFER {
                q.push(Unread);
            }
            assert_eq!(q.lost, LostDamage::Full);
        }

        #[test]
        fn a_dropped_samples_rects_go_out_with_the_next_frame() {
            let mut lost = LostDamage::default();
            lost.add(Some(vec![r(1.0)]));
            lost.add(Some(vec![r(2.0)]));
            assert_eq!(
                lost.merge(Some(vec![r(3.0)])),
                Some(vec![r(1.0), r(2.0), r(3.0)])
            );
        }

        #[test]
        fn nothing_lost_keeps_the_frames_own_rects() {
            assert_eq!(
                LostDamage::Nothing.merge(Some(vec![r(3.0)])),
                Some(vec![r(3.0)])
            );
            assert_eq!(LostDamage::Nothing.merge(None), None);
        }

        #[test]
        fn unknown_or_too_much_lost_damage_sends_the_whole_frame() {
            let mut lost = LostDamage::default();
            lost.add(Some(vec![r(1.0)]));
            lost.add(None);
            assert_eq!(lost, LostDamage::Full);
            lost.add(Some(vec![r(2.0)]));
            assert_eq!(lost.merge(Some(vec![r(3.0)])), None);

            let mut many = LostDamage::default();
            many.add(Some(vec![r(1.0); MAX_LOST_RECTS + 1]));
            assert_eq!(many, LostDamage::Full);

            let mut lost = LostDamage::default();
            lost.add(Some(vec![r(1.0)]));
            assert_eq!(lost.merge(None), None);
        }

        #[test]
        fn absorb_accumulates_across_consumer_skips() {
            let mut acc = LostDamage::default();
            acc.absorb(LostDamage::Rects(vec![r(1.0)]));
            acc.absorb(LostDamage::Nothing);
            acc.absorb(LostDamage::Rects(vec![r(2.0)]));
            assert_eq!(acc, LostDamage::Rects(vec![r(1.0), r(2.0)]));
            acc.absorb(LostDamage::Full);
            assert_eq!(acc, LostDamage::Full);
        }
    }

    /// One baseline per capture. In BGRA mode keep a reference to the last
    /// surface (the same extra SCK slot used for EGFX's flush frame). In
    /// NV12 mode swap the two conversion buffers to avoid a frame copy.
    #[derive(Default)]
    struct LegacyBitmap {
        previous: Option<CVPixelBuffer>,
        converted: Vec<u8>,
        scratch: Vec<u8>,
    }

    impl LegacyBitmap {
        fn reset(&mut self, stream: &DisplayStream) {
            if self.previous.is_some() {
                *self = Self::default();
                stream.samples.queue.lock().unwrap().set_latest_only(false);
            }
        }

        fn enqueue(
            &mut self,
            pb: &CVPixelBuffer,
            nv12: bool,
            native: Option<&[crate::refine::TileRect]>,
            stream: &DisplayStream,
            pending: &mut std::collections::VecDeque<DisplayUpdate>,
        ) -> Result<()> {
            let guard = pb
                .lock(CVPixelBufferLockFlags::READ_ONLY)
                .map_err(|e| anyhow!("CVPixelBuffer::lock OSStatus {e}"))?;
            let w = u16::try_from(guard.width()).context("pixel buffer width > u16")?;
            let h = u16::try_from(guard.height()).context("pixel buffer height > u16")?;
            let (src, stride): (&[u8], usize) = if nv12 {
                nv12_to_bgra(&guard, &mut self.scratch)?;
                (&self.scratch, usize::from(w) * 4)
            } else {
                (guard.as_slice(), guard.bytes_per_row())
            };
            let rects = {
                let prev = self
                    .previous
                    .as_ref()
                    .filter(|p| p.width() == pb.width() && p.height() == pb.height());
                if nv12 {
                    bitmap::damage(
                        prev.map(|_| self.converted.as_slice()),
                        src,
                        stride,
                        w,
                        h,
                        None,
                    )
                } else {
                    let locked = prev
                        .and_then(|p| p.lock(CVPixelBufferLockFlags::READ_ONLY).ok())
                        .filter(|p| p.bytes_per_row() == stride);
                    bitmap::damage(
                        locked.as_ref().map(|p| p.as_slice()),
                        src,
                        stride,
                        w,
                        h,
                        native,
                    )
                }
            };
            // Drain all these strips before taking the next sample. An EGFX
            // promotion can discard queued strips, and resets this baseline.
            for r in rects {
                for (x, y, w, h) in split_strips(r.x, r.y, r.w, r.h) {
                    if let Some(update) = rect_update(src, stride, x, y, w, h) {
                        pending.push_back(update);
                    }
                }
            }
            if nv12 {
                std::mem::swap(&mut self.converted, &mut self.scratch);
            }
            if self.previous.is_none() {
                stream.samples.queue.lock().unwrap().set_latest_only(true);
            }
            self.previous = Some(pb.clone());
            Ok(())
        }
    }

    pub struct ScreenCaptureUpdates {
        pub(super) trial: Option<crate::permissions::Trial>,
        stream: DisplayStream,
        /// What `stream` captures, kept to reopen it after SCK stops it.
        display_id: u32,
        /// Whether `display_id` is the virtual display, which can come back under a new id.
        session_display: Option<SessionDisplay>,
        stream_config: SCStreamConfiguration,
        pending: std::collections::VecDeque<DisplayUpdate>,
        /// The bitmap baseline is independent of the EGFX flush/refine frame.
        legacy: LegacyBitmap,
        first_frame_logged: bool,
        /// SCK scales into the session size, so damage hints are in source
        /// coordinates. Compare the output pixels instead.
        scaled: bool,
        cursor: CursorState,
        /// Last time the cursor shape was polled (`None` = never → poll
        /// immediately so the client gets its initial pointer). Each poll is a
        /// synchronous `SLSGetGlobalCursorData` WindowServer IPC sitting inline
        /// on the capture/encode path, and shape changes are human-timescale —
        /// so polling is throttled to ~15 Hz instead of once per 60 fps frame.
        /// Time-based, NOT identity-gated, so animated cursors (beachball /
        /// watch) still animate — just at ~15 fps (the identity-gate variant
        /// froze them entirely; see the cursor-animation feedback note).
        last_cursor_poll: Option<Instant>,
        /// EGFX frame sink; `None` with `--no-h264`.
        gfx: Option<crate::h264::Gfx>,
        /// On-demand-keyframe tuning (`--keyframe-on-change`). When disabled, no
        /// dirty-area work is done for keyframe decisions.
        keyframe_on_change: KeyframeOnChange,
        /// Rising-edge state for `keyframe_on_change`: true means "ready to fire
        /// on the next large change". Cleared when one fires; re-armed once the
        /// dirty area subsides below half the threshold (hysteresis). Stops
        /// sustained churn (e.g. video) from forcing an IDR every frame.
        kf_armed: bool,
        /// Mouse-click hint for the post-click keyframe-threshold drop. Only
        /// consulted when `keyframe_on_change.enabled`.
        click_signal: Option<ClickSignal>,
        /// Interval between SCK frames (1/fps). Doubles as the flush-burst
        /// timeout: when SCK goes idle we wait at most this long before
        /// re-submitting the last frame to drain mstsc's presentation buffer.
        frame_interval: Duration,
        /// How many trailing flush frames to re-send after each change
        /// (`--flush-frames`). Each is a tiny skip-P-frame; mstsc needs ≥2 to
        /// display a frame, default 4 gives margin. 0 disables the burst.
        flush_frames: u32,
        /// Trailing flush re-submits remaining after the last real change
        /// (EGFX/H.264 path only). SCK stops delivering frames on a static
        /// screen, so the last change before a pause (e.g. the final keystroke)
        /// would otherwise sit in mstsc's ~2-frame AVC420 presentation buffer
        /// until the next on-screen change or the periodic keyframe — that's
        /// the "typing follows the keyframe" lag. We re-submit the last frame
        /// `flush_frames` times to push it through within a couple of frame
        /// intervals. Stays 0 (no-op) on the legacy bitmap path.
        flush_remaining: u32,
        /// Last frame submitted to EGFX, re-encoded as cheap skip-P-frames
        /// during a flush burst. Held as a retained SCK pixel buffer rather
        /// than a byte copy: copying the whole frame after every submit was
        /// ~20% of macrdp's CPU at a large virtual display, and the flush
        /// path only reads it on the few idle-edge ticks. Holding it pins one
        /// surface of SCK's pool, which is why the stream's queue depth is
        /// one above SCK's default (see `SCK_QUEUE_DEPTH`).
        last_frame: Option<CVPixelBuffer>,
        /// Color limit for the lossless text refinement (see
        /// `crate::refine::color_share`): looser when SCK scales the picture.
        refine_color_share: usize,
        /// EGFX may still take over the current legacy picture. Its reference
        /// already lives in `legacy.previous`, even on a static screen.
        egfx_pending_frame: bool,
        /// Start of the legacy hold while EGFX negotiates.
        started_at: Instant,
        /// Capturing NV12 for the encoder (`--capture-nv12`). Frames that still
        /// ship as legacy bitmaps (before EGFX is ready, or a client without
        /// AVC) are converted back to BGRA on the CPU.
        nv12: bool,
        /// Shared "client minimized" flag — see [`super::CaptureDisplay::display_suppressed`].
        /// `None` disables the gate.
        display_suppressed: Option<SuppressedFlag>,
        /// Last observed value of `display_suppressed`, used to detect the
        /// false→true→false transition. On the un-suppress edge we force an
        /// IDR keyframe so the client resumes from a fresh reference frame
        /// (the P-frames we would have sent during the suppress depend on a
        /// state mstsc no longer has).
        was_suppressed: bool,
        /// Local "first observed suppress=true" timestamp for debouncing.
        /// `None` while the shared flag reads `false`; set to `Some(Instant::now())`
        /// the first iteration we read `true`. The suppress gate only fires
        /// after `elapsed >= SUPPRESS_DEBOUNCE` — so a real multi-second
        /// minimize trips it normally, but transient flaps under wire
        /// pressure (mstsc backs off for tens of ms when the encoded backlog
        /// is too large, then resumes) don't. Without this, those flaps
        /// stop/start the video pipeline rapidly under heavy local CPU/IO
        /// (cargo build) and the audio mute thrashes — both audible as
        /// stutter even though no real minimize happened.
        suppressed_since: Option<Instant>,
        /// True once the EGFX encoder has accepted at least one
        /// frame for this session (i.e., `gfx.submit_bgra` returned
        /// `Ok(true)`). The suppress gate is a no-op until this is set —
        /// mstsc's normal connect handshake includes a
        /// `SuppressOutput { None }` *before* its display surface is
        /// fully initialized, and stopping the first EGFX frame from
        /// going through leaves mstsc with nothing to display + a
        /// half-initialized surface that doesn't recover when we
        /// un-suppress. FreeRDP doesn't do this. Tracking
        /// "we've delivered the first frame" gives us a clean
        /// "client is fully wired up" signal that's stricter than just
        /// "connected" but cheap to maintain.
        first_egfx_frame_sent: bool,
        /// `last_frame` holds a frame captured while EGFX was still being
        /// negotiated (legacy hold) and not yet sent anywhere. SCK sends
        /// nothing more on a static screen, so the loop submits this frame to
        /// EGFX once it is ready, or sends it as a legacy update when the hold
        /// ends without EGFX.
        held_frame: bool,
        /// Changes from samples whose areas weren't sent yet (dropped by the
        /// sample buffer or skipped here), checked on the next legacy frame.
        lost_damage: LostDamage,
        /// Client-driven live-resize request (window drag), debounced — see
        /// `super::CaptureDisplay::pending_resize`. Polled once per loop
        /// iteration; once settled, changes `desktop_size` and returns a
        /// `DisplayUpdate::Resize` — the same core-reactivation route as the
        /// blank-recovery case above, but actually changing the size. On the
        /// EGFX path the per-connection surface/encoder state is reset first
        /// (`Gfx::reset_for_live_resize`) so the post-reactivation rebuild
        /// starts from scratch at the new size.
        pending_resize: PendingResize,
        /// The shared session size, so a settled `pending_resize` can be
        /// written back into it before emitting `DisplayUpdate::Resize` —
        /// input scaling and the H.264 pipeline (via `Gfx::desktop_size`) read
        /// this cell directly, so it must be current before the reactivation
        /// round-trips back through `request_initial_size`.
        desktop_size: SharedDesktopSize,
        /// See `CaptureDisplay::suppress_next_adopt`. Set right before this
        /// loop returns a server-driven `DisplayUpdate::Resize`, so the
        /// reactivation's `request_initial_size` call doesn't re-adopt
        /// whatever size the client's Confirm Active echoes.
        suppress_next_adopt: Arc<AtomicBool>,
        /// See `CaptureDisplay::live_pointer_scale`, plus the scale last
        /// applied to `cursor`.
        live_pointer_scale: Option<(Arc<std::sync::atomic::AtomicU32>, f64)>,
        applied_pointer_scale: u32,
    }

    /// Finds `target` in SCK's list, retrying while SCK trails WindowServer.
    pub(crate) async fn find_sck_display(
        target: u32,
    ) -> Result<screencapturekit::shareable_content::SCDisplay> {
        let mut attempt = 0;
        loop {
            let content = shareable_content_for_displays()
                .await
                .map_err(|e| anyhow!("AsyncSCShareableContent::get failed (likely Screen Recording permission denied): {e:?}"))?;
            let displays = content.displays();
            let id = crate::virtual_display::current_id(target);
            if let Some(d) = displays.iter().find(|d| d.display_id() == id) {
                if attempt > 0 {
                    tracing::info!(
                        display_id = id,
                        attempt,
                        "SCK listed the display after retrying"
                    );
                }
                return Ok(d.clone());
            }
            let seen = displays
                .iter()
                .map(|d| format!("id={} {}x{}", d.display_id(), d.width(), d.height()))
                .collect::<Vec<_>>()
                .join(", ");
            let Some(delay) = sck_retry_delay(attempt) else {
                return Err(DisplayMissing { id, seen }.into());
            };
            tracing::debug!(
                display_id = id,
                attempt,
                seen,
                "SCK doesn't list the display yet; retrying"
            );
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }

    impl ScreenCaptureUpdates {
        /// Once EGFX is up, re-send the frame captured before it was, and
        /// drop the legacy bitmap strips still queued for that frame.
        ///
        /// The first frame of a connection is usually captured ~100 ms before
        /// the EGFX channel is ready, so it goes out as legacy bitmaps: up to
        /// eight 1280x720 strips at 3456x2168. Over a WAN those strips took
        /// 38-68 s to send, and the H.264 stream waited behind them, so the
        /// desktop painted strip by strip. The client draws the H.264 surface
        /// over the whole desktop anyway, so the unsent strips are dropped.
        fn promote_frame_to_egfx(&mut self) {
            if !self.egfx_pending_frame || self.legacy.previous.is_none() {
                return;
            }
            let Some(gfx) = self.gfx.as_ref() else {
                self.egfx_pending_frame = false;
                return;
            };
            if !gfx.pipeline_ready() {
                if !gfx.pipeline_pending() {
                    self.egfx_pending_frame = false; // declined, or the client left
                }
                return;
            }
            // The bitmap baseline doubles as the retained picture for late
            // EGFX negotiation. Transfer it to the hold/flush slot before
            // dropping queued strips, even if the screen has gone idle.
            self.egfx_pending_frame = false;
            self.last_frame = self.legacy.previous.clone();
            self.legacy.reset(&self.stream);
            let queued = self.pending.len();
            self.pending
                .retain(|update| !matches!(update, DisplayUpdate::Bitmap(_)));
            self.held_frame = true;
            self.send_held_frame(Some(queued - self.pending.len()));
        }
    }

    impl ScreenCaptureUpdates {
        /// When the lossless text refinement wants to run (see
        /// `Gfx::refine_due`). Never in NV12 mode (the refinement needs the
        /// BGRA picture) or without a kept frame.
        fn refine_due(&self) -> Option<Instant> {
            if self.nv12 || self.last_frame.is_none() {
                return None;
            }
            self.gfx
                .as_ref()
                .and_then(|g| g.refine_due(self.frame_interval))
        }

        /// Run one lossless text refinement step on the kept last frame (see
        /// `Gfx::refine_step`).
        fn refine_step(&self) {
            let (Some(gfx), Some(pb)) = (self.gfx.as_ref(), self.last_frame.as_ref()) else {
                return;
            };
            let Ok(guard) = pb.lock(CVPixelBufferLockFlags::READ_ONLY) else {
                return;
            };
            let (Ok(w), Ok(h)) = (u16::try_from(guard.width()), u16::try_from(guard.height()))
            else {
                return;
            };
            gfx.refine_step(
                guard.as_slice(),
                guard.bytes_per_row(),
                (w, h),
                self.refine_color_share,
            );
        }

        /// The SCK stream sent no frame for one interval while a frame is held
        /// for the EGFX negotiation (`held_frame`): submit it to EGFX if EGFX
        /// is ready now, keep holding it while the hold lasts, or send it as a
        /// full legacy picture once the hold ends without EGFX.
        /// A late promotion also reports how many unsent strips it replaced.
        fn send_held_frame(&mut self, dropped_bitmap_updates: Option<usize>) {
            let (Some(gfx), Some(pb)) = (self.gfx.as_ref(), self.last_frame.as_ref()) else {
                self.held_frame = false;
                return;
            };
            // `submit_to_gfx` hands the buffer over as NV12 or locks it as BGRA,
            // matching the capture format (`--capture-nv12`).
            match submit_to_gfx(gfx, pb, self.nv12, true, false) {
                Ok(true) => {
                    self.held_frame = false;
                    self.legacy.reset(&self.stream);
                    self.first_egfx_frame_sent = true;
                    self.flush_remaining = self.flush_frames;
                    if let Some(dropped_bitmap_updates) = dropped_bitmap_updates {
                        tracing::info!(
                            dropped_bitmap_updates,
                            "EGFX ready — re-sent the pre-EGFX frame over H.264"
                        );
                    } else {
                        tracing::debug!(
                            "EGFX ready — submitted the frame held during the negotiation"
                        );
                    }
                }
                Ok(false) if gfx.hold_legacy(self.started_at) || gfx.pipeline_ready() => {}
                Ok(false) => {
                    // Hold over without EGFX: send the held frame as a full
                    // legacy picture (converted back to BGRA in NV12 mode).
                    self.held_frame = false;
                    if let Err(e) =
                        self.legacy
                            .enqueue(pb, self.nv12, None, &self.stream, &mut self.pending)
                    {
                        tracing::warn!(error = ?e, "held frame: bitmap conversion failed");
                        return;
                    }
                    self.egfx_pending_frame = gfx.pipeline_pending();
                    self.last_frame = None; // retained by the bitmap baseline
                    tracing::debug!("legacy hold over — sent the held frame as legacy");
                }
                Err(e) => {
                    self.held_frame = false;
                    tracing::warn!(error = ?e, "EGFX held-frame submit failed");
                }
            }
        }

        #[allow(clippy::too_many_arguments)]
        pub async fn start(
            width: u16,
            height: u16,
            fps: u32,
            target_display_id: Option<u32>,
            session_display: Option<SessionDisplay>,
            cursor_scale_multiplier: f64,
            gfx: Option<crate::h264::Gfx>,
            keyframe_on_change: KeyframeOnChange,
            click_signal: Option<ClickSignal>,
            flush_frames: u32,
            capture_nv12: bool,
            display_suppressed: Option<SuppressedFlag>,
            auto_size: bool,
            stretch: bool,
            desktop_size: SharedDesktopSize,
            pending_resize: PendingResize,
            suppress_next_adopt: Arc<AtomicBool>,
            live_pointer_scale: Option<(Arc<std::sync::atomic::AtomicU32>, f64)>,
        ) -> Result<Self> {
            let display = match target_display_id {
                Some(id) => find_sck_display(id).await?,
                None => {
                    let content = shareable_content_for_displays()
                        .await
                        .map_err(|e| anyhow!("AsyncSCShareableContent::get failed (likely Screen Recording permission denied): {e:?}"))?;
                    let displays = content.displays();
                    // Mirror mode: follow the main display, as input does.
                    let ids: Vec<u32> = displays.iter().map(|d| d.display_id()).collect();
                    let main_id = core_graphics::display::CGDisplay::main().id;
                    let index = super::mirror_display_index(&ids, main_id)
                        .context("no displays available")?;
                    if ids.len() > 1 {
                        tracing::info!(
                            mirrored = ids[index],
                            main = main_id,
                            sck_displays = ?ids,
                            "multiple displays: mirroring the main display"
                        );
                    }
                    displays[index].clone()
                }
            };
            let display = &display;

            let native_w = u16::try_from(display.width()).context("display width > u16")?;
            let native_h = u16::try_from(display.height()).context("display height > u16")?;
            // Backing (Retina) pixel size of this display. Capturing at EITHER
            // the logical point size (native_w/h) or the backing pixel size
            // (the `--hidpi` path) is a 1:1 native capture — SCK delivers the
            // panel's own pixels and its dirty-rects line up with our
            // framebuffer. Only a size matching neither (explicit
            // --width/--height that asks SCK to scale) forces output comparisons,
            // because then dirty-rects arrive in source coords and misalign.
            let mode = core_graphics::display::CGDisplay::new(display.display_id()).display_mode();
            let (backing_w, backing_h) =
                if crate::virtual_display::is_hidpi_virtual_display(display.display_id()) {
                    // `CGDisplayCopyDisplayMode` returns nothing for a virtual
                    // display, so the HiDPI vd's 2× backing is derived here.
                    (native_w.saturating_mul(2), native_h.saturating_mul(2))
                } else {
                    mode.as_ref()
                        .and_then(|m| {
                            Some((
                                u16::try_from(m.pixel_width()).ok()?,
                                u16::try_from(m.pixel_height()).ok()?,
                            ))
                        })
                        .unwrap_or((native_w, native_h))
                };
            // See `capture_scaling_mode`: compare pixels when SCK scales (configured
            // size matches neither native points nor backing pixels), and
            // letterbox vs stretch on the auto-size path.
            let (scaled, letterbox) = capture_scaling_mode(
                (native_w, native_h),
                (backing_w, backing_h),
                (width, height),
                auto_size,
                stretch,
            );
            desktop_size.set_letterbox(letterbox);
            let refine_color_share =
                crate::refine::color_share(crate::refine::capture_pixel_scale(
                    (width, height),
                    (backing_w, backing_h),
                    letterbox,
                ));
            if scaled {
                tracing::info!(
                    requested_w = width,
                    requested_h = height,
                    native_w,
                    native_h,
                    backing_w,
                    backing_h,
                    aspect_mode = if letterbox { "letterbox" } else { "stretch" },
                    "SCK scales the capture; comparing output pixels for legacy bitmap damage"
                );
            }

            // A connection whose client already declined EGFX (a resize
            // rebuilds this) gets every frame as a bitmap: see `leave_nv12`.
            let nv12 = capture_nv12 && gfx.as_ref().is_some_and(|g| !g.egfx_declined());
            if nv12 {
                tracing::info!(
                    "capture: ScreenCaptureKit delivers full-range BT.709 NV12 to the \
                     encoder (--capture-nv12, experimental)"
                );
            }
            let display_hz = mode.map_or(0.0, |m| m.refresh_rate());
            let frame_cap = sck_needs_frame_cap(fps, display_hz);
            tracing::debug!(display_hz, fps, frame_cap, "SCK frame cap");
            let min_frame_interval = if frame_cap {
                CMTime::new(1, fps as i32)
            } else {
                CMTime::new(0, 1)
            };

            let config = SCStreamConfiguration::new()
                .with_width(u32::from(width))
                .with_height(u32::from(height))
                .with_pixel_format(if nv12 {
                    SckPixelFormat::YCbCr_420f
                } else {
                    SckPixelFormat::BGRA
                })
                .with_minimum_frame_interval(&min_frame_interval)
                // Hide the macOS cursor in the captured framebuffer; we forward
                // it separately as RGBAPointer so the client renders its own
                // (real-shape) cursor without doubling up.
                .with_shows_cursor(false)
                // Aspect handling on a scaling (non-native) capture:
                //   * letterbox=false (default for explicit --width/--height, or
                //     auto-size + --stretch): stretch the source to fill the
                //     output exactly — no black bars, but distorts on aspect
                //     mismatch.
                //   * letterbox=true (auto-size default): preserve the Mac's
                //     aspect ratio, padding with black bars. input.rs maps mouse
                //     coords into the centered content sub-rect to keep clicks
                //     aligned (the stretch path needs no such correction, which
                //     is why fill used to be the only mode).
                //
                // Apple replaced `scalesToFit` with `preservesAspectRatio`
                // (inverse semantics) in macOS 14; on 14+ the newer property is
                // what takes effect. `scales_to_fit(true)` stays set so the
                // source scales to the output either way; `preserves_aspect_ratio`
                // is the knob that picks letterbox vs stretch.
                .with_scales_to_fit(true)
                .with_preserves_aspect_ratio(letterbox)
                .with_queue_depth(if nv12 {
                    SCK_QUEUE_DEPTH_NV12
                } else {
                    SCK_QUEUE_DEPTH
                });
            // The encoder's NV12 is BT.709 (the session is tagged 709), and the
            // BGRA path converts with that matrix too, so ask SCK for the same.
            if nv12 {
                set_color_matrix_709(&config);
                tracing::debug!(color_matrix = ?config.color_matrix(), "capture: NV12 colour matrix");
            }

            let stream = DisplayStream::start(display, &config)
                .map_err(|e| anyhow!("SCStream::start_capture failed: {e:?}"))?;

            // Cursor scale = session framebuffer px ÷ display backing px.
            // SkyLight hands the cursor back at the display's backing pixels;
            // the client draws the pointer 1:1 against our framebuffer, so on
            // a Retina panel running at logical points (default, no --hidpi)
            // the raw cursor is 2× oversized with a 2×-off hotspot. This ratio
            // is 1.0 when they match (1× displays, and --hidpi on Retina).
            // The pointer is forwarded at its native macOS size — the raw
            // SkyLight backing-pixel bitmap — which matches the cursor on the
            // Mac's own screen and keeps the hotspot exact, on 1× panels,
            // Retina, and `--hidpi` alike. `--cursor-scale` (default 1.0) is a
            // pure comfort multiplier on top: some clients draw the pointer at
            // native pixels while upscaling the desktop image to their window,
            // which can make a native-size pointer look small. Clamped to a
            // sane band; the hotspot stays accurate at any value.
            // On the HiDPI virtual display the multiplier already includes
            // the pointer enlargement (`CaptureDisplay::pointer_scale`).
            let cursor_scale = cursor_scale_multiplier.clamp(0.1, 8.0);
            tracing::debug!(
                native_w,
                native_h,
                backing_w,
                backing_h,
                session_w = width,
                session_h = height,
                cursor_scale,
                "cursor pointer scaling"
            );
            let cursor =
                CursorState::new(desktop_size.clone(), display.display_id(), cursor_scale)?;
            let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));

            // Reset the cross-connection suppress flag — the `Arc<AtomicBool>`
            // is owned by the server and survives disconnect/reconnect, so a
            // value left set `true` at the previous session's teardown would
            // freeze the new session the moment the gate arms (first EGFX
            // frame ships). Fresh state per connection is the only safe
            // default; the gate then trips correctly when the new client's
            // own SuppressOutput PDU lands.
            if let Some(flag) = display_suppressed.as_ref() {
                flag.clear();
            }

            Ok(Self {
                trial: None,
                stream,
                display_id: display.display_id(),
                session_display,
                stream_config: config,
                pending: std::collections::VecDeque::new(),
                legacy: LegacyBitmap::default(),
                first_frame_logged: false,
                scaled,
                cursor,
                last_cursor_poll: None,
                gfx,
                keyframe_on_change,
                kf_armed: true,
                click_signal,
                frame_interval,
                flush_frames,
                flush_remaining: 0,
                last_frame: None,
                refine_color_share,
                egfx_pending_frame: false,
                started_at: Instant::now(),
                nv12,
                display_suppressed,
                was_suppressed: false,
                suppressed_since: None,
                first_egfx_frame_sent: false,
                held_frame: false,
                lost_damage: LostDamage::Nothing,
                pending_resize,
                desktop_size,
                suppress_next_adopt,
                applied_pointer_scale: live_pointer_scale
                    .as_ref()
                    .map_or(0, |(cell, _)| cell.load(Ordering::Relaxed)),
                live_pointer_scale,
            })
        }

        /// Switches the capture from NV12 to BGRA once the client has declined
        /// EGFX (no AVC420, e.g. the iOS Windows App). NV12 keeps colour at
        /// half resolution, which H.264 discards anyway, but such a client
        /// gets every frame as a bitmap, where it shows as soft text: on a
        /// phone-sized session it was visibly blurry. One-way; capture starts
        /// in NV12 because the capabilities arrive after it has started.
        async fn leave_nv12(&mut self) -> Result<()> {
            if !self.nv12 || !self.gfx.as_ref().is_some_and(|g| g.egfx_declined()) {
                return Ok(());
            }
            let display = match find_sck_display(self.display_id).await {
                Ok(d) => d,
                Err(e) => {
                    // NV12 still works meanwhile (converted back); try again
                    // on the next loop.
                    tracing::debug!(error = ?e, "capture: can't switch to BGRA yet");
                    return Ok(());
                }
            };
            self.stream_config.set_pixel_format(SckPixelFormat::BGRA);
            self.stream_config.set_queue_depth(SCK_QUEUE_DEPTH);
            self.nv12 = false;
            // Frames from the NV12 stream must not be re-sent as BGRA.
            self.last_frame = None;
            self.held_frame = false;
            self.egfx_pending_frame = false;
            self.flush_remaining = 0;
            self.stream.stop();
            match DisplayStream::start(&display, &self.stream_config) {
                Ok(stream) => {
                    self.stream = stream;
                    self.legacy.reset(&self.stream);
                    tracing::info!(
                        "capture: the client declined H.264 and gets bitmaps, so capturing \
                         BGRA instead of NV12 (full colour resolution)"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = ?e, "capture: restarting in BGRA failed; reopening");
                    self.reopen_stream().await?;
                }
            }
            Ok(())
        }

        /// Waits for the display of a capture SCK stopped to come back (a
        /// display sleep removes it until wake), then captures it again.
        async fn reopen_stream(&mut self) -> Result<()> {
            let started = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if !crate::permissions::screen_allowed() {
                    return Err(anyhow!(ScreenRecordingDenied));
                }
                let content = match shareable_content_for_displays().await {
                    Ok(content) => content,
                    Err(e) => {
                        let error = screen_recording_denied(anyhow!("reopening capture: {e:?}"));
                        if error.is::<ScreenRecordingDenied>() {
                            return Err(error);
                        }
                        continue;
                    }
                };
                let displays = content.displays();
                let id = if let Some(session) = &self.session_display {
                    let vd = session.upgrade().context("virtual session ended")?;
                    let live = vd.lock().unwrap_or_else(|e| e.into_inner()).handle_id();
                    anyhow::ensure!(live != 0, "virtual display owner unavailable");
                    let online: Vec<_> = displays
                        .iter()
                        .map(|d| crate::virtual_display::online_display(d.display_id()))
                        .collect();
                    match crate::virtual_display::pick_display_id(
                        live,
                        &online,
                        crate::virtual_display::DisplayIdentity::ours(),
                    ) {
                        Some(id) => id,
                        None => continue,
                    }
                } else {
                    self.display_id
                };
                let Some(display) = displays.iter().find(|d| d.display_id() == id) else {
                    continue;
                };
                if id != self.display_id {
                    // Input, audio, the HUD and the overlays follow it through `current_id`.
                    crate::virtual_display::record_id_change(self.display_id, id);
                    self.display_id = id;
                }
                match DisplayStream::start(display, &self.stream_config) {
                    Ok(stream) => {
                        self.stream = stream;
                        // The screen changed while the capture was down.
                        self.legacy.reset(&self.stream);
                        self.egfx_pending_frame = false;
                        self.first_frame_logged = false;
                        tracing::info!(
                            display_id = self.display_id,
                            after_ms = started.elapsed().as_millis() as u64,
                            "SCK capture reopened"
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        let error = screen_recording_denied(anyhow!("reopening capture: {e:?}"));
                        if error.is::<ScreenRecordingDenied>() {
                            return Err(error);
                        }
                        tracing::debug!(?error, "reopening the SCK capture failed");
                    }
                }
            }
        }
    }

    /// Set `SCStreamConfiguration.colorMatrix` to BT.709.
    ///
    /// Not `with_color_matrix`: the crate stores a temporary CFString built
    /// from its `&str`, but the property doesn't retain its value (Apple
    /// expects one of the CoreGraphics constants), so `SCStream` later copies
    /// a freed string and the process traps in `CFStringCreateCopy`. Hand it
    /// the real, never-freed constant instead.
    fn set_color_matrix_709(config: &SCStreamConfiguration) {
        /// Opaque `struct __CFString`, so the argument carries the
        /// `^{__CFString=}` type encoding objc2 checks against the method.
        #[repr(C)]
        struct CFStringOpaque {
            _private: [u8; 0],
        }
        // SAFETY: matches CoreFoundation's declaration of `CFStringRef`.
        unsafe impl objc2::encode::RefEncode for CFStringOpaque {
            const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Pointer(
                &objc2::encode::Encoding::Struct("__CFString", &[]),
            );
        }
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            static kCGDisplayStreamYCbCrMatrix_ITU_R_709_2: *const CFStringOpaque;
        }
        // SAFETY: `SCStreamConfiguration` is `#[repr(transparent)]` over the
        // retained `SCStreamConfiguration *`, so this reads that pointer; it
        // stays valid while `config` is borrowed. `setColorMatrix:` takes a
        // CFStringRef, and the constant lives for the process.
        unsafe {
            let obj =
                *(config as *const SCStreamConfiguration as *const *mut objc2::runtime::AnyObject);
            let matrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
            let () = objc2::msg_send![obj, setColorMatrix: matrix];
        }
    }

    /// The colour matrix must survive the configuration copy `SCStream` makes
    /// (`-[SCStreamConfiguration copyWithZone:]`). The crate's own setter left
    /// a dangling string there and the copy trapped, killing the server on
    /// connect.
    #[cfg(test)]
    #[test]
    fn color_matrix_survives_the_configuration_copy() {
        let config = SCStreamConfiguration::new().with_pixel_format(SckPixelFormat::YCbCr_420f);
        set_color_matrix_709(&config);
        assert_eq!(config.color_matrix().as_deref(), Some("ITU_R_709_2"));
        objc2::rc::autoreleasepool(|_| unsafe {
            let obj =
                *(&config as *const SCStreamConfiguration as *const *mut objc2::runtime::AnyObject);
            let copy: *mut objc2::runtime::AnyObject = objc2::msg_send![obj, copy];
            assert!(!copy.is_null());
            let () = objc2::msg_send![copy, release];
        });
    }

    /// Hand one captured frame to the EGFX pipeline: the buffer itself in NV12
    /// mode, its locked BGRA bytes otherwise. A flush re-submits the last
    /// frame, so no tile changed (lossless text refinement, see
    /// `crate::refine`). Same return contract as
    /// [`crate::h264::Gfx::submit_bgra`].
    fn submit_to_gfx(
        gfx: &crate::h264::Gfx,
        pixel_buffer: &CVPixelBuffer,
        nv12: bool,
        request_keyframe: bool,
        flush: bool,
    ) -> Result<bool> {
        if nv12 {
            return gfx.submit_nv12(pixel_buffer, request_keyframe, flush);
        }
        let guard = pixel_buffer
            .lock(CVPixelBufferLockFlags::READ_ONLY)
            .map_err(|e| anyhow!("CVPixelBuffer::lock OSStatus {e}"))?;
        if flush {
            if let (Ok(w), Ok(h)) = (u16::try_from(guard.width()), u16::try_from(guard.height())) {
                let same = crate::refine::TileGrid::new(u32::from(w), u32::from(h));
                return gfx.submit_bgra_tiles(
                    guard.as_slice(),
                    guard.bytes_per_row(),
                    (w, h),
                    Some(&same),
                    request_keyframe,
                    flush,
                );
            }
        }
        gfx.submit_bgra(
            guard.as_slice(),
            guard.bytes_per_row(),
            request_keyframe,
            flush,
        )
    }

    /// Hand a captured BGRA frame to the H.264 pipeline with the tiles in
    /// which it differs from `prev`, the frame given before (lossless text
    /// refinement; see `crate::refine::diff_frames`). Both buffers are read in
    /// place. Tiles set in `skip` are not compared. A `prev` of another size
    /// or stride counts as all changed. Same return contract as
    /// [`crate::h264::Gfx::submit_bgra`].
    fn submit_changed_tiles(
        gfx: &crate::h264::Gfx,
        pixel_buffer: &CVPixelBuffer,
        prev: Option<&CVPixelBuffer>,
        skip: &crate::refine::TileGrid,
        request_keyframe: bool,
    ) -> Result<bool> {
        let guard = pixel_buffer
            .lock(CVPixelBufferLockFlags::READ_ONLY)
            .map_err(|e| anyhow!("CVPixelBuffer::lock OSStatus {e}"))?;
        let w = u16::try_from(guard.width()).context("pixel buffer width > u16")?;
        let h = u16::try_from(guard.height()).context("pixel buffer height > u16")?;
        let stride = guard.bytes_per_row();
        let changed = {
            let prev = prev
                .and_then(|pb| pb.lock(CVPixelBufferLockFlags::READ_ONLY).ok())
                .filter(|p| {
                    p.width() == guard.width()
                        && p.height() == guard.height()
                        && p.bytes_per_row() == stride
                });
            crate::refine::diff_frames(
                prev.as_ref().map(|p| p.as_slice()),
                guard.as_slice(),
                stride,
                u32::from(w),
                u32::from(h),
                Some(skip),
            )
        };
        gfx.submit_bgra_tiles(
            guard.as_slice(),
            stride,
            (w, h),
            Some(&changed),
            request_keyframe,
            false,
        )
    }

    /// Convert a locked NV12 capture frame to tightly packed BGRA in `out`.
    fn nv12_to_bgra(
        guard: &screencapturekit::cv::CVPixelBufferLockGuard<'_>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let y = guard
            .plane_data(0)
            .ok_or_else(|| anyhow!("NV12 frame has no luma plane"))?;
        let cbcr = guard
            .plane_data(1)
            .ok_or_else(|| anyhow!("NV12 frame has no chroma plane"))?;
        crate::videotoolbox::nv12_full_range_to_bgra(
            y,
            guard.bytes_per_row_of_plane(0),
            cbcr,
            guard.bytes_per_row_of_plane(1),
            guard.width(),
            guard.height(),
            out,
        )
    }

    /// Spike diagnostic, once per session: the luma range of the first NV12
    /// frame. A desktop with true black and white reaches 0 and 255 when the
    /// buffer really is full range; 16..235 would mean video range.
    fn log_nv12_luma_range(pixel_buffer: &CVPixelBuffer) {
        let Ok(guard) = pixel_buffer.lock(CVPixelBufferLockFlags::READ_ONLY) else {
            return;
        };
        let Some(y) = guard.plane_data(0) else {
            return;
        };
        let (min, max) = y
            .iter()
            .step_by(61)
            .fold((u8::MAX, u8::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        tracing::info!(
            pixel_format = format_args!("{:#010x}", pixel_buffer.pixel_format()),
            luma_min = min,
            luma_max = max,
            "capture: first NV12 frame"
        );
    }

    /// Build a `BitmapUpdate` for a sub-rectangle of the captured frame by
    /// copying the rect's pixels into a tightly-packed buffer.
    pub(crate) fn rect_update(
        src: &[u8],
        src_stride: usize,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    ) -> Option<DisplayUpdate> {
        let (Some(width), Some(height)) = (NonZeroU16::new(w), NonZeroU16::new(h)) else {
            return None;
        };
        let row_bytes = usize::from(w) * 4;
        let stride = NonZeroUsize::new(row_bytes)?;
        let mut data = Vec::with_capacity(row_bytes * usize::from(h));
        for row in 0..usize::from(h) {
            let src_off = (usize::from(y) + row) * src_stride + usize::from(x) * 4;
            data.extend_from_slice(&src[src_off..src_off + row_bytes]);
        }
        Some(DisplayUpdate::Bitmap(BitmapUpdate {
            x,
            y,
            width,
            height,
            format: PixelFormat::BgrA32,
            data: Bytes::from(data),
            stride,
        }))
    }

    impl Drop for ScreenCaptureUpdates {
        fn drop(&mut self) {
            let _ = self.stream.stream.stop_capture();
            // Stream teardown also runs on a live resize. Leave the pointer
            // alone until the session display itself has been removed.
        }
    }

    impl ScreenCaptureUpdates {
        /// The capture loop. Kept on anyhow; the trait impl below converts at the boundary.
        async fn capture_next_update(&mut self) -> Result<Option<DisplayUpdate>> {
            loop {
                // EXPERIMENTAL blank-recovery: if the H.264 blank detector armed
                // a bare core reactivation (BlankAction::Reactivate), emit a
                // no-op DisplayUpdate::Resize to the same size. The vendored
                // server turns that into Server Deactivate All → new Demand
                // Active while preserving the static channels, so the EGFX DVC
                // and its surface survive (no resize_with_monitors/DeleteSurface)
                // — the one untested lever for the mstsc reconnect-blank. A
                // forced IDR was already armed on the ctx.
                if let Some(gfx) = self.gfx.as_ref() {
                    // Manual A/V resync hotkey (Ctrl+Alt+Shift+R, set in
                    // input.rs via crate::RESYNC_VIDEO): force a clean IDR
                    // keyframe to repaint a stale/idle-blanked mstsc presentation.
                    // Deliberately lighter than the full core reactivation
                    // (gfx.request_reactivation), which on the headless
                    // virtual-display path cascades into a visible session
                    // re-cycle — see Gfx::force_keyframe.
                    if crate::RESYNC_VIDEO.swap(false, Ordering::Relaxed) {
                        gfx.force_keyframe();
                    }
                    if let Some((w, h)) = gfx.take_reactivate_request() {
                        // See `CaptureDisplay::suppress_next_adopt`: without
                        // this, the reactivation's `request_initial_size`
                        // call could re-adopt whatever size the client's
                        // Confirm Active happens to echo, undoing this
                        // same-size reactivate. Same-size made the bug
                        // invisible here (see the pending_resize case below,
                        // where it was caught live), but the exposure is
                        // identical — set it unconditionally for safety.
                        self.suppress_next_adopt.store(true, Ordering::Relaxed);
                        return Ok(Some(DisplayUpdate::Resize(DesktopSize {
                            width: w,
                            height: h,
                        })));
                    }
                }

                // Client-driven live resize (window drag), debounced. Both
                // codec paths ride the SAME core deactivation-reactivation
                // (the vendored server's `DisplayUpdate::Resize` machinery):
                // after the reactivation, `client_loop` re-runs `updates()` and
                // a fresh `ScreenCaptureUpdates` is built at the new size, so
                // capture-side state rebuilds exactly like a fresh connect.
                //
                // The EGFX difference is one extra step: reset the per-
                // connection surface/encoder state FIRST (`reset_for_live_
                // resize`), so the first post-reactivation frame re-runs
                // `setup_locked` from scratch — RESET_GRAPHICS at the new
                // size, fresh surface, fresh VideoToolbox encoder, IDR —
                // exactly the sequence a brand-new connection gets, and the
                // resize response MS-RDPEDISP expects (deactivation-
                // reactivation + graphics reset, what real RDS servers send).
                // A channel-level surface swap withOUT the core reactivation
                // was tried first and was visually broken (blinking) on
                // Windows App for macOS despite clean wire mechanics.
                //
                // Write the new size into the shared `desktop_size` before
                // emitting (so input scaling sees it immediately) and arm
                // `suppress_next_adopt` — LIVE-VERIFIED 2026-07-09 against
                // Windows App for macOS that without it, the reactivation's
                // `request_initial_size` call re-adopts a DIFFERENT size from
                // the client's Confirm Active bitmap capset (its original
                // connect-time size, not the size we just told it via Demand
                // Active, and not the size it just told us via the
                // MonitorLayout PDU) — silently snapping the resize back
                // before the next frame ships.
                if let Some((w, h)) = self.pending_resize.take_settled(RESIZE_DEBOUNCE) {
                    self.desktop_size.set(w, h);
                    self.suppress_next_adopt.store(true, Ordering::Relaxed);
                    if let Some(gfx) = self.gfx.as_ref() {
                        gfx.reset_for_live_resize();
                    }
                    tracing::info!(w, h, "applying debounced client-driven resize");
                    return Ok(Some(DisplayUpdate::Resize(DesktopSize {
                        width: w,
                        height: h,
                    })));
                }

                // Poll cursor at loop top — preempts queued bitmap rects so
                // pointer shape updates keep up instead of batching behind the
                // bitmap drain of the previous SCK sample. Throttled to
                // ~15 Hz: each poll is a synchronous WindowServer IPC on the
                // capture/encode critical path, and 60 Hz buys nothing over
                // 15 Hz for shape changes (see the `last_cursor_poll` field
                // note — time-based, so animated cursors keep animating).
                const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(66);
                let poll_due = self
                    .last_cursor_poll
                    .is_none_or(|t| t.elapsed() >= CURSOR_POLL_INTERVAL);
                if poll_due {
                    self.last_cursor_poll = Some(Instant::now());
                    if let Some((cell, multiplier)) = self.live_pointer_scale.as_ref() {
                        let scale = cell.load(Ordering::Relaxed);
                        if scale != self.applied_pointer_scale {
                            self.applied_pointer_scale = scale;
                            self.cursor
                                .set_scale(multiplier.clamp(0.1, 8.0) * f64::from(scale));
                            tracing::info!(
                                pointer_ui_scale = scale,
                                "resending the pointer at a new scale"
                            );
                        }
                    }
                    let mut cursor_updates = self.cursor.poll();
                    if !cursor_updates.is_empty() {
                        let first = cursor_updates.remove(0);
                        for u in cursor_updates.into_iter().rev() {
                            self.pending.push_front(u);
                        }
                        return Ok(Some(first));
                    }
                }

                self.promote_frame_to_egfx();
                self.leave_nv12().await?;

                if let Some(update) = self.pending.pop_front() {
                    return Ok(Some(update));
                }

                // Client minimized (sent `SuppressOutput { desktop_rect: None }`)
                // — stop pulling SCK samples and stop encoding/shipping. Without
                // this, mstsc accumulates EGFX frames during a long minimize and
                // the refocus chew-through locks up its input dispatch for
                // seconds (typing/clicks queue behind decode-and-paint of every
                // buffered frame). Also tear down any in-flight flush burst —
                // re-submitting stale frames during a minimize is pointless.
                // Cursor + pending bitmap branches above still flow (they're
                // tiny and harmless to buffer at the client). Re-check the flag
                // every ~100 ms so resume is responsive.
                //
                // **Only honor suppress after the first EGFX frame has shipped.**
                // mstsc's normal connect handshake includes a
                // `SuppressOutput { None }` *before* its display surface is
                // ready; blocking the first frame leaves it with a half-init'd
                // surface that doesn't recover when we un-suppress (mstsc
                // freezes on the connection). FreeRDP doesn't issue suppress
                // during connect, so it was never affected. Gate the gate on
                // `first_egfx_frame_sent` so the handshake completes normally.
                //
                // **Debounce so transient flaps don't oscillate the pipeline.**
                // Under heavy local CPU/IO (cargo build) mstsc backs off
                // briefly when the encoded backlog grows, sending a quick
                // `SuppressOutput { None }` → `RefreshRectangle` pair (tens of
                // ms). Reacting to those rapid flaps stops/starts the video
                // pipeline and toggles the audio mute, both audible as
                // stutter. Track "first observed suppress" locally and only
                // engage the gate once the flag has been steady-`true` for
                // `SUPPRESS_DEBOUNCE`. Real multi-second minimizes still trip
                // normally.
                if self.first_egfx_frame_sent {
                    if let Some(flag) = self.display_suppressed.as_ref() {
                        if flag.load() {
                            let started = *self.suppressed_since.get_or_insert_with(Instant::now);
                            if started.elapsed() >= SUPPRESS_DEBOUNCE {
                                self.was_suppressed = true;
                                self.flush_remaining = 0;
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                continue;
                            }
                        } else {
                            self.suppressed_since = None;
                        }
                    }
                }

                // While a flush burst OR a debounced resize is pending, don't
                // block indefinitely on SCK: it stops delivering frames on a
                // static screen, so wait at most one frame interval before
                // looping back to the top (where the flush burst re-submits the
                // last frame, and a settled resize gets picked up promptly
                // instead of stalling until the next real desktop change).
                // Neither pending — the common idle case — still wakes at the
                // cursor-poll interval, so a pointer-shape change on a static
                // screen (the resize arrows at a window edge, which change no
                // pixels because the captured frame excludes the cursor) gets
                // polled and sent instead of waiting for the next redraw.
                // A frame held during the EGFX negotiation also waits at most
                // one frame interval, so it goes out once EGFX is ready even
                // when the screen is static.
                let sample = if self.flush_remaining > 0
                    || self.pending_resize.has_pending()
                    || self.held_frame
                {
                    match tokio::time::timeout(self.frame_interval, self.stream.next()).await {
                        Ok(sample) => sample,
                        Err(_) => {
                            if self.held_frame {
                                self.send_held_frame(None);
                                continue;
                            }
                            if self.flush_remaining > 0 {
                                self.flush_remaining -= 1;
                                if let Some(gfx) = self.gfx.as_ref() {
                                    if let Some(pb) = self.last_frame.as_ref() {
                                        if let Err(e) =
                                            submit_to_gfx(gfx, pb, self.nv12, false, true)
                                        {
                                            tracing::warn!(error = ?e, "EGFX flush submit_bgra failed");
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                    }
                } else if let Some(at) = self.refine_due() {
                    // Lossless text refinement waits for a quiet screen: it
                    // runs only when none of the above is pending (they come
                    // first). The wait still ends at the cursor-poll interval.
                    let now = Instant::now();
                    let wait = at.saturating_duration_since(now).min(CURSOR_POLL_INTERVAL);
                    match tokio::time::timeout(wait, self.stream.next()).await {
                        Ok(sample) => sample,
                        Err(_) => {
                            if Instant::now() >= at {
                                self.refine_step();
                            }
                            continue;
                        }
                    }
                } else {
                    match tokio::time::timeout(CURSOR_POLL_INTERVAL, self.stream.next()).await {
                        Ok(sample) => sample,
                        Err(_) => continue,
                    }
                };
                let Some((sample, lost)) = sample else {
                    self.reopen_stream().await?;
                    continue;
                };
                self.lost_damage.absorb(lost);

                // An idle notification can arrive instead of a timeout. On a
                // static desktop the held frame may be the only picture.
                if let Some(status) = sample.frame_status() {
                    if !status.has_content() {
                        if self.held_frame {
                            self.send_held_frame(None);
                        }
                        continue;
                    }
                }

                let Some(pixel_buffer) = sample.image_buffer() else {
                    // Its changes would be lost: compare the full next frame.
                    self.lost_damage.add(None);
                    continue;
                };

                // Dimensions come from the buffer itself, no lock: in NV12 mode
                // the EGFX path never needs the pixels on the CPU at all.
                let pb_width =
                    u16::try_from(pixel_buffer.width()).context("pixel buffer width > u16")?;
                let pb_height =
                    u16::try_from(pixel_buffer.height()).context("pixel buffer height > u16")?;

                // Only a fresh, non-idle video sample can complete the trial.
                if pb_width > 0 && pb_height > 0 {
                    if let Some(trial) = self.trial.take() {
                        trial.first_picture();
                    }
                }
                // Log the dimensions SCK actually delivers, once per session.
                // `pb_width`/`pb_height` are the real captured buffer size — at
                // backing (Retina) pixels with `--hidpi`, at logical points
                // otherwise. Confirms `--hidpi` took effect and that SCK didn't
                // silently downscale.
                if !self.first_frame_logged {
                    self.first_frame_logged = true;
                    tracing::debug!(
                        pb_width,
                        pb_height,
                        pixel_format = format_args!("{:#010x}", pixel_buffer.pixel_format()),
                        scaled = self.scaled,
                        "capture: first frame delivered"
                    );
                    if self.nv12 {
                        log_nv12_luma_range(&pixel_buffer);
                    }
                }

                // EGFX path: submit the full frame to the encoder. Once
                // EGFX has negotiated (`Ok(true)`), it owns the display — skip
                // the legacy BitmapUpdate emission entirely (cursor still flows
                // via the poll at the top of the loop). Before negotiation, or
                // for non-EGFX clients (`Ok(false)`), fall through to legacy.
                if let Some(gfx) = self.gfx.as_ref() {
                    // On-demand keyframes (opt-in via --keyframe-on-change). A
                    // large change at once (window raised to front, scroll, app
                    // launch) is applied cleanly by some clients (mstsc) only on a
                    // keyframe — as a P-frame it can render garbled/stale until the
                    // next periodic IDR. Force an IDR on the rising edge of a large
                    // dirty area; small changes (typing, caret) stay below the
                    // threshold and remain cheap P-frames. (We deliberately do NOT
                    // skip unchanged frames here — mstsc only flushes its ~2-frame
                    // presentation buffer when frames keep arriving, so a continuous
                    // stream is what keeps typing/window-switching snappy at 60fps.
                    // The vImage conversion makes a steady stream cheap anyway.)
                    let kfc = self.keyframe_on_change;
                    let big_change = if kfc.enabled {
                        let frame_px = u64::from(pb_width) * u64::from(pb_height);
                        // Dirty-rect area as a "how much moved" fraction (rects may
                        // be in source coords when scaling, but the ratio holds).
                        let changed_px: u64 = sample
                            .dirty_rects()
                            .map(|rects| {
                                rects
                                    .iter()
                                    .map(|r| {
                                        let s = r.size();
                                        (s.width.max(0.0) as u64) * (s.height.max(0.0) as u64)
                                    })
                                    .sum()
                            })
                            .unwrap_or(0);
                        // Briefly after a click, treat a much smaller change as
                        // keyframe-worthy too (a click usually precedes a UI
                        // update; the IDR still only fires if a change follows).
                        let high = if self
                            .click_signal
                            .as_ref()
                            .is_some_and(|s| s.within(kfc.click_window))
                        {
                            kfc.click_pct
                        } else {
                            kfc.change_pct
                        };
                        let low = (high / 2).max(1); // hysteresis re-arm band
                        let is_big = frame_px > 0 && changed_px * 100 >= frame_px * high;
                        let is_quiet = frame_px == 0 || changed_px * 100 < frame_px * low;
                        // Rising edge only: fire once when a large change begins,
                        // then stay quiet until it subsides below `low`. Without
                        // this, sustained churn (video, htop) above the threshold
                        // would force an IDR every frame and wreck quality.
                        if self.kf_armed && is_big {
                            self.kf_armed = false;
                            true
                        } else if is_quiet {
                            self.kf_armed = true;
                            false
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    // Force an IDR on the first frame after un-suppress: the
                    // P-frames we would have sent during the minimize depend
                    // on a reference frame mstsc may no longer hold (or its
                    // decoder state may have been torn down). Without a fresh
                    // keyframe the resume frame would decode against missing
                    // state and render garbled.
                    let resume_keyframe = if self.was_suppressed {
                        self.was_suppressed = false;
                        tracing::debug!("client un-suppress edge — forcing IDR on next encode");
                        // If EGFX is on the reliable UDP tunnel, mstsc's surface
                        // won't survive the minimize/restore — switch back to TCP
                        // BEFORE shipping the restore frame into the now-stale
                        // tunnel (no-op on TCP/lossy/default; see
                        // `Gfx::demigrate_on_resume`).
                        gfx.demigrate_on_resume();
                        true
                    } else {
                        false
                    };
                    // Lossless text refinement: compare against the kept last
                    // frame when the changed tiles are wanted. `last_frame` is
                    // then this frame, whatever the pipeline answers: the
                    // refinement keeps the changes of a dropped frame, so the
                    // next frame compares against this one.
                    let skip = if self.nv12 {
                        None
                    } else {
                        gfx.changed_tiles_wanted()
                    };
                    let submitted = match skip {
                        Some(skip) => {
                            let r = submit_changed_tiles(
                                gfx,
                                &pixel_buffer,
                                self.last_frame.as_ref(),
                                &skip,
                                big_change || resume_keyframe,
                            );
                            self.last_frame = Some(pixel_buffer.clone());
                            r
                        }
                        None => submit_to_gfx(
                            gfx,
                            &pixel_buffer,
                            self.nv12,
                            big_change || resume_keyframe,
                            false,
                        ),
                    };
                    match submitted {
                        Ok(true) => {
                            self.held_frame = false;
                            self.legacy.reset(&self.stream);
                            // A whole frame went out: nothing lost is pending.
                            self.lost_damage = LostDamage::Nothing;
                            // First-EGFX-frame milestone: arms the suppress
                            // gate (see `first_egfx_frame_sent` in the struct).
                            if !self.first_egfx_frame_sent {
                                self.first_egfx_frame_sent = true;
                                tracing::debug!(
                                    "first EGFX frame shipped — suppress gate now armed"
                                );
                            }
                            // Stash this frame and arm the flush burst so that,
                            // once SCK goes idle after this change, we re-submit
                            // it enough times to drain mstsc's presentation
                            // buffer. A retain, not a copy (see `last_frame`).
                            self.last_frame = Some(pixel_buffer.clone());
                            self.flush_remaining = self.flush_frames;
                            continue;
                        }
                        // EGFX still negotiating on this connection: do not send
                        // the frame as a legacy update (Windows 10 mstsc can stay
                        // frozen on a legacy picture sent just before EGFX starts;
                        // see `hold_legacy_for_egfx`). Keep it: on a static screen
                        // no other frame may come (see `held_frame`).
                        Ok(false) if gfx.hold_legacy(self.started_at) || gfx.pipeline_ready() => {
                            self.legacy.reset(&self.stream);
                            self.last_frame = Some(pixel_buffer.clone());
                            self.held_frame = true;
                            continue;
                        }
                        Ok(false) => {
                            self.egfx_pending_frame = gfx.pipeline_pending();
                        }
                        Err(e) => tracing::warn!(error = ?e, "EGFX submit_bgra failed"),
                    }
                }

                // This frame goes out as legacy, so a held one is obsolete.
                self.held_frame = false;
                self.last_frame = None;
                self.flush_remaining = 0;

                // Restrict comparison to native SCK damage, including dropped samples.
                // One invalid hint invalidates the entire list.
                let lost = std::mem::take(&mut self.lost_damage);
                let native = if !self.scaled && !self.nv12 && self.legacy.previous.is_some() {
                    lost.merge(sample.dirty_rects()).and_then(|rects| {
                        rects
                            .into_iter()
                            .map(|r| {
                                bitmap::native_rect(
                                    r.x, r.y, r.width, r.height, pb_width, pb_height,
                                )
                            })
                            .collect::<Option<Vec<_>>>()
                    })
                } else {
                    None
                };
                if let Err(error) = self.legacy.enqueue(
                    &pixel_buffer,
                    self.nv12,
                    native.as_deref(),
                    &self.stream,
                    &mut self.pending,
                ) {
                    self.lost_damage = LostDamage::Full;
                    return Err(error);
                }
            }
        }
    }

    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for ScreenCaptureUpdates {
        async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
            self.capture_next_update().await.map_err(display_error)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use super::*;
    use anyhow::Context;
    use std::collections::VecDeque;

    pub struct StubUpdates {
        queue: VecDeque<DisplayUpdate>,
        /// When true, `next_update` returns `Ok(None)` once `queue` drains
        /// (ends the stream) instead of parking forever. Only the test
        /// constructor sets this; production `new` keeps the park-forever
        /// behavior so a real non-macOS build's update loop neither spins
        /// nor exits after the single seed frame.
        end_on_drain: bool,
    }

    impl StubUpdates {
        pub fn new(width: u16, height: u16) -> Result<Self> {
            let w = NonZeroU16::new(width).context("width must be > 0")?;
            let h = NonZeroU16::new(height).context("height must be > 0")?;
            let stride = NonZeroUsize::new(usize::from(width) * 4).context("stride must be > 0")?;
            let pixel_count = usize::from(width) * usize::from(height);
            let mut data = Vec::with_capacity(pixel_count * 4);
            for _ in 0..pixel_count {
                data.extend_from_slice(&[0xFF, 0x10, 0x80, 0x90]);
            }
            let mut queue = VecDeque::new();
            queue.push_back(DisplayUpdate::Bitmap(BitmapUpdate {
                x: 0,
                y: 0,
                width: w,
                height: h,
                format: PixelFormat::ARgb32,
                data: Bytes::from(data),
                stride,
            }));
            Ok(Self {
                queue,
                end_on_drain: false,
            })
        }

        /// Test-only: drive an explicit sequence of updates through the
        /// `RdpServerDisplayUpdates` trait, then end the stream. Lets the
        /// protocol-layer tests assert the update plumbing without a real
        /// ScreenCaptureKit backend.
        #[cfg(test)]
        pub fn with_updates(updates: impl IntoIterator<Item = DisplayUpdate>) -> Self {
            Self {
                queue: updates.into_iter().collect(),
                end_on_drain: true,
            }
        }
    }

    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for StubUpdates {
        async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
            if let Some(u) = self.queue.pop_front() {
                return Ok(Some(u));
            }
            if self.end_on_drain {
                return Ok(None);
            }
            std::future::pending::<()>().await;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without Screen Recording the capture error tells the client why; with
    /// it, end the failed setup explicitly to prevent automatic reconnect loops.
    #[test]
    fn a_capture_error_without_screen_recording_carries_the_reason() {
        use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
        use ironrdp_server::ServerErrorKind;
        let denied = display_error(with_start_reason(
            anyhow::anyhow!("SCStream::start_capture failed"),
            false,
        ));
        assert!(matches!(
            denied.kind(),
            ServerErrorKind::ErrorInfo(ErrorInfo::ProtocolIndependentCode(
                ProtocolIndependentCode::ServerInsufficientPrivileges
            ))
        ));
        let source = core::error::Error::source(&denied).map(ToString::to_string);
        assert!(source.is_some_and(|s| s.contains("SCStream::start_capture failed")));
        let granted = display_error(with_start_reason(anyhow::anyhow!("other failure"), true));
        assert!(matches!(
            granted.kind(),
            ServerErrorKind::ErrorInfo(ErrorInfo::ProtocolIndependentCode(
                ProtocolIndependentCode::RpcInitiatedDisconnect
            ))
        ));
    }

    #[test]
    fn localized_sck_denials_are_missing_permissions() {
        for message in [
            "The user declined TCCs for application, window, display capture",
            "用户拒绝了应用程序、窗口、显示器捕捉的TCC",
            "使用者已拒絕應用程式、視窗、顯示器擷取的 TCC",
            "用戶拒絕了擷取視窗的TCC",
            "ユーザがアプリケーション、ウインドウ、ディスプレイのキャプチャのTCCを拒否しました",
            "Error Domain=com.apple.ScreenCaptureKit.SCStreamErrorDomain Code=-3801 \"…\"",
        ] {
            let err = anyhow::anyhow!("NoShareableContent(\"Content unavailable: {message}\")")
                .context("AsyncSCShareableContent::get failed");
            assert_eq!(
                declined_tcc(&err),
                Some(message.contains("Code=-3801")),
                "{message}"
            );
        }
    }

    #[test]
    fn unrelated_sck_errors_do_not_disable_capture_until_restart() {
        for message in [
            "SCStream::start_capture failed",
            "TCC service unavailable",
            "用户拒绝了网络连接",
            "使用者拒絕分享檔案",
            "ユーザが接続を拒否しました",
            "Error Domain=OtherDomain Code=-3801",
            "Error Domain=OtherSCStreamErrorDomain Code=-3801",
            "Error Domain=SCStreamErrorDomain Code=-3802",
            "Error Domain=SCStreamErrorDomain Code=-38010",
        ] {
            let err = anyhow::anyhow!("{message}").context(
                "AsyncSCShareableContent::get failed (likely Screen Recording permission denied)",
            );
            assert!(declined_tcc(&err).is_none(), "{message}");
        }
        let err = anyhow::anyhow!("TCC service unavailable").context("用户拒绝了网络连接");
        assert!(declined_tcc(&err).is_none());
    }

    #[test]
    fn sck_retry_backs_off_and_gives_up_within_seconds() {
        let delays: Vec<_> = (0..).map_while(sck_retry_delay).collect();
        assert!(delays.len() >= 3);
        assert!(delays.windows(2).all(|w| w[0] <= w[1]));
        let total: Duration = delays.iter().sum();
        assert!(total >= Duration::from_secs(2) && total <= Duration::from_secs(5));
        assert_eq!(sck_retry_delay(delays.len() as u32), None);
    }

    /// #205: mirror the main display even when SCK lists another first.
    #[test]
    fn mirror_display_prefers_the_main_display() {
        // Main display listed second: pick it, not the first.
        assert_eq!(mirror_display_index(&[3, 1, 7], 1), Some(1));
        // Main listed first, or the only display: unchanged from before.
        assert_eq!(mirror_display_index(&[1, 3], 1), Some(0));
        assert_eq!(mirror_display_index(&[1], 1), Some(0));
        // Main not in SCK's list at all: fall back to the first, as before.
        assert_eq!(mirror_display_index(&[3, 7], 1), Some(0));
        // No displays: nothing to mirror.
        assert_eq!(mirror_display_index(&[], 1), None);
    }

    #[test]
    fn shared_desktop_size_roundtrips() {
        let size = SharedDesktopSize::new(1512, 982);
        assert_eq!(size.get(), (1512, 982));
        size.set(1920, 1080);
        assert_eq!(size.get(), (1920, 1080));
        // Clones observe the same cell — that's the whole point.
        let clone = size.clone();
        clone.set(u16::MAX, 1);
        assert_eq!(size.get(), (u16::MAX, 1));
    }

    #[test]
    fn a_reactivation_hold_keeps_the_session_counted() {
        let t = SessionTracker::default();
        t.enter();
        // The stream hands the server a Resize, then is dropped, and the
        // reactivation builds a new one: the count never reaches zero.
        t.hold_for_reactivation(Duration::from_secs(3600));
        assert_eq!(t.count.load(Ordering::SeqCst), 2);
        t.leave();
        assert_eq!(t.count.load(Ordering::SeqCst), 1);
        t.enter();
        assert_eq!(t.count.load(Ordering::SeqCst), 1);
        // The hold is used up: a real disconnect reaches zero.
        t.leave();
        assert_eq!(t.count.load(Ordering::SeqCst), 0);
    }

    /// Between sessions the display is changed only when nobody uses it; a
    /// connection counts as using it from the start of its setup.
    #[test]
    fn a_connecting_client_is_in_use_before_it_is_counted() {
        let t = SessionTracker::default();
        assert!(!t.in_use());
        let starting = t.starting();
        assert_eq!(t.count.load(Ordering::SeqCst), 0);
        assert!(t.in_use());
        t.enter();
        drop(starting);
        assert!(t.in_use());
        t.leave();
        assert!(!t.in_use());
        // A setup that failed was never counted.
        drop(t.starting());
        assert!(!t.in_use());
    }

    #[test]
    fn a_reactivation_hold_nobody_takes_over_is_released() {
        let t = SessionTracker::default();
        t.enter();
        t.hold_for_reactivation(Duration::from_millis(20));
        t.leave();
        assert_eq!(t.count.load(Ordering::SeqCst), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.count.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(t.count.load(Ordering::SeqCst), 0);
        // Released, so a later connection counts normally.
        t.enter();
        assert_eq!(t.count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn disconnect_in_a_resize_releases_the_display_immediately() {
        use ironrdp_server::ConnectionHandler;
        let mut tracker = SessionTracker::default();
        tracker.enter();
        tracker.hold_for_reactivation(Duration::from_secs(60));
        tracker.leave();
        tracker.on_disconnected("127.0.0.1:3901".parse().unwrap(), Duration::ZERO, None);
        assert_eq!(tracker.count.load(Ordering::SeqCst), 0);
        tracker.enter();
        assert_eq!(tracker.count.load(Ordering::SeqCst), 1);
        tracker.leave();
    }

    #[test]
    fn reactivation_timeout_cannot_retire_a_setup_already_in_progress() {
        let tracker = SessionTracker::default();
        tracker.hold_for_reactivation(Duration::from_secs(60));
        let timer = tracker.hold.lock().unwrap().clone().unwrap();
        let setup = tracker.claim_reactivation().unwrap();
        assert!(!tracker.take_hold(Some(&timer)));
        assert_eq!(tracker.count.load(Ordering::SeqCst), 1);
        tracker.enter();
        drop(setup);
        assert_eq!(tracker.count.load(Ordering::SeqCst), 1);
        tracker.leave();
        tracker.hold_for_reactivation(Duration::from_secs(60));
        let cancelled = tracker.claim_reactivation().unwrap();
        drop(cancelled);
        assert_eq!(tracker.count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_previous_timer_cannot_release_the_next_resize() {
        let tracker = SessionTracker::default();
        tracker.hold_for_reactivation(Duration::from_secs(60));
        let old = tracker.hold.lock().unwrap().clone().unwrap();
        tracker.enter();
        tracker.hold_for_reactivation(Duration::from_secs(60));
        tracker.leave();
        assert!(!tracker.take_hold(Some(&old)));
        assert_eq!(tracker.count.load(Ordering::SeqCst), 1);
        tracker.enter();
        tracker.leave();
        assert_eq!(tracker.count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn pending_resize_starts_empty() {
        let pr = PendingResize::new();
        assert!(!pr.has_pending());
        assert_eq!(pr.take_settled(Duration::ZERO), None);
    }

    #[test]
    fn pending_resize_settles_once_debounce_elapses() {
        // `take_settled` takes the debounce as a parameter, so timing can be
        // tested deterministically without sleeping: a huge debounce never
        // elapses, a zero debounce elapses immediately.
        let pr = PendingResize::new();
        pr.request(1920, 1080);
        assert!(pr.has_pending());
        assert_eq!(pr.take_settled(Duration::from_secs(3600)), None);
        assert_eq!(pr.take_settled(Duration::ZERO), Some((1920, 1080)));
        // Consumed — nothing left to take, even at zero debounce.
        assert!(!pr.has_pending());
        assert_eq!(pr.take_settled(Duration::ZERO), None);
    }

    #[test]
    fn pending_resize_later_request_supersedes_earlier() {
        // A drag emits several layout PDUs; only the last size should apply.
        let pr = PendingResize::new();
        pr.request(1024, 768);
        pr.request(1920, 1080);
        assert_eq!(pr.take_settled(Duration::ZERO), Some((1920, 1080)));
    }

    #[test]
    fn pending_resize_clear_drops_an_outstanding_request() {
        let pr = PendingResize::new();
        assert_eq!(pr.clear(), None);
        pr.request(1920, 1080);
        assert_eq!(pr.clear(), Some((1920, 1080)));
        assert!(!pr.has_pending());
        assert_eq!(pr.take_settled(Duration::ZERO), None);
    }

    fn two_monitor_layout(secondary_width: i32) -> crate::monitor_layout::Layout {
        let m = |left: i32, width: i32, height: i32, primary: bool| Monitor {
            left,
            top: 0,
            right: left + width - 1,
            bottom: height - 1,
            flags: if primary {
                MonitorFlags::PRIMARY
            } else {
                MonitorFlags::empty()
            },
        };
        crate::monitor_layout::Layout::from_mid_session(
            &[m(0, 1920, 1080, true), m(1920, secondary_width, 720, false)],
            (8192, 8192),
        )
        .unwrap()
    }

    #[test]
    fn pending_resize_hands_over_its_layout_only_once_consumed() {
        let pr = PendingResize::new();
        let layout = two_monitor_layout(1280);
        pr.request_with_layout(3200, 1080, Some(layout.clone()));
        // Not settled: the reactivation hasn't happened, nothing to apply.
        assert_eq!(pr.take_settled(Duration::from_secs(3600)), None);
        assert_eq!(pr.take_layout(), None);
        assert_eq!(pr.take_settled(Duration::ZERO), Some((3200, 1080)));
        // The reactivation reads it before `updates()` takes it.
        assert_eq!(pr.peek_layout(), Some(Some(layout.clone())));
        assert_eq!(pr.take_layout(), Some(Some(layout)));
        assert_eq!(pr.take_layout(), None);
    }

    #[test]
    fn pending_resize_a_later_single_monitor_request_supersedes_a_layout() {
        // A multi-monitor layout, then the client drops to one monitor before
        // the debounce: the session must become single-monitor, not apply the
        // earlier layout with the later size.
        let pr = PendingResize::new();
        pr.request_with_layout(3200, 1080, Some(two_monitor_layout(1280)));
        pr.request_with_layout(1920, 1080, None);
        assert_eq!(pr.take_settled(Duration::ZERO), Some((1920, 1080)));
        assert_eq!(pr.take_layout(), Some(None));
    }

    #[test]
    fn pending_resize_clear_drops_a_queued_or_ready_layout() {
        let pr = PendingResize::new();
        pr.request_with_layout(3200, 1080, Some(two_monitor_layout(1280)));
        pr.clear();
        assert_eq!(pr.take_settled(Duration::ZERO), None);
        assert_eq!(pr.take_layout(), None);
        // Consumed but not yet applied when a new connection arrives.
        pr.request_with_layout(3366, 1080, Some(two_monitor_layout(1446)));
        assert!(pr.take_settled(Duration::ZERO).is_some());
        pr.clear();
        assert_eq!(pr.take_layout(), None);
    }

    /// A `CaptureDisplay` on the auto-size path with no virtual display, H.264
    /// pipeline or blanking guard: enough to drive `request_initial_size`.
    fn test_display(width: u16, height: u16) -> CaptureDisplay {
        CaptureDisplay {
            desktop_size: SharedDesktopSize::new(width, height),
            auto_size: true,
            stretch: false,
            fps: 60,
            display_id: None,
            screen_size_pts: (f64::from(width), f64::from(height)),
            cursor_scale: 1.0,
            session_tracker: None,
            headless: false,
            #[cfg(target_os = "macos")]
            gfx: None,
            keyframe_on_change: KeyframeOnChange {
                enabled: false,
                change_pct: 0,
                click_pct: 0,
                click_window: Duration::ZERO,
            },
            click_signal: None,
            flush_frames: 0,
            capture_nv12: false,
            display_suppressed: None,
            pending_resize: PendingResize::new(),
            max_client_size: None,
            suppress_next_adopt: Arc::new(AtomicBool::new(false)),
            virtual_display: None,
            vd_hidpi: crate::virtual_display::HidpiPolicy::Off,
            session_layout: Arc::default(),
            multi_monitor: false,
            promotion: None,
            main_display_while_connected: false,
            extra_displays: None,
            active_monitors: Arc::default(),
            pointer_ui_scale: Arc::new(AtomicU32::new(1)),
            captured_primary: None,
            shielded_primary: None,
            deferred_setup: None,
        }
    }

    /// A fake display stream: one `DefaultPointer`, then nothing.
    struct OneUpdate(bool);

    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for OneUpdate {
        async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
            if std::mem::replace(&mut self.0, false) {
                Ok(Some(DisplayUpdate::DefaultPointer))
            } else {
                std::future::pending().await
            }
        }
    }

    #[tokio::test]
    async fn protection_loss_ends_a_pending_stream_and_blocks_queued_frames() {
        let tracker = SessionTracker::default();
        let mut waiting = CountedUpdates::new(Box::new(OneUpdate(false)), tracker.clone());
        let mut queued = CountedUpdates::new(Box::new(OneUpdate(true)), tracker.clone());
        let stop = async {
            tokio::task::yield_now().await;
            tracker.abort_private_session();
        };
        let (update, ()) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(1), waiting.next_update()),
            stop
        );
        assert!(update.unwrap().unwrap().is_none());
        assert!(queued.next_update().await.unwrap().is_none());
        drop((queued, waiting));
        assert_eq!(tracker.count.load(Ordering::SeqCst), 0);
    }

    fn deferred(
        task: tokio::task::JoinHandle<anyhow::Result<Box<dyn RdpServerDisplayUpdates + Send>>>,
    ) -> DeferredUpdates {
        DeferredUpdates {
            task: Some(task),
            inner: None,
            disconnect: Arc::default(),
        }
    }

    #[tokio::test]
    async fn dropping_a_connection_cancels_its_deferred_setup() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let updates = deferred(tokio::spawn(async move {
            let _ = wait.await;
            Ok(Box::new(OneUpdate(true)) as Box<dyn RdpServerDisplayUpdates + Send>)
        }));
        drop(updates);
        let mut go = go;
        tokio::time::timeout(Duration::from_secs(2), go.closed())
            .await
            .expect("setup cancelled");
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn unlocked_disconnect_parks_the_display_without_a_live_target() {
        let tracker = SessionTracker {
            privacy: Some(Arc::new(crate::privacy::Privacy::default())),
            ..SessionTracker::default()
        };
        let displays = crate::virtual_display::AttachedDisplays::stub();
        let primary = Arc::downgrade(&displays.primary);
        *tracker.displays.lock().await = Some(displays);
        tracker.resumable.store(true, Ordering::SeqCst);
        tracker.enter();
        tracker.leave();
        // Register after leave, which also wakes pending reconnects.
        let retired = tracker.released.notified();
        crate::spawn_primary_overlay_watcher(tracker.clone(), false, None);
        tokio::time::timeout(Duration::from_secs(8), retired)
            .await
            .expect("physical protection not released after the reconnect window");
        assert!(tracker.displays.lock().await.is_none());
        assert!(tracker.target.id().is_none());
        let parked = tracker
            .parked
            .lock()
            .unwrap()
            .take()
            .expect("missing parked display");
        assert!(Arc::ptr_eq(&parked.primary, &primary.upgrade().unwrap()));
        drop(parked);
        assert!(primary.upgrade().is_none());
        assert!(!tracker.resumable.load(Ordering::SeqCst));
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn cancelled_handoff_cannot_resume_or_return_an_unlocked_desktop() {
        let tracker = SessionTracker {
            privacy: Some(Arc::new(crate::privacy::Privacy::default())),
            ..SessionTracker::default()
        };
        *tracker.displays.lock().await = Some(crate::virtual_display::AttachedDisplays::stub());
        tracker.resumable.store(true, Ordering::SeqCst);
        let gate = tracker.display_for_setup().await;
        assert!(tracker.begin_protected_setup());
        assert!(!tracker.take_unlock_request());
        assert!(!tracker.resumable.load(Ordering::SeqCst));
        drop(gate);
        // No replacement stream ever entered. Cleanup must still run.
        crate::spawn_primary_overlay_watcher(tracker.clone(), false, None);
        let next = tokio::time::timeout(Duration::from_secs(1), tracker.display_for_setup())
            .await
            .unwrap();
        assert!(next.is_none());
    }

    #[test]
    fn unlock_is_once_per_ready_connection_even_without_display_teardown() {
        let tracker = SessionTracker::default();
        tracker.enter();
        tracker.protected_ready(true);
        assert!(tracker.take_unlock_request());
        assert!(!tracker.take_unlock_request());
        tracker.protected_ready(false);
        assert!(!tracker.take_unlock_request());
        tracker.leave();
        let handoff = tracker.begin_protected_setup();
        assert!(handoff);
        tracker.enter();
        assert!(!tracker.take_unlock_request());
        tracker.protected_ready(handoff);
        assert!(tracker.take_unlock_request());
        assert!(!tracker.take_unlock_request());
        tracker.leave();
        tracker.enter();
        tracker.protected_ready(true);
        tracker.leave();
        assert!(!tracker.take_unlock_request());
        tracker.enter();
        tracker.protected_ready(true);
        tracker.abort_private_session();
        assert!(!tracker.take_unlock_request());
        tracker.leave();
    }

    #[test]
    fn protected_resize_does_not_trigger_a_handoff() {
        let tracker = SessionTracker::default();
        tracker.hold_for_reactivation(Duration::from_secs(60));
        assert!(!tracker.begin_protected_setup());
        assert!(!tracker.take_unlock_request());
        tracker.enter();
        tracker.leave();
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn protected_reconnect_waits_for_last_stream_but_keeps_its_display() {
        let tracker = SessionTracker::default();
        *tracker.display_for_setup().await = Some(crate::virtual_display::AttachedDisplays::stub());
        tracker.resumable.store(true, Ordering::SeqCst);
        let stream = CountedUpdates::new(Box::new(OneUpdate(false)), tracker.clone());
        let next = tracker.display_for_setup();
        tokio::pin!(next);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut next)
            .await
            .is_err());
        drop(stream);
        assert!(tokio::time::timeout(Duration::from_secs(1), next)
            .await
            .unwrap()
            .is_some());
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn plain_display_survives_resize_and_disconnect_but_setup_waits_for_cleanup() {
        let tracker = SessionTracker::default();
        let displays = crate::virtual_display::AttachedDisplays::stub();
        let primary = Arc::downgrade(&displays.primary);
        assert!(tracker.displays.lock().await.is_none());
        *tracker.display_for_setup().await = Some(displays);
        let first = CountedUpdates::new(Box::new(OneUpdate(false)), tracker.clone());
        tracker.hold_for_reactivation(Duration::from_secs(60));
        drop(first);
        assert!(tracker.display_for_setup().await.is_some());
        let resized = CountedUpdates::new(Box::new(OneUpdate(false)), tracker.clone());
        drop(resized);
        // A new client got here before the watcher ran. It must not be
        // allowed to re-use the old displays just because they still exist.
        assert!(
            tokio::time::timeout(Duration::from_millis(10), tracker.display_for_setup())
                .await
                .is_err()
        );
        crate::spawn_primary_overlay_watcher(tracker.clone(), false, None);
        let new = tokio::time::timeout(Duration::from_secs(2), tracker.display_for_setup())
            .await
            .expect("disconnect cleanup completed");
        assert!(new.is_none());
        let idle = tracker.parked.lock().unwrap().take().unwrap();
        assert!(Arc::ptr_eq(&idle.primary, &primary.upgrade().unwrap()));
        assert!(idle.disconnect());
        assert!(primary.upgrade().is_none());
    }

    /// Fast connect: once the setup task finishes, its stream's updates come
    /// through, and a poll the server's `select!` drops while the setup is
    /// still running loses nothing.
    #[tokio::test]
    async fn deferred_updates_wait_for_the_setup_and_survive_a_dropped_poll() {
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let mut updates = deferred(tokio::spawn(async move {
            wait.await.ok();
            Ok(Box::new(OneUpdate(true)) as Box<dyn RdpServerDisplayUpdates + Send>)
        }));
        // The setup is still running: a poll times out and is dropped.
        let early = tokio::time::timeout(Duration::from_millis(50), updates.next_update()).await;
        assert!(early.is_err(), "no update before the setup is done");
        go.send(()).unwrap();
        let update = tokio::time::timeout(Duration::from_secs(5), updates.next_update())
            .await
            .expect("the setup's update arrives")
            .expect("no error");
        assert!(matches!(update, Some(DisplayUpdate::DefaultPointer)));
    }

    /// Audio bound while the setup ran is bound again; audio that was
    /// already running before it (a reactivation) is left alone.
    #[test]
    fn audio_bound_during_the_setup_is_rebound() {
        assert!(audio_bound_during(3, 4), "bound during the setup");
        assert!(!audio_bound_during(4, 4), "bound before it: left alone");
    }

    /// A setup that fails for any reason but Screen Recording ends the
    /// connection (`None`), as the inline path's error did; so does a denied
    /// grant when no disconnect handle is set.
    #[tokio::test]
    async fn a_failed_deferred_setup_ends_the_connection() {
        for error in [
            anyhow::anyhow!("capture start failed"),
            anyhow::anyhow!("declined TCC").context(ScreenRecordingDenied),
        ] {
            let mut updates = deferred(tokio::spawn(async move { Err(error) }));
            let update = tokio::time::timeout(Duration::from_secs(5), updates.next_update())
                .await
                .expect("answers at once")
                .expect("no error");
            assert!(update.is_none(), "the connection ends");
        }
    }

    #[tokio::test]
    async fn new_connection_drops_a_resize_left_by_the_previous_one() {
        // Seen live 2026-11-22: the previous client resized to 1920x1080 and
        // disconnected before the debounce settled; the next client asked for
        // 3456x2168, got it, and was then re-moded to the leftover 1920x1080.
        let mut display = test_display(3440, 1440);
        display.pending_resize.request(1920, 1080);

        let size = display
            .request_initial_size(DesktopSize {
                width: 3456,
                height: 2168,
            })
            .await;

        assert_eq!((size.width, size.height), (3456, 2168));
        assert!(!display.pending_resize.has_pending());
        assert_eq!(display.pending_resize.take_settled(Duration::ZERO), None);
        assert_eq!(display.desktop_size.get(), (3456, 2168));
    }

    #[tokio::test]
    async fn a_flag_armed_before_a_disconnect_does_not_reach_the_next_connection() {
        // The capture loop armed `suppress_next_adopt` for a resize
        // reactivation, and the client disconnected before Confirm Active.
        // The connection hook clears it, so the next client still gets the
        // leftover resize dropped and its own size adopted.
        use ironrdp_server::ConnectionHandler as _;
        let mut display = test_display(3440, 1440);
        display.suppress_next_adopt.store(true, Ordering::Relaxed);
        display.pending_resize.request(1920, 1080);

        crate::conn_hooks::AdoptResetHook(display.suppress_next_adopt.clone()).on_connection_info(
            &ironrdp_server::ConnectionInfo::new(
                0x0409,
                ironrdp_pdu::gcc::KeyboardType::IBM_ENHANCED,
                String::new(),
            ),
        );
        let size = display
            .request_initial_size(DesktopSize {
                width: 3456,
                height: 2168,
            })
            .await;

        assert_eq!((size.width, size.height), (3456, 2168));
        assert_eq!(display.pending_resize.take_settled(Duration::ZERO), None);
    }

    #[tokio::test]
    async fn mobile_rounding_does_not_trigger_a_reactivation() {
        use ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout;
        let mut display = test_display(1200, 590);
        display.session_tracker = Some(SessionTracker::default());
        for height in [591, 590, 591] {
            display.request_layout(
                DisplayControlMonitorLayout::new_single_primary_monitor(1200, height, None, None)
                    .unwrap(),
            );
            assert_eq!(display.pending_resize.take_settled(Duration::ZERO), None);
        }
        display.request_layout(
            DisplayControlMonitorLayout::new_single_primary_monitor(600, 1252, None, None).unwrap(),
        );
        assert_eq!(
            display.pending_resize.take_settled(Duration::ZERO),
            Some((600, 1252))
        );
    }

    #[tokio::test]
    async fn session_display_adopts_the_client_then_follows_rotation_in_place() {
        use ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout;
        let mut display = test_display(1920, 1080);
        display.session_tracker = Some(SessionTracker::default());
        let initial = DesktopSize {
            width: 2048,
            height: 1536,
        };
        assert_eq!(display.request_initial_size(initial).await, initial);
        let rotate = || {
            DisplayControlMonitorLayout::new_single_primary_monitor(1536, 2048, Some(200), None)
                .unwrap()
        };
        display.request_layout(rotate());
        assert_eq!(
            display.pending_resize.take_settled(Duration::ZERO),
            Some((1536, 2048))
        );
        // A resize is a reactivation, not a new connection. The client can
        // echo the initial dimensions even after requesting portrait mode.
        display.desktop_size.set(1536, 2048);
        display.suppress_next_adopt.store(true, Ordering::Relaxed);
        display.request_initial_size(initial).await;
        assert_eq!(display.desktop_size.get(), (1536, 2048));
        display.request_layout(
            DisplayControlMonitorLayout::new_single_primary_monitor(2048, 1536, Some(200), None)
                .unwrap(),
        );
        assert_eq!(
            display.pending_resize.take_settled(Duration::ZERO),
            Some((2048, 1536))
        );
    }

    #[tokio::test]
    async fn a_reactivation_we_triggered_keeps_the_pending_resize() {
        // Our own reactivations (blank recovery, an applied live resize) must
        // not eat a resize the live client queued meanwhile.
        let mut display = test_display(3440, 1440);
        display.suppress_next_adopt.store(true, Ordering::Relaxed);
        display.pending_resize.request(1920, 1080);

        display
            .request_initial_size(DesktopSize {
                width: 3456,
                height: 2168,
            })
            .await;

        assert_eq!(
            display.pending_resize.take_settled(Duration::ZERO),
            Some((1920, 1080))
        );
    }

    #[test]
    fn split_strips_passes_small_rects_through() {
        // A rect already within the limit is returned unchanged (single strip).
        assert_eq!(split_strips(0, 0, 1280, 720), vec![(0, 0, 1280, 720)]);
        assert_eq!(split_strips(10, 20, 640, 480), vec![(10, 20, 640, 480)]);
        // Zero-area rects produce nothing.
        assert_eq!(split_strips(0, 0, 0, 100), Vec::new());
        assert_eq!(split_strips(0, 0, 100, 0), Vec::new());
    }

    #[test]
    fn split_strips_breaks_tall_rects_into_strips() {
        // 1920×1080 (≈2.1 MP) exceeds the 1280×720 cap and must be split.
        let strips = split_strips(0, 0, 1920, 1080);
        assert!(strips.len() > 1, "oversized rect should split: {strips:?}");
        // Each strip is within the per-update pixel budget.
        for &(_, _, w, h) in &strips {
            assert!(u32::from(w) * u32::from(h) <= MAX_BITMAP_UPDATE_PIXELS);
            assert_eq!(w, 1920, "width is preserved; only rows are split");
        }
        // Strips tile the original rect contiguously with no gaps/overlap and
        // cover the full height.
        assert_eq!(strips.first().unwrap().1, 0);
        let mut next_y = 0u16;
        for &(x, y, _, h) in &strips {
            assert_eq!(x, 0);
            assert_eq!(y, next_y);
            next_y += h;
        }
        assert_eq!(next_y, 1080, "strips cover the whole height");
    }

    #[test]
    fn adopt_client_size_adopts_in_band_change_when_auto() {
        // Auto-size on, a different in-band size → adopt it.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 1920,
                    height: 1080
                }
            ),
            Some(DesktopSize {
                width: 1920,
                height: 1080
            })
        );
    }

    #[test]
    fn adopt_client_size_refuses_when_disabled_or_unchanged_or_out_of_band() {
        // auto_size off → never adopt.
        assert_eq!(
            adopt_client_size(
                false,
                (1512, 982),
                DesktopSize {
                    width: 1920,
                    height: 1080
                }
            ),
            None
        );
        // No-op echo (already current) → no change.
        assert_eq!(
            adopt_client_size(
                true,
                (1920, 1080),
                DesktopSize {
                    width: 1920,
                    height: 1080
                }
            ),
            None
        );
        // Below the 200..=8192 protocol band → refuse.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 199,
                    height: 1080
                }
            ),
            None
        );
        // Above the band → refuse.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 1920,
                    height: 8193
                }
            ),
            None
        );
        // Band edges are inclusive and adoptable.
        assert_eq!(
            adopt_client_size(
                true,
                (1512, 982),
                DesktopSize {
                    width: 200,
                    height: 8192
                }
            ),
            Some(DesktopSize {
                width: 200,
                height: 8192
            })
        );
    }

    #[test]
    fn a_multi_monitor_session_is_one_x() {
        assert_eq!(session_ui_scale(false, 2), 2);
        assert_eq!(session_ui_scale(false, 1), 1);
        assert_eq!(session_ui_scale(true, 2), 1);
        assert_eq!(session_ui_scale(true, 1), 1);
    }

    #[test]
    fn cap_client_size_applies_the_operator_maximum() {
        let size = |width, height| DesktopSize { width, height };
        let max = Some(size(1920, 1080));
        // Issue #211: a client echoing 3840x2160 under a 1920x1080 cap.
        assert_eq!(cap_client_size(size(3840, 2160), max), size(1920, 1080));
        // Per dimension: a smaller side is kept.
        assert_eq!(cap_client_size(size(1280, 2160), max), size(1280, 1080));
        assert_eq!(cap_client_size(size(1280, 720), max), size(1280, 720));
        // No cap: unchanged.
        assert_eq!(cap_client_size(size(3840, 2160), None), size(3840, 2160));
        // Served at the cap already, the oversized echo is not adopted.
        assert_eq!(
            adopt_client_size(true, (1920, 1080), cap_client_size(size(3840, 2160), max)),
            None
        );
    }

    #[test]
    fn sck_frame_cap_only_for_a_faster_or_unknown_display() {
        assert!(!sck_needs_frame_cap(60, 60.0));
        assert!(!sck_needs_frame_cap(60, 59.94));
        assert!(!sck_needs_frame_cap(120, 60.0));
        assert!(sck_needs_frame_cap(60, 120.0));
        assert!(sck_needs_frame_cap(15, 60.0));
        assert!(sck_needs_frame_cap(60, 0.0));
    }

    #[test]
    fn capture_scaling_mode_native_or_backing_is_one_to_one() {
        let native = (1512, 982);
        let backing = (3024, 1964); // Retina backing pixels
                                    // Configured == native points: 1:1, no scaling, no letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1512, 982), true, false),
            (false, false)
        );
        // Configured == backing pixels (--hidpi): also 1:1, no scaling, no
        // letterbox. Dirty hints are valid on this path.
        assert_eq!(
            capture_scaling_mode(native, backing, (3024, 1964), true, false),
            (false, false)
        );
    }

    #[test]
    fn capture_scaling_mode_letterboxes_when_scaling_on_auto_size() {
        let native = (1512, 982);
        let backing = (3024, 1964);
        // Auto-size to a non-native size (scaling), no --stretch → letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1920, 1080), true, false),
            (true, true)
        );
        // --stretch opts back into fill: scaled, but no letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1920, 1080), true, true),
            (true, false)
        );
        // Explicit --width/--height (auto_size = false): SCK scales
        // but the picture fills (stretch), so no letterbox.
        assert_eq!(
            capture_scaling_mode(native, backing, (1920, 1080), false, false),
            (true, false)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn display_shareable_content_query_skips_offscreen_and_desktop_windows() {
        use screencapturekit::async_api::AsyncSCShareableContent;

        let opts = display_shareable_content_options();
        assert_eq!(
            opts,
            AsyncSCShareableContent::create()
                .with_exclude_desktop_windows(true)
                .with_on_screen_windows_only(true),
        );
        assert_ne!(opts, AsyncSCShareableContent::create());
    }

    #[test]
    fn display_only_sck_callers_do_not_use_unfiltered_get() {
        // Every call in capture.rs and audio.rs only inspects `.displays()` and
        // must go through `shareable_content_for_displays()` instead of the
        // unfiltered `AsyncSCShareableContent::get()`.
        for (name, src) in [
            ("src/capture.rs", include_str!("capture.rs")),
            ("src/audio.rs", include_str!("audio.rs")),
        ] {
            // capture.rs has a lost_damage_tests module between production callers.
            let (prod, _) = src
                .split_once("\n#[cfg(test)]\nmod tests {")
                .expect("expected the main tests module");
            for (idx, line) in prod.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                assert!(
                    !code.contains("AsyncSCShareableContent::get("),
                    "{name}:{} calls unfiltered AsyncSCShareableContent::get(); \
                     use capture::shareable_content_for_displays() instead",
                    idx + 1,
                );
            }
        }
    }

    // The programmable stub only exists on non-macOS builds (the Linux CI
    // target); it backs the protocol-layer trait tests below.
    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn stub_updates_yields_injected_sequence_then_ends() {
        use stub::StubUpdates;

        let mk = |w: u16| {
            DisplayUpdate::Bitmap(BitmapUpdate {
                x: 0,
                y: 0,
                width: NonZeroU16::new(w).unwrap(),
                height: NonZeroU16::new(1).unwrap(),
                format: PixelFormat::ARgb32,
                data: Bytes::from(vec![0u8; usize::from(w) * 4]),
                stride: NonZeroUsize::new(usize::from(w) * 4).unwrap(),
            })
        };

        let mut updates: Box<dyn RdpServerDisplayUpdates + Send> =
            Box::new(StubUpdates::with_updates([mk(10), mk(20), mk(30)]));

        // Driven through the trait, the injected updates come back in order...
        for expected_w in [10u16, 20, 30] {
            match updates.next_update().await.unwrap() {
                Some(DisplayUpdate::Bitmap(b)) => assert_eq!(b.width.get(), expected_w),
                other => panic!("expected bitmap width {expected_w}, got {other:?}"),
            }
        }
        // ...and then the stream ends (the test constructor sets end_on_drain).
        assert!(updates.next_update().await.unwrap().is_none());
    }
}
