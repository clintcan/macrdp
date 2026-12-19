//! H.264 / EGFX video pipeline (app side).
//!
//! Rewritten from scratch after `h264-attempt-1` (which negotiated EGFX but
//! never rendered correctly). The salvaged VideoToolbox encoder lives in
//! `src/videotoolbox.rs`; this module bridges it to upstream's
//! `GraphicsPipelineServer` via the vendored `GfxServerFactory` hooks.
//!
//! Flow — two decoupled threads (the "push model"):
//!
//!   Capture thread (`submit_bgra`, once per SCK frame):
//!     1. First call lazily creates the EGFX surface + VT encoder AND spawns the
//!        ship thread (not in `on_ready`, which holds the server mutex).
//!     2. Drop-to-latest throttle: if `submitted - shipped` ≥
//!        `--h264-frames-in-flight`, skip this capture. Bounds latency under
//!        load without relying on frame acks (clients commonly suspend them).
//!        Skipping a capture *before* encode doesn't break the reference chain.
//!     3. Otherwise `Encoder::encode_bgra` submits to VideoToolbox (async) and
//!        returns immediately — the capture thread never blocks on the encoder,
//!        so it keeps pace with ScreenCaptureKit instead of falling behind under
//!        heavy frames (which would queue stale frames → growing latency).
//!
//!   Ship thread (`ship_loop`):
//!     4. Blocks on VT's output channel; for each encoded frame, frames it (see
//!        `WireFormat`), hands it to `GraphicsPipelineServer::send_avc420_frame`
//!        (StartFrame / WireToSurface1 / EndFrame), then ships the resulting
//!        `DvcMessage`s through DRDYNVC via `ServerEvent::Egfx(SendMessages)`,
//!        and bumps `shipped`.
//!
//!   The EGFX send window is `u32::MAX` (see `GfxHandler::max_frames_in_flight`)
//!   so `send_avc420_frame` NEVER drops an encoded frame — dropping one (a
//!   P-frame, or worse a keyframe) breaks the H.264 reference chain and causes
//!   client-side artifacts. All throttling is the capture-side drop above.
//!
//!   (Earlier this was single-threaded with a blocking `drain_wait`; that
//!   serialized capture with encode and fell behind under load. See memory
//!   h264-latency-tuning.)
//!
//! ## The bitstream-format question (see memory: avc420-bitstream-format-trap)
//!
//! VideoToolbox emits **AVCC** (4-byte big-endian length-prefixed NALs), with
//! SPS/PPS out-of-band. The AVC420 wire payload can be either AVCC
//! (length-prefixed) or Annex-B (start codes). ironrdp's own decoder expects
//! length-prefixed, but **Microsoft's mstsc decoder requires Annex-B** — this
//! was settled empirically 2026-05-20: mstsc renders with Annex-B, but with
//! length-prefixed it never sends a single frame-ack and the surface stays
//! blank. So we DEFAULT to Annex-B and keep length-prefixed one env var away
//! (`MACRDP_H264_LENGTH_PREFIXED=1`) for ironrdp-decoder interop testing.

#![cfg(target_os = "macos")]

mod progressive_output;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use ironrdp_dvc::encode_dvc_messages;
use ironrdp_egfx::pdu::{
    Avc420Region, CacheImportOfferPdu, CapabilitiesAdvertisePdu, CapabilitiesV103Flags,
    CapabilitiesV104Flags, CapabilitiesV107Flags, CapabilitiesV10Flags, CapabilitiesV81Flags,
    CapabilitySet, PixelFormat,
};
use ironrdp_egfx::server::{
    GraphicsPipelineHandler, GraphicsPipelineServer, MixedTilePayload, QoeMetrics, Surface,
};
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_server::{
    EgfxServerMessage, GfxContext, GfxDvcBridge, GfxServerFactory, GfxServerHandle, ServerEvent,
    ServerEventSender,
};
use ironrdp_svc::ChannelFlags;
use tokio::sync::mpsc;
use tracing::{debug, info, trace, warn};

use crate::refine::{self, Refine, RefineGate, Regions};
use crate::videotoolbox::{EncodedFrame, Encoder};

/// Minimum spacing between "trickle" frames let through the EGFX-on-UDP
/// backpressure gate while the client's frame-ack lag is over the threshold.
/// ~10 fps: enough trailing frames for mstsc to keep presenting + acking (so
/// the window reopens and lag recovers) while still throttling well below the
/// full 60 fps so the client's decode queue drains net. See the gate in
/// `submit_bgra` and `ConnectionContext::last_throttle_ship`.
const UDP_THROTTLE_FLOOR: Duration = Duration::from_millis(100);

/// P3 cold-start guard: how long after the first frame-ack the adaptive controller
/// ignores the ack-lag congestion signal. At connect the encoder ships an initial
/// burst (keyframe + first frames) before the client starts acking, so `shipped −
/// acked` spikes (~25) for ~1.5 s — that's startup backlog, not congestion, and
/// honoring it dips the bitrate right as the session opens. The retransmit signal
/// stays active during warmup (it's acks-independent).
const ADAPTIVE_WARMUP: Duration = Duration::from_secs(2);

/// Slots in the per-connection ship-time ring used to sample each frame's
/// ship→ack round trip (indexed `frame_id % RTT_RING`). 128 comfortably covers
/// any realistic frames-in-flight window (even 500 ms RTT at 60 fps is ~30).
const RTT_RING: usize = 128;

/// Bucket width of the two-bucket windowed-minimum RTT filter. The min over
/// the current + previous bucket is the base-RTT estimate the queue-delay
/// signal subtracts; a route change (VPN reconnect) re-baselines within ~2
/// buckets. Long on purpose: a SHORT window lets a slowly-growing standing
/// queue launder itself into the baseline (the min "chases" the queued
/// samples and the measured delay reads as growth-per-window instead of the
/// absolute queue). 30 s buckets keep the base honest for 30–60 s while
/// still re-baselining after a genuine route change within a minute.
const RTT_MIN_WINDOW: Duration = Duration::from_secs(30);

/// Fold one ack-RTT sample into the current windowed-min bucket and return
/// `(new_bucket_min, standing_queue_delay_ms)` — the delay is the sample's
/// excess over the two-bucket minimum (never negative). Pure, unit-tested;
/// bucket rotation happens at the call site (it needs the clock).
fn queue_delay_fold(sample_ms: f64, bucket_min_ms: f64, prev_bucket_min_ms: f64) -> (f64, f64) {
    let cur = bucket_min_ms.min(sample_ms);
    let base = cur.min(prev_bucket_min_ms);
    (cur, (sample_ms - base).max(0.0))
}

/// The controller's effective congestion sample for one interval: the latest
/// ack-derived queue delay, floored by the **no-ack fallback** — when frames
/// are outstanding and we're actively shipping but acks have gone quiet, the
/// time since the last ack is itself a lower bound on the standing delay.
/// Without this, TOTAL saturation goes dark: a fully choked pipe delivers so
/// few frames that acks stop entirely → no RTT samples → `queue_delay_ms`
/// freezes at its last (healthy) value and the controller reads a drowning
/// link as clean (observed live on a shaped 500 Kbit pipe 2026-07-04: ack lag
/// grew 275→4746 while the sampled delay stayed 0.0). On a healthy link acks
/// arrive continuously, so `since_ack_ms` is just the tiny inter-ack gap and
/// the max() is a no-op; with nothing outstanding (static screen) or shipping
/// stopped (suppressed), the fallback is skipped so idle never reads as
/// congestion. Pure, unit-tested.
fn effective_queue_delay(
    queue_delay_ms: f64,
    since_ack_ms: f64,
    outstanding: bool,
    actively_shipping: bool,
) -> f64 {
    if outstanding && actively_shipping {
        queue_delay_ms.max(since_ack_ms)
    } else {
        queue_delay_ms
    }
}

/// How the H.264 NAL units are framed inside the AVC420 wire payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WireFormat {
    /// 4-byte big-endian length prefix per NAL (VideoToolbox's native AVCC).
    /// ironrdp's decoder documents this as the expected format.
    LengthPrefixed,
    /// `00 00 00 01` start codes (historical Windows/FreeRDP convention).
    AnnexB,
}

impl WireFormat {
    /// Annex-B is the verified-correct framing for Microsoft's decoder
    /// (mstsc renders the desktop with it; length-prefixed AVCC gets ZERO
    /// frame-acks and a blank surface — confirmed empirically 2026-05-20).
    /// Default to Annex-B; keep length-prefixed one env var away
    /// (`MACRDP_H264_LENGTH_PREFIXED=1`) for ironrdp-decoder interop testing.
    /// The legacy `MACRDP_H264_ANNEXB=1` is still accepted (now a no-op since
    /// Annex-B is the default).
    fn from_env() -> Self {
        match std::env::var("MACRDP_H264_LENGTH_PREFIXED") {
            Ok(v) if v == "1" || v.eq_ignore_ascii_case("true") => Self::LengthPrefixed,
            _ => Self::AnnexB,
        }
    }
}

/// Per-connection state, shared between the `Gfx` factory/handle (capture
/// side) and the `GfxHandler` callbacks (protocol side) via `Arc<Mutex<>>`.
/// A monitor's part of the link's bitrate target.
fn share_bps(bps: u32, share: f64) -> u32 {
    ((f64::from(bps) * share).round() as u32).max(1)
}

/// --multi-monitor: one non-primary monitor's EGFX surface and H.264 encoder
/// (docs/multi-monitor-design.md). The primary monitor keeps using the
/// connection's own `encoder` / `surface_id`; link-wide state (acks, RTT,
/// adaptive bitrate, UDP) stays on `ConnectionContext` and is shared.
struct ExtraSurface {
    encoder: Option<Encoder>,
    surface_id: u16,
    dims: (u16, u16),
    need_keyframe: bool,
    /// Bitrate last applied to this encoder, to follow the link's target.
    applied_bps: u32,
    /// This monitor's share of the link's bitrate target (its area over the
    /// desktop's monitors' total).
    share: f64,
    /// When the ack-lag throttle last let one of this monitor's frames through.
    last_throttle_ship: Instant,
    /// The keyframe interval (frames) last applied, to follow IDR backoff.
    applied_keyframe_frames: Option<u32>,
    submitted: Arc<AtomicU64>,
    shipped: Arc<AtomicU64>,
}

/// Which surface a ship thread ships for.
#[derive(Clone, Copy, Debug)]
enum ShipTarget {
    Primary,
    Extra(usize),
}

struct ConnectionContext {
    server_handle: GfxServerHandle,
    encoder: Option<Encoder>,
    surface_id: Option<u16>,
    /// --multi-monitor: the non-primary monitors' surfaces, in the layout's
    /// order (primary skipped). Empty in a single-monitor session.
    extras: Vec<ExtraSurface>,
    /// The primary monitor's share of the link's bitrate target: 1.0 with one
    /// monitor, its area share with several.
    primary_share: f64,
    /// The keyframe interval (frames) the adaptive controller last set (IDR
    /// backoff), for the extra monitors' encoders to follow.
    keyframe_frames_target: Option<u32>,
    is_ready: bool,
    epoch: Instant,
    /// True once the next shipped frame must be a forced keyframe (IDR):
    /// before the first frame, and after any backpressure-induced skip, so
    /// the client never applies P-frame deltas against frames it never got.
    need_keyframe: bool,
    /// An AVC-capable client takes the VideoToolbox path. Some clients
    /// explicitly disable AVC but can still use EGFX Progressive.
    client_supports_avc: bool,
    progressive_allowed: bool,
    progressive: Option<progressive_output::Output>,
    /// The client's zero decode+render time doesn't mean "not presenting", so
    /// blank recovery stays off for this connection ([`render_times_unreliable`]).
    render_times_unreliable: bool,
    /// The client's newest advertised EGFX version is V10.6 or older (mstsc),
    /// see [`advertises_egfx_up_to_v10_6`]. Selects the count latch and the
    /// fast-path lapse of the blank detector.
    egfx_up_to_v10_6: bool,
    /// The negotiation hook explicitly declined EGFX, so capture may
    /// release its initial hold and start sending legacy bitmaps.
    egfx_declined: Arc<AtomicBool>,
    /// Drop-to-latest throttle counters for the push pipeline. `submitted` is
    /// bumped by `submit_bgra` (capture thread) per frame handed to VT;
    /// `shipped` is bumped by the ship thread per frame pulled back out and
    /// sent. `submitted - shipped` is how many frames are in the VT/ship
    /// pipeline; when it reaches `max_in_flight` the capture thread skips
    /// (drops to latest) — an ack-INDEPENDENT throttle, since clients commonly
    /// suspend frame acks (queue_depth=0xFFFFFFFF) which disables the EGFX
    /// ack-based backpressure entirely. Per-connection (fresh each context) so
    /// counts don't leak across reconnects; `Arc` so the ship thread shares
    /// `shipped`.
    submitted: Arc<AtomicU64>,
    shipped: Arc<AtomicU64>,
    /// Dimensions the surface + encoder were created with (in
    /// `setup_locked`, from the live `SharedDesktopSize`). `ship_frames`
    /// builds its AVC420 regions from these — not from a fresh
    /// `SharedDesktopSize` read — so a size adoption between setup and ship
    /// can't tear the region away from the surface.
    dims: (u16, u16),
    /// Ack-driven IDR recovery state (EGFX-on-lossy). Wall-clock; per-connection
    /// (reset on reconnect), all init to `now` so warmup doesn't false-trigger.
    /// `last_ack_at` + `acks_suspended` set in `on_frame_ack`; `last_ship_at` set
    /// in `ship_frames`; `last_recovery_at` set when a recovery IDR is armed in
    /// `submit_bgra`. See [`should_force_recovery_idr`].
    last_ack_at: Instant,
    /// When the acked-frame id last ADVANCED (a real ack, not the suspend
    /// sentinel — `last_ack_at` refreshes on suspends too, by design, for the
    /// UDP watchdog). Drives the no-ack distress fallback: time since this is
    /// a lower bound on the standing delay while frames are outstanding.
    /// Initialized to the connection epoch, so a client that NEVER acks reads
    /// as maximally stale once past the connect grace.
    last_ack_advance_at: Instant,
    acks_suspended: bool,
    last_ship_at: Instant,
    last_recovery_at: Instant,
    /// EGFX-on-UDP frame-ack backpressure. `last_shipped_frame_id` is the id of
    /// the most recent frame handed to `send_avc420_frame` (bumped by the ship
    /// thread); `last_acked_frame_id` is the most recent frame the client
    /// reported *decoded* via RDPGFX_FRAME_ACKNOWLEDGE (bumped in `on_frame_ack`).
    /// Their difference is the client's decode backlog. On TCP the socket's own
    /// backpressure paces the server to the client; on the UDP tunnel nothing
    /// does, so without this the server floods frames and the client's decode
    /// queue runs away → frozen video. `submit_bgra` drops captures (to latest)
    /// when the lag exceeds the threshold — but only once `egfx_acks_seen` (avoid
    /// a cold-start false drop before the first ack) and only while EGFX is on the
    /// UDP tunnel (`Gfx::egfx_on_udp`) and acks aren't suspended. `Arc` so the
    /// ship thread can bump `last_shipped_frame_id` without taking the ctx lock
    /// (the ship-path lock-order invariant: never hold ctx under server_handle).
    last_shipped_frame_id: Arc<AtomicU64>,
    last_acked_frame_id: Arc<AtomicU64>,
    egfx_acks_seen: bool,
    /// Ship-time ring for ack-RTT sampling: slot `frame_id % RTT_RING` holds
    /// `(frame_id, shipped_at)`, written by the ship thread right after
    /// `send_avc420_frame` allocates the id (a leaf mutex held for
    /// nanoseconds; never taken while holding another lock), read in
    /// `on_frame_ack` to time each frame's ship→ack round trip.
    ship_times: Arc<Mutex<Vec<(u64, Instant)>>>,
    /// Windowed-minimum ack RTT (two `RTT_MIN_WINDOW` buckets, so a route
    /// change re-baselines within ~2 windows). The minimum over the window is
    /// the link's base RTT including the empty-pipe server-side path;
    /// everything above it is standing queue.
    rtt_min_cur_ms: f64,
    rtt_min_prev_ms: f64,
    rtt_bucket_started: Instant,
    /// Latest ack's queue delay: `sample_rtt − windowed_min_rtt`, in ms. THE
    /// adaptive controller's congestion signal (EWMA'd per control interval).
    /// Time-based, not frame-count: frames-in-flight scales with RTT × fps, so
    /// the old `shipped − acked` count read a long-but-CLEAN pipe (VPN /
    /// ZeroTier at ~240 ms RTT ⇒ ~14 frames in flight at 60 fps) as permanent
    /// congestion and crater-climb oscillated between floor and ceiling
    /// (diagnosed live under a shaped 240 ms/2 Mbit link, 2026-07-04). Queue
    /// delay is ~0 on a clean link at ANY RTT/fps and rises only when the pipe
    /// actually backs up.
    queue_delay_ms: f64,
    /// When the EGFX-on-UDP backpressure gate last let a "trickle" frame
    /// through while lag was over the threshold. The gate drops MOST captures
    /// when the client is behind, but NOT all of them: mstsc only *presents*
    /// (and thus frame-acks) an H.264 frame once a couple more arrive behind
    /// it, so dropping to zero starves that — the acks never advance, lag never
    /// recovers, and video freezes permanently. This timestamp paces a low-rate
    /// floor (`UDP_THROTTLE_FLOOR`) so the client always has trailing frames to
    /// drain its presentation buffer and the window reopens.
    last_throttle_ship: Instant,
    /// EGFX-over-UDP → TCP watchdog latch. Set true once the watchdog has
    /// de-migrated EGFX off a wedged RELIABLE UDP tunnel back onto TCP (see
    /// [`should_demigrate_to_tcp`]). One-way per connection — once de-migrated we
    /// never re-migrate to UDP in-session (no flapping); UDP is retried only on the
    /// next connection. Reset with the fresh context on reconnect.
    demigrated: bool,
    /// When this connection's EGFX moved onto the reliable UDP tunnel (first seen
    /// by the watchdog), so the watchdog doesn't count ack silence from before the
    /// move. `None` until then.
    egfx_udp_since: Option<Instant>,
    /// Adaptive-bitrate (congestion-responsive rate control) per-connection state.
    /// `adaptive_target_bps` is the controller's current target (starts at the
    /// configured `--bitrate` ceiling); `adaptive_last_control` rate-limits the AIMD
    /// step to one per `Gfx::adaptive_interval`; `adaptive_last_retransmits` is the
    /// last sampled value of the shared cumulative-retransmit loss counter, so the
    /// controller works on per-interval deltas. See [`Gfx::adaptive_bitrate_step`].
    adaptive_target_bps: u32,
    adaptive_last_control: Instant,
    adaptive_last_retransmits: u64,
    /// P2a IDR-backoff state: true while the periodic keyframe is suppressed
    /// (stretched) because the tunnel is congested. Restored (+ one recovery IDR)
    /// when the link fully recovers. See [`idr_backoff_decision`].
    idr_backed_off: bool,
    /// P3: which transport EGFX was on at the previous controller step, so the
    /// step can detect the UDP→TCP edge (watchdog de-migrate) and snap the bitrate
    /// back to the ceiling once before the TCP controller takes over. Mirrors
    /// `Gfx::egfx_on_udp`. See [`Gfx::adaptive_bitrate_step`].
    adaptive_on_udp: bool,
    /// P3 cold-start guard: set to `now + ADAPTIVE_WARMUP` the first time the
    /// controller sees acks flowing; while `now < this`, the ack-lag congestion
    /// signal is ignored (the connect-time startup backlog isn't congestion).
    /// `None` until the first ack. See [`Gfx::adaptive_bitrate_step`].
    adaptive_warmup_until: Option<Instant>,
    /// EWMA of the queue-delay signal, in ms (only updated while acks are
    /// usable, so the connect-time backlog never enters it). Fed to
    /// [`congested_hysteresis`]. See [`ConnectionContext::queue_delay_ms`].
    adaptive_delay_ewma: f64,
    /// The last `2 * DELAY_TREND_WINDOW` usable queue-delay samples (oldest
    /// first), for [`delay_trend`].
    adaptive_delay_samples: VecDeque<f64>,
    /// When the last bitrate decrease happened (for [`hold_trend_decrease`]).
    adaptive_last_decrease_at: Option<Instant>,
    /// The bitrate where the last congestion episode began (for
    /// [`increase_step`]); set on an episode's first decrease.
    adaptive_congestion_bps: Option<u32>,
    /// Whether the controller is inside a decrease episode (cleared by an
    /// increase), so `adaptive_congestion_bps` records its START.
    adaptive_in_decrease_episode: bool,
    /// While `Some`, the manual resync hotkey is draining the client's decoder
    /// before its IDR (see [`resync_drain_step`]); the deadline caps the hold.
    resync_drain_until: Option<Instant>,
    /// Hysteresis state: whether the controller is currently in a congestion episode
    /// (enters when the EWMA lag clears the high mark, exits below the low mark).
    adaptive_congested: bool,
    /// P2b: when the last capture was let through under the frame-rate floor (the
    /// fps cap that engages once bitrate is at the floor and the link is still
    /// congested). Throttles let-throughs to `Gfx::adaptive_min_fps_interval`, like
    /// `last_throttle_ship` does for the EGFX-on-UDP trickle. See [`frame_drop_at_floor`].
    last_floor_fps_pass: Instant,
    /// Blank-presentation detector state (the mstsc reconnect-blank; see
    /// [`should_blank_recover`]): consecutive zero / nonzero decode+render-time
    /// streaks from `on_qoe_metrics`, reset per recovery attempt so a re-fire
    /// needs a fresh window. See [`QoeEvidence`] for why this is a pair of
    /// streaks and not a "has ever rendered" latch.
    qoe: QoeEvidence,
    /// When the last NONZERO decode+render report arrived — drives the
    /// established wall-clock blackout branch in [`should_blank_recover`].
    /// Init to the connection epoch so a never-presented session reads as
    /// "since connect" (irrelevant there anyway: that branch requires an
    /// established session, which implies nonzero reports have updated this).
    last_nonzero_qoe_at: Instant,
    /// Recovery attempts this connection + when the last one ran (init to the
    /// connection epoch, which also serves as the arm-delay baseline).
    blank_recovery_attempts: u32,
    last_blank_recovery_at: Instant,
    /// When the first frame went to the client: the blank detector's clocks
    /// start here, not at EGFX ready (see [`ConnectionContext::blank_clock`]).
    first_frame_at: Option<Instant>,
    /// When this connection's first frame shipped (see
    /// [`ConnectionContext::note_ship`]): the adaptive controller's ack clocks
    /// and its no-ack grace start here.
    first_ship_at: Option<Instant>,
    /// Kernel-measured TCP RTT (ms) for this connection, sampled at accept by
    /// the vendored server (divergence 15) and frozen here at connection setup.
    /// 0 = unknown. Drives the blank-detector RTT gate ([`blank_rtt_gate`]) and
    /// the adaptive-bitrate seed ([`seeded_initial_bitrate`]).
    link_rtt_ms: u32,
    /// One-shot guard for the "blank recovery disarmed / scaled on this link"
    /// log line (the detector check runs on every capture).
    blank_gate_logged: bool,
    /// Copy of `BlankRecoveryParams::min_render_reports`, frozen here so
    /// `on_qoe_metrics` (which only sees the context, not the owning `Gfx`) can
    /// set the [`QoeEvidence::presented_clean`] latch. Not RTT-scaled.
    min_render_reports: u64,
    /// Arrival times of the most recent zero-EDR QoE reports since the last
    /// recovery attempt (newest at the back, at most
    /// [`MAX_POST_ATTEMPT_BURST_ZEROS`]). Recorded only while
    /// `blank_recovery_attempts > 0` and cleared when an attempt fires, so it
    /// feeds just the post-attempt zero-burst arm of [`should_blank_recover`].
    post_attempt_zero_at: VecDeque<Instant>,
    /// True once EGFX went ready with AVC on this connection. A later
    /// `on_close` clears `is_ready` but not this, so the legacy hold (see
    /// [`hold_legacy_for_egfx`]) applies only before the first ready.
    egfx_ever_ready: bool,
    /// One-shot guards for the "holding back" and "legacy hold expired" log
    /// lines.
    legacy_hold_logged: bool,
    legacy_hold_expired_logged: bool,
    /// Lossless text refinement state (see `crate::refine`; used with
    /// `Gfx::lossless_text`). A leaf mutex: never held while taking another
    /// lock.
    refine: Arc<Mutex<Refine>>,
}

/// Capacity of [`ConnectionContext::post_attempt_zero_at`], and so the ceiling
/// for `MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS`.
const MAX_POST_ATTEMPT_BURST_ZEROS: u64 = 32;

/// Time from the oldest of the last `k` post-attempt zero reports until `now`,
/// or `None` when fewer than `k` have arrived (or `k == 0`). The input to the
/// zero-burst arm of [`should_blank_recover`]. Pure, unit-tested.
fn post_attempt_zero_span(zeros: &VecDeque<Instant>, k: u64, now: Instant) -> Option<Duration> {
    let k = usize::try_from(k).ok()?;
    if k == 0 || zeros.len() < k {
        return None;
    }
    zeros
        .get(zeros.len() - k)
        .map(|oldest| now.saturating_duration_since(*oldest))
}

impl ConnectionContext {
    /// Every monitor's next frame is a keyframe: for events that concern the
    /// whole link (a tunnel recovery or move back to TCP, a resume, the end
    /// of an IDR backoff), not one monitor.
    fn keyframe_all(&mut self) {
        self.need_keyframe = true;
        self.extras.iter_mut().for_each(|e| e.need_keyframe = true);
    }

    /// The blank detector's time since the session started presenting:
    /// zero at the first frame, which (re)starts the detector's clocks there.
    /// Its clocks used to start at EGFX ready, but the first frame can come
    /// seconds later (a capture slow to start after a re-mode: 6 s, live
    /// 2026-11-25), and the detector then fired 0.2 s after the client began
    /// presenting, adding a reactivation to an already slow connect.
    fn blank_clock(&mut self, now: Instant) -> Duration {
        let first = *self.first_frame_at.get_or_insert_with(|| {
            if self.blank_recovery_attempts == 0 {
                self.last_nonzero_qoe_at = now;
                self.last_blank_recovery_at = now;
            }
            now
        });
        now.saturating_duration_since(first)
    }

    /// Starts the connection's clocks at `now`, the moment the EGFX channel goes
    /// ready. The context is built when the server attaches channels, which is
    /// at TCP accept, before TLS and authentication. A slow login (a
    /// certificate prompt, a typed password, NLA over a distant link) used to
    /// count as connected time: by the first frame the blank detector's 3 s arm
    /// delay and the adaptive controller's 3 s no-ack grace had already run out,
    /// so a session that had not yet had a chance to present was "recovered"
    /// within a fraction of a second. Nothing ships or is acknowledged before
    /// ready, so restarting every connection-start baseline here is exactly
    /// "the connection starts now". A new connection-start clock belongs here
    /// too.
    /// Start the adaptive controller over, as on a new connection: the target
    /// back at `target_bps`, the congestion history (delay average and trend,
    /// the current episode, the keyframe backoff) cleared, and a fresh warmup
    /// once acks are seen, so the burst that follows a resize isn't read as
    /// congestion. `retransmits` is the shared loss counter's current value,
    /// so the next step works on a fresh delta.
    fn restart_adaptive(&mut self, target_bps: u32, retransmits: u64, now: Instant) {
        self.adaptive_target_bps = target_bps;
        self.adaptive_last_control = now;
        self.adaptive_last_retransmits = retransmits;
        self.idr_backed_off = false;
        self.adaptive_warmup_until = None;
        self.adaptive_delay_ewma = 0.0;
        self.adaptive_delay_samples.clear();
        self.adaptive_last_decrease_at = None;
        self.adaptive_congestion_bps = None;
        self.adaptive_in_decrease_episode = false;
        self.adaptive_congested = false;
    }

    fn start_clocks(&mut self, now: Instant) {
        self.epoch = now;
        self.last_ack_at = now;
        self.last_ack_advance_at = now;
        self.last_ship_at = now;
        self.last_recovery_at = now;
        self.rtt_bucket_started = now;
        self.last_throttle_ship = now;
        self.adaptive_last_control = now;
        self.last_floor_fps_pass = now;
        self.last_nonzero_qoe_at = now;
        self.last_blank_recovery_at = now;
        self.first_ship_at = None;
    }

    /// Records a shipped frame. The first one restarts the ack clocks: nothing
    /// can be acknowledged before it, and with fast connect the EGFX channel is
    /// ready seconds before capture delivers a frame (ready at 1.2 s, first
    /// frame at 5.7 s on a two-monitor mstsc connect, 2026-11-30), so the time
    /// since the last ack counted the setup as silence and the no-ack fallback
    /// read a 4.8 s queue: a false congestion episode right after connecting.
    fn note_ship(&mut self, now: Instant) {
        self.last_ship_at = now;
        if self.first_ship_at.is_none() {
            self.first_ship_at = Some(now);
            self.last_ack_at = now;
            self.last_ack_advance_at = now;
        }
    }
}

/// Whether the adaptive controller's no-ack fallback counts as distress:
/// frames outstanding, still shipping, past the warmup, and more than
/// [`NO_ACK_GRACE`] since the first frame shipped (not since EGFX ready; see
/// [`ConnectionContext::note_ship`]). Pure, unit-tested.
fn no_ack_distress(
    outstanding: bool,
    actively_shipping: bool,
    in_warmup: bool,
    since_first_ship: Option<Duration>,
) -> bool {
    outstanding
        && actively_shipping
        && !in_warmup
        && since_first_ship.is_some_and(|d| d > NO_ACK_GRACE)
}

/// See [`no_ack_distress`].
const NO_ACK_GRACE: Duration = Duration::from_secs(3);

/// Tunables for ack-driven IDR recovery (EGFX-on-lossy). See
/// [`should_force_recovery_idr`] and `docs/rdp-udp-multitransport-feasibility.md`
/// ("Ack-driven IDR recovery").
#[derive(Clone, Copy, Debug)]
struct RecoveryParams {
    /// We only treat silent acks as loss while we're *actively* shipping — if the
    /// last ship is older than this, the screen is static and the periodic IDR
    /// backstops. Sized to cover the flush-burst window so a loss just before the
    /// screen goes static still heals.
    active_window: Duration,
    /// How long acks must stay silent (while shipping) before we infer a lost
    /// frame. Above normal ack jitter + RTT, below the periodic keyframe interval.
    ack_stall: Duration,
    /// Minimum spacing between forced recovery IDRs — the IDR is large and itself
    /// loss-vulnerable, so don't storm them if it keeps getting lost.
    min_recovery_interval: Duration,
}

/// Decide whether to force a recovery IDR from ack-staleness. Pure (takes
/// `Duration`s, not a clock) so it's unit-testable without timing. See the spec
/// in `docs/rdp-udp-multitransport-feasibility.md` — each clause guards a distinct
/// failure mode:
/// - `egfx_on_lossy`: only on the lossy tunnel; on TCP/reliable a missing ack is
///   congestion and an IDR would *worsen* it.
/// - `!acks_suspended`: with acks off (`queueDepth==0xFFFFFFFF`) loss is uninferable.
/// - `since_ship <= active_window`: only while actively shipping (else: static screen).
/// - `since_ack >= ack_stall`: the loss signal — acks went silent.
/// - `since_recovery >= min_recovery_interval`: rate-limit IDR storms.
fn should_force_recovery_idr(
    since_ship: Duration,
    since_ack: Duration,
    since_recovery: Duration,
    acks_suspended: bool,
    egfx_on_lossy: bool,
    p: &RecoveryParams,
) -> bool {
    egfx_on_lossy
        && !acks_suspended
        && since_ship <= p.active_window
        && since_ack >= p.ack_stall
        && since_recovery >= p.min_recovery_interval
}

/// Decide whether to de-migrate EGFX from the RELIABLE UDP tunnel back onto TCP.
/// Pure (Durations, not a clock) so it's unit-testable without timing.
///
/// The reliable (UdpFecR) tunnel is ordered, so it head-of-line-blocks under loss
/// exactly like TCP (feasibility finding #4): once the client stops acking while
/// we're *actively* shipping (the #89 trickle floor guarantees we keep shipping
/// even when the ack-lag is high), the tunnel is wedged and queued frames will
/// never arrive — the video freezes with no recovery until reconnect. The fix is
/// to route EGFX back over TCP, which mstsc accepts post-Soft-Sync (Spike A,
/// verified live 2026-06-29) — the caller pairs this with a forced IDR, since the
/// last UDP frames never arrived so the client's decode reference is stale.
///
/// Each clause guards a distinct failure mode:
/// - `egfx_on_udp && !egfx_on_lossy`: only on the RELIABLE UDP tunnel. The lossy
///   tunnel uses ack-driven IDR recovery instead ([`should_force_recovery_idr`]);
///   TCP needs nothing (socket backpressure paces it).
/// - `!already_demigrated`: fire once per connection (one-way latch, no flapping).
/// - `!acks_suspended`: with acks off (`queueDepth==0xFFFFFFFF`) a wedge can't be
///   inferred from ack-staleness.
/// - `since_ship <= active_window`: only while actively shipping (else: static
///   screen, where silent acks are normal and the periodic IDR backstops).
/// - `since_ack >= wedge_timeout`: the wedge signal — acks have gone fully silent
///   long enough to rule out a transient congestion blip.
#[allow(clippy::too_many_arguments)]
fn should_demigrate_to_tcp(
    since_ship: Duration,
    since_ack: Duration,
    acks_suspended: bool,
    egfx_on_udp: bool,
    egfx_on_lossy: bool,
    already_demigrated: bool,
    active_window: Duration,
    wedge_timeout: Duration,
) -> bool {
    egfx_on_udp
        && !egfx_on_lossy
        && !already_demigrated
        && !acks_suspended
        && since_ship <= active_window
        && since_ack >= wedge_timeout
}

/// How long acks have been silent, as the EGFX-over-UDP watchdog sees it: from
/// the last ack, or from when EGFX moved onto the tunnel if that came later. An
/// ack gap from before the move says nothing about the tunnel: a connection can
/// go seconds without shipping a frame (so without an ack) before the Soft-Sync,
/// and measuring from the last ack then declared the tunnel wedged on its first
/// frame (seen live with two tunnels, 2026-11-24: `since_ack_ms=5062`, 19 ms after
/// the Soft-Sync). Pure, unit-tested.
fn udp_watchdog_since_ack(
    now: Instant,
    last_ack_at: Instant,
    udp_since: Option<Instant>,
) -> Duration {
    let from = udp_since.map_or(last_ack_at, |moved| moved.max(last_ack_at));
    now.saturating_duration_since(from)
}

/// Whether capture must hold back a legacy bitmap update because this
/// connection is still negotiating EGFX. Pure, unit-tested.
///
/// Windows 10 mstsc 10.0.19041.4717 (2026-10-27): when one legacy bitmap
/// update reaches the client between capture start and EGFX ready, the
/// session often stays frozen on that legacy picture after EGFX starts:
/// every AVC420 frame is acknowledged, none is shown, and every QoE report
/// has `timeDiffEDR == 0`, so the blank detector reactivates it. Fresh
/// connects with moving content: 7 of 8 frozen with the legacy update sent,
/// 0 of 8 with it held.
///
/// Hold while EGFX has not yet been ready on this connection, the client
/// has not declined it (no AVC), and the hold has lasted less than `limit`:
/// a client that never opens EGFX gets legacy updates after `limit`.
fn hold_legacy_for_egfx(
    ever_ready: bool,
    declined: bool,
    held_for: Duration,
    limit: Duration,
) -> bool {
    !ever_ready && !declined && held_for < limit
}

/// Tunables for the blank-presentation detector + recovery (the mstsc
/// reconnect-blank). See [`should_blank_recover`] and the H.264 reconnect
/// quirk note in `docs/known-quirks.md`.
#[derive(Clone, Copy, Debug)]
struct BlankRecoveryParams {
    /// QoE reports that must accumulate (all with `time_diff_dr == 0`) before
    /// the session is declared blank. Upstream delivers ~8 `on_qoe_metrics`
    /// callbacks/s during active decoding (~1 per DVC batch, NOT per wire PDU —
    /// measured live 2026-07-02: ~850 wire QoE PDUs produced exactly 120
    /// callbacks), so the default 24 ≈ 3 s of active decoding. Also a floor on
    /// real decode activity — a static screen accrues slowly and simply defers
    /// detection. A *rendering* session is disarmed by its very first
    /// callbacks: the initial full-screen IDR present always costs >1 ms
    /// (observed 7–14 ms within ~230 ms of connect on every healthy session),
    /// so a whole all-zero window is unambiguous well before 24. (The original
    /// default was 40 ≈ 5 s; tightened once the drop became self-healing via
    /// the auto-reconnect cookie — a hypothetical false positive now costs one
    /// client-driven reconnect, not a dead session.)
    min_qoe_reports: u64,
    /// Consecutive nonzero-EDR reports that count as "the client is presenting"
    /// and disarm the detector. **Sustained, not a single report** — see
    /// [`QoeEvidence`] for the live case that forced this: a client can resume
    /// reporting nonzero decode+render times after a recovery reactivation
    /// while its picture stays black, and a one-report disarm then suppressed
    /// the fallback drop forever. `MACRDP_BLANK_RECOVERY_MIN_RENDER_REPORTS`,
    /// default 3 — at the ~8 callbacks/s upstream delivers during active
    /// decoding that is ~0.4 s, so a genuinely healthy session still disarms
    /// long before the 3 s `arm_delay` lets the detector evaluate anything.
    /// Deliberately NOT scaled by the RTT gate ([`blank_params_scaled`]):
    /// raising it on a slow link would make the disarm *harder*, and slow links
    /// are exactly where a false positive is most costly.
    min_render_reports: u64,
    /// Consecutive nonzero-EDR reports that mark a session as ESTABLISHED
    /// (presented for a meaningful stretch, presumed healthy). At the ~8
    /// callbacks/s active cadence the default 40 is ~5 s of continuous
    /// presentation. Above this bar a relapse to zero EDR is treated as
    /// probably-transient and held to `established_min_qoe` instead of the
    /// aggressive `min_qoe_reports`; below it (a never/barely-presented
    /// connection, incl. a post-reactivation few-frame flicker) the aggressive
    /// connect-blank path applies. Deliberately HIGHER than `min_render_reports`
    /// (the few-frame disarm) — the two gate opposite things. NOT RTT-scaled.
    /// `MACRDP_BLANK_RECOVERY_ESTABLISHED_REPORTS`.
    established_render_reports: u64,
    /// All-zero QoE window required to recover an ESTABLISHED session (see
    /// `established_render_reports`). Much larger than `min_qoe_reports`: this
    /// client has ~3 s windows where it stops reporting nonzero EDR while
    /// displaying fine, and the aggressive count dropped a healthy 12-minute
    /// session live (2026-07-22). At ~8/s the default 160 is ~20 s of sustained
    /// zeros — long enough that a transient clears first, while a genuine (rare)
    /// mid-session blackout still eventually recovers. RTT-scaled like
    /// `min_qoe_reports`. `MACRDP_BLANK_RECOVERY_ESTABLISHED_MIN_QOE`.
    established_min_qoe: u64,
    /// Wall-clock companion to `established_min_qoe`: an established session is
    /// also declared blank once no nonzero-EDR report has arrived for this long
    /// AND `established_wall_reports` consecutive zeros are in evidence. Exists
    /// because the count path assumes the active ~8/s QoE cadence — on a STATIC
    /// blank the cadence collapses to ~0.3/s and 160 reports is ~9 minutes, so
    /// without this bound a genuine mid-session blackout on an idle screen
    /// would practically never recover. Default 30 s; RTT-scaled like
    /// `blank_max_wait`. `MACRDP_BLANK_RECOVERY_ESTABLISHED_MAX_WAIT_MS`.
    established_max_wait: Duration,
    /// Consecutive-zero floor for the established wall-clock branch (above).
    /// Proves the client is still decoding/acking while nothing presents;
    /// without it an IDLE healthy session (frames stop ⇒ QoE stops ⇒ the
    /// since-nonzero clock grows unboundedly) would trip the branch after any
    /// quiet half-minute. Default 16 (~2 s of active decode). Not RTT-scaled —
    /// it is paired with the wall clock, which is.
    /// `MACRDP_BLANK_RECOVERY_ESTABLISHED_WALL_REPORTS`.
    established_wall_reports: u64,
    /// Don't evaluate before this much of the connection has elapsed — the
    /// connect-time surface/caps churn shouldn't race the detector.
    arm_delay: Duration,
    /// Minimum spacing between recovery attempts (the QoE-report counter also
    /// resets per attempt, so a re-fire needs a full fresh all-zero window).
    retry_interval: Duration,
    /// Post-attempt heal-confirmation deadline (2026-07-23, Windows App for
    /// macOS build 68576): once a recovery attempt has run, the session must
    /// PROVE it healed — a sustained nonzero-EDR run (`min_render_reports`) at
    /// some point since the attempt — within this much wall-clock, or the next
    /// attempt (normally the fallback drop) fires. Exists because this client
    /// starved the consecutive-zero escalation paths after a reactivation two
    /// distinct ways — interleaved phantom nonzero reports (runs of 2–18 while
    /// visibly black) that kept resetting `zero_streak`, or total QoE silence —
    /// and the user stared at black for 12 s then reconnected by hand while
    /// the drop that recovers this client sat unreachable. Guarded so an
    /// idle-but-healed session can't trip it: it requires the client to have
    /// ACKED frames since the attempt (the post-attempt IDR + flush frames
    /// give a live client something to ack; no acks ⇒ nothing shipped ⇒
    /// nothing to conclude) and either total QoE silence while acking (the
    /// blank tell — this client emitted QoE fine before the attempt). The
    /// interleaved-phantom case is owned by the zero-burst arm
    /// ([`Self::post_attempt_burst_zeros`]) since 2026-11-12: this deadline used
    /// to also fire on `blank_min_reports` (1) cumulative zero, which dropped a
    /// healed static-desktop mstsc on its first clock-tick zero. RTT-scaled like
    /// `blank_max_wait`. `MACRDP_BLANK_RECOVERY_HEAL_CONFIRM_MS`, default 8000;
    /// 0 disables.
    heal_confirm_deadline: Duration,
    /// Post-attempt zero BURST (2026-11-12): once a recovery attempt has run,
    /// escalate (normally to the drop) when this many zero-EDR reports arrived
    /// within [`Self::post_attempt_burst_window`]. This replaces the
    /// one-zero wall-clock fast path for the post-attempt phase, which dropped
    /// sessions the reactivation had HEALED: live on mstsc (11-09, 11-10,
    /// 11-12), a healed session showed presented runs of 0–31 and then a single
    /// zero (a static desktop's menu-bar clock tick reports zero EDR on a
    /// presenting mstsc), and the fast path dropped it — on a static desktop,
    /// once a minute, in a loop. Every logged false drop had 1–2 zeros in its
    /// window; every logged real blank had 3+. A density rule, not a running
    /// count, because a healed static session accrues ~1 zero per minute
    /// forever. Run length can't separate the cases: Windows App for macOS
    /// shows phantom runs up to 18 while black (07-23), and its interleaved
    /// zeros still form a burst. Withheld for an ESTABLISHED session (a heal
    /// that reached `established_render_reports`): live 11-12 a 75-long heal
    /// followed by 4 scattered zeros formed a burst and dropped a working
    /// session; the established tier's slower paths own that case. Also
    /// requires zeros to be at least half of the window's reports: with video
    /// playing a healed mstsc emits scattered zeros (7-17% of the window,
    /// live 11-12) that can still bunch into a burst.
    /// Trade-off: a still-black, fully STATIC screen
    /// is not escalated until something on it changes (the heal-confirmation
    /// deadline still catches total QoE silence).
    /// `MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS`, default 3 (clamped to
    /// 1..=[`MAX_POST_ATTEMPT_BURST_ZEROS`]).
    post_attempt_burst_zeros: u64,
    /// The window for [`Self::post_attempt_burst_zeros`]. Not RTT-scaled: a
    /// longer window only makes the burst easier to meet, and a healed
    /// session's zeros are ~a minute apart, far outside any sane value.
    /// `MACRDP_BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS`, default 10000; 0
    /// disables the burst arm.
    post_attempt_burst_window: Duration,
    /// Total attempts per connection. All attempts but the last REMAP the
    /// output to a fresh surface (non-destructive); the LAST attempt drops the
    /// connection so the client auto-reconnects (a fresh attempt renders with
    /// high probability, and the detector re-checks the new session). The
    /// default is 1 — i.e. go STRAIGHT to the drop: the remap was live-verified
    /// (2026-07-02) to never heal mstsc (its layer-2 re-composite bug is
    /// client-fatal for in-session surface swaps), so remap-first only added
    /// ~10 s of black (a wasted attempt + a second full detection window)
    /// before the drop that actually heals. Set ≥2 via
    /// `MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS` to re-enable remap-first
    /// experimentation (e.g. against a non-mstsc QoE-reporting client).
    max_attempts: u32,
    /// ON by default (`MACRDP_BLANK_RECOVERY_REACTIVATE=0` reverts to the
    /// remap/drop path): make the FIRST recovery attempt a bare core
    /// Deactivation–Reactivation ([`BlankAction::Reactivate`]); if it doesn't
    /// heal, the second attempt drops. Forces `max_attempts` to ≥2 so the
    /// fallback drop can fire.
    reactivate: bool,
    /// Wall-clock fast-path for detection on a STATIC blank. A blank desktop
    /// changes little, so QoE reports trickle in slowly (~0.3/s vs ~8/s on an
    /// active screen) and the `min_qoe_reports` count alone can take ~70 s to
    /// accumulate. Once this much wall-clock has elapsed with acks flowing and a
    /// small handful of all-zero reports (enough to rule out a client that sends
    /// no QoE at all), the session is conclusively blank — fire without waiting
    /// for the full count. Safe to be prompt because the reactivation heal is
    /// non-destructive: an occasional early fire costs a brief re-handshake, not
    /// a dropped session. **Connect phase only** (no attempt yet): after an
    /// attempt the next lever is the DROP, which is not cheap, and a single
    /// zero is not evidence there — see [`Self::post_attempt_burst_zeros`].
    /// `MACRDP_BLANK_RECOVERY_MAX_WAIT_MS`, default 4000.
    blank_max_wait: Duration,
    /// Minimum all-zero QoE reports for the wall-clock fast-path (above). Its
    /// only job is to rule out a client that sends NO QoE (e.g. FreeRDP, which
    /// would otherwise satisfy `!qoe_render_seen` forever) — so the default is a
    /// low **1**: a single all-zero report after `arm_delay` (by which a
    /// rendering session has already presented and disarmed via
    /// `qoe_render_seen`, ~1-2 s on LAN) is conclusive on a trustworthy-RTT
    /// link. Raise it (`MACRDP_BLANK_RECOVERY_MIN_WALL_REPORTS`) if a
    /// slow-to-first-present client trips a spurious (cheap) reactivation.
    /// This holds for a connection with no nonzero report so far; one with some
    /// nonzero reports also needs the [`Self::lapse`].
    blank_min_reports: u64,
    /// Lapse for the wall-clock fast path: `(zeros in a row, time since the
    /// last nonzero report)`. A connection that has reported some nonzero
    /// decode+render time but has not latched [`QoeEvidence::presented_clean`]
    /// is a fast-path blank only once both hold. Windows 10 mstsc reports
    /// `timeDiffEDR == 0` on 30-75 % of its QoE reports while it presents, also
    /// on large frames, so only a long run of zeros is evidence; time alone is
    /// not (on a static page the reports are sparse: a healthy session had 4
    /// zeros over 9 s after a nonzero report). Before the latch, 168 recorded
    /// healthy fresh connects had at most 13 zeros in a row. A frozen start
    /// with one stray nonzero report is caught by the count path at about
    /// 4.4 s on a moving screen (~5.7 reports/s), by this lapse at about 6.4 s
    /// at 2.5 reports/s, and at about 53 s on a static screen (~0.3 reports/s;
    /// the count path alone: about 80 s). The time is RTT-scaled like
    /// `blank_max_wait`. Default `(16, 6 s)`, no env knob. Only for a client
    /// whose newest EGFX version is V10.6 or older ([`advertises_egfx_up_to_v10_6`]);
    /// the capture loop sets `(0, 0)` (no lapse) for the others.
    lapse: (u64, Duration),
    /// Reconnect-storm guard: if this many CONSECUTIVE connections all ended in
    /// a blank-recovery drop (no connection in between ever presented a frame),
    /// stop dropping — the client is truly stuck (mstsc retains surfaces for
    /// its whole process lifetime, and on rare clients every in-process
    /// reconnect lands blank), and an endless drop → auto-reconnect → blank →
    /// drop loop flashing "reconnecting…" every few seconds is worse than a
    /// stable session plus clear log guidance (close + reopen the client — the
    /// known-reliable recovery). The counter resets the moment any connection
    /// reports a nonzero decode+render time (i.e. actually presents). 0 = no
    /// cap.
    max_consecutive_drops: u32,
    /// RTT gate (link-aware detection, 2026-07-05): the kernel-measured TCP RTT
    /// (ms) at or above which the DROP lever is withheld entirely for the
    /// connection. The blank signature (`timeDiffEDR == 0` while acks flow) is
    /// only trustworthy on fast links — live-verified over ZeroTier (~200 ms):
    /// a session that IS visibly rendering reports zero EDR on every frame, so
    /// the detector force-dropped a working session every ~5 s and the repeated
    /// drops poisoned mstsc's surface into a REAL permanent black (the recovery
    /// *caused* the blank). Below the gate the evidence window scales with RTT
    /// (see [`blank_rtt_gate`]); at/above it the detector is disarmed for the
    /// connection (log-only). 0 = no RTT gating (pre-2026-07-05 behavior).
    max_rtt_ms: u32,
}

/// Which recovery lever to pull for a given (1-based) attempt number: every
/// attempt before the last remaps to a fresh surface; the last one drops the
/// connection. Pure, unit-tested.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum BlankAction {
    /// Create a fresh surface, map it over the output, force an IDR — the
    /// non-destructive in-session heal. Deliberately sends NO DeleteSurface and
    /// NO RESET_GRAPHICS: the resize-dance variant (upstream `resize_with_
    /// monitors`, whose first PDU deletes the mapped surface) was tried live
    /// 2026-07-02 and KILLED mstsc's GFX channel outright (zero acks/QoE for
    /// the rest of the session) — the third independent confirmation that any
    /// DeleteSurface aimed at a blank mstsc is fatal. The old surface is left
    /// alive; the client leaks at most (max_attempts − 1) surfaces.
    Remap,
    /// Drop the connection (`ServerEvent::Quit` → per-connection
    /// `RunState::Disconnect`). mstsc treats the unexpected loss as an outage
    /// and auto-reconnects with its reconnect cookie; a fresh connection
    /// renders with high probability and the detector re-checks it.
    Drop,
    /// Gated by `MACRDP_BLANK_RECOVERY_REACTIVATE` (default on): trigger a bare
    /// core RDP **Deactivation–Reactivation** (Server Deactivate All → new
    /// Demand Active) WITHOUT touching the EGFX pipeline. Injected as a no-op
    /// `DisplayUpdate::Resize(current_size)` (see `capture.rs`), which the
    /// vendored server turns into `deactivate_all` +
    /// `Acceptor::new_deactivation_reactivation` — and that call PRESERVES the
    /// static channels, so the EGFX DVC (and our `ConnectionContext`/surface)
    /// survive: `build_server_with_handle` is not re-run, `setup_locked` skips
    /// (`surface_id` already `Some`), so NO `resize_with_monitors` / NO
    /// DeleteSurface fires. A forced IDR follows. **LIVE-VERIFIED 2026-07-07 to
    /// HEAL the mstsc reconnect-blank** — 5/5 blanks on real mstsc/WiFi went
    /// EDR=0 → presenting in ~1-2 s with zero drops (frame ids mid-stream, so
    /// the same connection healed in place, no reconnect). This is the DEFAULT
    /// first recovery action and overturns the long-held "layer-2 is
    /// client-fatal / not server-fixable" conclusion: prior attempts all
    /// bundled a surface delete or DVC close (which ARE client-fatal); a bare
    /// core reactivation, uniquely, is not. If it ever fails to heal, the
    /// detector re-fires and attempt 2 falls through to [`BlankAction::Drop`].
    Reactivate,
}

fn blank_action(attempt: u32, max_attempts: u32) -> BlankAction {
    if attempt < max_attempts {
        BlankAction::Remap
    } else {
        BlankAction::Drop
    }
}

/// Reconnect-storm guard (see [`BlankRecoveryParams::max_consecutive_drops`]):
/// true when the blank-recovery DROP lever must be withheld because the last
/// `cap` consecutive connections all ended in a blank drop without any
/// connection presenting in between. Pure, unit-tested.
fn blank_drop_capped(consecutive_drops: u32, cap: u32) -> bool {
    cap > 0 && consecutive_drops >= cap
}

/// Whether an in-flight connection should clear the reconnect-storm drop counter
/// (see the call site + [`blank_drop_capped`]). A genuinely-ESTABLISHED
/// connection resets it, and so does one that latched
/// [`QoeEvidence::presented_clean`] (it presented on its own before any recovery
/// attempt). A brief blip (a few post-reactivation frames that then relapse to
/// black) does NOT, so a brief-present-then-drop still counts toward the cap.
/// Reset only matters when the counter is non-zero. Pure, unit-tested.
///
/// Why `presented_clean` too: Windows 10 mstsc interleaves zero `timeDiffEDR`
/// reports with nonzero ones while it presents, so it rarely reaches the
/// ESTABLISHED run of consecutive nonzero reports. Healthy reconnects after a
/// blank drop then never cleared the counter, and after `max_consecutive_drops`
/// such drops in the server's lifetime the guard would withhold the drop for a
/// later, real blank.
fn storm_guard_should_reset(
    qoe: QoeEvidence,
    established_render_reports: u64,
    current_drops: u32,
) -> bool {
    current_drops != 0 && (qoe.established(established_render_reports) || qoe.presented_clean)
}

/// Raw QoE decode+render-time counters for the blank detector — pure tallies,
/// no policy (the thresholds live in [`BlankRecoveryParams`]).
///
/// **Why streaks rather than a "has ever rendered" latch.** The original design
/// latched `qoe_render_seen` on the *first* report with `time_diff_dr > 0` and
/// never cleared it, on the reasoning that one nonzero EDR proves the client
/// composited a frame. Live evidence (2026-07-22, Windows App for macOS)
/// refuted that as a disarm condition: after a recovery *reactivation* the
/// client resumed reporting nonzero decode+render times while the picture on
/// screen stayed black. The latch made that permanent — the detector considered
/// the session healed, so the fallback drop (the lever that actually recovers
/// this client) could never fire, and the user had to reconnect by hand.
///
/// Two independent counters fix both halves of that:
/// - `nonzero_streak` — consecutive nonzero-EDR reports. Requiring several
///   ("sustained") means a brief post-reactivation blip no longer disarms.
/// - `zero_streak` — consecutive all-zero reports, reset by ANY nonzero one.
///   This is what makes the disarm revocable: a client that lapses back to
///   zero rebuilds a full fresh evidence window and the detector re-fires.
///
/// `max_nonzero_streak` is the high-water mark of `nonzero_streak`, i.e. "did
/// this connection ever genuinely present" — kept only to gate the wall-clock
/// fast path (see [`should_blank_recover`]).
///
/// The three `*_since_reset` fields are CUMULATIVE tallies over the current
/// evidence window (since connect, or since the last recovery attempt's
/// [`reset_streaks`]) — unlike the streaks, a report of the opposite kind does
/// NOT clear them. They exist for the post-attempt heal-confirmation deadline
/// (2026-07-23, Windows App for macOS build 68576): after a reactivation this
/// client can emit interleaved phantom nonzero reports (runs of 2–18 observed
/// while visibly black) that reset `zero_streak` forever, or go QoE-silent
/// entirely — either way the consecutive-zero paths starve and the fallback
/// drop never fires. Cumulative counters are immune to the interleaving, and
/// `reports_since_reset == 0` is the silence tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QoeEvidence {
    zero_streak: u64,
    nonzero_streak: u64,
    max_nonzero_streak: u64,
    /// Total QoE reports folded in since the last [`reset_streaks`].
    reports_since_reset: u64,
    /// Cumulative ZERO reports since the last [`reset_streaks`] — NOT cleared
    /// by a nonzero report (that is the whole point; see the type doc).
    zeros_since_reset: u64,
    /// High-water `nonzero_streak` since the last [`reset_streaks`] — "did the
    /// client sustain presentation at any point in THIS window", as opposed to
    /// `max_nonzero_streak` which spans the whole connection.
    nonzero_max_since_reset: u64,
    /// Durable "this connection genuinely presented at connect" latch (v0.9.2).
    /// Set by the caller (`on_qoe_metrics`, see [`should_latch_presented_clean`])
    /// once `min_render_reports` nonzero-EDR reports have arrived (in total, not
    /// in a row) **while no recovery attempt has yet fired**, and never
    /// cleared for the connection. When set, [`should_blank_recover`] returns
    /// false unconditionally — the v0.9.0 one-shot-disarm behavior, restored.
    ///
    /// Why gate on "before any recovery attempt": QoE decode+render-time is
    /// bidirectionally unreliable — one client class reports nonzero-while-black
    /// (the #172 reconnect-blank client that flickers nonzero *after* a
    /// reactivation), another reports zero-while-presenting (the client whose
    /// working 50 s sessions #172 began false-dropping). The one signal that
    /// separates them is *when* the nonzero reports occur: several seen
    /// **before** any recovery prove the client painted the desktop on its own
    /// (it is not the connect-time reconnect-blank, which is black from frame
    /// one); a run seen **after** a reactivation may be the blank client's
    /// post-reactivation flicker and must not disarm. So the latch requires the
    /// former and the caller withholds it for the latter (`attempts == 0`).
    presented_clean: bool,
}

impl QoeEvidence {
    /// Fold in one QoE frame-acknowledge.
    fn record(&mut self, time_diff_dr: u16) {
        self.reports_since_reset = self.reports_since_reset.saturating_add(1);
        if time_diff_dr > 0 {
            self.zero_streak = 0;
            self.nonzero_streak = self.nonzero_streak.saturating_add(1);
            self.max_nonzero_streak = self.max_nonzero_streak.max(self.nonzero_streak);
            self.nonzero_max_since_reset = self.nonzero_max_since_reset.max(self.nonzero_streak);
        } else {
            self.nonzero_streak = 0;
            self.zero_streak = self.zero_streak.saturating_add(1);
            self.zeros_since_reset = self.zeros_since_reset.saturating_add(1);
        }
    }

    /// Clear the live streaks + the cumulative window tallies after a recovery
    /// attempt so a re-fire needs a full fresh window. `max_nonzero_streak` and
    /// `presented_clean` survive — they are facts about the connection, not
    /// evidence for the current window. (`presented_clean` can never be set
    /// once an attempt has fired, so in practice this only ever runs with it
    /// already false.)
    fn reset_streaks(&mut self) {
        self.zero_streak = 0;
        self.nonzero_streak = 0;
        self.reports_since_reset = 0;
        self.zeros_since_reset = 0;
        self.nonzero_max_since_reset = 0;
    }

    /// Has this connection presented for a MEANINGFUL stretch — i.e. it is an
    /// established, presumed-healthy session rather than one that merely
    /// flickered a few frames? A few-frame blip must still be treated as a
    /// suspicious (probably still-blank) connection and recovered aggressively
    /// (and does NOT clear the reconnect-storm guard — see
    /// [`storm_guard_should_reset`]), whereas a session that genuinely showed
    /// the desktop for seconds must tolerate a transient zero-EDR window without
    /// being dropped. See [`should_blank_recover`].
    fn established(&self, established_render_reports: u64) -> bool {
        self.max_nonzero_streak >= established_render_reports
    }

    /// Nonzero reports in the current evidence window (a count, not a run).
    /// Before any recovery attempt the window is the whole connection.
    fn nonzero_since_reset(&self) -> u64 {
        self.reports_since_reset
            .saturating_sub(self.zeros_since_reset)
    }
}

/// Whether to set the durable [`QoeEvidence::presented_clean`] latch now.
/// Pure, unit-tested.
///
/// Only before any recovery attempt (see the field doc), and on
/// `min_render_reports` nonzero reports in total since connect, NOT a run of
/// consecutive ones. Windows 10 mstsc interleaves zero `timeDiffEDR` reports
/// with nonzero ones while it presents (e.g. `0, 5, 0, 2, 18, 0, 16, 0, 18`),
/// so 3 consecutive nonzero reports often do not occur before the 4 s
/// wall-clock fast path, which then fired on the next zero report: live
/// 2026-12-02 on Windows 10 22H2 mstsc, 10 of 40 healthy fresh connects were
/// reactivated and 1 of them was dropped. A frozen or blank session reports
/// zero on every frame, so a count of nonzero reports separates the two as
/// well as a run does.
///
/// The count applies only to a client whose newest advertised EGFX version is
/// V10.6 or older (`count_nonzero`, mstsc: [`advertises_egfx_up_to_v10_6`]).
/// Other clients still need a run: Windows App for macOS can send stray
/// nonzero reports while its window is black (2 before the first attempt on
/// 2026-07-23), so a count could latch a real blank.
fn should_latch_presented_clean(
    qoe: &QoeEvidence,
    attempts: u32,
    min_render_reports: u64,
    count_nonzero: bool,
) -> bool {
    let nonzero = if count_nonzero {
        qoe.nonzero_since_reset()
    } else {
        qoe.nonzero_streak
    };
    !qoe.presented_clean && attempts == 0 && nonzero >= min_render_reports
}

/// Decide whether to run a blank-recovery attempt. Pure (counters + Durations,
/// not a clock) so it's unit-testable without timing.
///
/// The signal (pcap-proven 2026-07-02, validated live the same day — see
/// [[h264-reconnect-blank]]): a reconnect that lands on mstsc's stale retained
/// surface DECODES every frame — FrameAcks and QoE acks flow normally — but
/// never PRESENTS, and its QoE Frame Acknowledge PDUs report `timeDiffEDR == 0`
/// on every single frame. A rendering session shows nonzero EDR on its first
/// callbacks (~100–230 ms after connect). So: QoE flowing + zero render-time
/// ever = the client is painting into a surface nobody composites (the
/// reconnect-blank). The caller then pulls the [`blank_action`] lever for the
/// attempt number: remap to a fresh surface, or drop the connection.
///
/// Each clause guards a distinct failure mode:
/// - `zero_streak >= min_qoe_reports`: enough evidence, and implies the client
///   actually sends QoE acks at all (FreeRDP-family clients that don't are
///   simply never evaluated — no false recovery on non-QoE clients).
/// - `!presenting_now`: a SUSTAINED run of nonzero EDR proves presentation and
///   disarms the detector — see [`QoeEvidence`] for why a single report is not
///   enough and why the disarm has to be revocable.
/// - `egfx_acks_seen && !acks_suspended`: regular FrameAcks flowing too — the
///   blank signature is "acking normally while EDR stays zero", not a stalled
///   or suspended client (those are congestion, handled elsewhere).
/// - `since_connect >= arm_delay`: skip the connect-time churn window.
/// - `since_last_attempt >= retry_interval` + `attempts < max_attempts`:
///   rate-limit; the final attempt is the connection drop, after which the
///   fresh connection starts a fresh detector.
/// - `acked_since_attempt`: whether the client has acknowledged frames since
///   the last recovery attempt — only consulted by the post-attempt
///   heal-confirmation deadline (see [`BlankRecoveryParams::heal_confirm_deadline`]).
/// - `post_attempt_zero_span`: time from the oldest of the last
///   `post_attempt_burst_zeros` zero reports since the last attempt until now
///   ([`post_attempt_zero_span`]); `None` when fewer have arrived. Only
///   consulted after an attempt (see [`BlankRecoveryParams::post_attempt_burst_zeros`]).
#[allow(clippy::too_many_arguments)]
fn should_blank_recover(
    qoe: QoeEvidence,
    egfx_acks_seen: bool,
    acks_suspended: bool,
    since_connect: Duration,
    since_last_nonzero: Duration,
    since_last_attempt: Duration,
    attempts: u32,
    acked_since_attempt: bool,
    post_attempt_zero_span: Option<Duration>,
    p: &BlankRecoveryParams,
) -> bool {
    // Durable clean-presentation latch (v0.9.2): a connection that produced
    // `min_render_reports` nonzero-EDR reports BEFORE any recovery attempt presented
    // the desktop at connect, so it is not the reconnect-blank (which is black
    // from frame one) — never recover it. This is the v0.9.0 one-shot disarm,
    // restored: it fixes a client that presents fine but reports zero EDR
    // mid-session (its short nonzero runs never reach the `established` bar, so
    // the revocable disarm was force-dropping working 50 s sessions), WITHOUT
    // re-breaking #172's blank client — that one produces its nonzero run only
    // AFTER a reactivation, and the caller withholds the latch there
    // (`attempts == 0`). See [`QoeEvidence::presented_clean`].
    if qoe.presented_clean {
        return false;
    }
    // "Presenting" = the LAST `min_render_reports` reports were all nonzero.
    // Streak, not a latch: a client that goes back to reporting zero (the
    // post-reactivation relapse) re-arms the detector automatically, because a
    // single zero report resets the streak.
    let presenting_now = qoe.nonzero_streak >= p.min_render_reports;
    // Established = the session presented for a MEANINGFUL stretch, so it is
    // presumed healthy. This is the false-positive fix (2026-07-22): this
    // client (Windows App for macOS) has brief windows — a few seconds — where
    // it stops reporting nonzero EDR while still displaying fine. On a
    // never/barely-presented connection those zeros are the reconnect-blank and
    // we act in ~3 s; on an ESTABLISHED session they are almost always one of
    // those transients, so requiring only `min_qoe_reports` (~3 s) dropped a
    // healthy 12-minute session live. An established session therefore needs a
    // much longer sustained zero window (`established_min_qoe`, ~20 s) — long
    // enough that a hiccup clears first, while a genuine (rare) mid-session
    // blackout still eventually recovers. `established_render_reports` (~5 s of
    // presentation) is deliberately a HIGHER bar than `min_render_reports` (the
    // few-frame disarm), so a post-reactivation few-frame flicker stays on the
    // aggressive path and the reconnect-blank escalation is unaffected.
    let established = qoe.established(p.established_render_reports);
    let count_threshold = if established {
        p.established_min_qoe
    } else {
        p.min_qoe_reports
    };
    // The established tier needs its own WALL-CLOCK branch, because the count
    // path alone silently assumes the active QoE cadence (~8 reports/s): on a
    // STATIC blank the cadence collapses to ~0.3/s, at which the 160-report
    // window is ~9 minutes — the drop escalation would be theoretically
    // reachable but practically never fire. So: an established session is also
    // considered blank once NOTHING nonzero has arrived for
    // `established_max_wait` wall-clock AND at least `established_wall_reports`
    // consecutive zeros prove the client is still decoding/acking (without that
    // floor, an IDLE healthy session — frames stop, QoE stops, the since-
    // nonzero clock grows unboundedly — would trip this after any quiet
    // half-minute). `since_last_nonzero` is wall time since the last nonzero
    // EDR report, saturating at `since_connect` for a session that never had
    // one (irrelevant here — this branch requires `established`).
    let established_blackout = established
        && since_last_nonzero >= p.established_max_wait
        && qoe.zero_streak >= p.established_wall_reports;
    // Post-attempt heal-confirmation deadline (2026-07-23, Windows App for
    // macOS build 68576 — see the param doc): the consecutive-zero branches
    // above all assume the client keeps emitting zeros in an unbroken run, and
    // after a recovery attempt this client starved them for 12+ s live —
    // either interleaved phantom nonzero reports (each one resetting
    // `zero_streak`) or total QoE silence — so the fallback drop, the lever
    // that actually recovers it, never fired and the user reconnected by hand.
    // This arm owns the SILENT case: the client acks our post-attempt frames
    // but sends no QoE report at all, so nothing else here can ever fire.
    // (The interleaved case is the zero-burst arm below. This arm used to also
    // fire on `blank_min_reports` cumulative zeros, i.e. ONE zero with the
    // production default, which dropped a healed static-desktop mstsc whose
    // only post-attempt report was a clock-tick zero — 11-10, window 1/1/0.)
    // `acked_since_attempt` keeps an idle session out (no frames shipped ⇒
    // nothing to conclude).
    let post_attempt_silent = attempts >= 1
        && !p.heal_confirm_deadline.is_zero()
        && since_last_attempt >= p.heal_confirm_deadline
        && acked_since_attempt
        && qoe.reports_since_reset == 0;
    // Post-attempt zero BURST (2026-11-12, see the param doc): after an
    // attempt, escalate on `post_attempt_burst_zeros` zero reports within
    // `post_attempt_burst_window`. A density rule — immune to the interleaved
    // phantom nonzeros (they don't remove zeros from the burst), yet a healed
    // session's occasional clock-tick zero (~1/min) never forms one.
    // Withheld once the session is ESTABLISHED (a 40+ run, ~5 s of picture):
    // live 11-12, a reactivation healed mstsc into a 75-long run, then 4
    // scattered zeros formed a burst and dropped a session the user saw
    // working. An established session has its own, slower relapse paths
    // (the 160-report count and the 30 s blackout above). The Windows App
    // phantom runs (up to 18) stay well below the bar, so a real blank is
    // still escalated here.
    // Also needs zeros to be at least HALF of the reports since the attempt:
    // live 11-12 (third round, YouTube playing) four reconnects healed into
    // runs of 15-33 and then 3-4 dense zeros formed a burst — zeros were only
    // 7-17% of their windows and the user saw the desktop each time. Every
    // logged real blank was 73-100% zeros; the Windows App phantom pattern is
    // mostly zeros by definition.
    let post_attempt_zero_burst = attempts >= 1
        && !established
        && qoe.zeros_since_reset.saturating_mul(2) >= qoe.reports_since_reset
        && !p.post_attempt_burst_window.is_zero()
        && post_attempt_zero_span.is_some_and(|span| span <= p.post_attempt_burst_window);
    // Blank evidence: EITHER the full all-zero report count (fast on an active
    // screen), OR the established wall-clock blackout above, OR one of the two
    // post-attempt arms above, OR — for a STATIC connect-time blank whose QoE
    // trickles in slowly — enough wall-clock elapsed with at least
    // `blank_min_reports` all-zero reports (which rules out a client that
    // sends no QoE, e.g. FreeRDP, from ever firing on the wall-clock branch).
    // That last fast path is CONNECT-PHASE ONLY (`attempts == 0`): after an
    // attempt the next lever is the drop, and a single zero after a heal is
    // normal mstsc noise (it dropped healed sessions live, 11-09..11-12). It is
    // also withheld once the session is established: with `blank_min_reports`
    // as low as 1, a single stray zero from a healthy long-running session
    // would otherwise satisfy it.
    // One zero report is enough only for a connection that has not reported a
    // single nonzero decode+render time (the connect-time blank is zero from
    // the first report). A connection with some nonzero reports must also show
    // a lapse (`lapse`): enough zeros in a row, long enough after its last
    // nonzero report. Live 2026-12-02, Windows 10 mstsc: healthy sessions with
    // 1-3 nonzero reports in their first seconds (never 3 in a row) were
    // reactivated by the fast path on the next zero report, and one was then
    // dropped while its picture moved. For clients that are not mstsc the
    // caller sets the lapse to (0, 0), which always holds.
    let lapsed = qoe.nonzero_since_reset() == 0
        || (qoe.zero_streak >= p.lapse.0 && since_last_nonzero >= p.lapse.1);
    let blank_evidence = qoe.zero_streak >= count_threshold
        || established_blackout
        || post_attempt_silent
        || post_attempt_zero_burst
        || (attempts == 0
            && since_connect >= p.blank_max_wait
            && qoe.zero_streak >= p.blank_min_reports
            && lapsed
            && !established);
    blank_evidence
        && !presenting_now
        && egfx_acks_seen
        && !acks_suspended
        && since_connect >= p.arm_delay
        && since_last_attempt >= p.retry_interval
        && attempts < p.max_attempts
}

/// RTT gate for the blank detector (see [`BlankRecoveryParams::max_rtt_ms`]).
/// Returns the evidence-window multiplier for this connection's link RTT, or
/// `None` when the link is slow enough that the detector must not drop at all
/// (the EDR==0 signal is unreliable there — ZeroTier live finding 2026-07-05).
/// `link_rtt_ms == 0` means "unknown" (non-macOS / sample failed) and keeps
/// today's LAN behavior; `max_rtt_ms == 0` disables gating entirely. The
/// multiplier grows linearly from 1× at ≤25 ms, capped at 4×, so a moderately
/// distant client just needs a proportionally longer all-zero window. Pure,
/// unit-tested.
fn blank_rtt_gate(link_rtt_ms: u32, max_rtt_ms: u32) -> Option<f64> {
    if max_rtt_ms == 0 || link_rtt_ms == 0 {
        return Some(1.0);
    }
    if link_rtt_ms >= max_rtt_ms {
        return None;
    }
    Some((f64::from(link_rtt_ms) / 25.0).clamp(1.0, 4.0))
}

/// A client not on macOS that advertises an EGFX capability version above this
/// one (undocumented, unparsed by this build) is Windows App on Windows or iOS.
const UNRELIABLE_RENDER_TIMES_ABOVE: u32 = 0x000B_0101;

/// Whether the client's QoE decode+render times can't tell a blank from a
/// working session: it advertised an EGFX capability set newer than
/// [`UNRELIABLE_RENDER_TIMES_ABOVE`] and doesn't run on macOS.
///
/// Windows App on Windows advertises 0x000B0101, 0x000B0200, 0x000B0300 and
/// 0x000B0500, and its QoE reports carry a decode+render time only for the
/// first frame: every later report says 0 while it presents normally (captured
/// 2026-11-20, issue #269: 1 nonzero of 217 reports over 42 s, against 95–100%
/// for mstsc). The blank detector reads that as the reconnect-blank and drops a
/// working session three times. mstsc advertises nothing past V10.6 and keeps
/// blank recovery. The iOS Windows App advertises 0x000B0300 (#211), so it is
/// covered too; there is no QoE data from it either way.
///
/// Windows App for macOS also advertises 0x000B0300, so the versions alone
/// don't tell it from the iOS one; the platform in its General capability set
/// does (`mac_client`). It has had real reconnect-blanks, and its render times
/// are reliable, so it keeps blank recovery. Pure, unit-tested.
fn render_times_unreliable(mac_client: bool, versions: impl IntoIterator<Item = u32>) -> bool {
    !mac_client
        && versions
            .into_iter()
            .any(|v| v > UNRELIABLE_RENDER_TIMES_ABOVE)
}

/// Whether the newest EGFX version the client advertised is V10.6
/// (0x000A0600) or older, as mstsc on Windows 10 and 11 does. These clients
/// mix zero `timeDiffEDR` reports with nonzero ones while they present, so the
/// blank detector counts their nonzero reports ([`should_latch_presented_clean`])
/// and needs a lapse ([`BlankRecoveryParams::lapse`]) before the wall-clock fast
/// path. Windows App for macOS advertises 0x000B0300 and keeps the run rule.
/// An empty list is false. Pure, unit-tested.
fn advertises_egfx_up_to_v10_6(versions: impl IntoIterator<Item = u32>) -> bool {
    let mut any = false;
    for v in versions {
        if v > 0x000A_0600 {
            return false;
        }
        any = true;
    }
    any
}

/// The blank detector's per-connection gate: [`blank_rtt_gate`], except that a
/// client whose zero decode+render time doesn't mean "not presenting"
/// ([`render_times_unreliable`]) is never evaluated. `None` = disarmed
/// for this connection. Pure, unit-tested.
fn blank_detector_gate(
    render_times_unreliable: bool,
    link_rtt_ms: u32,
    max_rtt_ms: u32,
) -> Option<f64> {
    if render_times_unreliable {
        return None;
    }
    blank_rtt_gate(link_rtt_ms, max_rtt_ms)
}

/// Scale a [`BlankRecoveryParams`] evidence window by the RTT multiplier from
/// [`blank_rtt_gate`]: more all-zero QoE reports required and a longer arm
/// delay before the first evaluation. Attempt spacing/caps are unchanged.
fn blank_params_scaled(p: &BlankRecoveryParams, mult: f64) -> BlankRecoveryParams {
    BlankRecoveryParams {
        min_qoe_reports: ((p.min_qoe_reports as f64) * mult).ceil() as u64,
        established_min_qoe: ((p.established_min_qoe as f64) * mult).ceil() as u64,
        arm_delay: p.arm_delay.mul_f64(mult),
        blank_max_wait: p.blank_max_wait.mul_f64(mult),
        established_max_wait: p.established_max_wait.mul_f64(mult),
        // mul_f64 of zero stays zero, so "0 = disabled" survives scaling.
        heal_confirm_deadline: p.heal_confirm_deadline.mul_f64(mult),
        lapse: (p.lapse.0, p.lapse.1.mul_f64(mult)),
        ..*p
    }
}

/// RTT-seeded initial bitrate (2026-07-05): the encoder's starting target for a
/// new connection. On a slow link (`link_rtt_ms >= seed_rtt_ms`), start at
/// **ceiling / 3** (clamped to `[floor, ceiling]`) instead of slamming the full
/// ceiling into a pipe we already know is distant — the adaptive controller
/// then climbs toward the ceiling if the link has headroom (long-but-fat links
/// recover full quality within seconds) or backs off if it strains. Fast /
/// unknown links start at the ceiling exactly as before. `seed_rtt_ms == 0`
/// disables seeding. Pure, unit-tested.
fn seeded_initial_bitrate(ceiling: u32, floor: u32, link_rtt_ms: u32, seed_rtt_ms: u32) -> u32 {
    if seed_rtt_ms == 0 || link_rtt_ms == 0 || link_rtt_ms < seed_rtt_ms {
        return ceiling;
    }
    (ceiling / 3).clamp(floor.min(ceiling), ceiling.max(1))
}

/// Pure AIMD step for congestion-responsive bitrate (P1). Given the current target,
/// the reliable-tunnel loss delta observed this control interval, and the bounds/
/// params, return the new target bitrate. **Multiplicative-decrease** on any loss
/// (back off fast, clamp to `floor_bps`); **additive-increase** when clean (climb
/// slowly, clamp to `ceiling_bps`). Pure (no clock/state) so it's unit-testable.
/// See [`Gfx::adaptive_bitrate_step`].
fn aimd_bitrate(
    current: u32,
    loss_delta: u64,
    floor_bps: u32,
    ceiling_bps: u32,
    increase_bps: u32,
    decrease: f32,
) -> u32 {
    if loss_delta > 0 {
        (((current as f32) * decrease) as u32).max(floor_bps)
    } else {
        current.saturating_add(increase_bps).min(ceiling_bps)
    }
}

/// What the IDR-backoff sub-controller (P2a) should do this interval. A periodic
/// keyframe is a big intra frame — the worst thing to inject into a congested,
/// backed-up tunnel — so under congestion we **stretch** the keyframe interval
/// (effectively suppressing the periodic IDR) and **restore** it (plus force one
/// clean recovery IDR) once the link has fully recovered. Safe on the RELIABLE
/// tunnel: reliable delivery means there's no loss-corruption to heal, so the
/// periodic IDR is only a decode-glitch safety net we can defer until clear.
#[derive(Debug, PartialEq, Eq)]
enum IdrBackoff {
    /// Loss started and we're not yet backed off → suppress the periodic IDR.
    Stretch,
    /// Fully recovered (clean + back at the bitrate ceiling) while backed off →
    /// restore the normal interval and force one recovery IDR.
    Restore,
    /// No change this interval.
    Hold,
}

/// Pure IDR-backoff decision (P2a). `loss` = any reliable retransmit this interval;
/// `new_target`/`ceiling` are the post-AIMD bitrate and its ceiling; `backed_off`
/// is the current state. Unit-tested. See [`Gfx::adaptive_bitrate_step`].
fn idr_backoff_decision(loss: bool, new_target: u32, ceiling: u32, backed_off: bool) -> IdrBackoff {
    if loss && !backed_off {
        IdrBackoff::Stretch
    } else if !loss && new_target >= ceiling && backed_off {
        IdrBackoff::Restore
    } else {
        IdrBackoff::Hold
    }
}

/// Whether the reliable-tunnel retransmits observed this control interval count as
/// loss, given the per-interval `tolerance`. The tunnel retransmits on *any* packet
/// loss and a wireless link (WiFi) has near-continuous low-level loss, so a single
/// retransmit must NOT read as congestion — only `retransmit_delta > tolerance` does.
/// `tolerance == 0` restores the old "any retransmit = loss" behaviour. Only when
/// this connection's video is on the UDP tunnel (`on_udp`): the counter is shared
/// by the whole listener, so on TCP its retransmits are someone else's flow.
/// Pure + unit-tested. See [`Gfx::adaptive_bitrate_step`] and the
/// `adaptive_retx_tolerance` field.
fn retransmit_is_lossy(on_udp: bool, retransmit_delta: u64, tolerance: u64) -> bool {
    on_udp && retransmit_delta > tolerance
}

/// How many queue-delay samples (one per control interval) each half of the
/// trend comparison averages. Two halves of 3 at the 300 ms default interval
/// compare the last ~0.9 s against the ~0.9 s before it.
const DELAY_TREND_WINDOW: usize = 3;

/// Direction of the standing queue delay over the last ~2 trend windows, from
/// [`delay_trend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelayTrend {
    /// Fewer than `2 * DELAY_TREND_WINDOW` samples yet. The controller falls
    /// back to the original level-only rule, so a link that is congested from
    /// the first second (a thin VPN) is still backed off before a trend exists.
    Unknown,
    /// The queue is growing: sending faster than the bottleneck drains.
    Rising,
    /// The queue is shrinking: a previous back-off is draining it.
    Falling,
    /// Neither: a standing delay that isn't growing. At a high level this is
    /// mstsc's decode pipeline during video, not congestion (2026-11-12).
    Flat,
}

/// Classify the trend of the recent queue-delay samples (oldest first): the
/// mean of the newest `DELAY_TREND_WINDOW` against the mean of the window
/// before it, with `rise_ms` as the dead band. Pure, unit-tested.
///
/// Why a trend at all (2026-11-12, mstsc build 26100 on gigabit Ethernet,
/// YouTube at 1080p60): the delay sat FLAT at ~120 ms at 3 Mbit/s (samples
/// 123, 121, 118, 120, 122) with the TCP send queue empty, because mstsc keeps
/// ~10 frames of video in its decode pipeline. The level-only rule read that as
/// congestion, cut the bitrate (which didn't move the delay: it stayed
/// 118-148 ms all the way down to 0.5 Mbit/s), hit the 10 fps floor, and the
/// fps cap cleared the delay, so it climbed back: a stutter every 3-5 s. A real
/// backlog keeps GROWING while the sender is over capacity, so a growing delay
/// is the congestion evidence; a flat one isn't.
fn delay_trend(samples: &VecDeque<f64>, rise_ms: f64) -> DelayTrend {
    if samples.len() < 2 * DELAY_TREND_WINDOW {
        return DelayTrend::Unknown;
    }
    let n = samples.len();
    let mean = |from: usize| {
        samples.range(from..from + DELAY_TREND_WINDOW).sum::<f64>() / DELAY_TREND_WINDOW as f64
    };
    let delta = mean(n - DELAY_TREND_WINDOW) - mean(n - 2 * DELAY_TREND_WINDOW);
    if delta > rise_ms {
        DelayTrend::Rising
    } else if delta < -rise_ms {
        DelayTrend::Falling
    } else {
        DelayTrend::Flat
    }
}

/// The trend the controller acts on, from [`delay_trend`]'s. Before there are
/// enough samples for a trend (`Unknown`), [`delay_pressure`] falls back to the
/// level rule, so a thin VPN that is congested from its first second is backed
/// off at once. On a fast link (kernel RTT known and below `fast_below_ms`, the
/// adaptive seed's threshold) that level is the start-up burst instead: live on
/// the mini 2026-11-30 (mstsc, two monitors, 1 ms LAN), ~3 s after the first
/// frame, with the warm-up over and fewer than 6 samples, the start-up
/// keyframes held mstsc's queue at 235-250 ms (EWMA 125-133 ms), and the level
/// rule backed off the keyframes and bitrate of a healthy session. So a fast
/// link's `Unknown` counts as `Flat`: only the hard ceiling backs it off until a
/// trend exists. Pure, unit-tested.
fn startup_trend(trend: DelayTrend, link_rtt_ms: u32, fast_below_ms: u32) -> DelayTrend {
    let fast_link = fast_below_ms > 0 && link_rtt_ms > 0 && link_rtt_ms < fast_below_ms;
    if trend == DelayTrend::Unknown && fast_link {
        DelayTrend::Flat
    } else {
        trend
    }
}

/// Whether the smoothed delay is pressure to back off this interval: above
/// the hard `ceiling` (a delay only a real backlog reaches) whatever the trend,
/// or above `high` while growing (or before a trend exists). A flat or falling
/// delay below the ceiling isn't. Pure, unit-tested.
fn delay_pressure(ewma: f64, high: f64, ceiling: f64, trend: DelayTrend) -> bool {
    ewma > ceiling || (ewma > high && matches!(trend, DelayTrend::Rising | DelayTrend::Unknown))
}

/// Least time between two trend-driven decreases (2026-11-12, second live
/// round): after a cut the measured delay keeps rising for ~1.5 s while the
/// frames already in flight drain, so cutting every 300 ms interval while it
/// rose overshot all the way to the floor and the 10 fps cap (live: 3 → 0.5
/// Mbit/s in 1.5 s, delay still climbing to 366 ms). One cut per second lets
/// each one take effect. Not applied above the hard ceiling or on loss.
const TREND_DECREASE_SPACING: Duration = Duration::from_secs(1);

/// The increase step near the last congestion point is the normal step
/// divided by this (see [`increase_step`]).
const SLOW_APPROACH_DIVISOR: u32 = 5;

/// Whether a `Decrease` from the rate rule should be held back for spacing
/// (see [`TREND_DECREASE_SPACING`]): only a decrease driven by a RISING delay
/// below the hard ceiling, within the spacing of the last decrease. Loss, the
/// ceiling, and the level-only fallback (`Unknown`) are never held. Pure,
/// unit-tested.
fn hold_trend_decrease(
    retransmit_lossy: bool,
    ewma: f64,
    ceiling: f64,
    trend: DelayTrend,
    since_last_decrease: Option<Duration>,
    spacing: Duration,
) -> bool {
    !retransmit_lossy
        && ewma <= ceiling
        && trend == DelayTrend::Rising
        && since_last_decrease.is_some_and(|d| d < spacing)
}

/// The additive-increase step: the normal `increase_bps`, slowed to
/// `increase_bps / SLOW_APPROACH_DIVISOR` while the target is in a band around
/// the bitrate where the last congestion episode began (`congestion_bps`):
/// from 80% of it to 125% of it. Below the band the climb runs at the full
/// step; in it, slowly, so the climb doesn't race straight back into the
/// backlog it just left (the second live round: +250 kbit/s per 300 ms took it
/// from 1 to 2.5 Mbit/s in 2 s, past the ~2 Mbit/s where the reconnected
/// mstsc's delay starts growing).
///
/// The band has a top on purpose (2026-12-11): with no top, every step above
/// the trouble point stayed slow until the next decrease, and since an episode
/// often began low (a new one while still climbing), the trouble point sank and
/// the whole climb crawled. Live on the mini (26–27 Nov, mstsc on the LAN,
/// 3 Mbit/s ceiling): 1,642 slow steps taken above the trouble point, floor to
/// near the ceiling 3 times in 33 h with a median of 45 min, and 69% of the
/// time at or near the 0.5 Mbit/s floor. Past 125% the link has carried well
/// beyond the trouble level, so the normal step is safe again. Pure,
/// unit-tested.
fn increase_step(target_bps: u32, congestion_bps: Option<u32>, increase_bps: u32) -> u32 {
    match congestion_bps {
        Some(p)
            if u64::from(target_bps) * 5 >= u64::from(p) * 4
                && u64::from(target_bps) * 4 < u64::from(p) * 5 =>
        {
            (increase_bps / SLOW_APPROACH_DIVISOR).max(1)
        }
        _ => increase_bps,
    }
}

/// Note a decrease for the slow approach: the FIRST decrease of an episode
/// records the bitrate it started from (the trouble point [`increase_step`]
/// slows down near); later cuts in the same episode leave it, or the point
/// would sink to the floor with the cuts and slow the whole climb back. An
/// increase ends the episode (the caller clears `in_episode`).
fn note_decrease(in_episode: &mut bool, congestion_bps: &mut Option<u32>, target_bps: u32) {
    if !*in_episode {
        *in_episode = true;
        *congestion_bps = Some(target_bps);
    }
}

/// Seconds of frames the IDR backoff stretches the periodic-keyframe interval to
/// (see [`stretched_keyframe_interval`]).
const STRETCHED_KEYFRAME_SECS: u32 = 10;

/// The keyframe interval (frames) the IDR backoff uses under congestion: about
/// [`STRETCHED_KEYFRAME_SECS`] of frames at the configured rate, and always
/// longer than the normal interval. Pure; unit-tested.
///
/// It was ~10 minutes, which was harmless only because the stretch never took
/// effect (VideoToolbox ignored it; fixed 2026-11-13 by scheduling keyframes in
/// the encoder). Once it did, a session that stayed congested sent no healing
/// keyframe at all, because the backoff is only lifted when the bitrate climbs
/// back to the ceiling: live on 11-13 (mstsc decoding in software inside a
/// remote Windows session) one keyframe went out in 2.5 minutes, so a decode
/// glitch would have stayed on screen. Ten seconds still keeps the 2 s periodic
/// IDR off a congested link. It counts frames, so under the 10 fps floor it
/// stretches to about a minute.
fn stretched_keyframe_interval(fps: u32, normal_keyframe_frames: u32) -> u32 {
    fps.saturating_mul(STRETCHED_KEYFRAME_SECS)
        .max(normal_keyframe_frames.saturating_add(1))
}

/// Pure congestion decision with EWMA smoothing + hysteresis. `ewma_lag` is the
/// exponentially-smoothed frame-ack lag (shipped − acked); the caller smooths the raw
/// per-interval lag so a single spike doesn't trip a back-off (raw TCP ack-lag bursts
/// 0↔40 even at moderate loss, which a naive threshold turns into visible bitrate
/// pumping). **Hysteresis:** enter congestion when `ewma_lag` crosses `high`, then stay
/// congested until it falls below `low` (`low < high`) — so the bitrate doesn't
/// flip-flop while the signal straddles one threshold. `retransmit_lossy` (UDP — the
/// caller has already applied the per-interval retransmit *tolerance*, so this is
/// "loss above the wireless background", not "any retransmit") forces congested
/// immediately (a definite loss, no smoothing). With acks unusable (suspended / not yet
/// seen / cold-start warmup), the lag is uninferable so only the retransmit signal
/// counts. Unit-tested. See [`Gfx::adaptive_bitrate_step`].
///
/// **Trend (2026-11-12):** `trend` and `ceiling` refine the delay rule (see
/// [`delay_trend`]). Enter on [`delay_pressure`]. Stay while the delay is above
/// `low` and still moving (rising, or falling as a back-off drains it), or
/// above `ceiling`; a FLAT delay below the ceiling ends the episode, because a
/// standing delay that isn't growing is not a backlog. With `DelayTrend::Unknown`
/// this is exactly the original level-only rule.
#[allow(clippy::too_many_arguments)]
fn congested_hysteresis(
    ewma_lag: f64,
    high: f64,
    low: f64,
    ceiling: f64,
    trend: DelayTrend,
    retransmit_lossy: bool,
    acks_usable: bool,
    currently_congested: bool,
) -> bool {
    if retransmit_lossy {
        return true;
    }
    if !acks_usable {
        return false;
    }
    if currently_congested {
        // stay congested until the smoothed lag drops below the low mark, or
        // stops moving below the ceiling
        ewma_lag > ceiling || (ewma_lag > low && trend != DelayTrend::Flat)
    } else {
        // only enter on real pressure (see `delay_pressure`)
        delay_pressure(ewma_lag, high, ceiling, trend)
    }
}

/// What the controller does to the bitrate this interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RateAction {
    /// Smoothed lag is above the high mark (or a retransmit) — multiplicative-decrease.
    Decrease,
    /// In the hysteresis band (congested, lag decaying between low and high) — hold the
    /// current bitrate. Stops a single spike from cratering the bitrate as the EWMA
    /// decays back through the band (it would otherwise decrease every interval → the
    /// "video sometimes stops" deep dips).
    Hold,
    /// Cleared (below the low mark / not in an episode) — additive-increase toward ceiling.
    Increase,
}

/// Pure 3-zone bitrate action on the smoothed signal (AIMD with a hold band).
/// `congested` is the hysteresis state from [`congested_hysteresis`] this interval.
/// Decrease while genuinely congested (lag above `high`, or retransmits above the
/// tolerance); hold while
/// the episode is still latched but the smoothed lag is decaying back through the band;
/// increase once cleared. So a single spike = one step down then a plateau, while
/// *sustained* congestion (lag stays above `high`) keeps decreasing toward the floor.
/// Unit-tested. See [`Gfx::adaptive_bitrate_step`].
///
/// With a trend (2026-11-12) the decrease needs [`delay_pressure`]: a flat or
/// draining delay below `ceiling` holds or increases instead of cutting.
fn rate_action(
    ewma_lag: f64,
    high: f64,
    ceiling: f64,
    trend: DelayTrend,
    retransmit_lossy: bool,
    acks_usable: bool,
    congested: bool,
) -> RateAction {
    if retransmit_lossy || (acks_usable && delay_pressure(ewma_lag, high, ceiling, trend)) {
        RateAction::Decrease
    } else if !congested {
        RateAction::Increase
    } else {
        RateAction::Hold
    }
}

/// Longest the manual resync hotkey holds new video while the client's
/// decoder empties (see [`resync_drain_step`]).
const RESYNC_DRAIN_MAX: Duration = Duration::from_millis(2000);

/// What the manual-resync video drain does with this capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResyncDrain {
    /// Not draining: ship normally.
    Off,
    /// Still draining: drop this capture (the armed IDR waits).
    Hold,
    /// The drain just ended (the client acked everything shipped, or the cap
    /// ran out): ship this capture, which carries the armed IDR.
    Done,
}

/// Pure decision for the manual-resync video drain (2026-11-12). The hotkey
/// used to arm only an IDR, which then queued BEHIND the video backlog in
/// mstsc's decoder, so the drift stayed; minimize→restore fixed it because
/// SuppressOutput stops video for over a second first. The drain does the
/// same: hold new captures until the client has acknowledged every frame we
/// shipped (FrameAcknowledge comes after decode, so its decoder is then
/// empty), at most `RESYNC_DRAIN_MAX`, then ship the IDR. Unit-tested.
fn resync_drain_step(
    drain_until: Option<Instant>,
    now: Instant,
    last_shipped: u64,
    last_acked: u64,
) -> ResyncDrain {
    match drain_until {
        None => ResyncDrain::Off,
        Some(until) if last_acked >= last_shipped || now >= until => ResyncDrain::Done,
        Some(_) => ResyncDrain::Hold,
    }
}

/// P2b — pure decision: should this capture be DROPPED to enforce a frame-rate floor?
///
/// Engages only once the bitrate controller has already cut the encoder to its floor
/// (`at_floor`) AND the link is still `congested` — i.e. lowering quality can no longer
/// help, so the next lever is shedding *frames* (fewer frames → fewer packets → less
/// load). It caps the effective frame rate to a floor by dropping any capture that
/// arrives within `min_interval` of the last one we let through (`since_last_pass`).
///
/// It never drops to zero: a capture is let through once `min_interval` has elapsed, so
/// the client always keeps receiving trailing frames to present/ack (the same reason the
/// EGFX-on-UDP trickle floor never zeroes — dropping to zero pins the lag and freezes the
/// picture). Works on BOTH transports; on TCP it's the only fps lever (there's no UDP
/// frame-ack backpressure gate). When the link recovers (`congested` clears or the
/// controller climbs off the floor) it stops dropping and the full capture rate resumes.
/// Unit-tested. See [`Gfx::submit_bgra`].
fn frame_drop_at_floor(
    at_floor: bool,
    congested: bool,
    since_last_pass: Duration,
    min_interval: Duration,
) -> bool {
    at_floor && congested && since_last_pass < min_interval
}

/// Encoder adjustments the adaptive controller wants applied this frame: the P1
/// bitrate and the P2a keyframe interval. `None` fields = no change. The controller
/// also sets `ctx.need_keyframe` directly when forcing a recovery IDR.
#[derive(Default)]
struct AdaptiveActions {
    bitrate_bps: Option<u32>,
    keyframe_frames: Option<u32>,
}

/// Read the ack-recovery config from the environment once. Returns
/// `(enabled, params)`; disabled (default) keeps the feature off and the path
/// byte-identical. Tunables: `MACRDP_UDP_EGFX_ACK_STALL_MS` (200),
/// `MACRDP_UDP_EGFX_ACK_ACTIVE_MS` (500), `MACRDP_UDP_EGFX_ACK_RECOVERY_MS` (1000).
fn recovery_config_from_env() -> (bool, RecoveryParams) {
    let ms = |name: &str, default: u64| -> Duration {
        let v = std::env::var(name)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(default);
        Duration::from_millis(v)
    };
    let enabled = crate::multitransport::env_truthy("MACRDP_UDP_EGFX_ACK_RECOVERY");
    let params = RecoveryParams {
        active_window: ms("MACRDP_UDP_EGFX_ACK_ACTIVE_MS", 500),
        ack_stall: ms("MACRDP_UDP_EGFX_ACK_STALL_MS", 200),
        min_recovery_interval: ms("MACRDP_UDP_EGFX_ACK_RECOVERY_MS", 1000),
    };
    (enabled, params)
}

/// The client ack-lag cap (frames shipped but not yet acknowledged) for one
/// submit; 0 = no cap.
///
/// - On the reliable UDP tunnel the cap is always on (`udp_limit`, ≥ 1), for
///   every frame, flush re-submits included — unchanged from before the TCP cap.
/// - On TCP it applies only with `--h264-max-unacked-frames` (`tcp_limit` > 0),
///   and never to a flush re-submit. mstsc presents an AVC420 frame (and only
///   then acknowledges it) once about two more arrive behind it, so on a still
///   screen the flush frames are what get the last change shown. Capped, at most
///   one of them would pass the 100 ms trickle floor, and the last keystroke
///   could stay unshown until the next keyframe. They are bounded
///   (`--flush-frames` per change) and are what let the client catch up.
fn ack_lag_limit(on_udp: bool, udp_limit: u64, tcp_limit: u64, flush: bool) -> u64 {
    if on_udp {
        udp_limit
    } else if flush {
        0
    } else {
        tcp_limit
    }
}

/// Cloneable factory + frame-submit handle. One clone is boxed into
/// `RdpServer::builder().with_gfx_factory(...)`; another lives on the capture
/// side as the `submit_bgra` entry point.
#[derive(Clone)]
pub struct Gfx {
    progressive_allowed: bool,
    sender: Arc<Mutex<Option<mpsc::UnboundedSender<ServerEvent>>>>,
    ctx: Arc<Mutex<Option<ConnectionContext>>>,
    /// Live session desktop size, shared with `CaptureDisplay` /
    /// `MacInputHandler`. Read in `setup_locked` when the per-connection
    /// surface + encoder are created, so the H.264 pipeline tracks the
    /// client-resolution auto-adopt without rebuilding the factory.
    desktop_size: crate::capture::SharedDesktopSize,
    /// --multi-monitor: the connection's adopted layout, announced in
    /// `RESET_GRAPHICS` instead of one monitor spanning the desktop.
    session_layout: crate::multi_monitor::SessionLayout,
    /// The connected client runs on macOS ([`Self::with_mac_client`]).
    mac_client: Arc<AtomicBool>,
    fps: u32,
    bitrate_bps: u32,
    /// Periodic keyframe (IDR) interval in seconds (from `--keyframe-interval`).
    /// Heal-vs-smoothness knob; converted to a frame count by `Encoder::new`.
    keyframe_secs: f32,
    /// Capture-side drop-to-latest depth (from `--h264-frames-in-flight`): the
    /// max frames allowed in the VT/ship pipeline (`submitted - shipped`) before
    /// `submit_bgra` skips a capture. Bounds interactive latency under load: a
    /// deeper window buffers more (smoother video) but lets a backlog build; a
    /// shallow one drops-to-latest sooner (snappier) at the cost of more skips.
    /// Read in `submit_bgra` — NOT the EGFX send-side window (that's `u32::MAX`,
    /// so encoded frames are never dropped, which would break the H.264 chain).
    max_in_flight: u32,
    wire_format: WireFormat,
    /// Ack-driven IDR recovery (EGFX-on-lossy). `recovery_enabled` is the opt-in
    /// env gate (`MACRDP_UDP_EGFX_ACK_RECOVERY`); `egfx_on_lossy` is the *runtime*
    /// gate the vendored server flips true when it migrates EGFX onto the lossy
    /// tunnel. Both must hold for `submit_bgra` to arm a recovery IDR. Default-off
    /// → byte-identical to the pre-feature path.
    recovery_enabled: bool,
    recovery_params: RecoveryParams,
    egfx_on_lossy: Arc<AtomicBool>,
    /// Runtime gate the vendored server flips true when EGFX is migrated onto the
    /// UDP multitransport tunnel (reliable OR lossy). Enables the frame-ack-lag
    /// backpressure in `submit_bgra` — only on the UDP tunnel, since the TCP path
    /// is paced by socket backpressure and must stay byte-identical (never-drop
    /// push model). Stays false on TCP → the gate is a no-op there.
    egfx_on_udp: Arc<AtomicBool>,
    /// Max EGFX frame-ack lag (shipped − decoded, in frames) tolerated on the UDP
    /// tunnel before `submit_bgra` drops captures to let the client catch up.
    /// `MACRDP_UDP_EGFX_MAX_FRAME_LAG` (default 16 ≈ 266 ms at 60 fps). High enough
    /// that a healthy high-RTT link never trips it; low enough to cap the decode
    /// backlog so video degrades to choppy-but-live instead of freezing.
    max_frame_lag: u64,
    /// The same ack-lag cap on the TCP path (`--h264-max-unacked-frames`);
    /// 0 = off, leaving TCP paced by socket backpressure alone.
    tcp_max_frame_lag: u64,
    /// EGFX-over-UDP → TCP watchdog. On by default (disable with
    /// `MACRDP_UDP_EGFX_WATCHDOG=0`); only ever acts while EGFX is on the RELIABLE
    /// UDP tunnel (`egfx_on_udp && !egfx_on_lossy`), so it's a no-op unless
    /// `--udp-migrate-egfx` is in use. On a detected wedge `submit_bgra` forces an
    /// IDR, resets the lag baseline, and sets `demigrate_request` — the cue the
    /// vendored server reads to flip EGFX routing back to the TCP DRDYNVC channel.
    watchdog_enabled: bool,
    /// How long EGFX frame acks must stay fully silent (while actively shipping)
    /// before the reliable UDP tunnel is declared wedged.
    /// `MACRDP_UDP_EGFX_WATCHDOG_MS` (default 3000). The freeze the user sees
    /// before auto-recovery is ~this long; long enough to rule out a transient blip.
    watchdog_wedge_timeout: Duration,
    /// Companion to `watchdog_wedge_timeout`: the last ship must be within this
    /// window for the ack silence to read as a wedge (vs. a static screen).
    /// `MACRDP_UDP_EGFX_WATCHDOG_ACTIVE_MS` (default 1000).
    watchdog_active_window: Duration,
    /// Shared with the vendored server: set true here on a wedge, read there to
    /// flip `egfx_on_udp` → TCP routing; reset there on reconnect.
    demigrate_request: Arc<AtomicBool>,
    /// Adaptive bitrate (congestion-responsive rate control). On by
    /// `--adaptive-bitrate` (or `MACRDP_UDP_ADAPTIVE_BITRATE`); runs on both the UDP
    /// tunnel and the TCP path. The controller (AIMD) detects congestion primarily
    /// from **standing queue delay** — each frame's ship→ack round trip minus the
    /// windowed-minimum RTT (see [`ConnectionContext::queue_delay_ms`]) — and
    /// secondarily from the shared `congestion_retransmits` counter (a late
    /// RTO-based signal). It live-adjusts the VideoToolbox bitrate within
    /// `[adaptive_floor_bps, bitrate_bps]`: multiplicative-decrease
    /// `adaptive_decrease` per interval with congestion, additive-increase
    /// `adaptive_increase_bps` per interval when clean. `bitrate_bps` (the
    /// `--bitrate` value) is the ceiling. See [`Gfx::adaptive_bitrate_step`].
    adaptive_enabled: bool,
    adaptive_floor_bps: u32,
    adaptive_increase_bps: u32,
    adaptive_decrease: f32,
    adaptive_interval: Duration,
    /// Standing queue delay (ms above the windowed-min RTT) at which the
    /// controller treats the link as congested; hysteresis exits at half this.
    /// Time-based and transport-agnostic — it replaced the per-transport
    /// frame-count ack-lag thresholds (`MACRDP_{UDP,TCP}_ADAPTIVE_LAG_THRESHOLD`,
    /// now unused), which conflated RTT with congestion: frames-in-flight scales
    /// with RTT × fps, so a clean 240 ms VPN link at 60 fps sat permanently over
    /// the old threshold and the controller crater-climb oscillated (diagnosed
    /// live under a shaped 240 ms/2 Mbit link, 2026-07-04). 100 ms of standing
    /// queue is unambiguous congestion at any RTT (LEDBAT's classic target);
    /// `MACRDP_ADAPTIVE_QUEUE_HIGH_MS` overrides.
    adaptive_queue_high_ms: f64,
    /// Dead band (ms) for the queue-delay trend ([`delay_trend`]): the mean of
    /// the last ~0.9 s must differ from the ~0.9 s before by more than this to
    /// count as rising or falling. 20 ms ≈ a backlog growing ~22 ms/s, i.e.
    /// sending a few percent over the bottleneck. `MACRDP_ADAPTIVE_QUEUE_RISE_MS`.
    adaptive_queue_rise_ms: f64,
    /// Hard ceiling (ms): a smoothed delay above this is congestion whatever its
    /// trend, so a backlog that has stopped growing at a very high level is
    /// still worked down. Well above mstsc's ~120 ms video decode depth.
    /// Clamped to at least `adaptive_queue_high_ms`.
    /// `MACRDP_ADAPTIVE_QUEUE_CEILING_MS`, default 400.
    adaptive_queue_ceiling_ms: f64,
    /// EWMA weight on each new queue-delay sample in (0,1]: `ewma = α·sample +
    /// (1−α)·ewma`. Smooths the spiky raw signal so single bursts don't pump the
    /// bitrate; lower = more smoothing (slower reaction). Default 0.3;
    /// `MACRDP_ADAPTIVE_EWMA_ALPHA` overrides. The hysteresis exit threshold is
    /// half the entry threshold.
    adaptive_ewma_alpha: f64,
    /// Retransmit tolerance (per control interval) for the UDP loss signal. The
    /// reliable tunnel retransmits on *any* packet loss, and a wireless link (WiFi)
    /// has near-continuous low-level loss, so treating a single retransmit as
    /// congestion made the controller ratchet the bitrate down with no recovery
    /// (decrease on any retransmit; increase only on a *zero*-retransmit interval,
    /// which WiFi rarely gives). Instead, only `retransmit_delta > tolerance` in an
    /// interval counts as loss — so sporadic single retransmits are ignored and the
    /// bitrate can still climb under low background loss, while *sustained* loss
    /// (delta above the tolerance every interval) still backs off. Default 2;
    /// `MACRDP_UDP_ADAPTIVE_RETX_TOLERANCE` overrides (0 = the old "any retransmit"
    /// behaviour). Applied only while this connection's video is on the UDP tunnel:
    /// the counter counts the listener's retransmits, not this session's.
    adaptive_retx_tolerance: u64,
    /// P2a IDR backoff: the normal periodic-keyframe interval (frames, from
    /// `--keyframe-interval`) restored on recovery, and the stretched value used to
    /// suppress the periodic IDR under congestion.
    normal_keyframe_frames: u32,
    stretched_keyframe_frames: u32,
    /// Cumulative reliable-tunnel retransmit count, bumped by the UDP listener and
    /// sampled (as deltas) by the controller. Shared `Arc` like the egfx flags.
    congestion_retransmits: Arc<AtomicU64>,
    /// P2b: minimum spacing between captures once the frame-rate floor engages (bitrate
    /// at the floor AND still congested) — i.e. `1 / floor-fps`. When P2b is active,
    /// captures arriving sooner than this are dropped, capping the effective frame rate
    /// so a congested link sheds packet load that bitrate cuts alone can't. Default 10
    /// fps (100 ms); `MACRDP_ADAPTIVE_FLOOR_FPS` overrides. See [`frame_drop_at_floor`].
    adaptive_min_fps_interval: Duration,
    /// Blank-presentation recovery (the mstsc reconnect-blank). On by default
    /// (`MACRDP_BLANK_RECOVERY=0` disables); a strict no-op unless a QoE-acking
    /// client (mstsc) decodes a whole detection window without ever presenting —
    /// see [`should_blank_recover`]. On detection (default): drop the connection
    /// so the client auto-reconnects via the auto-reconnect cookie — the fresh
    /// connection renders with high probability. `MACRDP_BLANK_RECOVERY_MAX_
    /// ATTEMPTS ≥ 2` re-enables the non-destructive fresh-surface remap first
    /// ([`Gfx::perform_blank_remap`]; live-verified NOT to heal mstsc, kept for
    /// experimentation) — see [`BlankAction`].
    blank_recovery_enabled: bool,
    blank_params: BlankRecoveryParams,
    /// How long capture holds back legacy bitmap updates on a new connection
    /// while EGFX is not ready yet (see [`hold_legacy_for_egfx`]).
    /// `MACRDP_EGFX_LEGACY_HOLD_MS`, default 3000; 0 disables the hold.
    legacy_hold: Duration,
    /// Consecutive connections (process lifetime) that ended in a blank-recovery
    /// DROP with no connection presenting in between — the reconnect-storm guard
    /// counter (see [`blank_drop_capped`]). Incremented when a drop is armed;
    /// reset to 0 the moment any connection reports a nonzero decode+render
    /// time. Lives on the factory (not per-connection ctx) precisely because it
    /// must survive the drop → auto-reconnect cycle it guards against.
    consecutive_blank_drops: Arc<AtomicU32>,
    /// Kernel-measured TCP RTT (ms) of the most recently accepted connection,
    /// written by the vendored server at accept (divergence 15) and sampled
    /// into each connection's context at setup. 0 = unknown. Drives the blank
    /// detector's RTT gate and the adaptive-bitrate seed.
    link_rtt_ms: Arc<AtomicU32>,
    /// Link RTT (ms) at or above which a new connection's adaptive bitrate is
    /// seeded at ceiling/3 instead of the full ceiling (the controller climbs
    /// from there). `MACRDP_ADAPTIVE_SEED_RTT_MS`, default 50; 0 disables.
    adaptive_seed_rtt_ms: u32,
    /// EXPERIMENTAL blank-recovery reactivation request (see
    /// [`BlankAction::Reactivate`]). Packed `(width << 16) | height`; `0` = no
    /// request. Set by [`Gfx::perform_blank_reactivate`] and drained by the
    /// capture loop (`ScreenCaptureUpdates::next_update`), which emits a no-op
    /// `DisplayUpdate::Resize` to that size to drive the core
    /// deactivation–reactivation. Shared across `Gfx` clones (the capture loop
    /// holds one).
    reactivate_request: Arc<AtomicU32>,
    /// Lossless text refinement (`--no-lossless-text` turns it off): in a
    /// single-monitor BGRA session, H.264 frames update only the changed
    /// tiles, and a quiet screen's text tiles are sent again with ClearCodec.
    /// See `crate::refine`.
    lossless_text: bool,
    /// The refinement frame that is being ZGFX-compressed and not sent yet.
    /// Lock order: this, then ctx (released again), then a pipeline.
    refine_job: Arc<Mutex<Option<RefineJob>>>,
}

/// A ClearCodec refinement frame taken from the pipeline and not sent yet.
///
/// Its tiles show the H.264 frame sent before it, so no other EGFX frame may
/// go out before it: `submit_frame` sends it (uncompressed if the compression
/// is not done) before it encodes the next frame.
struct RefineJob {
    /// Pipeline of the connection the frame belongs to
    handle: GfxServerHandle,
    channel_id: u32,
    /// The ZGFX-wrapped, uncompressed PDUs and their names
    pdus: Arc<Vec<(Vec<u8>, &'static str)>>,
    frame_id: u32,
    /// ClearCodec bytes in the frame
    bytes: usize,
    /// Pending tiles looked at, and of those sent lossless (for the log)
    tiles: (usize, usize),
    /// Tells the compression to stop: the frame went out as it is
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// Surface and reset count when the frame was taken: it is dropped when
    /// they changed (live resize, new surface, RESET_GRAPHICS)
    tag: refine::JobTag,
    /// ClearCodec sequence number of its first bitmap, and its bitmap count:
    /// the sequence moves on by `count` when it is sent
    first_seq: u8,
    count: usize,
}

/// A ZGFX-wrapped EGFX PDU, as bytes.
struct ZgfxMessage {
    bytes: Vec<u8>,
    name: &'static str,
}

impl ironrdp_pdu::Encode for ZgfxMessage {
    fn encode(&self, dst: &mut ironrdp_pdu::WriteCursor<'_>) -> ironrdp_pdu::EncodeResult<()> {
        dst.write_slice(&self.bytes);
        Ok(())
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn size(&self) -> usize {
        self.bytes.len()
    }
}

impl ironrdp_dvc::DvcEncode for ZgfxMessage {}

/// One captured frame on its way to the encoder: BGRA bytes the encoder
/// converts to NV12 itself, or an NV12 pixel buffer ScreenCaptureKit already
/// converted on the GPU.
enum FrameInput<'a> {
    Bgra {
        bgra: &'a [u8],
        stride: usize,
        tiles: Option<FrameTiles<'a>>,
    },
    Nv12(&'a screencapturekit::cv::CVPixelBuffer),
}

/// What the capture loop knows of a BGRA frame for the lossless text
/// refinement (see [`Gfx::submit_bgra_tiles`]).
#[derive(Clone, Copy)]
struct FrameTiles<'a> {
    /// The frame size in pixels
    dims: (u16, u16),
    /// The tiles in which the frame differs from the frame given before;
    /// `None`: all of them
    changed: Option<&'a refine::TileGrid>,
}

impl Gfx {
    /// --multi-monitor: share the connection's adopted monitor layout.
    pub fn with_session_layout(mut self, layout: crate::multi_monitor::SessionLayout) -> Self {
        self.session_layout = layout;
        self
    }

    /// Whether the connected client runs on macOS, written per connection by
    /// `conn_hooks::MacClientHook`.
    pub fn with_mac_client(mut self, mac_client: Arc<AtomicBool>) -> Self {
        self.mac_client = mac_client;
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        desktop_size: crate::capture::SharedDesktopSize,
        fps: u32,
        bitrate_bps: u32,
        keyframe_secs: f32,
        max_in_flight: u32,
        tcp_max_unacked_frames: u32,
        egfx_on_lossy: Arc<AtomicBool>,
        egfx_on_udp: Arc<AtomicBool>,
        demigrate_request: Arc<AtomicBool>,
        adaptive_bitrate: bool,
        congestion_retransmits: Arc<AtomicU64>,
        link_rtt_ms: Arc<AtomicU32>,
    ) -> Self {
        let wire_format = WireFormat::from_env();
        let (recovery_enabled, recovery_params) = recovery_config_from_env();
        let max_frame_lag = std::env::var("MACRDP_UDP_EGFX_MAX_FRAME_LAG")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(16);
        let watchdog_enabled = match std::env::var("MACRDP_UDP_EGFX_WATCHDOG") {
            Ok(v) => !(v == "0" || v.eq_ignore_ascii_case("false")),
            Err(_) => true, // default on (no-op unless EGFX is on the reliable UDP tunnel)
        };
        let watchdog_ms = |name: &str, default: u64| -> Duration {
            Duration::from_millis(
                std::env::var(name)
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or(default),
            )
        };
        let watchdog_wedge_timeout = watchdog_ms("MACRDP_UDP_EGFX_WATCHDOG_MS", 3000);
        let watchdog_active_window = watchdog_ms("MACRDP_UDP_EGFX_WATCHDOG_ACTIVE_MS", 1000);
        // Adaptive bitrate (P1). Enabled by the --adaptive-bitrate flag OR the env
        // fallback; the controller still only acts while EGFX is on a UDP tunnel.
        let adaptive_enabled =
            adaptive_bitrate || crate::multitransport::env_truthy("MACRDP_UDP_ADAPTIVE_BITRATE");
        let env_u32 = |name: &str, default: u32| -> u32 {
            std::env::var(name)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .filter(|&n| n > 0)
                .unwrap_or(default)
        };
        // Floor: don't drop below this (degrade to "choppy but alive", not dead).
        // Default = 1/8 of the ceiling, clamped to ≥500 kbps and ≤ the ceiling.
        let adaptive_floor_bps = env_u32(
            "MACRDP_UDP_ADAPTIVE_FLOOR_BPS",
            (bitrate_bps / 8).max(500_000),
        )
        .min(bitrate_bps.max(1));
        // Additive-increase step per interval: ~1/16 of the ceiling (≈16 clean
        // intervals to climb the full range). Multiplicative-decrease factor on loss.
        let adaptive_increase_bps = env_u32(
            "MACRDP_UDP_ADAPTIVE_INCREASE_BPS",
            (bitrate_bps / 16).max(250_000),
        );
        let adaptive_decrease = std::env::var("MACRDP_UDP_ADAPTIVE_DECREASE")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|&f| f > 0.0 && f < 1.0)
            .unwrap_or(0.7);
        let adaptive_interval = watchdog_ms("MACRDP_UDP_ADAPTIVE_INTERVAL_MS", 300);
        // Congestion threshold: STANDING QUEUE DELAY in ms (sample ack-RTT minus
        // the windowed-min RTT). Time-based and transport-agnostic — replaced the
        // per-transport frame-count lag thresholds, which read a long-but-clean
        // pipe (high-RTT VPN/ZeroTier) as permanent congestion. 100 ms of queue
        // is unambiguous at any RTT; exit hysteresis at half.
        let adaptive_queue_high_ms = std::env::var("MACRDP_ADAPTIVE_QUEUE_HIGH_MS")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|&n| n > 0.0)
            .unwrap_or(100.0);
        let env_ms_f64 = |name: &str, default: f64| -> f64 {
            std::env::var(name)
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|&n| n > 0.0)
                .unwrap_or(default)
        };
        let adaptive_queue_rise_ms = env_ms_f64("MACRDP_ADAPTIVE_QUEUE_RISE_MS", 20.0);
        let adaptive_queue_ceiling_ms =
            env_ms_f64("MACRDP_ADAPTIVE_QUEUE_CEILING_MS", 400.0).max(adaptive_queue_high_ms);
        // EWMA smoothing weight for the queue-delay signal (clamped to (0,1]); default 0.3.
        let adaptive_ewma_alpha = std::env::var("MACRDP_ADAPTIVE_EWMA_ALPHA")
            .ok()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|&a| a > 0.0 && a <= 1.0)
            .unwrap_or(0.3);
        // Retransmit tolerance per control interval for the UDP loss signal (0 = the
        // old "any retransmit = loss" behaviour). Default 2 so sporadic single
        // wireless retransmits don't ratchet the bitrate down on WiFi. See the field.
        let adaptive_retx_tolerance = std::env::var("MACRDP_UDP_ADAPTIVE_RETX_TOLERANCE")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(2);
        // P2b frame-rate floor: once bitrate is pinned at the floor and the link is
        // still congested, cap the effective fps to this (drop captures arriving sooner
        // than 1/fps). Default 10 fps — matches the EGFX-on-UDP trickle floor and stays
        // well above "must keep presenting." `MACRDP_ADAPTIVE_FLOOR_FPS` overrides.
        let adaptive_floor_fps = env_u32("MACRDP_ADAPTIVE_FLOOR_FPS", 10).max(1);
        let adaptive_min_fps_interval = Duration::from_millis(1000 / u64::from(adaptive_floor_fps));
        // P2a IDR backoff: the configured periodic-keyframe interval in frames (same
        // derivation as Encoder::new), and the stretched value used under congestion.
        let normal_keyframe_frames =
            (f64::from(fps) * f64::from(keyframe_secs)).round().max(1.0) as u32;
        let stretched_keyframe_frames = stretched_keyframe_interval(fps, normal_keyframe_frames);
        // Blank-presentation recovery (the mstsc reconnect-blank): on by default —
        // it only ever acts on the pcap-proven blank signature (QoE acks flowing
        // with decode+render time zero on EVERY frame of a whole window), so a
        // rendering client is effectively never touched. `MACRDP_BLANK_RECOVERY=0`
        // is the kill switch; the window tunables are for experimentation.
        // min_qoe 24 ≈ 3 s of active decoding (callbacks arrive ~8/s, per DVC
        // batch — measured live). max_attempts 1 = drop straight away (the
        // remap was live-verified never to heal mstsc; ≥2 re-enables
        // remap-first). max_consecutive_drops caps the cross-connection
        // drop → reconnect → blank → drop loop on a truly-stuck client.
        let blank_recovery_enabled = crate::config_bool::env("MACRDP_BLANK_RECOVERY", true);
        // These two RTT knobs allow an explicit 0 (= "disable"), unlike env_u32
        // whose zero-filter falls back to the default.
        let env_u32_zero_ok = |name: &str, default: u32| -> u32 {
            std::env::var(name)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(default)
        };
        // DEFAULT ON (2026-07-07): the bare core Deactivation–Reactivation is
        // live-verified to HEAL the mstsc reconnect-blank in place — 5/5 blanks
        // on real mstsc/WiFi went EDR=0 → presenting in ~1-2 s with zero drops,
        // overturning the long-held "layer-2 is client-fatal / not
        // server-fixable" conclusion. It's strictly better than the old
        // remap-first (never healed) and the drop (kills the session): it
        // re-maps the client's retained surface with no disconnect. Set
        // `MACRDP_BLANK_RECOVERY_REACTIVATE=0` to fall back to the drop path.
        let blank_reactivate = crate::config_bool::env("MACRDP_BLANK_RECOVERY_REACTIVATE", true);
        let blank_params = BlankRecoveryParams {
            min_qoe_reports: u64::from(env_u32("MACRDP_BLANK_RECOVERY_MIN_QOE", 24)),
            min_render_reports: u64::from(env_u32("MACRDP_BLANK_RECOVERY_MIN_RENDER_REPORTS", 3)),
            established_render_reports: u64::from(env_u32(
                "MACRDP_BLANK_RECOVERY_ESTABLISHED_REPORTS",
                40,
            )),
            established_min_qoe: u64::from(env_u32(
                "MACRDP_BLANK_RECOVERY_ESTABLISHED_MIN_QOE",
                160,
            )),
            established_max_wait: watchdog_ms(
                "MACRDP_BLANK_RECOVERY_ESTABLISHED_MAX_WAIT_MS",
                30_000,
            ),
            established_wall_reports: u64::from(env_u32(
                "MACRDP_BLANK_RECOVERY_ESTABLISHED_WALL_REPORTS",
                16,
            )),
            arm_delay: watchdog_ms("MACRDP_BLANK_RECOVERY_ARM_MS", 3000),
            retry_interval: watchdog_ms("MACRDP_BLANK_RECOVERY_RETRY_MS", 4000),
            // Allows an explicit 0 (= disable the deadline), so not watchdog_ms
            // (whose zero-filter falls back to the default).
            heal_confirm_deadline: Duration::from_millis(u64::from(env_u32_zero_ok(
                "MACRDP_BLANK_RECOVERY_HEAL_CONFIRM_MS",
                8000,
            ))),
            // Reactivate-first needs ≥2 attempts so, if the reactivation ever
            // fails to heal, the fallback drop can still fire on the next window.
            max_attempts: if blank_reactivate {
                env_u32("MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS", 1).max(2)
            } else {
                env_u32("MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS", 1)
            },
            max_consecutive_drops: env_u32("MACRDP_BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS", 3),
            max_rtt_ms: env_u32_zero_ok("MACRDP_BLANK_RECOVERY_MAX_RTT_MS", 80),
            blank_max_wait: watchdog_ms("MACRDP_BLANK_RECOVERY_MAX_WAIT_MS", 4000),
            blank_min_reports: u64::from(env_u32("MACRDP_BLANK_RECOVERY_MIN_WALL_REPORTS", 1)),
            lapse: (16, Duration::from_secs(6)),
            post_attempt_burst_zeros: u64::from(env_u32(
                "MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS",
                3,
            ))
            .clamp(1, MAX_POST_ATTEMPT_BURST_ZEROS),
            // Allows an explicit 0 (= disable the burst arm), so not watchdog_ms.
            post_attempt_burst_window: Duration::from_millis(u64::from(env_u32_zero_ok(
                "MACRDP_BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS",
                10_000,
            ))),
            reactivate: blank_reactivate,
        };
        let adaptive_seed_rtt_ms = env_u32_zero_ok("MACRDP_ADAPTIVE_SEED_RTT_MS", 50);
        let legacy_hold = Duration::from_millis(u64::from(env_u32_zero_ok(
            "MACRDP_EGFX_LEGACY_HOLD_MS",
            3000,
        )));
        let (width, height) = desktop_size.get();
        info!(
            ?wire_format,
            width, height, fps, keyframe_secs, max_in_flight, "EGFX/H.264 pipeline configured"
        );
        if recovery_enabled {
            info!(
                ?recovery_params,
                "EGFX ack-driven IDR recovery ENABLED (MACRDP_UDP_EGFX_ACK_RECOVERY) — \
                 active only while EGFX is on the lossy UDP tunnel"
            );
        }
        if adaptive_enabled {
            info!(
                ceiling_bps = bitrate_bps,
                floor_bps = adaptive_floor_bps,
                increase_bps = adaptive_increase_bps,
                decrease = adaptive_decrease,
                interval_ms = adaptive_interval.as_millis() as u64,
                queue_high_ms = adaptive_queue_high_ms,
                queue_rise_ms = adaptive_queue_rise_ms,
                queue_ceiling_ms = adaptive_queue_ceiling_ms,
                ewma_alpha = adaptive_ewma_alpha,
                normal_keyframe_frames,
                stretched_keyframe_frames,
                floor_fps = adaptive_floor_fps,
                "EGFX adaptive bitrate + IDR backoff + frame-rate floor ENABLED (--adaptive-bitrate) — \
                 congestion-responsive rate control on both the UDP tunnel and the TCP path"
            );
        }
        Self {
            progressive_allowed: false,
            sender: Arc::new(Mutex::new(None)),
            ctx: Arc::new(Mutex::new(None)),
            desktop_size,
            session_layout: Arc::default(),
            mac_client: Arc::default(),
            fps,
            bitrate_bps,
            keyframe_secs,
            max_in_flight,
            wire_format,
            recovery_enabled,
            recovery_params,
            egfx_on_lossy,
            egfx_on_udp,
            max_frame_lag,
            tcp_max_frame_lag: u64::from(tcp_max_unacked_frames),
            watchdog_enabled,
            watchdog_wedge_timeout,
            watchdog_active_window,
            demigrate_request,
            adaptive_enabled,
            adaptive_floor_bps,
            adaptive_increase_bps,
            adaptive_decrease,
            adaptive_interval,
            adaptive_queue_high_ms,
            adaptive_queue_rise_ms,
            adaptive_queue_ceiling_ms,
            adaptive_ewma_alpha,
            adaptive_retx_tolerance,
            normal_keyframe_frames,
            stretched_keyframe_frames,
            congestion_retransmits,
            adaptive_min_fps_interval,
            blank_recovery_enabled,
            blank_params,
            legacy_hold,
            consecutive_blank_drops: Arc::new(AtomicU32::new(0)),
            link_rtt_ms,
            adaptive_seed_rtt_ms,
            reactivate_request: Arc::new(AtomicU32::new(0)),
            lossless_text: false,
            refine_job: Arc::new(Mutex::new(None)),
        }
    }

    /// Only enable this for a single BGRA surface on a reliable channel.
    pub fn with_progressive(mut self, enabled: bool) -> Self {
        self.progressive_allowed = enabled;
        self
    }

    /// Turn the lossless text refinement on or off (see `crate::refine`).
    pub fn with_lossless_text(mut self, on: bool) -> Self {
        self.lossless_text = on;
        self
    }

    /// Whether the connection keeps the tile state of the lossless text
    /// refinement: the refinement is on and the session has one monitor (one
    /// surface). Refinement of several surfaces is not done.
    fn tracks_tiles(&self, ctx: &ConnectionContext) -> bool {
        self.lossless_text && ctx.client_supports_avc && ctx.extras.is_empty()
    }

    /// The tiles `submit_bgra_tiles` need not compare (see
    /// `Refine::compare_skip`), or `None` when it need not compare any:
    /// the refinement is off, EGFX is not ready or is on the lossy UDP tunnel
    /// (every frame repaints the whole surface there), or every tile goes into
    /// the next frame anyway.
    pub fn changed_tiles_wanted(&self) -> Option<refine::TileGrid> {
        if !self.lossless_text || self.egfx_on_lossy.load(Ordering::Relaxed) {
            return None;
        }
        let guard = self.ctx.lock().unwrap();
        guard
            .as_ref()
            .filter(|c| c.is_ready && self.tracks_tiles(c))
            .and_then(|c| c.refine.lock().unwrap().compare_skip())
    }

    /// Proactively de-migrate EGFX off the reliable UDP tunnel back onto TCP when
    /// the client comes out of a minimize (SuppressOutput → restore).
    ///
    /// Once the EGFX channel has been Soft-Sync-migrated onto the reliable UDP
    /// tunnel, mstsc's surface does NOT survive a minimize/restore: on restore the
    /// picture freezes and the watchdog's *reactive* de-migrate (3–6 s later, after
    /// we've already shipped frames into the now-stale tunnel) is too late to heal
    /// it — recovery needs a fresh mstsc. The fix is to switch the transport back to
    /// TCP on the un-suppress edge, BEFORE shipping a single frame back into the
    /// post-minimize tunnel, so the forced restore-IDR lands over TCP (which mstsc
    /// renders cleanly across minimize, exactly like an EGFX-on-TCP-from-start
    /// session). One-way per connection (the `demigrated` latch), and a no-op unless
    /// EGFX is currently on the reliable UDP tunnel → the TCP/default path and the
    /// lossy path are byte-unchanged.
    pub fn demigrate_on_resume(&self) {
        let on_reliable_udp =
            self.egfx_on_udp.load(Ordering::Relaxed) && !self.egfx_on_lossy.load(Ordering::Relaxed);
        let mut guard = self.ctx.lock().unwrap();
        let Some(ctx) = guard.as_mut() else {
            return;
        };
        if !on_reliable_udp {
            if ctx.progressive.is_some() {
                // The client may have discarded the surface while minimized.
                ctx.need_keyframe = true;
            }
            return;
        }
        if ctx.demigrated {
            return; // already on TCP for this session
        }
        ctx.keyframe_all();
        ctx.last_acked_frame_id.store(
            ctx.last_shipped_frame_id.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        ctx.demigrated = true;
        self.demigrate_request.store(true, Ordering::Relaxed);
        warn!(
            "client resumed from minimize while EGFX was on the reliable UDP tunnel — \
             proactively de-migrating to TCP (one-way for this session) so the restore \
             IDR lands over TCP instead of a stale tunnel"
        );
    }

    /// Called by capture when [`Self::submit_bgra`] returned `Ok(false)`:
    /// true means "do not send this frame as a legacy bitmap update" because
    /// the connection is still negotiating EGFX (see [`hold_legacy_for_egfx`]).
    /// Capture keeps the frame and submits it again when EGFX is ready, or
    /// sends it as legacy when this returns false later.
    ///
    /// `capture_started` is when this connection's capture stream started:
    /// the hold is measured from it, not from state on the shared ctx, which a
    /// takeover candidate can replace while the live session still captures.
    pub fn hold_legacy(&self, capture_started: Instant) -> bool {
        if self.legacy_hold.is_zero() {
            return false;
        }
        let mut guard = self.ctx.lock().unwrap();
        let Some(ctx) = guard.as_mut() else {
            return false;
        };
        if ctx.is_ready {
            // EGFX became ready after `submit_bgra` returned `Ok(false)` for
            // this frame: do not send a legacy picture now; capture submits
            // its held frame to EGFX on the next loop.
            return true;
        }
        let held_for = capture_started.elapsed();
        let declined = ctx.egfx_declined.load(Ordering::Relaxed);
        let hold = hold_legacy_for_egfx(ctx.egfx_ever_ready, declined, held_for, self.legacy_hold);
        if hold && !ctx.legacy_hold_logged {
            ctx.legacy_hold_logged = true;
            debug!(
                limit_ms = self.legacy_hold.as_millis() as u64,
                "EGFX not ready yet — holding back legacy bitmap updates"
            );
        }
        if !hold && !ctx.egfx_ever_ready && !ctx.legacy_hold_expired_logged {
            ctx.legacy_hold_expired_logged = true;
            info!(
                held_ms = held_for.as_millis() as u64,
                declined, "EGFX did not become ready — sending legacy bitmap updates"
            );
        }
        hold
    }

    /// Feed one full-frame BGRA buffer. Never blocks on the encoder.
    ///
    /// `request_keyframe` asks for the next encoded frame to be a forced IDR —
    /// pass it when a lot of the screen just changed (a window raised to front,
    /// a scroll, an app launch). Such large updates render as a big P-frame that
    /// some clients (mstsc) only resolve cleanly at the next periodic IDR (the
    /// "takes a while to come to front" lag); a forced IDR lands them at once.
    ///
    /// `flush` marks a trailing flush re-submit (`--flush-frames`): the last
    /// frame sent again on a static screen so mstsc presents it. Those are
    /// exempt from the TCP ack-lag cap (see [`ack_lag_limit`]).
    ///
    /// Returns `Ok(true)` when EGFX is the active display path (so the caller
    /// should suppress legacy BitmapUpdates for this frame — even if this
    /// particular frame was skipped for backpressure or isn't encoded yet).
    /// Returns `Ok(false)` when EGFX hasn't negotiated (no connection, still
    /// negotiating, or a non-EGFX client), so the caller falls back to legacy.
    pub fn submit_bgra(
        &self,
        bgra: &[u8],
        stride: usize,
        request_keyframe: bool,
        flush: bool,
    ) -> Result<bool> {
        self.submit_frame(
            FrameInput::Bgra {
                bgra,
                stride,
                tiles: None,
            },
            request_keyframe,
            flush,
        )
    }

    /// [`Self::submit_bgra`] with what the lossless text refinement needs:
    /// `dims` is the frame size in pixels, and `changed` the tiles in which
    /// the frame differs from the one given before (see
    /// `crate::refine::diff_frames`; `None`: all of them). An empty grid is
    /// the same frame again (a flush re-submit). Same return contract.
    pub fn submit_bgra_tiles(
        &self,
        bgra: &[u8],
        stride: usize,
        dims: (u16, u16),
        changed: Option<&refine::TileGrid>,
        request_keyframe: bool,
        flush: bool,
    ) -> Result<bool> {
        self.submit_frame(
            FrameInput::Bgra {
                bgra,
                stride,
                tiles: Some(FrameTiles { dims, changed }),
            },
            request_keyframe,
            flush,
        )
    }

    /// [`Self::submit_bgra`] for a capture-owned full-range NV12 pixel buffer
    /// (`--capture-nv12`): VideoToolbox encodes it as-is, with no CPU colour
    /// conversion and no copy. Same return contract.
    /// --multi-monitor: submit one monitor's frame (`monitor` in the layout's
    /// order) to that monitor's surface. The primary monitor goes through the
    /// single-monitor path ([`submit_bgra`](Self::submit_bgra)); the others
    /// through [`submit_extra`](Self::submit_extra). Same return contract.
    pub fn submit_bgra_monitor(
        &self,
        monitor: usize,
        primary: usize,
        bgra: &[u8],
        stride: usize,
        request_keyframe: bool,
        flush: bool,
    ) -> Result<bool> {
        if monitor == primary {
            return self.submit_bgra(bgra, stride, request_keyframe, flush);
        }
        let extra = if monitor > primary {
            monitor - 1
        } else {
            monitor
        };
        self.submit_extra(extra, bgra, stride, request_keyframe)
    }

    /// Encode a frame for extra surface `index`. Before the primary monitor's
    /// first frame has set the surfaces up, reports "not ready".
    fn submit_extra(
        &self,
        index: usize,
        bgra: &[u8],
        stride: usize,
        request_keyframe: bool,
    ) -> Result<bool> {
        let mut guard = self.ctx.lock().unwrap();
        let Some(ctx) = guard.as_mut() else {
            return Ok(false);
        };
        if !ctx.is_ready || ctx.surface_id.is_none() {
            return Ok(false);
        }
        // Flow control shared with the primary (submit_frame), applied to this
        // monitor's frames too, since every monitor's frames load the link.
        // A manual resync drain: hold until the primary's drain finishes, so
        // every monitor resumes from its IDR together (keyframe_all armed it).
        if ctx.resync_drain_until.is_some() {
            return Ok(true);
        }
        let now = Instant::now();
        if self.adaptive_enabled
            && frame_drop_at_floor(
                ctx.adaptive_target_bps <= self.adaptive_floor_bps,
                ctx.adaptive_congested,
                now.duration_since(ctx.last_floor_fps_pass),
                self.adaptive_min_fps_interval,
            )
        {
            return Ok(true);
        }
        let lag_limit = ack_lag_limit(
            self.egfx_on_udp.load(Ordering::Relaxed),
            self.max_frame_lag,
            self.tcp_max_frame_lag,
            false,
        );
        let lagging = lag_limit > 0
            && ctx.egfx_acks_seen
            && !ctx.acks_suspended
            && ctx
                .last_shipped_frame_id
                .load(Ordering::Relaxed)
                .saturating_sub(ctx.last_acked_frame_id.load(Ordering::Relaxed))
                > lag_limit;
        let target_bps = ctx.adaptive_target_bps;
        let keyframe_frames = ctx.keyframe_frames_target;
        let Some(extra) = ctx.extras.get_mut(index) else {
            return Ok(false);
        };
        if extra.encoder.is_none() {
            let (w, h) = extra.dims;
            let bps = share_bps(target_bps, extra.share);
            let mut encoder = Encoder::new(w, h, self.fps, bps, self.keyframe_secs)?;
            let rx = encoder
                .take_receiver()
                .ok_or_else(|| anyhow!("EGFX: encoder receiver already taken"))?;
            extra.encoder = Some(encoder);
            extra.applied_bps = bps;
            extra.submitted.store(0, Ordering::Relaxed);
            extra.shipped.store(0, Ordering::Relaxed);
            let gfx = self.clone();
            let shipped = extra.shipped.clone();
            std::thread::Builder::new()
                .name("egfx-ship-extra".into())
                .spawn(move || gfx.ship_loop(rx, shipped, ShipTarget::Extra(index)))
                .map_err(|e| anyhow!("EGFX: failed to spawn ship thread: {e}"))?;
            info!(
                monitor_extra = index,
                w,
                h,
                bitrate_bps = bps,
                "EGFX encoder for an extra monitor initialized + ship thread started"
            );
        }
        if lagging {
            if now.duration_since(extra.last_throttle_ship) < UDP_THROTTLE_FLOOR {
                return Ok(true);
            }
            extra.last_throttle_ship = now;
        }
        // Drop-to-latest, per encoder, as for the primary.
        let outstanding = extra
            .submitted
            .load(Ordering::Relaxed)
            .saturating_sub(extra.shipped.load(Ordering::Relaxed));
        if outstanding >= u64::from(self.max_in_flight) {
            extra.need_keyframe = true;
            return Ok(true);
        }
        let force_keyframe = std::mem::replace(&mut extra.need_keyframe, false) || request_keyframe;
        let Some(encoder) = extra.encoder.as_mut() else {
            return Ok(true);
        };
        if keyframe_frames.is_some() && extra.applied_keyframe_frames != keyframe_frames {
            if let Some(frames) = keyframe_frames {
                encoder.set_keyframe_interval(frames);
            }
            extra.applied_keyframe_frames = keyframe_frames;
        }
        // Follow the link's adaptive target: this monitor's share of it.
        let bps = share_bps(target_bps, extra.share);
        if extra.applied_bps != bps {
            if let Err(e) = encoder.set_bitrate(bps) {
                trace!(error = ?e, bps, "extra monitor set_bitrate failed");
            }
            extra.applied_bps = bps;
        }
        encoder.encode_bgra(bgra, stride, force_keyframe)?;
        extra.submitted.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    pub fn submit_nv12(
        &self,
        pixel_buffer: &screencapturekit::cv::CVPixelBuffer,
        request_keyframe: bool,
        flush: bool,
    ) -> Result<bool> {
        self.submit_frame(FrameInput::Nv12(pixel_buffer), request_keyframe, flush)
    }

    fn submit_frame(
        &self,
        frame: FrameInput<'_>,
        request_keyframe: bool,
        flush: bool,
    ) -> Result<bool> {
        // Push pipeline: this (capture) thread only converts + submits to VT and
        // returns immediately; a dedicated ship thread (spawned in setup_locked)
        // pulls each encoded frame off VT's output channel and ships it the
        // instant it's ready. The capture thread never blocks on the encoder, so
        // it keeps pace with ScreenCaptureKit instead of falling behind under
        // heavy frames (which would queue stale frames → growing latency).
        // Blank-presentation recovery: when the detector fires inside the ctx
        // guard below, the action itself must run OUTSIDE it (the remap locks
        // `server_handle`, which is never taken while holding ctx — the ship/ack
        // lock-order invariant). The decision extracts what the action needs here.
        let mut blank_recovery: Option<(BlankAction, GfxServerHandle, u16, u16, u32)> = None;
        let force_keyframe = 'ctx_step: {
            let mut guard = self.ctx.lock().unwrap();
            let Some(ctx) = guard.as_mut() else {
                return Ok(false); // no active connection
            };
            if !ctx.is_ready {
                return Ok(false); // channel not negotiated yet (or non-EGFX client)
            }
            if !ctx.client_supports_avc && ctx.progressive_allowed {
                // Once confirmed we must stay on EGFX, even for an empty
                // diff, an invalid buffer, or a congested connection.
                let FrameInput::Bgra { bgra, stride, .. } = &frame else {
                    return Err(anyhow!("Progressive needs BGRA capture"));
                };
                let dims = self.desktop_size.get();
                if ctx.progressive.is_none() || ctx.dims != dims {
                    let sender = self
                        .sender
                        .lock()
                        .unwrap()
                        .clone()
                        .ok_or_else(|| anyhow!("EGFX: server-event sender not set"))?;
                    ctx.progressive = Some(progressive_output::Output::new(
                        dims,
                        self.bitrate_bps,
                        ctx.server_handle.clone(),
                        sender,
                    ));
                    ctx.dims = dims;
                    ctx.need_keyframe = true;
                }
                // Flush repeats are an AVC decoder workaround. Repaint on
                // resync/restore, but don't turn large changes into full frames.
                if !flush || ctx.need_keyframe {
                    ctx.progressive
                        .as_ref()
                        .unwrap()
                        .submit(bgra, *stride, ctx.need_keyframe)?;
                    ctx.need_keyframe = false;
                }
                return Ok(true);
            }
            // Lossless text refinement: the tiles this frame changed stay
            // marked until a frame is encoded, also when this one is dropped
            // below.
            if self.tracks_tiles(ctx) {
                let changed = match &frame {
                    FrameInput::Bgra { tiles: Some(t), .. } => t.changed,
                    _ => None,
                };
                ctx.refine.lock().unwrap().on_captured(changed);
            }
            // Arm the keyframe BEFORE the throttle check so a large change that
            // lands on a dropped frame still forces the IDR on the next encoded
            // frame (the change is still on screen by then).
            if request_keyframe {
                ctx.need_keyframe = true;
            }
            // Ack-driven IDR recovery (opt-in, EGFX-on-lossy only): if acks have
            // gone silent while we're actively shipping, infer a lost frame and arm
            // an IDR so the client recovers without waiting for the periodic
            // keyframe. Armed BEFORE the throttle so a dropped capture still carries
            // the IDR forward (need_keyframe persists across skips). No-op unless
            // both the env gate and the runtime lossy-tunnel gate hold → default
            // path unchanged.
            if self.recovery_enabled {
                let now = Instant::now();
                let since_ack = now.saturating_duration_since(ctx.last_ack_at);
                if should_force_recovery_idr(
                    now.saturating_duration_since(ctx.last_ship_at),
                    since_ack,
                    now.saturating_duration_since(ctx.last_recovery_at),
                    ctx.acks_suspended,
                    self.egfx_on_lossy.load(Ordering::Relaxed),
                    &self.recovery_params,
                ) {
                    ctx.keyframe_all();
                    ctx.last_recovery_at = now;
                    info!(
                        since_ack_ms = since_ack.as_millis() as u64,
                        "EGFX ack-stall on lossy tunnel — forcing recovery IDR"
                    );
                }
            }
            // EGFX-over-UDP → TCP watchdog (default on): the RELIABLE tunnel is
            // ordered, so it head-of-line-blocks under loss (finding #4). If acks go
            // fully silent while we're still actively shipping (the #89 trickle keeps
            // frames flowing even when lag is high), the tunnel is wedged and queued
            // frames will never arrive → the video freezes with no recovery until
            // reconnect. Route EGFX back to TCP (mstsc renders it post-Soft-Sync —
            // Spike A) + force an IDR (the last UDP frames never arrived, so the
            // client's reference is stale) + reset the lag baseline so the trickle
            // gate below doesn't drop the recovery IDR before the server flips
            // routing. One-way per connection (the `demigrated` latch). No-op unless
            // EGFX is on the reliable UDP tunnel → default path unchanged.
            if self.watchdog_enabled {
                let now = Instant::now();
                let on_udp = self.egfx_on_udp.load(Ordering::Relaxed);
                if on_udp && ctx.egfx_udp_since.is_none() {
                    ctx.egfx_udp_since = Some(now);
                }
                let since_ack = udp_watchdog_since_ack(now, ctx.last_ack_at, ctx.egfx_udp_since);
                if should_demigrate_to_tcp(
                    now.saturating_duration_since(ctx.last_ship_at),
                    since_ack,
                    ctx.acks_suspended,
                    on_udp,
                    self.egfx_on_lossy.load(Ordering::Relaxed),
                    ctx.demigrated,
                    self.watchdog_active_window,
                    self.watchdog_wedge_timeout,
                ) {
                    ctx.keyframe_all();
                    ctx.last_acked_frame_id.store(
                        ctx.last_shipped_frame_id.load(Ordering::Relaxed),
                        Ordering::Relaxed,
                    );
                    ctx.demigrated = true;
                    self.demigrate_request.store(true, Ordering::Relaxed);
                    warn!(
                        since_ack_ms = since_ack.as_millis() as u64,
                        "EGFX-over-UDP reliable tunnel wedged (acks silent while shipping) — \
                         de-migrating to TCP + forcing IDR (one-way for this session)"
                    );
                }
            }
            // Lazy one-time setup on the first ready frame (creates the encoder
            // and spawns the ship thread).
            if ctx.surface_id.is_none() || ctx.encoder.is_none() {
                self.setup_locked(ctx)?;
            }
            // Blank-presentation detector (the mstsc reconnect-blank): the client
            // is decoding + acking every frame (QoE reports flowing) but its
            // reported decode+render time has been zero on every single one — it
            // is compositing into a stale retained surface and never presenting
            // (pcap-proven signature, 2026-07-02). Pull the recovery lever for
            // this attempt: remap the output to a fresh surface, or (last
            // attempt) drop the connection so the client auto-reconnects.
            // Decision here (under ctx), action after the guard drops.
            // `qoe_reports` resets so a re-fire needs a fresh all-zero window.
            // With several monitors too (live 2026-11-25: mstsc reconnected
            // blank after a drop and nothing healed it), but only with the
            // connection-wide levers (reactivate, drop): the re-map acts on the
            // primary surface alone. QoE names a frame, not a surface, so a
            // blank client is one that presents none of them.
            if self.blank_recovery_enabled && ctx.surface_id.is_some() {
                // A GENUINELY-ESTABLISHED connection clears the reconnect-storm
                // guard: the consecutive-drop counter only tracks UNBROKEN runs
                // of blank-dropped connections (see `blank_drop_capped`).
                //
                // Gate on the ESTABLISHED bar (~5 s of sustained presentation),
                // NOT the low `min_render_reports` bar (3 frames). REVERSED
                // 2026-07-29 from the earlier "even a brief render breaks the
                // pattern, don't harmonize up" reasoning — a live restart-while-
                // connected repro disproved it: the client re-lands on its stale
                // retained surface (blank), the reactivation HALF-heals it (a
                // ~4-frame run) and then it relapses to black and is dropped,
                // forever. That 4-frame blip cleared `min_render_reports`, so it
                // reset the counter on EVERY cycle → the cap never tripped and
                // the drop→ARC-reconnect→blank→drop loop was infinite. A brief
                // blip is NOT "escaped the blank cycle"; only a connection that
                // SUSTAINS presentation (`established` — whether at connect or via
                // a reactivation that actually healed) has, so only that resets
                // the guard. A brief-present-then-drop now counts toward the cap,
                // which trips after `max_consecutive_drops` and ends the cycle.
                if storm_guard_should_reset(
                    ctx.qoe,
                    self.blank_params.established_render_reports,
                    self.consecutive_blank_drops.load(Ordering::Relaxed),
                ) {
                    self.consecutive_blank_drops.store(0, Ordering::Relaxed);
                    debug!("EGFX connection established — consecutive blank-drop counter reset");
                }
                // RTT gate (2026-07-05): on a slow link the EDR==0 signal is
                // unreliable (a rendering ZeroTier client reports zero), so the
                // evidence window scales with RTT and past `max_rtt_ms` the
                // drop lever is withheld entirely for this connection.
                let gate = blank_detector_gate(
                    ctx.render_times_unreliable,
                    ctx.link_rtt_ms,
                    self.blank_params.max_rtt_ms,
                );
                if !ctx.blank_gate_logged {
                    match gate {
                        None if ctx.render_times_unreliable => {
                            ctx.blank_gate_logged = true;
                            info!(
                                "blank recovery DISARMED for this connection — the client looks like \
                                 Windows App on Windows or iOS (newer EGFX capability sets, not on \
                                 macOS), which reports zero decode+render time while presenting, so \
                                 the zero-render-time signal can't tell a blank from a working session (#269)"
                            );
                        }
                        None => {
                            ctx.blank_gate_logged = true;
                            info!(
                                link_rtt_ms = ctx.link_rtt_ms,
                                max_rtt_ms = self.blank_params.max_rtt_ms,
                                "blank recovery DISARMED for this connection — link RTT too high for the \
                                 zero-render-time signal to be trustworthy (a slow rendering client reports \
                                 zero EDR; a false drop cycle is worse than an un-healed blank)"
                            );
                        }
                        Some(mult) if mult > 1.0 => {
                            ctx.blank_gate_logged = true;
                            info!(
                                link_rtt_ms = ctx.link_rtt_ms,
                                window_multiplier = mult,
                                "blank recovery evidence window scaled for link RTT"
                            );
                        }
                        Some(_) => {} // LAN — nothing to say, keep checking cheaply
                    }
                }
                let effective_params = gate.map(|m| {
                    let mut p = blank_params_scaled(&self.blank_params, m);
                    if !ctx.egfx_up_to_v10_6 {
                        // The lapse is for mstsc only; (0, 0) always holds.
                        p.lapse = (0, Duration::ZERO);
                    }
                    p
                });
                let now = Instant::now();
                let since_first_frame = ctx.blank_clock(now);
                // `gate == None` (disarmed: link too slow) skips detection but
                // never the frame path — this whole branch is decision-only.
                if effective_params.as_ref().is_some_and(|p| {
                    should_blank_recover(
                        ctx.qoe,
                        ctx.egfx_acks_seen,
                        ctx.acks_suspended,
                        since_first_frame,
                        now.saturating_duration_since(ctx.last_nonzero_qoe_at),
                        now.saturating_duration_since(ctx.last_blank_recovery_at),
                        ctx.blank_recovery_attempts,
                        // Real frame acks after the attempt = the client is
                        // alive and decoding our post-attempt IDR/flush frames
                        // (feeds the post-attempt heal-confirmation deadline).
                        ctx.last_ack_advance_at > ctx.last_blank_recovery_at,
                        post_attempt_zero_span(
                            &ctx.post_attempt_zero_at,
                            p.post_attempt_burst_zeros,
                            now,
                        ),
                        p,
                    )
                }) {
                    let attempt_no = ctx.blank_recovery_attempts + 1;
                    let action = if self.blank_params.reactivate {
                        // Experimental: first fire = bare core reactivation;
                        // later fires fall through to the drop.
                        if attempt_no == 1 {
                            BlankAction::Reactivate
                        } else {
                            BlankAction::Drop
                        }
                    } else {
                        blank_action(attempt_no, self.blank_params.max_attempts)
                    };
                    let action = if action == BlankAction::Remap && !ctx.extras.is_empty() {
                        BlankAction::Drop
                    } else {
                        action
                    };
                    let drops_so_far = self.consecutive_blank_drops.load(Ordering::Relaxed);
                    if action == BlankAction::Drop
                        && blank_drop_capped(drops_so_far, self.blank_params.max_consecutive_drops)
                    {
                        // Reconnect-storm guard: the last N connections ALL
                        // ended in a blank drop and none presented in between —
                        // another drop won't heal this client. Permanently
                        // disarm the detector for this connection (attempts =
                        // max stops `should_blank_recover` re-firing) and hand
                        // the user the known-reliable recovery instead of an
                        // endless reconnect loop.
                        ctx.blank_recovery_attempts = self.blank_params.max_attempts;
                        warn!(
                            consecutive_blank_drops = drops_so_far,
                            cap = self.blank_params.max_consecutive_drops,
                            "EGFX blank persisted across every auto-reconnect — giving up on \
                             automatic recovery for this client (it re-lands on its stale \
                             surface every time). Fully close and reopen the RDP client \
                             window to clear its surface cache."
                        );
                    } else {
                        ctx.blank_recovery_attempts += 1;
                        ctx.last_blank_recovery_at = now;
                        let evidence = ctx.qoe.zero_streak;
                        let presented_before = ctx.qoe.max_nonzero_streak;
                        let window_reports = ctx.qoe.reports_since_reset;
                        let window_zeros = ctx.qoe.zeros_since_reset;
                        let window_best_run = ctx.qoe.nonzero_max_since_reset;
                        ctx.qoe.reset_streaks();
                        // A new evidence window: the next attempt needs its
                        // own burst (see `post_attempt_burst_zeros`).
                        ctx.post_attempt_zero_at.clear();
                        let (w, h) = ctx.dims;
                        if action == BlankAction::Reactivate {
                            // The surface survives the core reactivation, so the
                            // first frame after it must be a fresh IDR (the
                            // client's reference is stale) — arm it now while we
                            // still hold ctx.
                            ctx.need_keyframe = true;
                        }
                        if action == BlankAction::Drop {
                            // Count the drop toward the storm guard now (arming
                            // time): the connection is ending either way.
                            self.consecutive_blank_drops
                                .store(drops_so_far.saturating_add(1), Ordering::Relaxed);
                        }
                        blank_recovery = Some((
                            action,
                            ctx.server_handle.clone(),
                            w,
                            h,
                            ctx.blank_recovery_attempts,
                        ));
                        warn!(
                            ?action,
                            attempt = ctx.blank_recovery_attempts,
                            max_attempts = self.blank_params.max_attempts,
                            qoe_reports_all_zero = evidence,
                            // >0 means this connection HAD presented and lapsed
                            // back to zero EDR — the post-reactivation relapse
                            // the streak-based disarm exists to catch.
                            longest_render_run_before = presented_before,
                            // The cumulative tallies over THIS evidence window
                            // (since connect, or since the previous attempt).
                            // reports==0 on an attempt ≥2 = the client went
                            // QoE-SILENT after the previous attempt; zeros <
                            // reports with a short best run = the interleaved
                            // phantom-nonzero pattern. Both starve the streak
                            // paths and are what the heal-confirmation
                            // deadline exists to catch.
                            window_reports,
                            window_zeros,
                            window_best_render_run = window_best_run,
                            "EGFX client is decoding but not presenting (QoE decode+render \
                             time zero across the whole window — the reconnect-blank) — \
                             running blank recovery"
                        );
                    }
                }
            }
            // A recovery action is armed. The action below drops this capture
            // anyway, so skip the drain and the throttles: their early returns
            // would lose the action, and `blank_recovery_attempts` already
            // counts it, so the detector would not fire it again. An armed
            // `need_keyframe` stays set for the next capture.
            if blank_recovery.is_some() {
                break 'ctx_step false;
            }
            // Manual-resync drain (the Ctrl+Alt+Shift+R hotkey): hold new
            // captures until the client's decoder has emptied, then let the
            // armed IDR through (see `resync_drain_step`). Dropping before
            // encode keeps the reference chain valid, and `need_keyframe`
            // persists across the drop. No-op unless the hotkey was pressed.
            {
                let now = Instant::now();
                let shipped = ctx.last_shipped_frame_id.load(Ordering::Relaxed);
                let acked = ctx.last_acked_frame_id.load(Ordering::Relaxed);
                match resync_drain_step(ctx.resync_drain_until, now, shipped, acked) {
                    ResyncDrain::Off => {}
                    ResyncDrain::Hold => return Ok(true),
                    ResyncDrain::Done => {
                        ctx.resync_drain_until = None;
                        info!(
                            unacked_frames = shipped.saturating_sub(acked),
                            "manual A/V resync: client decoder drained (or the cap ran out) — \
                             shipping the IDR"
                        );
                    }
                }
            }
            // P2b frame-rate floor: once the adaptive controller has cut the bitrate to
            // its floor AND the link is still congested, lowering quality can't help —
            // so shed FRAMES. Cap the effective fps (drop captures arriving within
            // `adaptive_min_fps_interval`), cutting packet load on BOTH transports — it's
            // the only fps lever on TCP, which has no UDP frame-ack backpressure gate.
            // Never zero: one capture per interval gets through so the client keeps
            // trailing frames to present/ack. The controller state read here was set by
            // the previous interval's adaptive_bitrate_step (runs after submit) — fine,
            // congestion persists for seconds. need_keyframe persists across the drop
            // (consumed below), so an armed IDR lands on the next let-through. Dropping
            // before encode keeps the H.264 reference chain valid. No-op unless
            // --adaptive-bitrate AND the controller is actually at the floor under
            // congestion → default path unchanged.
            if self.adaptive_enabled {
                let at_floor = ctx.adaptive_target_bps <= self.adaptive_floor_bps;
                let now = Instant::now();
                if frame_drop_at_floor(
                    at_floor,
                    ctx.adaptive_congested,
                    now.duration_since(ctx.last_floor_fps_pass),
                    self.adaptive_min_fps_interval,
                ) {
                    trace!(
                        "EGFX at bitrate floor + congested; dropping capture (frame-rate floor)"
                    );
                    return Ok(true);
                }
                if at_floor && ctx.adaptive_congested {
                    ctx.last_floor_fps_pass = now;
                    debug!("EGFX frame-rate floor active — capping fps (let a capture through)");
                }
            }
            // Drop-to-latest throttle: if too many frames are still in the
            // VT/ship pipeline, skip this capture entirely. This bounds latency
            // under load WITHOUT relying on frame acks (clients commonly suspend
            // them, which disables the EGFX ack-based backpressure). Skipping a
            // capture before encode doesn't break the reference chain — the next
            // encoded frame is a valid P-frame against the last encoded one — and
            // an armed `need_keyframe` persists across the skip.
            let outstanding = ctx
                .submitted
                .load(Ordering::Relaxed)
                .saturating_sub(ctx.shipped.load(Ordering::Relaxed));
            if outstanding >= u64::from(self.max_in_flight) {
                trace!(
                    outstanding,
                    "EGFX pipeline full; dropping capture to latest"
                );
                return Ok(true); // still the active path; just dropped this frame
            }
            // EGFX-on-UDP frame-ack backpressure: on the UDP tunnel there's no
            // socket backpressure to pace us to the client (unlike TCP), so without
            // this the server floods frames and the client's DECODE queue runs away
            // → frozen video while audio (on TCP) keeps playing. When the client's
            // decode backlog (shipped − decoded, from FrameAcknowledge) exceeds the
            // threshold, drop this capture so the client catches up — video degrades
            // to choppy-but-live instead of freezing. Always on for the UDP tunnel;
            // on TCP only with --h264-max-unacked-frames (default off, so the TCP
            // push path stays byte-identical). TCP's socket backpressure doesn't
            // help when the network is fine but the client's own decode/present
            // loop runs at about the rate we send: every burst then leaves a
            // backlog that drains at the small rate difference, which measured as
            // 200–600 ms of lag for 10–20 s at a time (Windows App, 3456×2168).
            // Flush re-submits are exempt on TCP (see `ack_lag_limit`).
            // Gated to acks actually flowing (a suspended-ack client falls back to
            // the submitted−shipped throttle above), and to having seen ≥1 ack (no
            // cold-start false drop). Dropping before encode keeps the H.264
            // reference chain valid.
            let lag_limit = ack_lag_limit(
                self.egfx_on_udp.load(Ordering::Relaxed),
                self.max_frame_lag,
                self.tcp_max_frame_lag,
                flush,
            );
            if lag_limit > 0 && ctx.egfx_acks_seen && !ctx.acks_suspended {
                let lag = ctx
                    .last_shipped_frame_id
                    .load(Ordering::Relaxed)
                    .saturating_sub(ctx.last_acked_frame_id.load(Ordering::Relaxed));
                if lag > lag_limit {
                    // Client is behind. Drop MOST captures so it catches up — but
                    // keep a low-rate trickle, never zero: mstsc only presents (and
                    // thus frame-acks) an H.264 frame once a couple more arrive
                    // behind it, so dropping to zero means it never acks the
                    // in-flight frames, `lag` never falls back under the threshold,
                    // and the video freezes PERMANENTLY (recovers only on
                    // reconnect). The trickle keeps trailing frames flowing so the
                    // presentation buffer drains and the window reopens. Dropping
                    // before encode keeps the H.264 reference chain valid (the
                    // encoder never sees the dropped frames, so the next encoded
                    // frame is a valid P-frame from the client's last reference).
                    let now = Instant::now();
                    if now.duration_since(ctx.last_throttle_ship) < UDP_THROTTLE_FLOOR {
                        trace!(
                            lag,
                            "EGFX client ack lag high; dropping capture (trickle floor)"
                        );
                        return Ok(true);
                    }
                    ctx.last_throttle_ship = now;
                    trace!(
                        lag,
                        "EGFX client ack lag high; letting a trickle frame through to drain client buffer"
                    );
                    // fall through: ship this one to keep the client presenting/acking
                }
            }
            std::mem::replace(&mut ctx.need_keyframe, false)
        };

        // Run the armed recovery action now that ctx is released (lock order).
        // This capture is dropped either way: a remap re-arms `need_keyframe`,
        // so the NEXT capture ships as the IDR into the fresh surface, cleanly
        // ordered after the queued CreateSurface/Map PDUs; a drop needs no frame
        // at all (the connection is ending).
        if let Some((action, server_handle, width, height, attempt)) = blank_recovery {
            let result = match action {
                BlankAction::Remap => self.perform_blank_remap(&server_handle, width, height),
                BlankAction::Drop => self.perform_blank_drop(),
                // The session's desktop, not the surface: with several
                // monitors the surface is one monitor, and reactivating at its
                // size told mstsc the desktop was that monitor (live 2026-11-25).
                BlankAction::Reactivate => {
                    let (w, h) = self.desktop_size.get();
                    self.perform_blank_reactivate(w, h)
                }
            };
            if let Err(e) = result {
                warn!(error = ?e, ?action, attempt, "EGFX blank recovery failed");
            }
            return Ok(true);
        }

        // A refinement frame still being compressed goes out first, as it is:
        // its tiles show the frame before this one.
        if self.lossless_text {
            self.flush_refine_job();
        }

        // Submit to VideoToolbox (async). The ship thread delivers + ships the
        // output; we just count the submission for the drop-to-latest throttle.
        {
            let mut guard = self.ctx.lock().unwrap();
            let Some(ctx) = guard.as_mut() else {
                return Ok(true);
            };
            // Congestion-responsive control (P1 bitrate + P2a IDR backoff): compute
            // the adjustments (mutates ctx adaptive state, may set need_keyframe)
            // BEFORE borrowing the encoder, then apply them live. No-op unless
            // adaptive is enabled AND EGFX is on a UDP tunnel.
            let adaptive = self.adaptive_bitrate_step(ctx);
            let primary_share = ctx.primary_share;
            let Some(encoder) = ctx.encoder.as_mut() else {
                return Ok(true);
            };
            if let Some(bps) = adaptive.bitrate_bps {
                let bps = share_bps(bps, primary_share);
                if let Err(e) = encoder.set_bitrate(bps) {
                    trace!(error = ?e, bps, "adaptive set_bitrate failed");
                }
            }
            if let Some(frames) = adaptive.keyframe_frames {
                encoder.set_keyframe_interval(frames);
                ctx.keyframe_frames_target = Some(frames);
            }
            // Lossless text refinement: the frame updates only the changed
            // tiles and those still shown from H.264 (see `crate::refine`). A
            // forced keyframe, a frame of another size than the surface, an
            // NV12 frame and a frame on the lossy UDP tunnel repaint the whole
            // surface. A frame that changes nothing on the client is not
            // encoded (the client already shows it).
            let regions = if self.lossless_text && ctx.client_supports_avc && ctx.extras.is_empty()
            {
                let tiles = match &frame {
                    FrameInput::Bgra { tiles, .. } => *tiles,
                    FrameInput::Nv12(_) => None,
                };
                let surface_dims = ctx.dims;
                let whole = force_keyframe
                    || self.egfx_on_lossy.load(Ordering::Relaxed)
                    || tiles.is_none_or(|t| t.dims != surface_dims);
                let mut r = ctx.refine.lock().unwrap();
                match r.regions(whole) {
                    Some(regions) => Some(regions),
                    None => {
                        r.on_unchanged();
                        trace!("EGFX frame changes no tile; not encoded");
                        return Ok(true);
                    }
                }
            } else {
                None
            };
            let pts = encoder.next_pts();
            match frame {
                FrameInput::Bgra { bgra, stride, .. } => {
                    encoder.encode_bgra(bgra, stride, force_keyframe)?
                }
                FrameInput::Nv12(pb) => encoder.encode_pixel_buffer(pb, force_keyframe)?,
            }
            if let Some(regions) = regions {
                ctx.refine.lock().unwrap().on_encoded(pts, regions);
            }
            ctx.submitted.fetch_add(1, Ordering::Relaxed);
        }
        Ok(true)
    }

    /// When the capture loop should call [`Self::refine_step`] (None: no
    /// refinement to do). While encoded frames are still on their way, the
    /// loop checks every `poll` (their shipping sets the quiet time). Nothing
    /// is due on the lossy UDP tunnel: the pending tiles wait there.
    pub fn refine_due(&self, poll: Duration) -> Option<Instant> {
        if !self.lossless_text || self.egfx_on_lossy.load(Ordering::Relaxed) {
            return None;
        }
        let guard = self.ctx.lock().unwrap();
        let ctx = guard
            .as_ref()
            .filter(|c| c.is_ready && self.tracks_tiles(c))?;
        let due = ctx.refine.lock().unwrap().due();
        let in_pipeline =
            ctx.submitted.load(Ordering::Relaxed) > ctx.shipped.load(Ordering::Relaxed);
        match (due, in_pipeline) {
            (Some(d), _) => Some(d),
            (None, true) => Some(Instant::now() + poll),
            (None, false) => None,
        }
    }

    /// The screen is quiet: send the tiles that the client shows from H.264
    /// and that have few colors (text, UI) again with ClearCodec (lossless).
    ///
    /// `frame` is the last frame given to `submit_bgra_tiles` (`dims` pixels,
    /// `stride` bytes per row); it is used only when that frame was encoded,
    /// so it is the picture the client has. The tiles go in chunks of about
    /// `refine::REFINE_CHUNK_BYTES`, one at a time (the next after the client
    /// acknowledged the last one), so that a new H.264 frame waits behind one
    /// chunk at most. ZGFX compression of the chunk runs on a blocking thread.
    pub fn refine_step(&self, frame: &[u8], stride: usize, dims: (u16, u16), color_share: usize) {
        if !self.lossless_text || self.egfx_on_lossy.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let Some((
            refine,
            handle,
            surface_id,
            ready,
            pipeline_empty,
            h264_in_flight,
            epoch,
            acks_suspended,
        )) = ({
            let guard = self.ctx.lock().unwrap();
            guard
                .as_ref()
                .filter(|ctx| self.tracks_tiles(ctx))
                .map(|ctx| {
                    let ready = ctx.is_ready && ctx.encoder.is_some() && ctx.dims == dims;
                    // `>=`: frames of a replaced encoder can still count as
                    // shipped after the counters were reset.
                    let pipeline_empty = ctx.shipped.load(Ordering::Relaxed)
                        >= ctx.submitted.load(Ordering::Relaxed);
                    // H.264 frames sent and not acknowledged (refinement
                    // frames are in neither id), 0 when the client does not
                    // acknowledge.
                    let h264_in_flight = if ctx.egfx_acks_seen && !ctx.acks_suspended {
                        let lag = ctx
                            .last_shipped_frame_id
                            .load(Ordering::Relaxed)
                            .saturating_sub(ctx.last_acked_frame_id.load(Ordering::Relaxed));
                        u32::try_from(lag).unwrap_or(u32::MAX)
                    } else {
                        0
                    };
                    (
                        ctx.refine.clone(),
                        ctx.server_handle.clone(),
                        ctx.surface_id,
                        ready,
                        pipeline_empty,
                        h264_in_flight,
                        ctx.epoch,
                        ctx.acks_suspended,
                    )
                })
        })
        else {
            return;
        };
        let Some(surface_id) = surface_id.filter(|_| ready) else {
            refine.lock().unwrap().give_up();
            return;
        };
        if self.refine_job.lock().unwrap().is_some() {
            // The last chunk is not sent yet.
            refine.lock().unwrap().poll_later(now);
            return;
        }
        let (mut pending, first_seq, tag) = {
            let mut r = refine.lock().unwrap();
            if r.due().is_none_or(|d| d > now) {
                return;
            }
            if acks_suspended {
                // The client suspended acknowledgements: none comes for the
                // last chunk, so do not wait for it (1 s per chunk otherwise).
                r.on_ack(0, true);
            }
            match r.gate(true, pipeline_empty, h264_in_flight, now) {
                RefineGate::Go => {}
                RefineGate::Wait => {
                    r.poll_later(now);
                    return;
                }
                RefineGate::Idle => return,
                RefineGate::GiveUp => {
                    r.give_up();
                    return;
                }
            }
            let need = stride * usize::from(dims.1).saturating_sub(1) + usize::from(dims.0) * 4;
            if frame.len() < need || stride < usize::from(dims.0) * 4 {
                r.give_up();
                return;
            }
            (r.take_pending(), r.next_seq(), r.job_tag(surface_id))
        };
        // ClearCodec encoding takes some milliseconds: outside the lock (the
        // frame-ack handler takes it).
        let chunk = refine::take_refine_chunk(&mut pending, frame, stride, color_share);
        refine
            .lock()
            .unwrap()
            .return_pending(&pending, Instant::now());
        let encode_ms = now.elapsed().as_secs_f64() * 1000.0;
        if chunk.tiles.is_empty() {
            trace!(
                tiles = chunk.total,
                "Refine: no text-like tile in this chunk"
            );
            return;
        }
        let mut tiles = chunk.tiles;
        refine::stamp_clear_seq(&mut tiles, first_seq);
        let count = tiles.len();
        let bytes: usize = tiles.iter().map(|(_, d)| d.len()).sum();
        let payload: Vec<MixedTilePayload> = tiles
            .into_iter()
            .map(|(r, bitmap_data)| MixedTilePayload::ClearCodec {
                destination: ExclusiveRectangle {
                    left: r.x,
                    top: r.y,
                    right: r.x + r.w,
                    bottom: r.y + r.h,
                },
                bitmap_data,
            })
            .collect();
        // Queue the frame in the pipeline and take its PDUs out: from here it
        // goes out (compressed or as it is) before the next H.264 frame.
        let taken = {
            let mut server = handle.lock().unwrap();
            let ts_ms =
                u32::try_from(epoch.elapsed().as_millis() % u128::from(u32::MAX)).unwrap_or(0);
            // No channel: nothing is queued.
            let channel_id = server.channel_id();
            let frame_id =
                channel_id.and_then(|_| server.send_mixed_frame(surface_id, payload, ts_ms));
            match (channel_id, frame_id) {
                (Some(channel_id), Some(frame_id)) => server
                    .drain_output()
                    .iter()
                    .map(|m| {
                        let mut out = vec![0u8; m.size()];
                        m.encode(&mut ironrdp_pdu::WriteCursor::new(&mut out))
                            .map(|()| (out, m.name()))
                    })
                    .collect::<Result<Vec<(Vec<u8>, &'static str)>, _>>()
                    .map_err(|e| warn!(error = %e, "Refine: PDU encode failed"))
                    .ok()
                    .map(|pdus| (channel_id, frame_id, pdus)),
                _ => None,
            }
        };
        // A frame not taken is never sent: the ClearCodec sequence does not
        // count it.
        let Some((channel_id, frame_id, pdus)) = taken else {
            debug!("Refine: the pipeline did not take the frame");
            refine.lock().unwrap().give_up();
            return;
        };
        refine
            .lock()
            .unwrap()
            .on_chunk_queued(frame_id, Instant::now());
        debug!(
            frame_id,
            tiles = chunk.total,
            lossless = chunk.picked,
            rects = count,
            bytes,
            encode_ms = format!("{encode_ms:.1}"),
            "Refine: frame taken, compressing"
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let pdus = Arc::new(pdus);
        *self.refine_job.lock().unwrap() = Some(RefineJob {
            handle: handle.clone(),
            channel_id,
            pdus: pdus.clone(),
            frame_id,
            bytes,
            tiles: (chunk.total, chunk.picked),
            cancel: cancel.clone(),
            started: Instant::now(),
            tag,
            first_seq,
            count,
        });
        // ZGFX takes 10-30 ms per chunk: off the capture loop, so that a new
        // frame does not wait for it.
        let gfx = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::with_capacity(pdus.len());
            for (wrapped, name) in pdus.iter() {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let bytes = refine::compress_wrapped(wrapped).unwrap_or_else(|e| {
                    warn!(error = %e, "Refine: PDU not compressed");
                    wrapped.clone()
                });
                out.push((bytes, *name));
            }
            let mut slot = gfx.refine_job.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|j| j.frame_id == frame_id && Arc::ptr_eq(&j.handle, &handle))
            {
                let job = slot.take().expect("checked");
                // Held while sending: `submit_frame` cannot send a frame
                // before it.
                gfx.send_refine_job(&job, Some(out));
            }
        });
    }

    /// Send the refinement frame now, uncompressed, if its compression is not
    /// done (called before a new frame is encoded).
    fn flush_refine_job(&self) {
        let mut slot = self.refine_job.lock().unwrap();
        if let Some(job) = slot.take() {
            job.cancel.store(true, Ordering::Relaxed);
            self.send_refine_job(&job, None);
        }
    }

    /// Send a refinement frame: `compressed` PDUs if given, else as it is. A
    /// frame of an older connection, of a surface reset since it was taken,
    /// or of a channel that closed after it was taken, is dropped. The caller
    /// holds `refine_job`.
    fn send_refine_job(&self, job: &RefineJob, compressed: Option<Vec<(Vec<u8>, &'static str)>>) {
        let current = self.ctx.lock().unwrap().as_ref().map(|c| {
            let tag = c
                .surface_id
                .map(|sid| c.refine.lock().unwrap().job_tag(sid));
            (c.server_handle.clone(), tag, c.refine.clone())
        });
        let Some((handle, tag, refine)) = current else {
            return;
        };
        if !Arc::ptr_eq(&handle, &job.handle) {
            debug!(
                frame_id = job.frame_id,
                "Refine: frame of an older connection dropped"
            );
            return;
        }
        if tag != Some(job.tag) {
            debug!(
                frame_id = job.frame_id,
                "Refine: the surface was reset since the frame was taken, frame dropped"
            );
            return;
        }
        // Held until the PDUs are queued: the channel cannot close in between.
        let server = job.handle.lock().unwrap();
        if !server.is_ready() || server.channel_id() != Some(job.channel_id) {
            debug!(
                frame_id = job.frame_id,
                "Refine: EGFX channel closed, frame dropped"
            );
            return;
        }
        let was_compressed = compressed.is_some();
        let pdus = compressed.unwrap_or_else(|| job.pdus.as_ref().clone());
        let wire: usize = pdus.iter().map(|(b, _)| b.len()).sum();
        let msgs: Vec<ironrdp_dvc::DvcMessage> = pdus
            .into_iter()
            .map(|(bytes, name)| Box::new(ZgfxMessage { bytes, name }) as ironrdp_dvc::DvcMessage)
            .collect();
        let sent = encode_dvc_messages(job.channel_id, msgs, ChannelFlags::SHOW_PROTOCOL)
            .map_err(|e| anyhow!("encode_dvc_messages failed: {e}"))
            .and_then(|messages| {
                let sender = self
                    .sender
                    .lock()
                    .unwrap()
                    .clone()
                    .ok_or_else(|| anyhow!("server-event sender not set"))?;
                sender
                    .send(ServerEvent::Egfx(EgfxServerMessage::SendMessages {
                        messages,
                    }))
                    .map_err(|_| anyhow!("ServerEvent send failed"))
            });
        drop(server);
        if sent.is_ok() {
            refine
                .lock()
                .unwrap()
                .on_chunk_sent(job.first_seq, job.count);
        }
        match sent {
            Ok(()) => debug!(
                frame_id = job.frame_id,
                tiles = job.tiles.0,
                lossless = job.tiles.1,
                bytes = job.bytes,
                wire,
                compressed = was_compressed,
                wait_ms = format!("{:.1}", job.started.elapsed().as_secs_f64() * 1000.0),
                "Refine: sent lossless tiles"
            ),
            Err(e) => warn!(error = ?e, "Refine: frame not sent"),
        }
    }

    /// Congestion-responsive controller (P1 bitrate AIMD + P2a IDR backoff). Called
    /// once per capture from `submit_bgra` while holding the ctx lock; rate-limited to
    /// one step per `adaptive_interval`. Detects congestion from the client's frame-ack
    /// lag (fast, leads the watchdog) and the shared retransmit counter (late), and
    /// per interval:
    /// - **bitrate:** multiplicative-decrease toward `adaptive_floor_bps` on any loss,
    ///   else additive-increase toward the `bitrate_bps` ceiling;
    /// - **IDR backoff:** stretch the periodic keyframe interval (suppress the
    ///   periodic IDR) when congestion starts, restore it + force one recovery IDR
    ///   when the link is fully recovered (clean + back at the ceiling).
    ///
    /// Returns the encoder adjustments to apply this frame; may also set
    /// `ctx.need_keyframe`. A no-op (`AdaptiveActions::default()`) unless
    /// `--adaptive-bitrate` is set — so with the feature off the path stays
    /// byte-identical. With it on, the bitrate AIMD runs on BOTH transports (P3): the
    /// `shipped − acked` ack-lag signal works on TCP too (FrameAcknowledge flows
    /// there and the unbounded ship channel lets `shipped` advance, so the lag
    /// reflects the real backlog). IDR backoff stays UDP-only — on TCP the periodic
    /// keyframe is cheap insurance and not worth the false-suppress risk.
    fn adaptive_bitrate_step(&self, ctx: &mut ConnectionContext) -> AdaptiveActions {
        let mut actions = AdaptiveActions::default();
        if !self.adaptive_enabled {
            return actions;
        }
        let on_udp = self.egfx_on_udp.load(Ordering::Relaxed);
        let ceiling = self.bitrate_bps.max(1);
        let now = Instant::now();
        // Cold-start guard: arm the warmup window the first time acks flow, then
        // ignore the ack-lag signal until it elapses (the connect-time startup
        // backlog spikes ack_lag but isn't congestion). Retransmit signal stays on.
        if ctx.egfx_acks_seen && ctx.adaptive_warmup_until.is_none() {
            ctx.adaptive_warmup_until = Some(now + ADAPTIVE_WARMUP);
        }
        let in_warmup = ctx.adaptive_warmup_until.is_some_and(|t| now < t);
        // Transport edge: EGFX moved UDP→TCP (watchdog de-migrate). Snap the bitrate
        // back to the full ceiling + restore the normal keyframe once — TCP handles
        // far more than the UDP floor and never HOL-freezes (it just slows), so we
        // want instant recovery, not a slow AIMD climb from the floor. The TCP
        // controller below then manages from the ceiling. Skip one control interval
        // afterward (reset adaptive_last_control) so the post-de-migrate IDR's
        // transient ack-lag spike doesn't immediately re-trigger a back-off.
        if ctx.adaptive_on_udp && !on_udp {
            if ctx.adaptive_target_bps < ceiling {
                ctx.adaptive_target_bps = ceiling;
                actions.bitrate_bps = Some(ceiling);
            }
            if ctx.idr_backed_off {
                ctx.idr_backed_off = false;
                actions.keyframe_frames = Some(self.normal_keyframe_frames);
            }
            if actions.bitrate_bps.is_some() || actions.keyframe_frames.is_some() {
                ctx.adaptive_last_control = now;
                info!(
                    ceiling_bps = ceiling,
                    "EGFX left the UDP tunnel — restoring full bitrate + normal keyframe for the TCP path"
                );
            }
            // Stale UDP-side smoothing state doesn't apply to the fresh TCP path.
            ctx.adaptive_delay_ewma = 0.0;
            ctx.adaptive_delay_samples.clear();
            ctx.adaptive_last_decrease_at = None;
            ctx.adaptive_congestion_bps = None;
            ctx.adaptive_in_decrease_episode = false;
            ctx.adaptive_congested = false;
        }
        ctx.adaptive_on_udp = on_udp;

        if now.duration_since(ctx.adaptive_last_control) < self.adaptive_interval {
            return actions;
        }
        ctx.adaptive_last_control = now;
        let cur = self.congestion_retransmits.load(Ordering::Relaxed);
        let retransmit_delta = cur.saturating_sub(ctx.adaptive_last_retransmits);
        ctx.adaptive_last_retransmits = cur;
        // Apply the per-interval retransmit tolerance: a wireless link retransmits
        // continuously at a low rate, so only loss *above* the tolerance counts as
        // congestion. Without this, any single retransmit forced a multiplicative
        // decrease while an increase needed a zero-retransmit interval (rare on WiFi)
        // → the bitrate ratcheted down with no recovery.
        let retransmit_lossy =
            retransmit_is_lossy(on_udp, retransmit_delta, self.adaptive_retx_tolerance);
        // Congestion signal: STANDING QUEUE DELAY in ms — the latest frame's
        // ship→ack round trip minus the windowed-minimum RTT (sampled in
        // `on_frame_ack`; see `ConnectionContext::queue_delay_ms`). Time-based,
        // NOT frame-count: the old shipped−acked lag conflated RTT with
        // congestion (frames-in-flight = RTT × fps, so a clean 240 ms VPN link
        // at 60 fps sat permanently over the frame threshold → the controller
        // crater-climb oscillated between floor and ceiling; diagnosed live
        // under a shaped 240 ms/2 Mbit link 2026-07-04). Queue delay is ~0 on a
        // clean link at ANY RTT/fps and rises only when the pipe actually backs
        // up. It rises the moment the client stops acking (each interval's
        // sample keeps growing), so it keeps the fast pre-watchdog property on
        // UDP too. Raw samples are spiky → EWMA + hysteresis + the 3-zone hold,
        // unchanged. Exit at half the entry threshold.
        let ack_lag = ctx
            .last_shipped_frame_id
            .load(Ordering::Relaxed)
            .saturating_sub(ctx.last_acked_frame_id.load(Ordering::Relaxed));
        let acks_usable = ctx.egfx_acks_seen && !ctx.acks_suspended && !in_warmup;
        // No-ack fallback: a TOTALLY choked pipe delivers so few frames that
        // acks stop — or never start — entirely. No RTT samples means the
        // sampled delay freezes (or stays) at 0 and the controller would read a
        // drowning link as clean (observed live on a shaped 500 Kbit pipe:
        // ack lag grew into the thousands, sampled delay pinned 0.0, ZERO acks
        // the whole session). While frames are outstanding and we're actively
        // shipping, the time since the last REAL ack (or since connect, if
        // there's never been one) is a lower bound on the standing delay; on a
        // healthy link it's just the tiny inter-ack gap.
        let outstanding = ack_lag > 0;
        let actively_shipping =
            now.saturating_duration_since(ctx.last_ship_at) < Duration::from_secs(1);
        let sample_ms = effective_queue_delay(
            ctx.queue_delay_ms,
            now.saturating_duration_since(ctx.last_ack_advance_at)
                .as_secs_f64()
                * 1000.0,
            outstanding,
            actively_shipping,
        );
        // Distress makes the signal usable even when acks aren't: shipping into
        // outstanding frames past the connect grace with acks silent (never
        // seen, or suspended mid-flood) IS the choked-pipe signature —
        // `acks_usable` alone would blind the controller exactly then. mstsc's
        // minimize suspend doesn't land here: SuppressOutput gates capture, so
        // `actively_shipping` goes false. (A client that simply never sends
        // FrameAcknowledge converges to the floor bitrate under this rule —
        // with no feedback at all, conservatism beats flooding.)
        let distress = no_ack_distress(
            outstanding,
            actively_shipping,
            in_warmup,
            ctx.first_ship_at.map(|t| now.saturating_duration_since(t)),
        );
        let signal_usable = acks_usable || distress;
        // Only fold real samples into the EWMA — during warmup (and idle
        // no-ack periods) the delay is startup backlog / silence, not
        // congestion, and must not pre-load the average.
        if signal_usable {
            ctx.adaptive_delay_ewma = self.adaptive_ewma_alpha * sample_ms
                + (1.0 - self.adaptive_ewma_alpha) * ctx.adaptive_delay_ewma;
            if ctx.adaptive_delay_samples.len() >= 2 * DELAY_TREND_WINDOW {
                ctx.adaptive_delay_samples.pop_front();
            }
            ctx.adaptive_delay_samples.push_back(sample_ms);
        }
        let trend = startup_trend(
            delay_trend(&ctx.adaptive_delay_samples, self.adaptive_queue_rise_ms),
            ctx.link_rtt_ms,
            self.adaptive_seed_rtt_ms,
        );
        // Per-interval visibility even when the target doesn't change (the
        // adjusted-line below only logs on a change; Hold periods were opaque).
        trace!(
            queue_ms = sample_ms,
            ewma_queue_ms = ctx.adaptive_delay_ewma,
            ack_lag,
            acks_usable,
            distress,
            ?trend,
            target_bps = ctx.adaptive_target_bps,
            "EGFX adaptive controller interval"
        );
        let high = self.adaptive_queue_high_ms;
        let ceiling_ms = self.adaptive_queue_ceiling_ms;
        let congested = congested_hysteresis(
            ctx.adaptive_delay_ewma,
            high,
            high * 0.5, // exit threshold (hysteresis low mark)
            ceiling_ms,
            trend,
            retransmit_lossy,
            signal_usable,
            ctx.adaptive_congested,
        );
        ctx.adaptive_congested = congested;
        // 3-zone action: decrease above the high mark, hold while the EWMA decays
        // through the band (so a single spike doesn't crater the bitrate), increase
        // once cleared. aimd_bitrate does the decrease/increase math (1 = decrease,
        // 0 = increase); Hold leaves the target untouched.
        let action = rate_action(
            ctx.adaptive_delay_ewma,
            high,
            ceiling_ms,
            trend,
            retransmit_lossy,
            signal_usable,
            congested,
        );
        // Let each trend-driven cut take effect before the next (see
        // `TREND_DECREASE_SPACING`): hold instead.
        let action = if action == RateAction::Decrease
            && hold_trend_decrease(
                retransmit_lossy,
                ctx.adaptive_delay_ewma,
                ceiling_ms,
                trend,
                ctx.adaptive_last_decrease_at
                    .map(|t| now.saturating_duration_since(t)),
                TREND_DECREASE_SPACING,
            ) {
            RateAction::Hold
        } else {
            action
        };
        let new_target = match action {
            RateAction::Hold => ctx.adaptive_target_bps,
            RateAction::Decrease => {
                note_decrease(
                    &mut ctx.adaptive_in_decrease_episode,
                    &mut ctx.adaptive_congestion_bps,
                    ctx.adaptive_target_bps,
                );
                ctx.adaptive_last_decrease_at = Some(now);
                aimd_bitrate(
                    ctx.adaptive_target_bps,
                    1,
                    self.adaptive_floor_bps,
                    ceiling,
                    self.adaptive_increase_bps,
                    self.adaptive_decrease,
                )
            }
            RateAction::Increase => {
                ctx.adaptive_in_decrease_episode = false;
                aimd_bitrate(
                    ctx.adaptive_target_bps,
                    0,
                    self.adaptive_floor_bps,
                    ceiling,
                    increase_step(
                        ctx.adaptive_target_bps,
                        ctx.adaptive_congestion_bps,
                        self.adaptive_increase_bps,
                    ),
                    self.adaptive_decrease,
                )
            }
        };
        if new_target != ctx.adaptive_target_bps {
            let prev = ctx.adaptive_target_bps;
            ctx.adaptive_target_bps = new_target;
            debug!(
                transport = if on_udp { "udp" } else { "tcp" },
                queue_ms = sample_ms,
                ewma_queue_ms = ctx.adaptive_delay_ewma,
                ack_lag,
                retransmit_delta,
                ?trend,
                ?action,
                prev_bps = prev,
                new_bps = new_target,
                "EGFX adaptive bitrate adjusted"
            );
            actions.bitrate_bps = Some(new_target);
        }
        // P2a IDR backoff: don't inject a big periodic keyframe into a congested
        // pipe. BOTH transports since the queue-delay signal landed: `congested`
        // now means a genuinely backed-up link (not high RTT misread), and on a
        // thin pipe the periodic IDR is the single biggest queue spike we inject
        // (an IDR can be seconds of link time at floor bitrate) — on TCP it
        // doesn't HOL-freeze but it stalls everything behind it just the same.
        // The reliability argument is identical on both transports: no
        // loss-corruption to heal, so the periodic IDR is only decode-glitch
        // insurance, deferrable until the link clears (Restore then forces one
        // clean recovery IDR). (Originally UDP-only because the frame-count
        // signal false-positived on TCP; that calculus changed with the signal.)
        match idr_backoff_decision(congested, new_target, ceiling, ctx.idr_backed_off) {
            IdrBackoff::Stretch => {
                ctx.idr_backed_off = true;
                actions.keyframe_frames = Some(self.stretched_keyframe_frames);
                // info (not debug): fires at most once per congestion episode,
                // with what tripped it, so an episode explains itself in a
                // default log (the per-interval values are trace-only).
                info!(
                    transport = if on_udp { "udp" } else { "tcp" },
                    queue_ms = sample_ms.round(),
                    ewma_queue_ms = ctx.adaptive_delay_ewma.round(),
                    ?trend,
                    ack_lag,
                    acks_usable,
                    distress,
                    retransmit_delta,
                    retransmit_lossy,
                    target_bps = new_target,
                    "EGFX IDR backoff: suppressing periodic keyframe under congestion"
                );
            }
            IdrBackoff::Restore => {
                ctx.idr_backed_off = false;
                actions.keyframe_frames = Some(self.normal_keyframe_frames);
                ctx.keyframe_all(); // one clean recovery IDR now the link is clear
                info!(
                    "EGFX IDR backoff: link recovered — restoring periodic keyframe + forcing recovery IDR"
                );
            }
            IdrBackoff::Hold => {}
        }
        // stats: publish the live per-interval values (no-op unless --stats-endpoint).
        // Runs ~once per adaptive_interval, not per frame. No fps cap is computed
        // here (the P2b floor lives elsewhere), so report the configured fps.
        if let Some(s) = crate::stats::global() {
            s.bitrate_bps
                .store(ctx.adaptive_target_bps, Ordering::Relaxed);
            s.queue_delay_ms
                .store(sample_ms.round() as u32, Ordering::Relaxed);
            s.rtt_ms
                .store(self.link_rtt_ms.load(Ordering::Relaxed), Ordering::Relaxed);
            s.fps.store(self.fps, Ordering::Relaxed);
        }
        actions
    }

    /// Ship loop for the push pipeline: owns VideoToolbox's output receiver and
    /// ships each encoded frame the instant it arrives, fully decoupled from the
    /// capture tick. Bumps `shipped` per frame so the capture thread's
    /// drop-to-latest throttle can bound the pipeline depth. Exits when the
    /// channel closes (encoder dropped on connection teardown).
    fn ship_loop(
        &self,
        rx: std::sync::mpsc::Receiver<EncodedFrame>,
        shipped: Arc<AtomicU64>,
        target: ShipTarget,
    ) {
        while let Ok(frame) = rx.recv() {
            // Sweep up any others VT delivered alongside it (keeps order).
            let mut frames = vec![frame];
            while let Ok(f) = rx.try_recv() {
                frames.push(f);
            }
            let n = frames.len() as u64;
            if let Err(e) = self.ship_frames(&frames, target) {
                warn!(error = ?e, "EGFX ship_frames failed");
            }
            shipped.fetch_add(n, Ordering::Relaxed);
        }
        debug!("EGFX ship loop exiting (output channel closed)");
    }

    /// One-time per-connection surface + encoder setup. Caller holds `ctx`.
    fn setup_locked(&self, ctx: &mut ConnectionContext) -> Result<()> {
        // Read the live session size once and pin it for this connection's
        // surface + encoder + ship-side regions.
        let (width, height) = self.desktop_size.get();
        if ctx.surface_id.is_none() {
            ctx.dims = (width, height);
            let mut server = ctx.server_handle.lock().unwrap();
            server.set_output_dimensions(width, height);
            // Emit RESET_GRAPHICS with an explicit single-monitor layout
            // covering the full desktop, BEFORE create_surface. The auto-reset
            // path inside create_surface sends an EMPTY monitor array; mstsc
            // tolerates that on the first GFX session (it falls back to the
            // demand-active desktop region) but NOT on reconnect — with no
            // monitor defining the graphics output region, a correctly decoded
            // + acked surface has nowhere to composite and the screen stays
            // blank. resize_with_monitors sets reset_graphics_sent=true so the
            // empty-monitor reset never fires. (reconnect-blank fix 2026-05-20.)
            let monitors = match self
                .session_layout
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                // --multi-monitor: the client's monitors, as it sent them
                // (docs/multi-monitor-design.md, "Coordinates").
                Some(layout) if layout.desktop() == (width, height) => {
                    layout.client_monitors().to_vec()
                }
                _ => vec![Monitor {
                    left: 0,
                    top: 0,
                    right: i32::from(width).saturating_sub(1),
                    bottom: i32::from(height).saturating_sub(1),
                    flags: MonitorFlags::PRIMARY,
                }],
            };
            server.resize_with_monitors(width, height, monitors);
            // RESET_GRAPHICS: a refinement taken before it must not go out
            // after it. The ClearCodec sequence goes on (see `Refine::seq`).
            ctx.refine.lock().unwrap().on_reset_graphics();
            // --multi-monitor: one surface per monitor, each mapped at its
            // monitor's desktop position (as xrdp does): mstsc never splits a
            // single surface across its monitors (seen live 2026-11-25).
            let layout = self
                .session_layout
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .filter(|l| l.desktop() == (width, height));
            if let Some(layout) = layout {
                let primary = layout.primary();
                ctx.extras.clear();
                let area = |m: &crate::monitor_layout::SessionMonitor| {
                    f64::from(m.width) * f64::from(m.height)
                };
                let total: f64 = layout.monitors().iter().map(area).sum::<f64>().max(1.0);
                for (i, m) in layout.monitors().iter().enumerate() {
                    let sid = server
                        .create_surface_with_format(m.width, m.height, PixelFormat::XRgb)
                        .ok_or_else(|| anyhow!("EGFX: create_surface failed (monitor {i})"))?;
                    if !server.map_surface_to_output(sid, u32::from(m.x), u32::from(m.y)) {
                        return Err(anyhow!("EGFX: map_surface_to_output failed (monitor {i})"));
                    }
                    info!(
                        monitor = i,
                        surface_id = sid,
                        x = m.x,
                        y = m.y,
                        w = m.width,
                        h = m.height,
                        "EGFX surface created + mapped (multi-monitor)"
                    );
                    if i == primary {
                        ctx.surface_id = Some(sid);
                        ctx.dims = (m.width, m.height);
                        ctx.primary_share = area(m) / total;
                        ctx.refine
                            .lock()
                            .unwrap()
                            .on_new_surface(u32::from(m.width), u32::from(m.height));
                    } else {
                        ctx.extras.push(ExtraSurface {
                            encoder: None,
                            surface_id: sid,
                            dims: (m.width, m.height),
                            need_keyframe: true,
                            applied_bps: 0,
                            share: area(m) / total,
                            last_throttle_ship: Instant::now(),
                            applied_keyframe_frames: None,
                            submitted: Arc::new(AtomicU64::new(0)),
                            shipped: Arc::new(AtomicU64::new(0)),
                        });
                    }
                }
            }
        }
        if ctx.surface_id.is_none() {
            let mut server = ctx.server_handle.lock().unwrap();
            // Create the surface with upstream's auto-allocated id. mstsc retains
            // EGFX surfaces by id for its whole process lifetime and no-ops a
            // CreateSurface for an id it already holds, so a reconnect to the
            // same mstsc process can land on a stale surface and paint blank.
            // A fresh per-session id (the old vendored `create_surface_with_id`)
            // only mitigated this *unreliably* on mstsc — sometimes the desktop
            // drew, sometimes it didn't — for the cost of a permanent upstream
            // divergence. Since the reliable recovery is the same either way
            // (close + reopen mstsc, which clears its surface cache), we use the
            // stock API and document the quirk instead. See [[h264-reconnect-blank]].
            let sid = server
                .create_surface_with_format(width, height, PixelFormat::XRgb)
                .ok_or_else(|| anyhow!("EGFX: create_surface failed (not ready?)"))?;
            if !server.map_surface_to_output(sid, 0, 0) {
                return Err(anyhow!("EGFX: map_surface_to_output failed"));
            }
            ctx.surface_id = Some(sid);
            ctx.refine
                .lock()
                .unwrap()
                .on_new_surface(u32::from(width), u32::from(height));
            info!(
                surface_id = sid,
                w = width,
                h = height,
                "EGFX surface created + mapped"
            );
        }
        // Encoder dims always follow the surface's creation dims, so an
        // encoder (re)build can never disagree with an existing surface.
        let (width, height) = ctx.dims;
        if ctx.encoder.is_none() {
            // Pass actual dims; VideoToolbox pads to 16-px macroblocks
            // internally and encodes the crop in the SPS, so the client
            // decodes back to actual dims.
            // Start at the connection's current adaptive target, not the raw
            // ceiling: equal to the ceiling unless the RTT seed lowered it
            // (slow link) or the controller already adjusted it (encoder
            // rebuild mid-connection).
            let mut encoder = Encoder::new(
                width,
                height,
                self.fps,
                share_bps(ctx.adaptive_target_bps, ctx.primary_share),
                self.keyframe_secs,
            )?;
            // Hand VT's output channel to a dedicated ship thread (push model),
            // so encoded frames are sent the instant they're ready, off the
            // capture thread. The thread exits when the encoder is dropped (on
            // connection teardown) and its sender closes.
            let rx = encoder
                .take_receiver()
                .ok_or_else(|| anyhow!("EGFX: encoder receiver already taken"))?;
            ctx.encoder = Some(encoder);
            ctx.refine.lock().unwrap().on_new_encoder();
            // Fresh throttle counters for this connection.
            ctx.submitted.store(0, Ordering::Relaxed);
            ctx.shipped.store(0, Ordering::Relaxed);
            let gfx = self.clone();
            let shipped = ctx.shipped.clone();
            std::thread::Builder::new()
                .name("egfx-ship".into())
                .spawn(move || gfx.ship_loop(rx, shipped, ShipTarget::Primary))
                .map_err(|e| anyhow!("EGFX: failed to spawn ship thread: {e}"))?;
            info!(
                bitrate_bps = share_bps(ctx.adaptive_target_bps, ctx.primary_share),
                "EGFX VideoToolbox encoder initialized + ship thread started"
            );
        }
        // stats: publish the per-connection baseline (no-op unless --stats-endpoint).
        if let Some(s) = crate::stats::global() {
            let (w, h) = ctx.dims;
            s.connected.store(true, Ordering::Relaxed);
            s.width.store(u32::from(w), Ordering::Relaxed);
            s.height.store(u32::from(h), Ordering::Relaxed);
            s.ceiling_bps.store(self.bitrate_bps, Ordering::Relaxed);
            s.bitrate_bps.store(self.bitrate_bps, Ordering::Relaxed);
            s.fps.store(self.fps, Ordering::Relaxed);
            s.adaptive.store(self.adaptive_enabled, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Blank-recovery attempt A — remap the graphics output to a FRESH surface
    /// (see [`should_blank_recover`] / [`BlankAction::Remap`]): CreateSurface
    /// with a fresh id + MapSurfaceToOutput over the same origin + a forced IDR
    /// on the next capture. Deliberately **non-destructive**: no DeleteSurface,
    /// no RESET_GRAPHICS — the resize-dance variant (upstream
    /// `resize_with_monitors`, whose first PDU deletes the mapped surface) was
    /// tried live 2026-07-02 and killed mstsc's GFX channel outright (zero
    /// acks/QoE afterwards; visual: shrunken black + transparent). The stale
    /// surface is left alive client-side (bounded: at most `max_attempts − 1`
    /// extra surfaces per connection); MapSurfaceToOutput over the same output
    /// origin makes the fresh surface the composite source per MS-RDPEGFX.
    ///
    /// Lock order: `server_handle` is taken ALONE (never under ctx — the
    /// ship/ack invariant); ctx is re-taken afterwards to publish the new
    /// surface id, guarded by `Arc::ptr_eq` so a reconnect that swapped the
    /// context mid-remap is left untouched. Frames the ship thread sends in
    /// that window still target the old surface — which still exists (nothing
    /// was deleted), so the stream stays valid either way.
    fn perform_blank_remap(
        &self,
        server_handle: &GfxServerHandle,
        width: u16,
        height: u16,
    ) -> Result<()> {
        let (dvc_messages, egfx_channel_id, new_sid) = {
            let mut server = server_handle.lock().unwrap();
            let egfx_channel_id = server
                .channel_id()
                .ok_or_else(|| anyhow!("EGFX blank remap: channel_id not assigned"))?;
            // Fresh id: the allocator has advanced past the (stale) id 0.
            // reset_graphics_sent is true since setup, so no implicit
            // RESET_GRAPHICS rides along with the create.
            let sid = server
                .create_surface_with_format(width, height, PixelFormat::XRgb)
                .ok_or_else(|| anyhow!("EGFX blank remap: create_surface failed"))?;
            if !server.map_surface_to_output(sid, 0, 0) {
                return Err(anyhow!("EGFX blank remap: map_surface_to_output failed"));
            }
            (server.drain_output(), egfx_channel_id, sid)
        };
        if !dvc_messages.is_empty() {
            let svc_messages =
                encode_dvc_messages(egfx_channel_id, dvc_messages, ChannelFlags::SHOW_PROTOCOL)
                    .map_err(|e| anyhow!("EGFX blank remap: encode_dvc_messages failed: {e}"))?;
            let sender = self
                .sender
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| anyhow!("EGFX blank remap: server-event sender not set"))?;
            sender
                .send(ServerEvent::Egfx(EgfxServerMessage::SendMessages {
                    messages: svc_messages,
                }))
                .map_err(|_| anyhow!("EGFX blank remap: ServerEvent send failed"))?;
        }
        // Publish the fresh surface to the connection — unless a reconnect
        // swapped the context out from under the remap.
        let mut guard = self.ctx.lock().unwrap();
        match guard.as_mut() {
            Some(ctx) if Arc::ptr_eq(&ctx.server_handle, server_handle) => {
                ctx.surface_id = Some(new_sid);
                ctx.need_keyframe = true;
                ctx.refine
                    .lock()
                    .unwrap()
                    .on_new_surface(u32::from(width), u32::from(height));
                info!(
                    new_surface_id = new_sid,
                    w = width,
                    h = height,
                    "EGFX blank remap complete — fresh surface mapped over the output, next \
                     frame is an IDR; a nonzero QoE decode+render time will confirm the client \
                     presents"
                );
            }
            _ => warn!("EGFX blank remap finished on a stale connection — result discarded"),
        }
        Ok(())
    }

    /// Capture stops submitting after its debounced SuppressOutput gate.
    /// Also invalidate pending and in-flight work in the separate encoder.
    pub(crate) fn pause_progressive(&self) {
        if let Some(output) = self
            .ctx
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|ctx| ctx.progressive.as_ref())
        {
            output.pause();
        }
    }

    /// A static screen may send no further samples after a client restore,
    /// capability re-advertisement or manual resync. Re-submit the retained
    /// capture once. A successful submit consumes need_keyframe.
    pub(crate) fn progressive_repaint_pending(&self, resumed: bool) -> bool {
        let mut guard = self.ctx.lock().unwrap();
        let Some(ctx) = guard.as_mut() else {
            return false;
        };
        if !ctx.is_ready || ctx.client_supports_avc || !ctx.progressive_allowed {
            return false;
        }
        ctx.need_keyframe |= resumed;
        ctx.need_keyframe
    }

    /// A confirmed non-AVC pipeline uses Progressive, even before the
    /// first frame creates its output worker.
    pub(crate) fn progressive_active(&self) -> bool {
        self.ctx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ctx| ctx.is_ready && !ctx.client_supports_avc && ctx.progressive_allowed)
    }

    /// Whether this connection's graphics pipeline is up.
    pub(crate) fn pipeline_ready(&self) -> bool {
        self.ctx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ctx| ctx.is_ready)
    }

    /// Whether this connection's client declined the graphics pipeline (it
    /// has no AVC420), so every frame goes out as a legacy bitmap update.
    pub(crate) fn egfx_declined(&self) -> bool {
        self.ctx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ctx| ctx.egfx_declined.load(Ordering::Relaxed))
    }

    /// Whether a client is connected whose graphics pipeline is still being
    /// negotiated: neither ready nor declined.
    pub(crate) fn pipeline_pending(&self) -> bool {
        self.ctx
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|ctx| !ctx.is_ready && !ctx.egfx_declined.load(Ordering::Relaxed))
    }

    /// Live client-driven resize (MS-RDPEDISP monitor layout — the client
    /// resized its window) for an active EGFX/H.264 session. Called by the
    /// capture loop right before it emits the `DisplayUpdate::Resize` that
    /// drives the core deactivation-reactivation.
    ///
    /// Just resets the per-connection surface/encoder state so the first
    /// frame after the reactivation re-runs `setup_locked` from scratch —
    /// `resize_with_monitors` at the new size (DeleteSurface of the old
    /// surfaces + RESET_GRAPHICS + fresh surface + map) + a fresh
    /// VideoToolbox encoder + ship thread + IDR — the exact sequence a
    /// brand-new connection gets, and the resize response MS-RDPEDISP
    /// expects (real RDS servers send a deactivation-reactivation + graphics
    /// reset). Dropping `ctx.encoder` here synchronously invalidates the old
    /// VT session and closes its channel, so the old ship thread exits
    /// cleanly; frames it still holds fail the `surface_id` lookup and are
    /// dropped harmlessly.
    ///
    /// History: a channel-level non-destructive surface swap (CreateSurface
    /// then MapSurfaceToOutput over the live session, NO core reactivation,
    /// old surfaces left alive) was tried first — wire-mechanically clean
    /// but visually broken on Windows App for macOS (blinking). The
    /// `resize_with_monitors` DeleteSurface sequence this path triggers is
    /// documented as fatal when aimed at a *blank/stale* mstsc mid-stream
    /// (see `docs/known-quirks.md`), but here it runs inside the
    /// client-requested resize/reactivation window where the client expects
    /// a graphics reset — the same position it occupies on every fresh
    /// connection.
    pub(crate) fn reset_for_live_resize(&self) {
        let mut guard = self.ctx.lock().unwrap();
        if let Some(ctx) = guard.as_mut() {
            // The adaptive controller starts over as on a new connection. Its
            // target is a congestion estimate made for the old picture size;
            // carried over, the encoder rebuilt below restarted at it, as low
            // as 0.5 Mbit/s on a LAN. On the Mac mini (2026-11-24 to 12-18)
            // every resize that mstsc answered by resetting the connection
            // ("protocol error") had restarted the encoder below 1.5 Mbit/s:
            // 3 of 16 such resizes, against 0 of 41 at the configured rate.
            let target = self.initial_target_bps(ctx.link_rtt_ms);
            let was = ctx.adaptive_target_bps;
            ctx.restart_adaptive(
                target,
                self.congestion_retransmits.load(Ordering::Relaxed),
                Instant::now(),
            );
            if was != target {
                info!(
                    was_bps = was,
                    now_bps = target,
                    "EGFX live resize: adaptive bitrate restarts as on a new connection"
                );
            }
            // Order matters only in that both must be cleared before the
            // post-reactivation submit: encoder drop tears down the old VT
            // session + ship thread now; surface_id=None makes the next
            // `submit_bgra` run `setup_locked` (which also rebuilds the
            // encoder and resets the throttle counters).
            ctx.encoder = None;
            ctx.progressive = None;
            ctx.surface_id = None;
            ctx.extras.clear();
            ctx.need_keyframe = true;
            // A refinement frame still being compressed is for the old surface.
            ctx.refine.lock().unwrap().drop_jobs();
            info!("EGFX live resize: connection surface/encoder state reset — the post-reactivation setup will rebuild at the new size");
        }
    }

    /// The bitrate a connection's encoder starts at: the configured ceiling,
    /// or a third of it on a slow link when adaptive bitrate is on
    /// ([`seeded_initial_bitrate`]). Used at connection start and when a live
    /// resize restarts the controller.
    fn initial_target_bps(&self, link_rtt_ms: u32) -> u32 {
        if self.adaptive_enabled {
            seeded_initial_bitrate(
                self.bitrate_bps,
                self.adaptive_floor_bps,
                link_rtt_ms,
                self.adaptive_seed_rtt_ms,
            )
        } else {
            self.bitrate_bps
        }
    }

    /// EXPERIMENTAL blank-recovery — request a bare core
    /// Deactivation–Reactivation ([`BlankAction::Reactivate`]). Does NOT touch
    /// the EGFX pipeline: it just stashes the current desktop size (packed) in
    /// `reactivate_request`; the capture loop drains it and emits a no-op
    /// `DisplayUpdate::Resize` to that size, which the vendored server turns
    /// into Server Deactivate All → new Demand Active while PRESERVING the
    /// static channels (so the EGFX DVC + our surface survive; `setup_locked`
    /// skips, no `resize_with_monitors`/DeleteSurface). The post-reactivation
    /// IDR was already armed under ctx in the decision block.
    fn perform_blank_reactivate(&self, width: u16, height: u16) -> Result<()> {
        let packed = (u32::from(width) << 16) | u32::from(height);
        self.reactivate_request.store(packed, Ordering::Relaxed);
        warn!(
            width,
            height,
            "EGFX blank recovery: requesting a bare core deactivation–reactivation \
             (no EGFX surface touch) — does re-running the capability handshake make \
             the client re-map its retained surface?"
        );
        Ok(())
    }

    /// Manual A/V resync (the `Ctrl+Alt+Shift+R` hotkey — see `input.rs` and the
    /// `crate::RESYNC_VIDEO` flag). Arms a forced IDR keyframe so the next frame
    /// is a clean, self-contained repaint — enough to recover a stale/idle-blanked
    /// mstsc presentation without the heavyweight core Deactivation–Reactivation,
    /// which on the `--virtual-display`/`--capture-primary` headless path cascades
    /// into a full session re-cycle (a re-mod of the virtual display → the #155
    /// live-resize surface reset → a headless re-capture — the visible reconnect
    /// flicker). If a plain IDR turns out not to un-blank the surface-retention
    /// case on some client, [`request_reactivation`] is the heavier escalation.
    /// `capture.rs` calls this when it observes the flag.
    ///
    /// Since 2026-11-12 it first DRAINS the client: new video is held until
    /// the client has acknowledged everything already shipped (at most
    /// [`RESYNC_DRAIN_MAX`]), so the IDR doesn't queue behind a video backlog.
    /// See [`resync_drain_step`].
    /// Every monitor's next frame is a keyframe (no drain, no log): a
    /// multi-monitor session resuming from a minimize.
    pub(crate) fn request_keyframe_all(&self) {
        if let Ok(mut guard) = self.ctx.lock() {
            if let Some(ctx) = guard.as_mut() {
                ctx.keyframe_all();
            }
        }
    }

    pub(crate) fn force_keyframe(&self) {
        if let Ok(mut guard) = self.ctx.lock() {
            if let Some(ctx) = guard.as_mut() {
                ctx.keyframe_all();
                ctx.resync_drain_until = Some(Instant::now() + RESYNC_DRAIN_MAX);
            }
        }
        info!(
            "manual A/V resync (Ctrl+Alt+Shift+R): draining the client's video queue, then \
             forcing an IDR keyframe"
        );
    }

    /// Heavier manual-resync escalation: request the same bare core
    /// Deactivation–Reactivation as blank-recovery ([`perform_blank_reactivate`])
    /// plus a forced IDR. Re-maps a retained/blanked mstsc surface, but on the
    /// headless virtual-display path it cascades into a session re-cycle (see
    /// [`force_keyframe`]). Kept for the surface-retention case; not wired to the
    /// hotkey by default.
    #[allow(dead_code)]
    pub(crate) fn request_reactivation(&self, width: u16, height: u16) {
        let packed = (u32::from(width) << 16) | u32::from(height);
        self.reactivate_request.store(packed, Ordering::Relaxed);
        if let Ok(mut guard) = self.ctx.lock() {
            if let Some(ctx) = guard.as_mut() {
                ctx.keyframe_all();
            }
        }
        info!(
            width,
            height,
            "manual A/V resync (Ctrl+Alt+Shift+R): requesting a core reactivation + forced IDR"
        );
    }

    /// Drain a pending [`perform_blank_reactivate`] request. Called by the
    /// capture loop each poll; returns `Some((width, height))` exactly once per
    /// request (the size to emit a no-op `DisplayUpdate::Resize` to), else
    /// `None`. Shared across `Gfx` clones.
    pub(crate) fn take_reactivate_request(&self) -> Option<(u16, u16)> {
        let packed = self.reactivate_request.swap(0, Ordering::Relaxed);
        if packed == 0 {
            None
        } else {
            Some(((packed >> 16) as u16, (packed & 0xffff) as u16))
        }
    }

    /// Blank-recovery attempt B — drop the connection
    /// ([`BlankAction::Drop`]). `ServerEvent::Quit` is handled by the active
    /// connection's `client_loop` as a per-connection `RunState::Disconnect`
    /// (the listener keeps accepting), and mstsc treats the unexpected loss as
    /// an outage and auto-reconnects with its reconnect cookie — a fresh
    /// connection renders with high probability, and its fresh detector
    /// re-checks. (Narrow, accepted race: if the client vanishes in the same
    /// instant, the queued Quit could reach the between-connections event loop
    /// and stop the server — under the LaunchAgent that's an auto-restart; the
    /// detector only fires on a live, actively-decoding connection, so the
    /// window is microscopic.)
    fn perform_blank_drop(&self) -> Result<()> {
        let sender = self
            .sender
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("EGFX blank drop: server-event sender not set"))?;
        warn!(
            "EGFX blank recovery: dropping the connection so the client auto-reconnects \
             via the auto-reconnect cookie (a fresh connection usually renders)"
        );
        sender
            .send(ServerEvent::Quit(
                "EGFX blank recovery: client decodes but never presents".into(),
            ))
            .map_err(|_| anyhow!("EGFX blank drop: ServerEvent send failed"))?;
        Ok(())
    }

    fn ship_frames(&self, frames: &[EncodedFrame], target: ShipTarget) -> Result<()> {
        let (dvc_messages, egfx_channel_id) = {
            // Phase 1: read what we need out of `ctx`, then DROP the ctx lock
            // before touching `server_handle`. The inbound EGFX frame-ack path
            // (`GfxDvcBridge::process` → `GraphicsPipelineServer::process` →
            // `GfxHandler::on_frame_ack`) locks `server_handle` FIRST and then
            // `ctx`. Holding `ctx` here while taking `server_handle` is the
            // opposite order — a classic lock-order inversion that deadlocks the
            // ship thread against an inbound ack. Over a long session the exact
            // interleaving eventually hits and the whole pipeline freezes (idle
            // CPU, no error, no reset — the "renders fine then freezes after a
            // few seconds" stall, far more likely once acks ride the UDP tunnel).
            // Cloning the `server_handle` Arc and releasing `ctx` first keeps the
            // lock order consistent (server_handle is never nested under ctx).
            let (surface_id, width, height, epoch, server_handle, last_shipped, ship_times, refine) = {
                let mut guard = self.ctx.lock().unwrap();
                let ctx = guard
                    .as_mut()
                    .ok_or_else(|| anyhow!("EGFX: ctx vanished mid-submit"))?;
                let (surface_id, (width, height)) = match target {
                    ShipTarget::Primary => (
                        ctx.surface_id
                            .ok_or_else(|| anyhow!("EGFX: no surface_id"))?,
                        ctx.dims,
                    ),
                    ShipTarget::Extra(i) => {
                        let extra = ctx
                            .extras
                            .get(i)
                            .ok_or_else(|| anyhow!("EGFX: extra surface {i} gone"))?;
                        (extra.surface_id, extra.dims)
                    }
                };
                let epoch = ctx.epoch;
                // Liveness for ack-driven IDR recovery: we're actively shipping.
                ctx.note_ship(Instant::now());
                // Clone the shipped-frame-id gauge + ship-time ring so we can
                // bump them in Phase 2 (under server_handle) WITHOUT re-taking
                // the ctx lock — preserving the never-hold-ctx-under-
                // server_handle invariant.
                // Lossless text refinement: the primary surface's frames take
                // the regions recorded when they were encoded.
                let refine = (matches!(target, ShipTarget::Primary) && self.tracks_tiles(ctx))
                    .then(|| ctx.refine.clone());
                (
                    surface_id,
                    width,
                    height,
                    epoch,
                    ctx.server_handle.clone(),
                    ctx.last_shipped_frame_id.clone(),
                    ctx.ship_times.clone(),
                    refine,
                )
            };
            // The tiles each frame updates (lossless text refinement), or
            // `None`: the whole frame.
            let regions: Vec<Option<Regions>> = frames
                .iter()
                .map(|f| {
                    refine
                        .as_ref()
                        .map(|r| r.lock().unwrap().take_regions(f.pts))
                })
                .collect();
            let mut shipped_regions: Vec<Regions> = Vec::new();

            // Phase 2: lock `server_handle` ALONE (ctx already released).
            let mut server = server_handle.lock().unwrap();
            let egfx_channel_id = server
                .channel_id()
                .ok_or_else(|| anyhow!("EGFX: channel_id not assigned"))?;

            for (f, frame_regions) in frames.iter().zip(regions) {
                // Rebuilt per frame because `Avc420Region` isn't `Copy`.
                let region = match &frame_regions {
                    Some(r) => avc420_regions(r, width, height),
                    None => vec![frame_region(width, height)],
                };
                let payload = self.frame_payload(f);
                let ts_ms =
                    u32::try_from(epoch.elapsed().as_millis() % u128::from(u32::MAX)).unwrap_or(0);
                // Diagnostic for the reconnect-blank investigation: keyframes
                // are rare (session start + backpressure resume), so log each
                // at INFO. A correct (re)connect must emit an IDR with SPS/PPS
                // as the FIRST frame of the session; if the first shipped frame
                // after "EGFX surface created" is a P-frame (keyframe=false /
                // param_sets=0), the new client has no reference to paint and
                // the surface stays blank.
                let ps_count = f.parameter_sets.len();
                let ps_bytes: usize = f.parameter_sets.iter().map(Vec::len).sum();
                let sent = server.send_avc420_frame(surface_id, &payload, &region, ts_ms);
                // Record the newest shipped frame id for the UDP frame-ack-lag
                // backpressure gate (`submit_bgra`), and stamp the ship time
                // into the RTT ring so `on_frame_ack` can time this frame's
                // round trip for the queue-delay congestion signal.
                if let Some(frame_id) = sent {
                    // Max, not store: with several monitors, ship threads can
                    // record their frames out of order.
                    last_shipped.fetch_max(u64::from(frame_id), Ordering::Relaxed);
                    // stats: no-op unless --stats-endpoint.
                    if let Some(s) = crate::stats::global() {
                        s.frames_sent.store(u64::from(frame_id), Ordering::Relaxed);
                    }
                    ship_times.lock().unwrap()[frame_id as usize % RTT_RING] =
                        (u64::from(frame_id), Instant::now());
                    if let Some(r) = frame_regions {
                        shipped_regions.push(r);
                    }
                }
                match sent {
                    Some(frame_id) if f.is_keyframe => debug!(
                        frame_id,
                        ?self.wire_format,
                        param_sets = ps_count,
                        param_bytes = ps_bytes,
                        payload_bytes = payload.len(),
                        "EGFX shipped keyframe (IDR)"
                    ),
                    Some(frame_id) => trace!(
                        frame_id,
                        keyframe = false,
                        payload_bytes = payload.len(),
                        "EGFX shipped frame"
                    ),
                    None => debug!(
                        keyframe = f.is_keyframe,
                        param_sets = ps_count,
                        bytes = payload.len(),
                        "send_avc420_frame returned None"
                    ),
                }
            }
            let out = (server.drain_output(), egfx_channel_id);
            drop(server);
            // The tiles these frames updated are now shown from H.264: they
            // wait for refinement (after a quiet time).
            if let Some(r) = refine.as_ref() {
                let now = Instant::now();
                let mut r = r.lock().unwrap();
                for regions in &shipped_regions {
                    r.on_shipped(regions, now);
                }
            }
            out
        };

        if dvc_messages.is_empty() {
            return Ok(());
        }
        // DRDYNVC framing, addressed to the EGFX dynamic channel. SHOW_PROTOCOL
        // matches what upstream's Echo handler uses for DRDYNVC-wrapped data.
        let svc_messages =
            encode_dvc_messages(egfx_channel_id, dvc_messages, ChannelFlags::SHOW_PROTOCOL)
                .map_err(|e| anyhow!("encode_dvc_messages failed: {e}"))?;
        let sender = self
            .sender
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| anyhow!("EGFX: server-event sender not set"))?;
        sender
            .send(ServerEvent::Egfx(EgfxServerMessage::SendMessages {
                messages: svc_messages,
            }))
            .map_err(|_| anyhow!("EGFX: ServerEvent send failed (event loop closed)"))?;
        Ok(())
    }

    /// Frame the encoded NALs for the wire per the selected `WireFormat`,
    /// prepending SPS/PPS (from VT's format description) on keyframes.
    fn frame_payload(&self, f: &EncodedFrame) -> Vec<u8> {
        match self.wire_format {
            // VT data is already AVCC (length-prefixed); just prepend the
            // parameter sets as length-prefixed NALs on keyframes.
            WireFormat::LengthPrefixed => {
                if !f.is_keyframe || f.parameter_sets.is_empty() {
                    return f.data.clone();
                }
                let mut out = Vec::with_capacity(f.data.len() + 64);
                for ps in &f.parameter_sets {
                    out.extend_from_slice(&(ps.len() as u32).to_be_bytes());
                    out.extend_from_slice(ps);
                }
                out.extend_from_slice(&f.data);
                out
            }
            WireFormat::AnnexB => avcc_to_annex_b(&f.data, &f.parameter_sets, f.is_keyframe),
        }
    }
}

impl core::fmt::Debug for Gfx {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let (width, height) = self.desktop_size.get();
        f.debug_struct("Gfx")
            .field("w", &width)
            .field("h", &height)
            .field("fps", &self.fps)
            .field("bitrate", &self.bitrate_bps)
            .field("keyframe_secs", &self.keyframe_secs)
            .field("wire_format", &self.wire_format)
            .finish()
    }
}

impl ServerEventSender for Gfx {
    fn set_sender(&mut self, sender: mpsc::UnboundedSender<ServerEvent>) {
        *self.sender.lock().unwrap() = Some(sender);
    }
}

impl Gfx {
    /// The EGFX callbacks for the connection this `Gfx` is serving.
    fn handler(&self) -> GfxHandler {
        GfxHandler {
            ctx: self.ctx.clone(),
            mac_client: self.mac_client.clone(),
        }
    }

    /// Builds the connection's EGFX server and its context (see
    /// [`GfxServerFactory::build_server_with_handle`]). Separate from the trait
    /// method so tests can call it: they cannot build a `GfxContext`.
    pub(crate) fn build_connection_server(&self) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        let handler = Box::new(self.handler());
        // A fresh `GraphicsPipelineServer` per connection — its surface-id
        // allocator resets to 0, so every (re)connect creates surface id 0. This
        // marker brackets each connection in the log; on an mstsc reconnect to a
        // still-running macrdp, the id-0 `CreateSurface` no-ops against the
        // surface mstsc retained from the prior session → the reconnect-blank.
        // See the H.264 reconnect quirk note + `on_close` instrumentation below.
        debug!("EGFX: building fresh GraphicsPipelineServer for new connection (surface-id counter resets to 0)");
        let server = GraphicsPipelineServer::new(handler);
        let handle: GfxServerHandle = Arc::new(Mutex::new(server));
        // Release the legacy hold immediately if accept_capabilities declines.
        let egfx_declined = Arc::new(AtomicBool::new(false));
        // Link-aware setup (2026-07-05): freeze the kernel-measured TCP RTT the
        // vendored server sampled at accept, and seed the encoder's starting
        // bitrate from it — ceiling/3 on a slow link so the first seconds don't
        // overshoot a distant pipe (the controller climbs back if there's
        // headroom). Adaptive-off keeps the plain ceiling.
        let link_rtt_ms = self.link_rtt_ms.load(Ordering::Relaxed);
        let initial_target_bps = self.initial_target_bps(link_rtt_ms);
        if initial_target_bps < self.bitrate_bps {
            info!(
                link_rtt_ms,
                seed_bps = initial_target_bps,
                ceiling_bps = self.bitrate_bps,
                "slow link at connect — seeding adaptive bitrate at ceiling/3 (climbs back if the link has headroom)"
            );
        }
        *self.ctx.lock().unwrap() = Some(ConnectionContext {
            server_handle: handle.clone(),
            encoder: None,
            surface_id: None,
            extras: Vec::new(),
            primary_share: 1.0,
            keyframe_frames_target: None,
            is_ready: false,
            epoch: Instant::now(),
            need_keyframe: true,
            client_supports_avc: false,
            progressive_allowed: self.progressive_allowed,
            progressive: None,
            render_times_unreliable: false,
            egfx_up_to_v10_6: false,
            egfx_declined: egfx_declined.clone(),
            submitted: Arc::new(AtomicU64::new(0)),
            shipped: Arc::new(AtomicU64::new(0)),
            dims: (0, 0),
            last_ack_at: Instant::now(),
            last_ack_advance_at: Instant::now(),
            acks_suspended: false,
            last_ship_at: Instant::now(),
            last_recovery_at: Instant::now(),
            last_shipped_frame_id: Arc::new(AtomicU64::new(0)),
            last_acked_frame_id: Arc::new(AtomicU64::new(0)),
            egfx_acks_seen: false,
            ship_times: Arc::new(Mutex::new(vec![(u64::MAX, Instant::now()); RTT_RING])),
            rtt_min_cur_ms: f64::INFINITY,
            rtt_min_prev_ms: f64::INFINITY,
            rtt_bucket_started: Instant::now(),
            queue_delay_ms: 0.0,
            last_throttle_ship: Instant::now(),
            demigrated: false,
            egfx_udp_since: None,
            adaptive_target_bps: initial_target_bps,
            adaptive_last_control: Instant::now(),
            adaptive_last_retransmits: self.congestion_retransmits.load(Ordering::Relaxed),
            idr_backed_off: false,
            adaptive_on_udp: self.egfx_on_udp.load(Ordering::Relaxed),
            adaptive_warmup_until: None,
            adaptive_delay_ewma: 0.0,
            adaptive_delay_samples: VecDeque::with_capacity(2 * DELAY_TREND_WINDOW),
            adaptive_last_decrease_at: None,
            adaptive_congestion_bps: None,
            adaptive_in_decrease_episode: false,
            resync_drain_until: None,
            adaptive_congested: false,
            last_floor_fps_pass: Instant::now(),
            qoe: QoeEvidence::default(),
            last_nonzero_qoe_at: Instant::now(),
            blank_recovery_attempts: 0,
            last_blank_recovery_at: Instant::now(),
            first_frame_at: None,
            first_ship_at: None,
            link_rtt_ms,
            blank_gate_logged: false,
            min_render_reports: self.blank_params.min_render_reports,
            post_attempt_zero_at: VecDeque::new(),
            egfx_ever_ready: false,
            legacy_hold_logged: false,
            legacy_hold_expired_logged: false,
            refine: Arc::new(Mutex::new(Refine::default())),
        });
        Some((GfxDvcBridge::new(handle.clone()), handle))
    }

    /// Identity of the connection whose context is active (the address of its
    /// `GraphicsPipelineServer`), so a test can tell one connection's context
    /// from another's.
    #[cfg(test)]
    pub(crate) fn active_connection(&self) -> Option<usize> {
        self.ctx
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| Arc::as_ptr(&c.server_handle) as usize)
    }
}

impl ironrdp_server::ConnectionHandler for Gfx {
    fn on_disconnected(
        &mut self,
        _peer: std::net::SocketAddr,
        _duration: Duration,
        _error: Option<&ironrdp_server::ServerError>,
    ) -> ironrdp_server::PostConnectionAction {
        // This runs for the served connection before handing off to its
        // successor. A closed socket need not send a DRDYNVC Close PDU.
        if let Some(ctx) = self.ctx.lock().unwrap().as_mut() {
            if !ctx.client_supports_avc {
                ctx.is_ready = false;
                ctx.progressive = None;
            }
        }
        ironrdp_server::PostConnectionAction::Continue
    }
}

impl GfxServerFactory for Gfx {
    fn build_gfx_handler(&self, _ctx: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        // We override build_server_with_handle, so this is only a safety stub.
        Box::new(StubHandler)
    }

    fn build_server_with_handle(
        &self,
        _ctx: GfxContext,
    ) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        self.build_connection_server()
    }
}

/// Whether the client's advertised EGFX capabilities indicate AVC420 (H.264)
/// decode support.
///
/// Returns true only on a POSITIVE signal: V8.1 with `AVC420_ENABLED`, or a
/// V10+ capset whose flags lack `AVC_DISABLED`. Bare `V8` / `V10_1` carry no AVC
/// flag and are treated as no-signal (a decoder-less client advertises both of
/// those plus `AVC_DISABLED` on every flagged V10 capset, so it yields false and
/// we fall back to legacy). Verified against three real clients: decoder-less
/// FreeRDP → false; mstsc (V10 without AVC_DISABLED) → true; FreeRDP-with-H.264
/// (V8.1 + AVC420_ENABLED) → true.
fn caps_indicate_avc(caps: &[CapabilitySet]) -> bool {
    caps.iter().any(|c| match c {
        CapabilitySet::V8_1 { flags } => flags.contains(CapabilitiesV81Flags::AVC420_ENABLED),
        CapabilitySet::V10 { flags } | CapabilitySet::V10_2 { flags } => {
            !flags.contains(CapabilitiesV10Flags::AVC_DISABLED)
        }
        CapabilitySet::V10_3 { flags } => !flags.contains(CapabilitiesV103Flags::AVC_DISABLED),
        CapabilitySet::V10_4 { flags }
        | CapabilitySet::V10_5 { flags }
        | CapabilitySet::V10_6 { flags }
        | CapabilitySet::V10_6Err { flags } => !flags.contains(CapabilitiesV104Flags::AVC_DISABLED),
        CapabilitySet::V10_7 { flags } => !flags.contains(CapabilitiesV107Flags::AVC_DISABLED),
        // Bare V8 / V10_1 carry no AVC flag — no positive AVC signal.
        CapabilitySet::V8 { .. } | CapabilitySet::V10_1 => false,
    })
}

/// One log entry for a capability set that didn't parse: its version, the first
/// four data bytes read as the flags word (every EGFX capset starts with one), and
/// why it didn't parse. Never prints more than the flags word, so a long or
/// garbage body can't flood the log.
fn describe_unparsed_capset(version: u32, data: &[u8], reason: &str) -> String {
    let flags = match data.first_chunk::<4>() {
        Some(word) => format!("{:#010x}", u32::from_le_bytes(*word)),
        None => "none".to_owned(),
    };
    format!(
        "version={version:#010x} flags={flags} len={} ({reason})",
        data.len()
    )
}

/// Per-connection EGFX state callbacks from upstream `GraphicsPipelineServer`.
/// MUST NOT lock `server_handle` from these — the server mutex is already held.
struct GfxHandler {
    ctx: Arc<Mutex<Option<ConnectionContext>>>,
    /// See [`Gfx::with_mac_client`].
    mac_client: Arc<AtomicBool>,
}

impl GraphicsPipelineHandler for GfxHandler {
    /// Effectively unlimited, so the vendored `send_avc420_frame` NEVER drops an
    /// encoded frame on its ack-based backpressure. Dropping an encoded H.264
    /// frame — a P-frame, or worse a keyframe — breaks the decode reference
    /// chain and produces persistent artifacts on the client (observed:
    /// `send_avc420_frame returned None` dropped a 209 KB IDR mid-stream).
    /// Throttling belongs at *capture* (drop-to-latest BEFORE encode, gated by
    /// `--h264-frames-in-flight` in `submit_bgra`), never after encode.
    fn max_frames_in_flight(&self) -> u32 {
        u32::MAX
    }

    fn capabilities_advertise(&mut self, pdu: &CapabilitiesAdvertisePdu) {
        // Upstream split `Vec<CapabilitySet>` into a wire-level
        // `Vec<RawCapabilitySet>` in IronRDP#1305 — typed lookup now
        // requires `.parsed()` per entry. Decode errors or
        // unrecognized versions yield `None` and are filtered out;
        // they carry no positive AVC signal anyway.
        let typed: Vec<CapabilitySet> = pdu
            .0
            .iter()
            .filter_map(|raw| raw.parsed().ok().flatten())
            .collect();
        let supports_avc = caps_indicate_avc(&typed);
        // The sets that didn't parse, with their raw version and flags, so a
        // client whose AVC support hides in a set this build can't read shows
        // up in the log (#211).
        let unparsed: Vec<String> = pdu
            .0
            .iter()
            .filter_map(|raw| {
                let reason = match raw.parsed() {
                    Ok(Some(_)) => return None,
                    Ok(None) => "unknown version".to_owned(),
                    Err(e) => format!("decode error: {e}"),
                };
                Some(describe_unparsed_capset(raw.version.0, &raw.data, &reason))
            })
            .collect();
        info!(
            count = pdu.0.len(),
            parsed_count = typed.len(),
            supports_avc,
            caps = ?typed,
            unparsed = ?unparsed,
            "EGFX: client advertised capabilities"
        );
        // Set for this connection by `MacClientHook` before any channel data.
        let render_times_unreliable = render_times_unreliable(
            self.mac_client.load(Ordering::Relaxed),
            pdu.0.iter().map(|raw| raw.version.0),
        );
        let egfx_up_to_v10_6 = advertises_egfx_up_to_v10_6(pdu.0.iter().map(|raw| raw.version.0));
        if let Some(ctx) = self.ctx.lock().unwrap().as_mut() {
            ctx.client_supports_avc = supports_avc;
            ctx.render_times_unreliable = render_times_unreliable;
            ctx.egfx_up_to_v10_6 = egfx_up_to_v10_6;
        }
    }

    fn on_ready(&mut self, negotiated: &CapabilitySet) {
        if let Some(ctx) = self.ctx.lock().unwrap().as_mut() {
            ctx.progressive = None;
            if !ctx.client_supports_avc
                && ctx.progressive_allowed
                && progressive_output::supported(negotiated)
            {
                ctx.encoder = None;
                ctx.surface_id = None;
                ctx.start_clocks(Instant::now());
                ctx.is_ready = true;
                ctx.egfx_ever_ready = true;
                ctx.need_keyframe = true;
                info!(
                    ?negotiated,
                    "EGFX channel ready (RemoteFX Progressive active)"
                );
            } else if ctx.client_supports_avc {
                // Only on the first ready: a mid-session capabilities
                // re-advertise must not push detection back by an arm delay.
                if !ctx.is_ready {
                    ctx.start_clocks(Instant::now());
                } else {
                    // A mid-session re-advertise: the client cleared its
                    // surfaces before sending it, and upstream cleared its
                    // surface table without a DeleteSurface. Nothing showed
                    // until the surfaces were recreated: live on the mini
                    // 2026-11-30, mstsc re-advertised 55 ms after a
                    // DYNVC_SOFT_SYNC_REQUEST that came as the first frames
                    // shipped, and the session had sound but a black desktop.
                    // Forgetting the surface makes the next frame run
                    // `setup_locked`'s full path: RESET_GRAPHICS with the
                    // monitor layout, CreateSurface + MapSurfaceToOutput for
                    // each monitor, then the keyframe requested below.
                    ctx.surface_id = None;
                    // A new pipeline: its ClearCodec decoder starts over.
                    ctx.refine.lock().unwrap().on_pipeline_restart();
                    info!(
                        "EGFX: the client re-advertised its capabilities — recreating the surfaces"
                    );
                }
                ctx.is_ready = true;
                ctx.egfx_ever_ready = true;
                ctx.keyframe_all();
                info!(?negotiated, "EGFX channel ready (H.264 active)");
            } else {
                // No codec in common: accept_capabilities normally declines first.
                ctx.is_ready = false;
            }
        }
    }

    /// Decline at the channel level when no EGFX encoder can serve this
    /// session. Confirming EGFX and sending legacy updates disconnects Android.
    fn accept_capabilities(&mut self, negotiated: &CapabilitySet) -> bool {
        let mut guard = self.ctx.lock().unwrap();
        let Some(ctx) = guard.as_mut() else {
            return true;
        };
        // The AVC-only path accepts a positive signal in any advertised
        // set. Only opt-in sessions choose between codecs using the
        // negotiated set. V10.1 carries no AVC flag of its own.
        if ctx.progressive_allowed && !matches!(negotiated, CapabilitySet::V10_1) {
            ctx.client_supports_avc &= caps_indicate_avc(std::slice::from_ref(negotiated));
        }
        if ctx.client_supports_avc
            || (ctx.progressive_allowed && progressive_output::supported(negotiated))
        {
            ctx.egfx_declined.store(false, Ordering::Relaxed);
            return true;
        }
        ctx.progressive = None;
        ctx.is_ready = false;
        ctx.egfx_declined.store(true, Ordering::Relaxed);
        warn!(
            ?negotiated,
            "EGFX client advertised no AVC420 support — declining the graphics \
             pipeline (no CapabilitiesConfirm) and serving legacy BitmapUpdate"
        );
        false
    }

    // `_total_frames_decoded` (the client's cumulative decoded-frame count, added to
    // the QoE/frame-ack callback upstream in #1345) is accepted but unused: macrdp
    // derives its decode-backlog floor from `frame_id`/`last_acked_frame_id` below.
    fn on_frame_ack(&mut self, frame_id: u32, queue_depth: u32, _total_frames_decoded: u32) {
        trace!(frame_id, queue_depth, "EGFX frame ack");
        // Feed ack-driven IDR recovery (EGFX-on-lossy): record liveness, and note
        // whether the client suspended acks (queueDepth == SUSPEND_FRAME_
        // ACKNOWLEDGEMENT 0xFFFFFFFF) — with acks off, loss can't be inferred.
        if let Some(ctx) = self.ctx.lock().unwrap().as_mut() {
            ctx.last_ack_at = Instant::now();
            ctx.acks_suspended = queue_depth == 0xFFFF_FFFF;
            if let Some(output) = &ctx.progressive {
                output.acknowledged(frame_id, ctx.acks_suspended);
                return;
            }
            // Lossless text refinement: an ack frees the next chunk.
            let refine_frame = {
                let mut r = ctx.refine.lock().unwrap();
                r.on_ack(frame_id, ctx.acks_suspended);
                r.is_refine_frame(frame_id)
            };
            // Record decode progress for the UDP frame-ack-lag backpressure gate.
            // The client sends FrameAcknowledge after it DECODES a frame, so this
            // is the floor of its decode backlog. Only advance on a real ack (not
            // the suspend sentinel), and mark that we've seen at least one ack so
            // `submit_bgra` doesn't false-drop during cold start. An ack of a
            // lossless refinement frame does not count: it is not H.264 decode
            // progress (the blank detector and the resync drain read it so),
            // and the frame has no ship time for the RTT sample.
            if !ctx.acks_suspended && !refine_frame {
                ctx.last_acked_frame_id
                    .store(u64::from(frame_id), Ordering::Relaxed);
                ctx.egfx_acks_seen = true;
                ctx.last_ack_advance_at = Instant::now();
                // Ack-RTT sample for the adaptive controller's queue-delay
                // signal: time since this exact frame left send_avc420_frame.
                let (slot_id, shipped_at) =
                    ctx.ship_times.lock().unwrap()[frame_id as usize % RTT_RING];
                let sample_ms = if slot_id == u64::from(frame_id) {
                    // Exact match: the frame's true ship→ack round trip.
                    Some(shipped_at.elapsed().as_secs_f64() * 1000.0)
                } else if slot_id != u64::MAX && slot_id > u64::from(frame_id) {
                    // The slot was OVERWRITTEN by a newer ship — i.e. the ack
                    // lag exceeds the ring depth (>RTT_RING frames behind).
                    // That is itself unambiguous deep-backlog evidence, and
                    // skipping it would blind the controller exactly when the
                    // pipe is most backed up (the first shaped-link test did
                    // exactly that: 60 fps into 2 Mbit, ack lag >128, zero
                    // samples, controller silent). The acked frame shipped
                    // BEFORE the frame now in its slot, so the newer frame's
                    // age is a valid LOWER BOUND on the true RTT — feed that.
                    Some(shipped_at.elapsed().as_secs_f64() * 1000.0)
                } else {
                    None // pre-ship ack (slot never written) — nothing to time
                };
                if let Some(sample_ms) = sample_ms {
                    // Rotate the two-bucket windowed minimum so the base-RTT
                    // estimate tracks route changes instead of latching the
                    // all-time minimum.
                    if ctx.rtt_bucket_started.elapsed() >= RTT_MIN_WINDOW {
                        ctx.rtt_min_prev_ms = ctx.rtt_min_cur_ms;
                        ctx.rtt_min_cur_ms = f64::INFINITY;
                        ctx.rtt_bucket_started = Instant::now();
                    }
                    let (cur_min, delay) =
                        queue_delay_fold(sample_ms, ctx.rtt_min_cur_ms, ctx.rtt_min_prev_ms);
                    ctx.rtt_min_cur_ms = cur_min;
                    ctx.queue_delay_ms = delay;
                }
            }
        }
    }

    /// Inbound `RDPGFX_CACHE_IMPORT_OFFER`. Behavior is UNCHANGED from the trait
    /// default (reject all slots → empty reply); logged only. The bitmap cache is
    /// for offscreen bitmaps, not our AVC surface, so it's irrelevant to the
    /// reconnect-blank — capturing whether mstsc even offers a cache at
    /// (re)connect is part of the "no cache-clear PDU" re-audit.
    fn on_cache_import_offer(&mut self, offer: &CacheImportOfferPdu) -> Vec<u16> {
        debug!(
            entries = offer.cache_entries.len(),
            "EGFX on_cache_import_offer (rejecting all — cache is offscreen bitmaps, not the AVC surface)"
        );
        vec![]
    }

    /// Fires when the server allocates a surface (our `create_surface`). Logged
    /// so each connection's surface id + geometry is visible alongside the
    /// `on_close` teardown marker.
    fn on_surface_created(&mut self, surface: &Surface) {
        debug!(
            id = surface.id,
            w = surface.width,
            h = surface.height,
            mapped = surface.is_mapped,
            "EGFX on_surface_created"
        );
    }

    /// Inbound client QoE frame-acknowledge. Feeds the blank-presentation
    /// detector (see [`should_blank_recover`]): `time_diff_dr` is the client's own
    /// decode+render time for the frame — a blank (stale-surface) mstsc session
    /// reports it as 0 on EVERY frame while still decoding/acking normally,
    /// whereas a rendering session shows nonzero values within ~60 ms of the
    /// first frame (pcap-proven 2026-07-02). Runs with the server mutex held
    /// (like `on_frame_ack`), so it only touches ctx — never `server_handle`.
    fn on_qoe_metrics(&mut self, metrics: QoeMetrics) {
        trace!(?metrics, "EGFX on_qoe_metrics");
        if let Some(ctx) = self.ctx.lock().unwrap().as_mut() {
            // A lossless refinement frame has no H.264 to decode: its report
            // says nothing about the blank presentation the detector looks for.
            if ctx.refine.lock().unwrap().is_refine_frame(metrics.frame_id) {
                return;
            }
            let was = ctx.qoe;
            ctx.qoe.record(metrics.time_diff_dr);
            if metrics.time_diff_dr > 0 {
                ctx.last_nonzero_qoe_at = Instant::now();
            } else if ctx.blank_recovery_attempts > 0 {
                // Feeds the post-attempt zero-burst arm of
                // `should_blank_recover`; bounded (oldest dropped).
                if ctx.post_attempt_zero_at.len() as u64 >= MAX_POST_ATTEMPT_BURST_ZEROS {
                    ctx.post_attempt_zero_at.pop_front();
                }
                ctx.post_attempt_zero_at.push_back(Instant::now());
            }
            // INFO (not debug) deliberately, and rare (once per recovery
            // attempt): the deployed agent runs at RUST_LOG=info, and the
            // 2026-07-23 incident was undiagnosable from its log precisely
            // because the post-attempt QoE pattern (phantom nonzeros vs
            // silence) was invisible. This one line disambiguates next time.
            if ctx.blank_recovery_attempts > 0 && was.reports_since_reset == 0 {
                info!(
                    frame_id = metrics.frame_id,
                    time_diff_dr = metrics.time_diff_dr,
                    since_attempt_ms = ctx.last_blank_recovery_at.elapsed().as_millis() as u64,
                    "EGFX first QoE report after a blank-recovery attempt (nonzero = the \
                     client claims to be presenting; only a SUSTAINED run confirms the heal — \
                     otherwise the heal-confirmation deadline escalates)"
                );
            }
            // Durable clean-presentation latch (v0.9.2): once the connection has
            // shown `min_render_reports` nonzero-EDR reports (in total; see
            // `should_latch_presented_clean` for why not a run) WHILE no
            // recovery attempt has yet fired, it genuinely presented at connect
            // — latch the detector off for the connection (v0.9.0 behavior).
            // Gated on `attempts == 0` because nonzero reports AFTER a
            // reactivation can be the #172 blank
            // client's post-reactivation flicker-while-black, which must NOT
            // disarm. `min_render_reports` is not RTT-scaled, so read it raw.
            if should_latch_presented_clean(
                &ctx.qoe,
                ctx.blank_recovery_attempts,
                ctx.min_render_reports,
                ctx.egfx_up_to_v10_6,
            ) {
                ctx.qoe.presented_clean = true;
                debug!(
                    nonzero_reports = ctx.qoe.nonzero_since_reset(),
                    reports = ctx.qoe.reports_since_reset,
                    "EGFX connection presented cleanly before any recovery — blank detector \
                     latched off for this connection"
                );
            }
            if metrics.time_diff_dr > 0 && was.nonzero_streak == 0 {
                debug!(
                    frame_id = metrics.frame_id,
                    time_diff_dr = metrics.time_diff_dr,
                    zero_streak_broken = was.zero_streak,
                    "EGFX nonzero QoE decode+render time — client is presenting (the blank \
                     detector disarms once the nonzero run is sustained, and re-arms if it \
                     lapses back to zero)"
                );
            }
            // stats: keep RTT live for mstsc sessions even without
            // --adaptive-bitrate (no-op unless --stats-endpoint). ~8/s.
            if let Some(s) = crate::stats::global() {
                s.rtt_ms.store(ctx.link_rtt_ms, Ordering::Relaxed);
            }
        }
    }

    fn on_close(&mut self) {
        // Disconnect-side instrumentation. This is the EGFX DVC channel close;
        // whether it fires (and how promptly) on a *graceful* mstsc disconnect
        // (Disconnect menu) vs an *abrupt* window-close is the key unmeasured
        // datum for the reconnect-blank investigation — it decides whether a
        // "DeleteSurface before the channel goes away" approach is even reachable.
        // We can only log our own per-connection view here: the
        // `GraphicsPipelineServer` mutex is held while this callback runs, so we
        // must not lock `server_handle`.
        if let Some(ctx) = self.ctx.lock().unwrap().as_mut() {
            debug!(
                surface_id = ?ctx.surface_id,
                dims = ?ctx.dims,
                submitted = ctx.submitted.load(Ordering::Relaxed),
                shipped = ctx.shipped.load(Ordering::Relaxed),
                "EGFX on_close: graphics channel closed (client disconnect/teardown)"
            );
            ctx.is_ready = false;
            ctx.encoder = None;
            ctx.progressive = None;
            ctx.surface_id = None;
            ctx.extras.clear();
            ctx.need_keyframe = true;
            // The client no longer shows our tiles: no refinement is pending
            // or in flight for the closed channel.
            ctx.refine.lock().unwrap().give_up();
        } else {
            debug!("EGFX on_close: graphics channel closed (no active context)");
        }
    }
}

/// Fallback handler for the default `build_gfx_handler` path, which our
/// `build_server_with_handle` override means we never actually hit.
struct StubHandler;

impl GraphicsPipelineHandler for StubHandler {
    fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}
    fn on_ready(&mut self, _negotiated: &CapabilitySet) {
        warn!("EGFX StubHandler::on_ready — build_server_with_handle should have replaced this");
    }
}

/// Rewrite AVCC (4-byte length-prefixed NALs) to Annex-B (`00 00 00 01` start
/// codes), prepending SPS/PPS on keyframes. Only used when `MACRDP_H264_ANNEXB`
/// selects Annex-B framing.
fn avcc_to_annex_b(avcc: &[u8], parameter_sets: &[Vec<u8>], is_keyframe: bool) -> Vec<u8> {
    const START_CODE: [u8; 4] = [0, 0, 0, 1];
    let mut out = Vec::with_capacity(avcc.len() + 64);

    if is_keyframe {
        for ps in parameter_sets {
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(ps);
        }
    }

    let mut i = 0;
    while i + 4 <= avcc.len() {
        let nal_len = u32::from_be_bytes([avcc[i], avcc[i + 1], avcc[i + 2], avcc[i + 3]]) as usize;
        i += 4;
        if i + nal_len > avcc.len() {
            warn!(
                avcc_len = avcc.len(),
                offset = i,
                nal_len,
                "AVCC NAL length overflows buffer; truncating"
            );
            break;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&avcc[i..i + nal_len]);
        i += nal_len;
    }
    out
}

/// The AVC420 region of a whole `width` x `height` frame. Its right and bottom
/// edges are exclusive (`Avc420Region`, MS-RDPEGFX `RDPGFX_RECT16`),
/// so they are the frame size: with `width - 1` / `height - 1` the client never
/// paints the last pixel column and row. QP 22 / quality 100 are first-light
/// defaults.
fn frame_region(width: u16, height: u16) -> Avc420Region {
    Avc420Region::full_frame(width, height, 22)
}

/// AVC420 region rectangles for a frame of `width` x `height`: the tiles of
/// `regions` (lossless text refinement), or the whole frame
/// ([`frame_region`]). Edges are exclusive, as in `frame_region`; a tile
/// stops at the frame edge.
fn avc420_regions(regions: &Regions, width: u16, height: u16) -> Vec<Avc420Region> {
    match regions {
        Regions::Tiles(grid) if grid.size() == (u32::from(width), u32::from(height)) => grid
            .rects()
            .into_iter()
            .map(|r| {
                Avc420Region::new(
                    r.x,
                    r.y,
                    r.x.saturating_add(r.w).min(width),
                    r.y.saturating_add(r.h).min(height),
                    22,
                    100,
                )
            })
            .filter(|r| r.right > r.left && r.bottom > r.top)
            .collect(),
        _ => vec![frame_region(width, height)],
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ack_lag_limit_tcp_is_off_unless_configured() {
        // TCP with N = 0 never drops, flush or not.
        assert_eq!(super::ack_lag_limit(false, 30, 0, false), 0);
        assert_eq!(super::ack_lag_limit(false, 30, 0, true), 0);
        // TCP with N > 0 caps captures at N.
        assert_eq!(super::ack_lag_limit(false, 30, 4, false), 4);
    }

    #[test]
    fn ack_lag_limit_exempts_tcp_flush_frames() {
        assert_eq!(super::ack_lag_limit(false, 30, 4, true), 0);
    }

    #[test]
    fn ack_lag_limit_udp_always_caps() {
        // The UDP tunnel keeps its own limit whatever the TCP setting, and
        // flush re-submits stay capped there as they always were.
        for tcp in [0, 4] {
            for flush in [false, true] {
                assert_eq!(super::ack_lag_limit(true, 30, tcp, flush), 30);
            }
        }
    }

    use super::*;

    /// Multi-monitor: each encoder gets its monitor's area share of the link
    /// target, so the link carries the target, not a multiple of it.
    #[test]
    fn each_monitor_gets_its_area_share_of_the_bitrate() {
        // 1920x1080 + 1366x768: 2,073,600 + 1,049,088 pixels.
        let total = 2_073_600.0 + 1_049_088.0;
        let primary = share_bps(6_000_000, 2_073_600.0 / total);
        let secondary = share_bps(6_000_000, 1_049_088.0 / total);
        assert_eq!((primary, secondary), (3_984_260, 2_015_740));
        assert!((primary + secondary).abs_diff(6_000_000) <= 1);
        // One monitor keeps the whole target; a tiny share never reaches 0.
        assert_eq!(share_bps(6_000_000, 1.0), 6_000_000);
        assert_eq!(share_bps(1, 0.001), 1);
    }

    #[test]
    fn the_frame_region_covers_the_last_column_and_row() {
        let region = frame_region(1280, 720);
        assert_eq!((region.left, region.top), (0, 0));
        // Exclusive edges: the region includes column 1279 and row 719.
        assert_eq!((region.right, region.bottom), (1280, 720));
        let rect = region.to_rectangle();
        assert_eq!((rect.right, rect.bottom), (1280, 720));
    }

    #[test]
    fn avc420_tile_regions_reach_the_right_and_bottom_edges() {
        // 1000 x 700: 31 x 21 tiles of about 32 px, the last ones ending at
        // the frame edge.
        let (w, h) = (1000u16, 700u16);
        let mut all = refine::TileGrid::new(u32::from(w), u32::from(h));
        all.mark_all();
        let regions = avc420_regions(&Regions::Tiles(all), w, h);
        assert_eq!(regions.len(), 21, "one run per tile row");
        assert!(regions.iter().all(|r| r.left == 0 && r.right == w));
        assert_eq!(regions.first().map(|r| r.top), Some(0));
        assert_eq!(regions.last().map(|r| r.bottom), Some(h));
        // Rows meet without a gap or an overlap.
        for pair in regions.windows(2) {
            assert_eq!(pair[0].bottom, pair[1].top);
        }
        assert!(regions
            .iter()
            .all(|r| (r.quantization_parameter, r.quality) == (22, 100)));
    }

    #[test]
    fn avc420_regions_of_one_tile_or_the_whole_frame() {
        let (w, h) = (1280u16, 720u16);
        let mut one = refine::TileGrid::new(u32::from(w), u32::from(h));
        let (cols, rows) = one.cols_rows();
        one.mark_all();
        for row in 0..rows {
            for col in 0..cols {
                if (col, row) != (cols - 1, rows - 1) {
                    one.unset(col, row);
                }
            }
        }
        let regions = avc420_regions(&Regions::Tiles(one), w, h);
        assert_eq!(regions.len(), 1);
        assert_eq!(
            (
                regions[0].left,
                regions[0].top,
                regions[0].right,
                regions[0].bottom
            ),
            (1248, 687, 1280, 720)
        );
        // The whole frame, or a grid of another size: the frame region.
        assert_eq!(
            avc420_regions(&Regions::Whole, w, h),
            vec![frame_region(w, h)]
        );
        let other = refine::TileGrid::new(640, 480);
        assert_eq!(
            avc420_regions(&Regions::Tiles(other), w, h),
            vec![frame_region(w, h)]
        );
    }

    /// #211: the iOS client sends two capsets this build can't parse. The log
    /// line must say which versions they are, and the flags, without dumping
    /// the body.
    #[test]
    fn unparsed_capsets_log_version_and_flags_only() {
        use ironrdp_egfx::pdu::{CapabilityVersion, RawCapabilitySet};

        // An undocumented "Azure" version FreeRDP knows about: unknown here.
        let azure =
            RawCapabilitySet::new(CapabilityVersion(0x000B_0101), vec![0x20, 0x00, 0x00, 0x00]);
        assert!(matches!(azure.parsed(), Ok(None)));
        assert_eq!(
            describe_unparsed_capset(azure.version.0, &azure.data, "unknown version"),
            "version=0x000b0101 flags=0x00000020 len=4 (unknown version)"
        );

        // A known version with a body too short to hold its flags word.
        let short = RawCapabilitySet::new(CapabilityVersion::V10_7, vec![0x01]);
        let e = short.parsed().unwrap_err();
        assert_eq!(
            describe_unparsed_capset(short.version.0, &short.data, &format!("decode error: {e}")),
            format!("version=0x000a0701 flags=none len=1 (decode error: {e})")
        );

        // A long body still logs only the flags word.
        let long = describe_unparsed_capset(0x000B_0300, &[0xAA; 4096], "unknown version");
        assert_eq!(
            long,
            "version=0x000b0300 flags=0xaaaaaaaa len=4096 (unknown version)"
        );
    }

    fn recovery_params() -> RecoveryParams {
        RecoveryParams {
            active_window: Duration::from_millis(500),
            ack_stall: Duration::from_millis(200),
            min_recovery_interval: Duration::from_millis(1000),
        }
    }

    // Convenience: build a Duration in ms for the table below.
    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn recovery_fires_on_ack_stall_while_shipping_on_lossy() {
        let p = recovery_params();
        // Actively shipping (30ms), acks silent (300ms > 200), past rate-limit
        // (5s), acks not suspended, EGFX on the lossy tunnel → force a recovery IDR.
        assert!(should_force_recovery_idr(
            ms(30),
            ms(300),
            ms(5000),
            false,
            true,
            &p
        ));
    }

    #[test]
    fn recovery_suppressed_when_acks_suspended() {
        let p = recovery_params();
        // queueDepth==0xFFFFFFFF → acks_suspended: loss can't be inferred.
        assert!(!should_force_recovery_idr(
            ms(30),
            ms(300),
            ms(5000),
            true,
            true,
            &p
        ));
    }

    #[test]
    fn recovery_never_on_reliable_or_tcp() {
        let p = recovery_params();
        // egfx_on_lossy=false (TCP / reliable tunnel): a missing ack is congestion,
        // not loss — an IDR would worsen it, so never fire.
        assert!(!should_force_recovery_idr(
            ms(30),
            ms(300),
            ms(5000),
            false,
            false,
            &p
        ));
    }

    #[test]
    fn recovery_not_when_acks_fresh() {
        let p = recovery_params();
        // since_ack (50ms) below ack_stall (200ms): acks still flowing, no loss.
        assert!(!should_force_recovery_idr(
            ms(30),
            ms(50),
            ms(5000),
            false,
            true,
            &p
        ));
    }

    #[test]
    fn recovery_not_when_idle_not_shipping() {
        let p = recovery_params();
        // since_ship (2s) above active_window (500ms): static screen, nothing to
        // lose — the periodic IDR backstops; don't force.
        assert!(!should_force_recovery_idr(
            ms(2000),
            ms(300),
            ms(5000),
            false,
            true,
            &p
        ));
    }

    #[test]
    fn recovery_rate_limited() {
        let p = recovery_params();
        // since_recovery (200ms) below min_recovery_interval (1000ms): just forced
        // one; don't storm IDRs even if acks are still silent.
        assert!(!should_force_recovery_idr(
            ms(30),
            ms(300),
            ms(200),
            false,
            true,
            &p
        ));
    }

    #[test]
    fn recovery_thresholds_are_inclusive() {
        let p = recovery_params();
        // Exactly at the boundaries: since_ship == active_window (<=), since_ack ==
        // ack_stall (>=), since_recovery == min_recovery_interval (>=) → fires.
        assert!(should_force_recovery_idr(
            ms(500),
            ms(200),
            ms(1000),
            false,
            true,
            &p
        ));
    }

    // ---- EGFX-over-UDP → TCP watchdog (`should_demigrate_to_tcp`) ----
    // Arg order: since_ship, since_ack, acks_suspended, egfx_on_udp, egfx_on_lossy,
    // already_demigrated, active_window, wedge_timeout.
    const WD_ACTIVE: Duration = Duration::from_millis(1000);
    const WD_WEDGE: Duration = Duration::from_millis(3000);

    /// The two-tunnel live case (2026-11-24): no frame (so no ack) for 5 s before
    /// the Soft-Sync moved EGFX onto the reliable tunnel, then the first frame
    /// 19 ms later. Ack silence counts from the move, so the watchdog stays quiet.
    #[test]
    fn watchdog_counts_ack_silence_from_the_move_onto_udp() {
        let now = Instant::now();
        let last_ack = now - Duration::from_millis(5062);
        let moved = now - Duration::from_millis(19);
        let since_ack = udp_watchdog_since_ack(now, last_ack, Some(moved));
        assert_eq!(since_ack, Duration::from_millis(19));
        assert!(!should_demigrate_to_tcp(
            Duration::ZERO,
            since_ack,
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
        // Measured from the last ack, as before, it would have fired.
        assert!(should_demigrate_to_tcp(
            Duration::ZERO,
            now.saturating_duration_since(last_ack),
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_ack_silence_still_grows_after_the_move() {
        let now = Instant::now();
        // An ack after the move counts from that ack.
        let moved = now - Duration::from_millis(4000);
        let acked = now - Duration::from_millis(500);
        assert_eq!(
            udp_watchdog_since_ack(now, acked, Some(moved)),
            Duration::from_millis(500)
        );
        // No ack since the move: silence counts from the move, so a real wedge
        // still trips the watchdog.
        let stale_ack = now - Duration::from_millis(9000);
        let since_ack = udp_watchdog_since_ack(now, stale_ack, Some(moved));
        assert_eq!(since_ack, Duration::from_millis(4000));
        assert!(should_demigrate_to_tcp(
            Duration::ZERO,
            since_ack,
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
        // Not on UDP yet: from the last ack, unchanged.
        assert_eq!(
            udp_watchdog_since_ack(now, acked, None),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn watchdog_fires_on_reliable_udp_wedge_while_shipping() {
        // Reliable UDP (on_udp && !on_lossy), actively shipping (30ms), acks silent
        // past the wedge timeout (4s > 3s), not suspended, not yet de-migrated → fire.
        assert!(should_demigrate_to_tcp(
            ms(30),
            ms(4000),
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_never_on_tcp() {
        // egfx_on_udp=false (plain TCP): socket backpressure paces us; nothing to do.
        assert!(!should_demigrate_to_tcp(
            ms(30),
            ms(4000),
            false,
            false,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_never_on_lossy_tunnel() {
        // egfx_on_lossy=true: the lossy tunnel uses ack-driven IDR recovery, not
        // de-migration (a dropped frame there is real loss, not a wedge).
        assert!(!should_demigrate_to_tcp(
            ms(30),
            ms(4000),
            false,
            true,
            true,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_suppressed_when_acks_suspended() {
        // queueDepth==0xFFFFFFFF → a wedge can't be inferred from ack-staleness.
        assert!(!should_demigrate_to_tcp(
            ms(30),
            ms(4000),
            true,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_latches_one_way() {
        // already_demigrated=true: fire once per connection, never flap back.
        assert!(!should_demigrate_to_tcp(
            ms(30),
            ms(4000),
            false,
            true,
            false,
            true,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_not_when_acks_fresh() {
        // since_ack (500ms) below the wedge timeout (3s): acks still flowing.
        assert!(!should_demigrate_to_tcp(
            ms(30),
            ms(500),
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_not_when_static_screen() {
        // since_ship (2s) above active_window (1s): the screen went static, so silent
        // acks are normal — not a wedge. Heals on the next activity if still wedged.
        assert!(!should_demigrate_to_tcp(
            ms(2000),
            ms(4000),
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    #[test]
    fn watchdog_thresholds_are_inclusive() {
        // since_ship == active_window (<=), since_ack == wedge_timeout (>=) → fires.
        assert!(should_demigrate_to_tcp(
            ms(1000),
            ms(3000),
            false,
            true,
            false,
            false,
            WD_ACTIVE,
            WD_WEDGE
        ));
    }

    // ---- adaptive bitrate AIMD (`aimd_bitrate`) ----
    // (current, loss_delta, floor, ceiling, increase, decrease)
    #[test]
    fn aimd_decreases_multiplicatively_on_loss() {
        // 10 Mbps, loss this interval, 0.7 factor → 7 Mbps (above the 1 Mbps floor).
        assert_eq!(
            aimd_bitrate(10_000_000, 3, 1_000_000, 10_000_000, 500_000, 0.7),
            7_000_000
        );
    }

    #[test]
    fn aimd_decrease_clamps_to_floor() {
        // Already near the floor; a further cut can't go below it.
        assert_eq!(
            aimd_bitrate(1_200_000, 5, 1_000_000, 10_000_000, 500_000, 0.7),
            1_000_000
        );
    }

    #[test]
    fn aimd_increases_additively_when_clean() {
        // No loss → climb by the step.
        assert_eq!(
            aimd_bitrate(5_000_000, 0, 1_000_000, 10_000_000, 500_000, 0.7),
            5_500_000
        );
    }

    #[test]
    fn aimd_increase_clamps_to_ceiling() {
        // Near the ceiling; the additive step can't exceed it.
        assert_eq!(
            aimd_bitrate(9_800_000, 0, 1_000_000, 10_000_000, 500_000, 0.7),
            10_000_000
        );
    }

    #[test]
    fn aimd_at_ceiling_clean_is_stable() {
        // At the ceiling on a clean interval → unchanged (caller treats == as no-op).
        assert_eq!(
            aimd_bitrate(10_000_000, 0, 1_000_000, 10_000_000, 500_000, 0.7),
            10_000_000
        );
    }

    #[test]
    fn aimd_at_floor_with_loss_is_stable() {
        // At the floor under continued loss → stays at the floor (choppy-but-alive).
        assert_eq!(
            aimd_bitrate(1_000_000, 9, 1_000_000, 10_000_000, 500_000, 0.7),
            1_000_000
        );
    }

    // ---- IDR backoff (`idr_backoff_decision`) ----
    // (loss, new_target, ceiling, backed_off)
    #[test]
    fn idr_stretches_when_congestion_starts() {
        // Loss begins, not yet backed off → suppress the periodic IDR.
        assert_eq!(
            idr_backoff_decision(true, 7_000_000, 10_000_000, false),
            IdrBackoff::Stretch
        );
    }

    #[test]
    fn idr_holds_while_already_backed_off_under_loss() {
        // Still losing, already suppressed → nothing to change.
        assert_eq!(
            idr_backoff_decision(true, 5_000_000, 10_000_000, true),
            IdrBackoff::Hold
        );
    }

    #[test]
    fn idr_holds_during_clean_climbback_below_ceiling() {
        // Recovering (no loss) but not yet at the ceiling → keep suppressed (don't
        // inject a keyframe mid-recovery).
        assert_eq!(
            idr_backoff_decision(false, 8_000_000, 10_000_000, true),
            IdrBackoff::Hold
        );
    }

    #[test]
    fn idr_restores_on_full_recovery() {
        // Clean AND back at the ceiling while backed off → restore + recovery IDR.
        assert_eq!(
            idr_backoff_decision(false, 10_000_000, 10_000_000, true),
            IdrBackoff::Restore
        );
    }

    #[test]
    fn idr_no_op_when_never_backed_off() {
        // Clean at ceiling but never suppressed → nothing to do.
        assert_eq!(
            idr_backoff_decision(false, 10_000_000, 10_000_000, false),
            IdrBackoff::Hold
        );
    }

    // retransmit_is_lossy(on_udp, retransmit_delta, tolerance)
    #[test]
    fn retransmit_tolerance_ignores_sporadic_wireless_loss() {
        // Default tolerance 2: up to 2 retransmits/interval is background wireless loss,
        // NOT congestion — so a sporadic single/double retransmit no longer ratchets the
        // bitrate down, and the controller can still climb under it.
        assert!(!retransmit_is_lossy(true, 0, 2));
        assert!(!retransmit_is_lossy(true, 1, 2));
        assert!(!retransmit_is_lossy(true, 2, 2)); // at tolerance → still tolerated
        assert!(retransmit_is_lossy(true, 3, 2)); // above tolerance → real loss → back off
                                                  // Video on TCP: the listener's retransmits are another flow's, whatever
                                                  // their number (an unauthenticated peer's, say).
        assert!(!retransmit_is_lossy(false, 128, 2));
        assert!(!retransmit_is_lossy(false, 1, 0));
        // tolerance 0 restores the old "any retransmit = loss" behaviour.
        assert!(!retransmit_is_lossy(true, 0, 0));
        assert!(retransmit_is_lossy(true, 1, 0));
    }

    // congested_hysteresis(ewma_lag, high, low, ceiling, trend, retransmit_lossy, acks_usable, currently)
    // These tests pass an infinite ceiling + DelayTrend::Unknown = the original level-only rule.
    #[test]
    fn hysteresis_enters_only_above_high() {
        // Not yet congested: enter only once the smoothed lag clears the HIGH mark.
        assert!(!congested_hysteresis(
            10.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            false
        )); // below high
        assert!(!congested_hysteresis(
            12.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            false
        )); // exactly at
        assert!(congested_hysteresis(
            13.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            false
        )); // above high
    }

    #[test]
    fn hysteresis_stays_until_below_low() {
        // Already congested: stay through the (low, high] band, exit at or below low.
        assert!(congested_hysteresis(
            9.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            true
        )); // in the band → stay
        assert!(congested_hysteresis(
            7.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            true
        )); // just above low → stay
        assert!(!congested_hysteresis(
            6.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            true
        )); // at low → exit
        assert!(!congested_hysteresis(
            5.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            true
        )); // below low → exit
    }

    #[test]
    fn hysteresis_retransmit_forces_congested() {
        // Loss above the tolerance is a definite loss → congested regardless of lag/acks.
        assert!(congested_hysteresis(
            0.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            true,
            true,
            false
        ));
        assert!(congested_hysteresis(
            0.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            true,
            false,
            false
        )); // even acks-unusable
    }

    #[test]
    fn hysteresis_ignores_lag_when_acks_unusable() {
        // Acks suspended / cold-start: lag uninferable → not congested (no retransmit),
        // and a stale-high EWMA can't keep an episode latched.
        assert!(!congested_hysteresis(
            10_000.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            false,
            false
        ));
        assert!(!congested_hysteresis(
            10_000.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            false,
            true
        ));
    }

    #[test]
    fn hysteresis_transport_specific_high() {
        // Same smoothed lag enters congestion at the UDP high (8) but not the TCP high
        // (12) — TCP's send buffer adds baseline depth, so it needs a higher mark.
        assert!(congested_hysteresis(
            10.0,
            8.0,
            4.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            false
        )); // UDP
        assert!(!congested_hysteresis(
            10.0,
            12.0,
            6.0,
            f64::INFINITY,
            DelayTrend::Unknown,
            false,
            true,
            false
        )); // TCP
    }

    #[test]
    fn resync_drain_holds_until_the_client_catches_up_or_the_cap() {
        let t0 = Instant::now();
        let until = Some(t0 + RESYNC_DRAIN_MAX);
        // Not pressed → ship normally.
        assert_eq!(resync_drain_step(None, t0, 100, 90), ResyncDrain::Off);
        // Pressed, 10 frames still in the client's decoder → hold.
        assert_eq!(resync_drain_step(until, t0, 100, 90), ResyncDrain::Hold);
        assert_eq!(
            resync_drain_step(until, t0 + ms(1_999), 100, 99),
            ResyncDrain::Hold
        );
        // Everything shipped is acked → done (ship the IDR now).
        assert_eq!(
            resync_drain_step(until, t0 + ms(300), 100, 100),
            ResyncDrain::Done
        );
        // Acks never catch up (suspended, or a stuck client) → the cap ends it.
        assert_eq!(
            resync_drain_step(until, t0 + RESYNC_DRAIN_MAX, 100, 40),
            ResyncDrain::Done
        );
    }

    fn delay_samples(v: &[f64]) -> VecDeque<f64> {
        v.iter().copied().collect()
    }

    #[test]
    fn delay_trend_classifies_rising_falling_flat_and_unknown() {
        // Fewer than two windows → Unknown (level-only fallback).
        assert_eq!(
            delay_trend(&delay_samples(&[10.0, 50.0, 90.0, 130.0, 170.0]), 20.0),
            DelayTrend::Unknown
        );
        // The measured mstsc plateau at 3 Mbit/s (11-12): flat.
        assert_eq!(
            delay_trend(
                &delay_samples(&[123.0, 121.0, 118.0, 120.0, 122.0, 121.0]),
                20.0
            ),
            DelayTrend::Flat
        );
        // The measured ramp into it (72, 72, 80 → 99, 103, 150): rising.
        assert_eq!(
            delay_trend(
                &delay_samples(&[72.0, 72.0, 80.0, 99.0, 103.0, 150.0]),
                20.0
            ),
            DelayTrend::Rising
        );
        // A back-off draining a queue: falling.
        assert_eq!(
            delay_trend(
                &delay_samples(&[300.0, 280.0, 260.0, 200.0, 170.0, 140.0]),
                20.0
            ),
            DelayTrend::Falling
        );
        // One jittery sample at the window edge doesn't flip it: the halves
        // are averaged (110 vs 120 = +10, Flat), though the endpoints alone
        // differ by 60.
        assert_eq!(
            delay_trend(
                &delay_samples(&[100.0, 130.0, 100.0, 100.0, 100.0, 160.0]),
                20.0
            ),
            DelayTrend::Flat
        );
        // Exactly the dead band either way is still Flat.
        assert_eq!(
            delay_trend(
                &delay_samples(&[100.0, 100.0, 100.0, 120.0, 120.0, 120.0]),
                20.0
            ),
            DelayTrend::Flat
        );
    }

    #[test]
    fn delay_pressure_needs_growth_below_the_ceiling() {
        // Above high: only Rising (or Unknown, the old rule) is pressure.
        assert!(delay_pressure(150.0, 100.0, 400.0, DelayTrend::Rising));
        assert!(delay_pressure(150.0, 100.0, 400.0, DelayTrend::Unknown));
        assert!(!delay_pressure(150.0, 100.0, 400.0, DelayTrend::Flat));
        assert!(!delay_pressure(150.0, 100.0, 400.0, DelayTrend::Falling));
        // Above the ceiling: always pressure.
        for t in [
            DelayTrend::Flat,
            DelayTrend::Falling,
            DelayTrend::Rising,
            DelayTrend::Unknown,
        ] {
            assert!(delay_pressure(450.0, 100.0, 400.0, t));
        }
        // Below high: never.
        assert!(!delay_pressure(90.0, 100.0, 400.0, DelayTrend::Rising));
        // A flat episode ends below the ceiling; a moving one holds until `low`.
        assert!(!congested_hysteresis(
            150.0,
            100.0,
            50.0,
            400.0,
            DelayTrend::Flat,
            false,
            true,
            true
        ));
        assert!(congested_hysteresis(
            150.0,
            100.0,
            50.0,
            400.0,
            DelayTrend::Falling,
            false,
            true,
            true
        ));
        assert!(congested_hysteresis(
            450.0,
            100.0,
            50.0,
            400.0,
            DelayTrend::Flat,
            false,
            true,
            true
        ));
        // Loss still forces it regardless.
        assert!(congested_hysteresis(
            0.0,
            100.0,
            50.0,
            400.0,
            DelayTrend::Flat,
            true,
            true,
            false
        ));
    }

    /// Result of [`simulate_adaptive`]: bitrate per interval and how many
    /// intervals sat at the floor (where the fps floor engages).
    struct AdaptiveSim {
        bps: Vec<u32>,
        at_floor_intervals: usize,
        decreases: usize,
        max_ewma: f64,
    }

    /// Which controller [`simulate_adaptive`] runs.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SimMode {
        /// The pre-2026-11-12 level-only controller.
        Old,
        /// The trend gate alone (the first live round of this fix).
        TrendOnly,
        /// The trend gate plus decrease spacing and the slow approach.
        Full,
    }

    /// Closed-loop run of the controller's pure decision chain (EWMA → trend →
    /// hysteresis → rate action → decrease spacing → AIMD with the slow
    /// approach) at the production defaults and the 300 ms interval, against a
    /// `link` model mapping (interval, current bitrate) to the delay sample.
    fn simulate_adaptive(
        intervals: usize,
        mode: SimMode,
        mut link: impl FnMut(usize, u32) -> f64,
    ) -> AdaptiveSim {
        let (floor, ceiling_bps, inc, dec) = (500_000u32, 3_000_000u32, 250_000u32, 0.7f32);
        let (high, low, ceiling_ms, rise, alpha) = (100.0, 50.0, 400.0, 20.0, 0.3);
        let interval = ms(300);
        let mut target = ceiling_bps;
        let mut ewma = 0.0;
        let mut samples = VecDeque::new();
        let mut congested = false;
        let mut last_decrease: Option<Duration> = None;
        let mut congestion_bps: Option<u32> = None;
        let mut in_episode = false;
        let mut sim = AdaptiveSim {
            bps: Vec::new(),
            at_floor_intervals: 0,
            decreases: 0,
            max_ewma: 0.0,
        };
        for i in 0..intervals {
            let now = interval * i as u32;
            let sample = link(i, target);
            ewma = alpha * sample + (1.0 - alpha) * ewma;
            sim.max_ewma = sim.max_ewma.max(ewma);
            if samples.len() >= 2 * DELAY_TREND_WINDOW {
                samples.pop_front();
            }
            samples.push_back(sample);
            let (trend, ceil) = if mode == SimMode::Old {
                (DelayTrend::Unknown, f64::INFINITY)
            } else {
                (delay_trend(&samples, rise), ceiling_ms)
            };
            congested = congested_hysteresis(ewma, high, low, ceil, trend, false, true, congested);
            let mut action = rate_action(ewma, high, ceil, trend, false, true, congested);
            if mode == SimMode::Full
                && action == RateAction::Decrease
                && hold_trend_decrease(
                    false,
                    ewma,
                    ceil,
                    trend,
                    last_decrease.map(|t| now - t),
                    TREND_DECREASE_SPACING,
                )
            {
                action = RateAction::Hold;
            }
            target = match action {
                RateAction::Hold => target,
                RateAction::Decrease => {
                    sim.decreases += 1;
                    note_decrease(&mut in_episode, &mut congestion_bps, target);
                    last_decrease = Some(now);
                    aimd_bitrate(target, 1, floor, ceiling_bps, inc, dec)
                }
                RateAction::Increase => {
                    in_episode = false;
                    let step = if mode == SimMode::Full {
                        increase_step(target, congestion_bps, inc)
                    } else {
                        inc
                    };
                    aimd_bitrate(target, 0, floor, ceiling_bps, step, dec)
                }
            };
            if target <= floor && congested {
                sim.at_floor_intervals += 1;
            }
            sim.bps.push(target);
        }
        sim
    }

    #[test]
    fn adaptive_controller_does_not_oscillate_on_mstsc_decode_depth() {
        // THE 11-12 LAN STUTTER: mstsc keeps ~10 frames of 1080p60 video in
        // its decoder, so the measured delay ramps to ~120 ms and sits there
        // regardless of bitrate (it stayed 118-148 ms from 3 down to
        // 0.5 Mbit/s). Model: a ramp then a flat 120 ms with the measured ±5 ms
        // jitter, independent of the bitrate. 60 intervals = 18 s of video.
        let jitter = [3.0, -2.0, -5.0, 0.0, 2.0, 1.0, -3.0, 4.0];
        let mstsc = |i: usize, _bps: u32| {
            if i < 6 {
                20.0 + 20.0 * i as f64
            } else {
                120.0 + jitter[i % jitter.len()]
            }
        };
        let fixed = simulate_adaptive(60, SimMode::Full, mstsc);
        // Never reaches the floor (so the 10 fps cap never engages) and
        // spends the second half at or near the 3 Mbit/s ceiling.
        assert_eq!(
            fixed.at_floor_intervals, 0,
            "fixed controller hit the floor: {:?}",
            fixed.bps
        );
        assert!(
            fixed.bps[30..].iter().all(|&b| b >= 2_500_000),
            "{:?}",
            fixed.bps
        );
        assert!(
            fixed.decreases <= 3,
            "{} decreases: {:?}",
            fixed.decreases,
            fixed.bps
        );
        // The old level-only rule on the same input is what stuttered: it
        // keeps cutting and reaches the floor.
        let old = simulate_adaptive(60, SimMode::Old, mstsc);
        assert!(
            old.at_floor_intervals > 0,
            "old controller never hit the floor: {:?}",
            old.bps
        );
    }

    /// A bottleneck of `capacity_bps` with an infinite buffer: each interval
    /// the queue grows (or drains) by the over/under-send, in ms of link time.
    fn thin_link(capacity_bps: u32) -> impl FnMut(usize, u32) -> f64 {
        let mut queue_ms = 0.0f64;
        move |_i, bps| {
            let interval_ms = 300.0;
            queue_ms +=
                interval_ms * (f64::from(bps) - f64::from(capacity_bps)) / f64::from(capacity_bps);
            queue_ms = queue_ms.max(0.0);
            queue_ms
        }
    }

    #[test]
    fn adaptive_controller_still_tracks_a_thin_link() {
        // A 1.5 Mbit/s VPN-class bottleneck, starting at the 3 Mbit/s
        // ceiling: the queue grows while over capacity, so the trend sees it.
        let sim = simulate_adaptive(200, SimMode::Full, thin_link(1_500_000));
        assert!(sim.decreases > 0);
        // Settles around the capacity: over the last 30 s (100 intervals) the
        // average stays within 60-120% of it, and the delay stays bounded
        // well below the hard ceiling's order of magnitude.
        let tail = &sim.bps[100..];
        let avg = tail.iter().map(|&b| f64::from(b)).sum::<f64>() / tail.len() as f64;
        assert!(
            (900_000.0..=1_800_000.0).contains(&avg),
            "avg {avg} bps: {:?}",
            tail
        );
        assert!(
            sim.max_ewma < 1_000.0,
            "queue ran away: max ewma {}",
            sim.max_ewma
        );
    }

    #[test]
    fn adaptive_controller_still_backs_off_a_saturated_link() {
        // The 2026-07-04 lab case: a 500 Kbit/s pipe at a 3 Mbit/s start. The
        // queue climbs fast; the controller must cut to the floor quickly.
        let sim = simulate_adaptive(60, SimMode::Full, thin_link(500_000));
        let first_floor = sim.bps.iter().position(|&b| b <= 500_000);
        assert!(matches!(first_floor, Some(i) if i <= 15), "{:?}", sim.bps);
        // And it backs off exactly as the old level-only controller did: on
        // a growing queue the trend is Rising, so nothing here changed. (The
        // model's 6x overshoot builds a multi-second queue before any
        // controller can react; that part is the link, not the rule.)
        let old = simulate_adaptive(60, SimMode::Old, thin_link(500_000));
        assert_eq!(sim.bps, old.bps);
    }

    #[test]
    fn the_idr_backoff_stretch_is_bounded() {
        // 60 fps with the default 2 s interval (120 frames): ten seconds.
        assert_eq!(stretched_keyframe_interval(60, 120), 600);
        // Always longer than the normal interval, even when that is long.
        assert_eq!(stretched_keyframe_interval(60, 900), 901);
        // Never the old ~10 minutes.
        assert!(stretched_keyframe_interval(60, 120) < 60 * 600);
    }

    #[test]
    fn trend_decreases_are_spaced_and_the_climb_slows_near_the_last_congestion() {
        let s = TREND_DECREASE_SPACING;
        // A rising-delay cut within the spacing of the last one is held…
        assert!(hold_trend_decrease(
            false,
            150.0,
            400.0,
            DelayTrend::Rising,
            Some(ms(300)),
            s
        ));
        // …but not once the spacing has passed, nor for the first cut.
        assert!(!hold_trend_decrease(
            false,
            150.0,
            400.0,
            DelayTrend::Rising,
            Some(s),
            s
        ));
        assert!(!hold_trend_decrease(
            false,
            150.0,
            400.0,
            DelayTrend::Rising,
            None,
            s
        ));
        // Never held: loss, above the ceiling, or the level-only fallback.
        assert!(!hold_trend_decrease(
            true,
            150.0,
            400.0,
            DelayTrend::Rising,
            Some(ms(300)),
            s
        ));
        assert!(!hold_trend_decrease(
            false,
            450.0,
            400.0,
            DelayTrend::Rising,
            Some(ms(300)),
            s
        ));
        assert!(!hold_trend_decrease(
            false,
            150.0,
            400.0,
            DelayTrend::Unknown,
            Some(ms(300)),
            s
        ));

        // Full step until 80% of where the last episode began, a fifth up to
        // 125% of it, then the full step again.
        assert_eq!(increase_step(1_000_000, None, 250_000), 250_000);
        assert_eq!(increase_step(1_500_000, Some(2_500_000), 250_000), 250_000);
        assert_eq!(increase_step(2_000_000, Some(2_500_000), 250_000), 50_000);
        assert_eq!(increase_step(2_900_000, Some(2_500_000), 250_000), 50_000);
        assert_eq!(increase_step(3_124_999, Some(2_500_000), 250_000), 50_000);
        assert_eq!(increase_step(3_125_000, Some(2_500_000), 250_000), 250_000);
    }

    #[test]
    fn the_climb_is_fast_again_past_a_low_trouble_point() {
        // The 26–27 Nov ratchet on the mini: an episode began while the target
        // was still low (750 kbit/s), so the trouble point sat at 750 kbit/s
        // and, with no top to the slow band, every step from 600 kbit/s to the
        // 3 Mbit/s ceiling was a fifth (2,400 kbit/s / 50 kbit/s = 48 steps,
        // about 14 s at 300 ms with nothing else going on, and any cut in
        // between started it over from lower). Now only the band around the
        // trouble point is slow.
        let (ceiling, inc) = (3_000_000u32, 250_000u32);
        let point = Some(750_000);
        let mut target = 525_000u32;
        let mut steps = 0;
        let mut slow = 0;
        while target < ceiling {
            let step = increase_step(target, point, inc);
            if step < inc {
                slow += 1;
            }
            target = aimd_bitrate(target, 0, 500_000, ceiling, step, 0.7);
            steps += 1;
        }
        assert!(slow <= 8, "slow steps {slow}");
        assert!(steps <= 20, "steps to the ceiling {steps}");
    }

    /// A client whose decoder falls behind above `capacity_bps`, seen with a
    /// lag of `lag` intervals (frames already in flight still have to be
    /// decoded after a cut — the 11-12 second live round, a reconnected mstsc).
    fn lagged_decoder(capacity_bps: u32, lag: usize) -> impl FnMut(usize, u32) -> f64 {
        let mut queue_ms = 0.0f64;
        let mut line: VecDeque<f64> = VecDeque::new();
        move |_i, bps| {
            queue_ms +=
                300.0 * (f64::from(bps) - f64::from(capacity_bps)) / f64::from(capacity_bps);
            queue_ms = queue_ms.max(0.0);
            line.push_back(queue_ms);
            20.0 + if line.len() > lag {
                line.pop_front().unwrap_or(0.0)
            } else {
                0.0
            }
        }
    }

    #[test]
    fn adaptive_controller_settles_instead_of_sawing_on_a_lagged_decoder() {
        // THE 11-12 SECOND LIVE ROUND: on a reconnected mstsc the delay really
        // grows above ~2 Mbit/s and keeps rising after each cut, so cutting
        // every interval plunged to the floor and the 10 fps cap.
        let tail_avg = |sim: &AdaptiveSim| {
            let t = &sim.bps[60..];
            t.iter().map(|&b| f64::from(b)).sum::<f64>() / t.len() as f64
        };
        let full = simulate_adaptive(200, SimMode::Full, lagged_decoder(2_000_000, 3));
        let trend_only = simulate_adaptive(200, SimMode::TrendOnly, lagged_decoder(2_000_000, 3));
        assert!(
            full.at_floor_intervals * 2 < trend_only.at_floor_intervals,
            "floor intervals: full {} vs trend-only {}",
            full.at_floor_intervals,
            trend_only.at_floor_intervals
        );
        assert!(
            tail_avg(&full) > tail_avg(&trend_only) + 300_000.0,
            "avg {} vs {}",
            tail_avg(&full),
            tail_avg(&trend_only)
        );
        // On the thin links the follow-up never costs throughput or delay
        // against the old controller.
        for cap in [1_000_000u32, 1_500_000, 2_500_000] {
            let f = simulate_adaptive(200, SimMode::Full, thin_link(cap));
            let o = simulate_adaptive(200, SimMode::Old, thin_link(cap));
            let avg =
                |s: &AdaptiveSim| s.bps[100..].iter().map(|&b| f64::from(b)).sum::<f64>() / 100.0;
            assert!(avg(&f) >= avg(&o), "thin {cap}: {} < {}", avg(&f), avg(&o));
            assert!(
                f.max_ewma <= o.max_ewma + 1.0,
                "thin {cap}: {} > {}",
                f.max_ewma,
                o.max_ewma
            );
            assert!(f.at_floor_intervals <= o.at_floor_intervals, "thin {cap}");
        }
    }

    #[test]
    fn the_climb_back_is_fast_until_near_where_the_episode_began() {
        // One congestion episode cut 3 Mbit/s down through several spaced
        // cuts; then the link clears. The trouble point is where the episode
        // BEGAN (3 Mbit/s), so the climb runs at the full step up to 2.4
        // Mbit/s. (Recording each cut instead would put it near the bottom
        // and slow the whole climb to a fifth.)
        let mut in_episode = false;
        let mut point = None;
        for bps in [3_000_000, 2_100_000, 1_470_000, 1_029_000] {
            note_decrease(&mut in_episode, &mut point, bps);
        }
        assert_eq!(point, Some(3_000_000));
        assert_eq!(increase_step(1_029_000, point, 250_000), 250_000);
        assert_eq!(increase_step(2_300_000, point, 250_000), 250_000);
        assert_eq!(increase_step(2_400_000, point, 250_000), 50_000);
        // A new episode after an increase records its own start.
        in_episode = false;
        note_decrease(&mut in_episode, &mut point, 2_600_000);
        assert_eq!(point, Some(2_600_000));
    }

    #[test]
    fn adaptive_controller_backs_off_a_flat_delay_above_the_ceiling() {
        // A backlog that stopped growing at a very high level is still worked
        // down: flat 500 ms is over the 400 ms ceiling.
        let sim = simulate_adaptive(30, SimMode::Full, |_i, _bps| 500.0);
        assert!(sim.decreases >= 5, "{:?}", sim.bps);
    }

    // rate_action(ewma_lag, high, ceiling, trend, retransmit_lossy, acks_usable, congested) — again
    // with an infinite ceiling + DelayTrend::Unknown, i.e. the original level-only rule.
    #[test]
    fn rate_action_decreases_above_high_or_on_retransmit() {
        assert_eq!(
            rate_action(
                13.0,
                12.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                false,
                true,
                true
            ),
            RateAction::Decrease
        ); // lag>high
        assert_eq!(
            rate_action(
                0.0,
                12.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                true,
                true,
                true
            ),
            RateAction::Decrease
        ); // loss>tolerance
        assert_eq!(
            rate_action(
                0.0,
                12.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                true,
                false,
                false
            ),
            RateAction::Decrease
        ); // loss>tolerance, acks unusable
    }

    #[test]
    fn rate_action_holds_in_band_while_congested() {
        // Latched congested but the smoothed lag has decayed below high (decaying through
        // the band) → hold, don't keep cratering. This is the "single spike" fix.
        assert_eq!(
            rate_action(
                9.0,
                12.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                false,
                true,
                true
            ),
            RateAction::Hold
        );
    }

    #[test]
    fn rate_action_increases_when_cleared() {
        // Not congested (cleared below low) → climb back toward the ceiling.
        assert_eq!(
            rate_action(
                2.0,
                12.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                false,
                true,
                false
            ),
            RateAction::Increase
        );
        // Acks unusable (warmup/suspend) with no retransmit → not congested → increase
        // (target is already at ceiling at connect, so this is a clamp-no-op there).
        assert_eq!(
            rate_action(
                99.0,
                12.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                false,
                false,
                false
            ),
            RateAction::Increase
        );
    }

    #[test]
    fn rate_action_climbs_under_tolerated_wireless_loss() {
        // The WiFi-ratchet fix end-to-end: low background loss (delta=1) is below the
        // default tolerance → retransmit_lossy=false → with a low smoothed lag the
        // controller still INCREASES instead of being pinned in decrease.
        let lossy = retransmit_is_lossy(true, 1, 2);
        assert!(!lossy);
        assert_eq!(
            rate_action(
                1.0,
                8.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                lossy,
                true,
                false
            ),
            RateAction::Increase
        );
        // But sustained loss (delta=5) crosses the tolerance → back off.
        let lossy = retransmit_is_lossy(true, 5, 2);
        assert!(lossy);
        assert_eq!(
            rate_action(
                1.0,
                8.0,
                f64::INFINITY,
                DelayTrend::Unknown,
                lossy,
                true,
                true
            ),
            RateAction::Decrease
        );
    }

    // ---- Blank-presentation detector (reconnect-blank resize dance) ----

    /// `(zero_streak, nonzero_streak, max_nonzero_streak)` — note the first two
    /// are mutually exclusive in reality (either kind of report resets the
    /// other), so a realistic "was presenting, now blank" state is
    /// `qoe(N, 0, M)`. The cumulative window tallies are filled as if the
    /// current streaks are the whole window (the smallest consistent state);
    /// tests exercising the post-attempt deadline or the clean-presentation
    /// latch build richer states directly via struct literal / struct-update.
    fn qoe(zero: u64, nonzero: u64, max_nonzero: u64) -> QoeEvidence {
        QoeEvidence {
            zero_streak: zero,
            nonzero_streak: nonzero,
            max_nonzero_streak: max_nonzero,
            reports_since_reset: zero + nonzero,
            zeros_since_reset: zero,
            nonzero_max_since_reset: nonzero,
            presented_clean: false,
        }
    }

    fn blank_params() -> BlankRecoveryParams {
        BlankRecoveryParams {
            min_qoe_reports: 120,
            // 3 = the production default; the sustained-disarm tests assert
            // against this value directly.
            min_render_reports: 3,
            // Established tier: a run of >= 50 nonzero reports marks a healthy
            // session, which then needs >= 600 all-zero to recover. Both are
            // well clear of the count-based tests' small values so they don't
            // interfere; the established-tier tests assert against these.
            established_render_reports: 50,
            established_min_qoe: 600,
            // Established wall-clock blackout: 30 s since the last nonzero
            // report + >= 16 consecutive zeros. Every test that is NOT
            // exercising this branch passes since_last_nonzero = ms(0), which
            // can never satisfy it.
            established_max_wait: ms(30_000),
            established_wall_reports: 16,
            arm_delay: ms(3000),
            retry_interval: ms(5000),
            // Post-attempt heal-confirmation deadline (8 s, the production
            // default). Existing tests pass acked_since_attempt = false, which
            // keeps this branch inert for them; its own tests set true.
            heal_confirm_deadline: ms(8000),
            max_attempts: 2,
            max_consecutive_drops: 3,
            max_rtt_ms: 80,
            // High so existing count-based tests (which use small
            // `since_connect`) don't trip the wall-clock fast-path; the
            // wall-clock branch has its own dedicated tests.
            blank_max_wait: ms(60000),
            // 3 for the tests (the production default is a more aggressive 1);
            // the wall-clock test asserts against this value.
            blank_min_reports: 3,
            // The production default.
            lapse: (16, ms(6000)),
            // The production defaults (3 zeros within 10 s); the post-attempt
            // tests assert against these values.
            post_attempt_burst_zeros: 3,
            post_attempt_burst_window: ms(10_000),
            reactivate: false,
        }
    }

    /// #269: blank recovery stays off for the client family whose QoE reports
    /// zero decode+render time while presenting, and only for it. The lists are
    /// the capability versions each client advertised in the 2026-11-20 capture
    /// (iOS from #211, macOS from 2026-12-22).
    #[test]
    fn blank_recovery_skips_newer_clients_except_on_macos() {
        use ironrdp_egfx::pdu::CapabilityVersion as V;
        let windows_app_windows = [
            V::V8.0,
            V::V8_1.0,
            V::V10.0,
            V::V10_2.0,
            V::V10_3.0,
            V::V10_4.0,
            V::V10_5.0,
            V::V10_6.0,
            V::V10_7.0,
            0x000B_0101,
            0x000B_0200,
            0x000B_0300,
            0x000B_0500,
        ];
        let mstsc = [
            V::V8.0,
            V::V8_1.0,
            V::V10.0,
            V::V10_2.0,
            V::V10_3.0,
            V::V10_4.0,
            V::V10_5.0,
            V::V10_6.0,
        ];
        let windows_app_macos = [
            V::V8.0,
            V::V8_1.0,
            V::V10.0,
            V::V10_2.0,
            V::V10_3.0,
            V::V10_4.0,
            V::V10_7.0,
            0x000B_0101,
            0x000B_0300,
        ];
        let windows_app_ios_unparsed = [0x000B_0101, 0x000B_0300];
        assert!(render_times_unreliable(false, windows_app_windows));
        assert!(render_times_unreliable(false, windows_app_ios_unparsed));
        // The macOS client and mstsc have had real reconnect-blanks: recovery stays
        // on. The macOS client advertises the iOS one's newest version, so only
        // its platform keeps it on.
        assert!(!render_times_unreliable(true, windows_app_macos));
        assert!(render_times_unreliable(false, windows_app_macos));
        assert!(!render_times_unreliable(false, mstsc));
        assert!(!render_times_unreliable(false, []));
    }

    /// The platform reaches the decision through the handler: the same version
    /// list keeps blank recovery on a Mac and turns it off for the next client.
    #[test]
    fn a_mac_client_keeps_blank_recovery_and_the_next_client_is_judged_afresh() {
        use ironrdp_egfx::pdu::{CapabilityVersion, RawCapabilitySet};
        let mac_client = Arc::new(AtomicBool::new(true));
        let gfx = gfx_with_context().with_mac_client(mac_client.clone());
        let pdu = CapabilitiesAdvertisePdu(vec![RawCapabilitySet {
            version: CapabilityVersion(0x000B_0300),
            data: vec![0; 4],
        }]);
        let unreliable = |gfx: &Gfx| {
            gfx.handler().capabilities_advertise(&pdu);
            let guard = gfx.ctx.lock().unwrap();
            guard.as_ref().unwrap().render_times_unreliable
        };
        assert!(!unreliable(&gfx));
        mac_client.store(false, Ordering::Relaxed);
        assert!(gfx.build_connection_server().is_some());
        assert!(unreliable(&gfx));
    }

    #[test]
    fn blank_detector_gate_disarms_newer_clients_whatever_the_link() {
        // A newer client is never evaluated, on a LAN, an unknown link, or with
        // RTT gating turned off.
        assert_eq!(blank_detector_gate(true, 2, 80), None);
        assert_eq!(blank_detector_gate(true, 0, 80), None);
        assert_eq!(blank_detector_gate(true, 2, 0), None);
        // Every other client gets exactly the RTT gate.
        for (rtt, max) in [(0, 80), (2, 80), (50, 80), (80, 80), (200, 80), (200, 0)] {
            assert_eq!(
                blank_detector_gate(false, rtt, max),
                blank_rtt_gate(rtt, max)
            );
        }
    }

    #[test]
    fn blank_rtt_gate_lan_and_unknown_pass_through_unscaled() {
        // LAN (≤25 ms) and unknown (0) keep the exact pre-RTT-gate behavior.
        assert_eq!(blank_rtt_gate(2, 80), Some(1.0));
        assert_eq!(blank_rtt_gate(25, 80), Some(1.0));
        assert_eq!(blank_rtt_gate(0, 80), Some(1.0));
        // Gate disabled entirely (max 0): even a huge RTT stays armed at 1×.
        assert_eq!(blank_rtt_gate(500, 0), Some(1.0));
    }

    #[test]
    fn blank_rtt_gate_scales_then_disarms() {
        // Moderate WAN: window scales with RTT (50 ms → 2×), capped at 4×.
        assert_eq!(blank_rtt_gate(50, 80), Some(2.0));
        let just_under = blank_rtt_gate(79, 80).unwrap();
        assert!(just_under > 3.0 && just_under <= 4.0);
        // At/above the threshold (the ZeroTier case): drop lever withheld.
        assert_eq!(blank_rtt_gate(80, 80), None);
        assert_eq!(blank_rtt_gate(250, 80), None);
    }

    #[test]
    fn blank_params_scaled_stretches_the_evidence_window_only() {
        let p = blank_params();
        let s = blank_params_scaled(&p, 2.0);
        assert_eq!(s.min_qoe_reports, 240);
        // The established-tier window scales the same way.
        assert_eq!(s.established_min_qoe, 1200);
        assert_eq!(s.established_max_wait, ms(60_000));
        // The wall-branch report floor is paired with the (scaled) wall clock,
        // so it stays put.
        assert_eq!(s.established_wall_reports, p.established_wall_reports);
        assert_eq!(s.arm_delay, ms(6000));
        // Attempt spacing/caps untouched — and so are the presentation-quality
        // thresholds: scaling those up on a slow link would make the DISARM (or
        // the established bar) harder, which is backwards (slow links are where
        // a false positive costs most).
        assert_eq!(s.min_render_reports, p.min_render_reports);
        assert_eq!(s.established_render_reports, p.established_render_reports);
        assert_eq!(s.retry_interval, p.retry_interval);
        assert_eq!(s.max_attempts, p.max_attempts);
        assert_eq!(s.max_consecutive_drops, p.max_consecutive_drops);
        // A window that fires at 1× must NOT fire mid-window at 2×.
        assert!(should_blank_recover(
            qoe(150, 0, 0),
            true,
            false,
            ms(7000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(7000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        assert!(!should_blank_recover(
            qoe(150, 0, 0),
            true,
            false,
            ms(7000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(7000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &s
        ));
    }

    #[test]
    fn seeded_initial_bitrate_thirds_slow_links_only() {
        // The user-specified contract: 6 Mbit ceiling on a slow link → 2 Mbit.
        assert_eq!(
            seeded_initial_bitrate(6_000_000, 750_000, 200, 50),
            2_000_000
        );
        // Fast link and unknown RTT start at the ceiling, as before.
        assert_eq!(seeded_initial_bitrate(6_000_000, 750_000, 3, 50), 6_000_000);
        assert_eq!(seeded_initial_bitrate(6_000_000, 750_000, 0, 50), 6_000_000);
        // Seeding disabled (threshold 0) → ceiling regardless of RTT.
        assert_eq!(
            seeded_initial_bitrate(6_000_000, 750_000, 200, 0),
            6_000_000
        );
        // Seed never goes below the floor…
        assert_eq!(seeded_initial_bitrate(1_200_000, 750_000, 200, 50), 750_000);
        // …and never above the ceiling even with a floor misconfigured high.
        assert_eq!(
            seeded_initial_bitrate(1_200_000, 9_000_000, 200, 50),
            1_200_000
        );
    }

    #[test]
    fn qoe_evidence_streaks_reset_each_other() {
        let mut q = QoeEvidence::default();
        for _ in 0..5 {
            q.record(0);
        }
        assert_eq!(
            (q.zero_streak, q.nonzero_streak, q.max_nonzero_streak),
            (5, 0, 0)
        );
        // One nonzero report clears the all-zero STREAK outright…
        q.record(7);
        assert_eq!(
            (q.zero_streak, q.nonzero_streak, q.max_nonzero_streak),
            (0, 1, 1)
        );
        q.record(9);
        assert_eq!(
            (q.zero_streak, q.nonzero_streak, q.max_nonzero_streak),
            (0, 2, 2)
        );
        // …but NOT the cumulative window tallies (the post-attempt deadline
        // reads those precisely because a phantom nonzero can't erase them).
        assert_eq!((q.reports_since_reset, q.zeros_since_reset), (7, 5));
        // …and one zero report clears the nonzero run, but not its high-water
        // mark (that is what "did this connection ever present" reads).
        q.record(0);
        assert_eq!(
            (q.zero_streak, q.nonzero_streak, q.max_nonzero_streak),
            (1, 0, 2)
        );
        assert!(q.max_nonzero_streak < 3);
        for _ in 0..3 {
            q.record(4);
        }
        assert_eq!(
            (q.zero_streak, q.nonzero_streak, q.max_nonzero_streak),
            (0, 3, 3)
        );
        assert_eq!(q.nonzero_max_since_reset, 3);
        assert!(q.max_nonzero_streak >= 3);
        // A recovery attempt clears the live streaks AND the window tallies;
        // only the connection-lifetime high-water mark survives.
        q.reset_streaks();
        assert_eq!(
            q,
            QoeEvidence {
                max_nonzero_streak: 3,
                ..QoeEvidence::default()
            }
        );
        assert!(q.max_nonzero_streak >= 3);
    }

    #[test]
    fn blank_recovery_fires_on_the_pcap_signature() {
        // The captured blank session: QoE reports flowing (well past the window),
        // zero render-time ever, regular acks alive, connection well past arm.
        let p = blank_params();
        assert!(should_blank_recover(
            qoe(131, 0, 0),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_disarmed_while_the_client_is_presenting() {
        // A rendering session shows nonzero EDR within ~60 ms of the first
        // frame; a sustained run of them disarms the detector no matter what
        // else holds.
        let p = blank_params();
        assert!(!should_blank_recover(
            qoe(0, 3, 3),
            true,
            false,
            ms(60_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // A long healthy run is likewise never touched.
        assert!(!should_blank_recover(
            qoe(0, 5_000, 5_000),
            true,
            false,
            ms(60_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_not_disarmed_by_a_brief_nonzero_blip() {
        // THE 2026-07-22 REGRESSION (Windows App for macOS): after a recovery
        // reactivation the client emitted a couple of nonzero decode+render
        // times while its picture stayed black. Under the old "first nonzero
        // report latches" disarm that suppressed the fallback drop for the rest
        // of the connection and the user had to reconnect by hand. A run
        // shorter than `min_render_reports` must NOT count as presenting.
        let p = blank_params();
        assert_eq!(p.min_render_reports, 3);
        // Two nonzero reports, then back to a full all-zero window.
        assert!(should_blank_recover(
            qoe(200, 0, 2),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            1,     // i.e. the reactivation already ran; this is the fallback drop
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Mid-blip (the blip itself is the most recent report) it still holds
        // off — 2 < 3, but there is no fresh all-zero evidence either.
        assert!(!should_blank_recover(
            qoe(0, 2, 2),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            1,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_post_attempt_deadline_escalates_the_starved_cases() {
        // THE 2026-07-23 INCIDENT (Windows App for macOS build 68576): after a
        // reactivation the client starved BOTH streak-based escalation paths
        // for 12+ s while visibly black — either interleaved phantom nonzero
        // reports kept resetting `zero_streak`, or QoE went silent entirely —
        // and the user reconnected by hand. Once the deadline passes with no
        // sustained presentation since the attempt, cumulative / silence
        // evidence must escalate to the fallback drop.
        let p = blank_params();

        // (a) The interleaved phantom pattern: the most recent report was a
        // nonzero blip (zero_streak reset to 0!), but zeros kept arriving
        // densely between the blips. Since 2026-11-12 this is the zero-burst
        // arm's case (3 zeros within 10 s), not the deadline's.
        let interleaved = QoeEvidence {
            zero_streak: 0,
            nonzero_streak: 2,
            max_nonzero_streak: 2,
            reports_since_reset: 12,
            zeros_since_reset: 8,
            nonzero_max_since_reset: 2,
            presented_clean: false,
        };
        assert!(should_blank_recover(
            interleaved,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(8000),       // since the attempt (past retry_interval)
            1,              // the reactivation already ran
            true,           // client is acking our post-attempt frames
            Some(ms(6000)), // the last 3 zeros span 6 s: a burst
            &p
        ));
        // A phantom RUN as long as 18 (07-23) earlier in the window doesn't
        // shield it: the burst is what decides, not run length.
        assert!(should_blank_recover(
            QoeEvidence {
                nonzero_max_since_reset: 18,
                max_nonzero_streak: 18,
                ..interleaved
            },
            true,
            false,
            ms(30_000),
            ms(0),
            ms(8000),
            1,
            true,
            Some(ms(6000)),
            &p
        ));
        // Inside retry_interval (5 s) → hold (give the heal time).
        assert!(!should_blank_recover(
            interleaved,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(4000),
            1,
            true,
            Some(ms(3000)),
            &p
        ));
        // Same tallies but the zeros were NOT dense (span past the window, or
        // fewer than 3 recorded) → hold; the cumulative tally alone no longer
        // escalates (that is what dropped healed sessions).
        for span in [Some(ms(10_001)), None] {
            assert!(!should_blank_recover(
                interleaved,
                true,
                false,
                ms(30_000),
                ms(0),
                ms(8000),
                1,
                true,
                span,
                &p
            ));
        }
        // A zero-length window disables the burst arm.
        assert!(!should_blank_recover(
            interleaved,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(8000),
            1,
            true,
            Some(ms(1)),
            &BlankRecoveryParams {
                post_attempt_burst_window: ms(0),
                ..p
            }
        ));

        // (b) Total QoE silence after the attempt, while frame acks flow: the
        // client is decoding our post-attempt IDR/flush frames but has stopped
        // claiming presentation at all.
        let silent = QoeEvidence {
            max_nonzero_streak: 2, // the pre-attempt phantom blips
            ..QoeEvidence::default()
        };
        assert!(should_blank_recover(
            silent,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(8000),
            1,
            true,
            None, // post_attempt_zero_span
            &p
        ));
        // …but silence WITHOUT acks proves nothing (nothing shipped — an idle
        // or wedged session is not deadline-escalation evidence).
        assert!(!should_blank_recover(
            silent,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(8000),
            1,
            false,
            None, // post_attempt_zero_span
            &p
        ));
        // …and the branch is strictly post-attempt (attempts == 0 → inert;
        // the connect-time paths own that phase).
        assert!(!should_blank_recover(
            silent,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(8000),
            0,
            true,
            None, // post_attempt_zero_span
            &p
        ));
    }

    /// The production defaults that matter for the post-attempt arms (the test
    /// `blank_params` deliberately blunts the connect-phase fast path, which
    /// would hide the 11-09..11-12 false drop).
    fn production_like_blank_params() -> BlankRecoveryParams {
        BlankRecoveryParams {
            min_qoe_reports: 24,
            established_render_reports: 40,
            established_min_qoe: 160,
            retry_interval: ms(4000),
            blank_max_wait: ms(4000),
            blank_min_reports: 1,
            ..blank_params()
        }
    }

    /// A post-attempt window as the recovery warning logs it, with the last
    /// report a zero (the moment the old fast path fired).
    fn window_ending_in_a_zero(reports: u64, zeros: u64, best_run: u64) -> QoeEvidence {
        QoeEvidence {
            zero_streak: 1,
            nonzero_streak: 0,
            max_nonzero_streak: best_run,
            reports_since_reset: reports,
            zeros_since_reset: zeros,
            nonzero_max_since_reset: best_run,
            presented_clean: false,
        }
    }

    #[test]
    fn blank_recovery_post_attempt_lone_zero_after_a_heal_does_not_drop() {
        // THE 11-09 / 11-10 / 11-12 FALSE DROPS (mstsc build 26100, LAN and
        // ZeroTier): the reactivation healed the session (the user saw the
        // desktop), then ONE zero-EDR report — on a static desktop, the
        // menu-bar clock tick — made the one-zero wall-clock fast path drop
        // it; on 11-10 once a minute in a loop. Each tuple is a logged window:
        // (window_reports, window_zeros, window_best_render_run).
        let p = production_like_blank_params();
        for (reports, zeros, best) in [
            (22, 2, 20),
            (1, 1, 0),
            (9, 2, 7),
            (4, 1, 3),
            (33, 2, 31),
            (2, 1, 1),
        ] {
            let w = window_ending_in_a_zero(reports, zeros, best);
            // 5.6 s (11-12) and a minute (the 11-10 clock-tick loop) after
            // the attempt; fewer than 3 post-attempt zeros ⇒ no span.
            for since_attempt in [ms(5_600), ms(60_000)] {
                assert!(
                    !should_blank_recover(
                        w,
                        true,
                        false,
                        ms(120_000),
                        ms(1_000),
                        since_attempt,
                        1,
                        true,
                        None,
                        &p
                    ),
                    "dropped a healed window {reports}/{zeros}/{best} at {since_attempt:?}"
                );
            }
        }
        // THE THIRD LIVE ROUND (11-12, YouTube playing): heals into runs of
        // 15-33, then 3-4 zeros that DID form a burst, at 7-17% of the
        // window. The majority rule holds them.
        for (reports, zeros, best) in [(44, 4, 33), (38, 4, 20), (18, 3, 15), (50, 3, 25)] {
            let w = window_ending_in_a_zero(reports, zeros, best);
            assert!(
                !should_blank_recover(
                    w,
                    true,
                    false,
                    ms(12_000),
                    ms(500),
                    ms(8_000),
                    1,
                    true,
                    Some(ms(2_000)),
                    &p
                ),
                "dropped a healed window {reports}/{zeros}/{best} during video"
            );
        }
        // A healed STATIC session keeps collecting a clock-tick zero about
        // once a minute, forever: three of them never form a burst.
        let w = window_ending_in_a_zero(40, 3, 20);
        assert!(!should_blank_recover(
            w,
            true,
            false,
            ms(300_000),
            ms(60_000),
            ms(180_000),
            1,
            true,
            Some(ms(120_000)),
            &p
        ));
        // THE 11-12 LIVE FALSE DROP on the first cut of this fix: the heal
        // reached a 75-long run (ESTABLISHED), then 4 scattered zeros, the
        // last 3 within 10 s, formed a burst. The user saw a working desktop.
        // An established session is judged by the slower established tier
        // instead, so the burst must not fire.
        assert!(!should_blank_recover(
            QoeEvidence {
                zero_streak: 2,
                ..window_ending_in_a_zero(85, 4, 75)
            },
            true,
            false,
            ms(19_000),
            ms(1_000),
            ms(14_000),
            1,
            true,
            Some(ms(8_000)),
            &p
        ));
        // The connect-phase fast path is unchanged: before any attempt one
        // zero past blank_max_wait still fires (the reactivation is cheap).
        assert!(should_blank_recover(
            qoe(1, 0, 0),
            true,
            false,
            ms(4_000),
            ms(4_000),
            ms(4_000),
            0,
            false,
            None,
            &p
        ));
    }

    #[test]
    fn blank_recovery_post_attempt_zero_burst_escalates_a_real_blank() {
        // Logged windows of drops that were real blanks (Windows App for
        // macOS, Aug 2026): mostly zeros, short runs. With the zeros arriving
        // densely (the last 3 within 3 s) every one still escalates.
        let p = production_like_blank_params();
        for (reports, zeros, best) in [
            (15, 11, 2),
            (23, 18, 2),
            (18, 17, 1),
            (5, 5, 0),
            (17, 15, 1),
            (10, 9, 1),
            (4, 3, 1),
            (3, 3, 0),
        ] {
            let w = window_ending_in_a_zero(reports, zeros, best);
            assert!(
                should_blank_recover(
                    w,
                    true,
                    false,
                    ms(30_000),
                    ms(5_000),
                    ms(5_000),
                    1,
                    true,
                    Some(ms(3_000)),
                    &p
                ),
                "missed a real blank {reports}/{zeros}/{best}"
            );
        }
        // The burst arm is post-attempt only: a span handed in at attempts 0
        // (which the caller never does) can't fire on its own. Inside
        // blank_max_wait, so the connect fast path is out of the way too.
        assert!(!should_blank_recover(
            window_ending_in_a_zero(5, 5, 0),
            true,
            false,
            ms(3_500),
            ms(3_500),
            ms(3_500),
            0,
            true,
            Some(ms(1_000)),
            &p
        ));
        // Total silence after the attempt (acks flowing, no QoE at all) still
        // escalates on the heal-confirmation deadline.
        assert!(should_blank_recover(
            QoeEvidence::default(),
            true,
            false,
            ms(30_000),
            ms(30_000),
            ms(8_000),
            1,
            true,
            None,
            &p
        ));
    }

    #[test]
    fn post_attempt_zero_span_measures_the_kth_newest_zero() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let zeros: VecDeque<Instant> = [at(0), at(50), at(55), at(58)].into_iter().collect();
        // k = 3 → the third-newest zero (t = 50 s) to now (t = 60 s).
        assert_eq!(post_attempt_zero_span(&zeros, 3, at(60)), Some(ms(10_000)));
        assert_eq!(post_attempt_zero_span(&zeros, 1, at(60)), Some(ms(2_000)));
        assert_eq!(post_attempt_zero_span(&zeros, 4, at(60)), Some(ms(60_000)));
        // Fewer zeros than k, or k = 0 → None.
        assert_eq!(post_attempt_zero_span(&zeros, 5, at(60)), None);
        assert_eq!(post_attempt_zero_span(&zeros, 0, at(60)), None);
        assert_eq!(post_attempt_zero_span(&VecDeque::new(), 3, at(60)), None);
    }

    #[test]
    fn blank_recovery_post_attempt_sustained_presentation_confirms_the_heal() {
        // A genuinely healed session (e.g. mstsc after the verified-healing
        // reactivation) shows a sustained nonzero run at some point in the
        // post-attempt window — that confirms the heal and the deadline must
        // NOT fire, even if stray zeros arrived around it (this client emits
        // zero-EDR windows during healthy operation).
        let p = blank_params();
        let healed = QoeEvidence {
            zero_streak: 1, // a stray healthy zero is the most recent report
            nonzero_streak: 0,
            max_nonzero_streak: 9,
            reports_since_reset: 10,
            zeros_since_reset: 4,
            nonzero_max_since_reset: 9, // sustained run since the attempt
            presented_clean: false,
        };
        assert!(!should_blank_recover(
            healed,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(9000),
            1,
            true,
            None, // post_attempt_zero_span
            &p
        ));
        // A healed-but-static mstsc: a couple of honest nonzero reports and NO
        // zeros since the attempt — matches neither the silence arm nor the
        // cumulative-zeros arm, so it is not dropped either.
        let static_healed = QoeEvidence {
            zero_streak: 0,
            nonzero_streak: 2,
            max_nonzero_streak: 2,
            reports_since_reset: 2,
            zeros_since_reset: 0,
            nonzero_max_since_reset: 2,
            presented_clean: false,
        };
        assert!(!should_blank_recover(
            static_healed,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(9000),
            1,
            true,
            None, // post_attempt_zero_span
            &p
        ));
        // A zero-length deadline disables the branch outright.
        let disabled = BlankRecoveryParams {
            heal_confirm_deadline: ms(0),
            ..p
        };
        let silent = QoeEvidence::default();
        assert!(!should_blank_recover(
            silent,
            true,
            false,
            ms(30_000),
            ms(0),
            ms(60_000),
            1,
            true,
            None, // post_attempt_zero_span
            &disabled
        ));
    }

    #[test]
    fn blank_recovery_re_arms_after_a_relapse_but_only_on_a_long_window() {
        // THE 2026-07-22 FALSE POSITIVE (Windows App for macOS): a healthy
        // 12-minute session briefly (~3 s) stopped reporting nonzero EDR while
        // displaying fine, and the revocable disarm dropped it. So an
        // ESTABLISHED session (max_nonzero >= established_render_reports = 50)
        // must NOT fire on the aggressive `min_qoe_reports` window — a relapse
        // that short is almost always a transient.
        let p = blank_params();
        assert_eq!(p.established_render_reports, 50);
        assert_eq!(p.established_min_qoe, 600);
        // 200 all-zero on a long-presented session: over the aggressive 120,
        // but under the established 600 → HOLD (the transient window).
        assert!(!should_blank_recover(
            qoe(200, 0, 5_000),
            true,
            false,
            ms(60_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // A stray/short zero run likewise holds off.
        assert!(!should_blank_recover(
            qoe(5, 0, 5_000),
            true,
            false,
            ms(60_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // But the disarm is still REVOCABLE: a genuinely sustained blackout
        // (>= established_min_qoe of continuous zeros) DOES eventually fire, so
        // a real mid-session blank still recovers.
        assert!(should_blank_recover(
            qoe(600, 0, 5_000),
            true,
            false,
            ms(60_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_established_blackout_fires_on_the_wall_clock() {
        // The count path assumes the ACTIVE QoE cadence (~8/s); on a static
        // blank it collapses to ~0.3/s, at which established_min_qoe would take
        // ~9 minutes — so an established session is also declared blank once
        // nothing nonzero has arrived for established_max_wait AND enough
        // consecutive zeros prove the client is still decoding.
        let p = blank_params();
        // 20 zeros (>= the 16 floor), 35 s since the last nonzero → fires.
        assert!(should_blank_recover(
            qoe(20, 0, 5_000),
            true,
            false,
            ms(600_000),
            ms(35_000),
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Same zeros but the last nonzero was recent → the transient window.
        assert!(!should_blank_recover(
            qoe(20, 0, 5_000),
            true,
            false,
            ms(600_000),
            ms(20_000),
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Long silence but too few zero reports: an IDLE session (frames stop,
        // QoE stops) must never trip this — the floor is the idle guard.
        assert!(!should_blank_recover(
            qoe(10, 0, 5_000),
            true,
            false,
            ms(600_000),
            ms(120_000),
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Not established → this branch never applies. (since_connect kept
        // under blank_max_wait so the CONNECT-time fast path — which correctly
        // owns never-established sessions — doesn't fire either and the hold is
        // attributable to the established branch alone.)
        assert!(!should_blank_recover(
            qoe(20, 0, 5),
            true,
            false,
            ms(30_000),
            ms(35_000),
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_barely_presented_stays_aggressive() {
        // A few-frame flicker (e.g. a post-reactivation blip) is BELOW the
        // established bar, so it keeps the aggressive connect-blank window — the
        // reconnect-blank escalation must not be slowed by the established-tier
        // leniency.
        let p = blank_params();
        // max_nonzero 40 < established 50 → aggressive min_qoe 120 applies.
        assert!(should_blank_recover(
            qoe(120, 0, 40),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            1,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Just over the established bar → the long window is required instead.
        assert!(!should_blank_recover(
            qoe(120, 0, 50),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            1,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_disarmed_by_clean_presentation() {
        // The v0.9.2 regression fix: a connection that presented cleanly at
        // connect (`presented_clean` latched) is NEVER recovered, no matter how
        // large the subsequent all-zero window grows — this is the client that
        // presents fine but reports zero EDR mid-session, whose short nonzero
        // runs never reach the established bar. Before the latch, its working
        // 50 s sessions were force-dropped.
        let p = blank_params();
        let latched = QoeEvidence {
            zero_streak: 10_000,
            nonzero_streak: 0,
            // Deliberately BELOW the established bar (50): the whole point is
            // that this client never establishes, yet must not be dropped.
            max_nonzero_streak: 14,
            reports_since_reset: 10_000,
            zeros_since_reset: 10_000,
            nonzero_max_since_reset: 0,
            presented_clean: true,
        };
        // Every other condition that would normally fire is satisfied: huge
        // zero window, acks flowing, well past arm_delay/retry, attempts under
        // cap, long since_connect, and even the acked-since-attempt / stale
        // cumulative-window evidence the post-attempt deadline would otherwise
        // read as a starved escalation. The latch alone holds it off.
        assert!(!should_blank_recover(
            latched,
            true,
            false,
            ms(600_000),
            ms(120_000),
            ms(60_000),
            0,
            true,
            None, // post_attempt_zero_span
            &p
        ));
        // And it survives even the established wall-clock blackout inputs.
        assert!(!should_blank_recover(
            latched,
            true,
            false,
            ms(600_000),
            ms(120_000),
            ms(60_000),
            1,
            true,
            None, // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_clean_latch_does_not_shield_a_never_presented_blank() {
        // The #172 fix is preserved: the reconnect-blank client never presents
        // BEFORE a recovery attempt (it is black from frame one), so the caller
        // never latches `presented_clean` for it — and with the latch clear, a
        // full all-zero window still fires exactly as before. (Its later
        // nonzero-while-black flicker arrives with attempts > 0, so the caller
        // withholds the latch; that gating lives in `on_qoe_metrics`, this
        // asserts the pure function is unchanged when the latch is absent.)
        let p = blank_params();
        assert!(should_blank_recover(
            qoe(120, 0, 0), // presented_clean defaults false
            true,
            false,
            ms(10_000),
            ms(0),
            ms(10_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_needs_a_full_evidence_window() {
        // Too few QoE reports (also covers non-QoE clients: FreeRDP sends none,
        // so the count never reaches the window and the dance never fires).
        let p = blank_params();
        assert!(!should_blank_recover(
            qoe(119, 0, 0),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        assert!(!should_blank_recover(
            qoe(0, 0, 0),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_requires_live_unsuspended_acks() {
        let p = blank_params();
        // No regular FrameAcks seen → not the blank signature.
        assert!(!should_blank_recover(
            qoe(200, 0, 0),
            false,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Acks suspended (queueDepth sentinel) → congestion territory, not blank.
        assert!(!should_blank_recover(
            qoe(200, 0, 0),
            true,
            true,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(10_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_recovery_respects_arm_delay_spacing_and_attempt_cap() {
        let p = blank_params();
        // Inside the connect-time arm delay → hold.
        assert!(!should_blank_recover(
            qoe(200, 0, 0),
            true,
            false,
            ms(2999),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(2999),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Too soon after the previous dance → hold.
        assert!(!should_blank_recover(
            qoe(200, 0, 0),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(4999),
            1,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Attempts exhausted → give up (client-side floor).
        assert!(!should_blank_recover(
            qoe(200, 0, 0),
            true,
            false,
            ms(60_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            2,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Second attempt inside the cap, past the spacing → fires.
        assert!(should_blank_recover(
            qoe(200, 0, 0),
            true,
            false,
            ms(10_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(5000),
            1,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn blank_wall_clock_fast_path_fires_on_static_blank() {
        // A STATIC blank trickles QoE (few reports) but has been up long enough:
        // fewer than min_qoe_reports, yet >= 3 reports and past blank_max_wait
        // with acks flowing and no render → the wall-clock branch fires.
        let p = BlankRecoveryParams {
            blank_max_wait: ms(8000),
            ..blank_params()
        };
        assert!(p.min_qoe_reports > 3, "test assumes a high count threshold");
        assert!(should_blank_recover(
            qoe(4, 0, 0), // few reports (< min_qoe_reports) but >= 3, never rendered
            true,         // acks flowing
            false,        // not suspended
            ms(8000),     // == blank_max_wait
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000), // long since last attempt
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // …but NOT once the client is ESTABLISHED (presented for a meaningful
        // stretch). With the production `blank_min_reports` of 1, a single stray
        // zero report from a healthy long-running session would otherwise
        // satisfy this branch and drop a working connection. (A few-frame blip
        // below the established bar still keeps the fast path — see
        // `blank_recovery_barely_presented_stays_aggressive`.)
        assert!(!should_blank_recover(
            qoe(4, 0, 5_000),
            true,
            false,
            ms(8000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Same but only 2 reports → the >=3 floor blocks it (guards a client
        // that sends no / almost no QoE, e.g. FreeRDP, from ever firing here).
        assert!(!should_blank_recover(
            qoe(2, 0, 0),
            true,
            false,
            ms(8000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Zero reports (QoE-less client) never fires on the wall-clock path.
        assert!(!should_blank_recover(
            qoe(0, 0, 0),
            true,
            false,
            ms(30_000),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
        // Before blank_max_wait, with a low count → still holds (neither path
        // is satisfied yet).
        assert!(!should_blank_recover(
            qoe(4, 0, 0),
            true,
            false,
            ms(7999),
            ms(0), // since_last_nonzero — irrelevant unless the established wall branch is under test
            ms(60_000),
            0,
            false, // acked_since_attempt — irrelevant unless the post-attempt deadline is under test
            None,  // post_attempt_zero_span
            &p
        ));
    }

    #[test]
    fn legacy_hold_lasts_until_egfx_is_ready_or_the_limit() {
        let limit = ms(3000);
        // Negotiating, within the limit: hold.
        assert!(hold_legacy_for_egfx(false, false, ms(0), limit));
        assert!(hold_legacy_for_egfx(false, false, ms(2999), limit));
        // Limit reached without EGFX: send legacy.
        assert!(!hold_legacy_for_egfx(false, false, ms(3000), limit));
        // EGFX was ready once (a later on_close does not restart the hold).
        assert!(!hold_legacy_for_egfx(true, false, ms(0), limit));
        // The client declined EGFX (no AVC): legacy at once.
        assert!(!hold_legacy_for_egfx(false, true, ms(0), limit));
    }

    #[test]
    fn blank_action_remaps_then_drops() {
        // DEFAULT max_attempts=1: straight to the drop — the remap was
        // live-verified never to heal mstsc, so remap-first only delayed the
        // heal by a wasted attempt + a second detection window.
        assert_eq!(blank_action(1, 1), BlankAction::Drop);
        // Tuned max_attempts=2 (the original default): attempt 1 = the
        // non-destructive remap, attempt 2 (last) = drop the connection.
        assert_eq!(blank_action(1, 2), BlankAction::Remap);
        assert_eq!(blank_action(2, 2), BlankAction::Drop);
        // max_attempts=3 gets two remaps before the drop.
        assert_eq!(blank_action(1, 3), BlankAction::Remap);
        assert_eq!(blank_action(2, 3), BlankAction::Remap);
        assert_eq!(blank_action(3, 3), BlankAction::Drop);
    }

    // ---- Queue-delay congestion signal (RTT-aware, replaces frame-count lag) ----

    #[test]
    fn queue_delay_is_zero_on_a_clean_high_rtt_link() {
        // First-ever sample seeds the bucket: base == sample → delay 0, at ANY RTT.
        let (cur, delay) = queue_delay_fold(240.0, f64::INFINITY, f64::INFINITY);
        assert_eq!(cur, 240.0);
        assert_eq!(delay, 0.0);
        // Steady samples at the base RTT stay at ~0 delay — the fix for the
        // VPN/ZeroTier crater-climb oscillation (RTT is not congestion).
        let (cur, delay) = queue_delay_fold(241.0, cur, f64::INFINITY);
        assert_eq!(cur, 240.0);
        assert!((delay - 1.0).abs() < 1e-9);
    }

    #[test]
    fn queue_delay_rises_when_the_pipe_backs_up() {
        // Base RTT 240 ms established; a sample at 400 ms = 160 ms standing queue.
        let (cur, delay) = queue_delay_fold(400.0, 240.0, f64::INFINITY);
        assert_eq!(cur, 240.0); // min unchanged
        assert!((delay - 160.0).abs() < 1e-9);
    }

    #[test]
    fn no_ack_fallback_floors_the_sample_when_acks_go_quiet() {
        // Total saturation: acks silent 3 s while shipping with frames
        // outstanding → the fallback dominates the stale sampled delay.
        assert_eq!(effective_queue_delay(4.0, 3000.0, true, true), 3000.0);
        // Healthy link: since-last-ack is the tiny inter-ack gap → no-op.
        assert_eq!(effective_queue_delay(4.0, 16.0, true, true), 16.0);
        assert_eq!(effective_queue_delay(40.0, 16.0, true, true), 40.0);
        // Nothing outstanding (all acked, e.g. static screen): idle silence is
        // NOT congestion.
        assert_eq!(effective_queue_delay(4.0, 60_000.0, false, true), 4.0);
        // Not actively shipping (suppressed/minimized): also not congestion.
        assert_eq!(effective_queue_delay(4.0, 60_000.0, true, false), 4.0);
    }

    #[test]
    fn queue_delay_rebaselines_via_the_previous_bucket() {
        // After a bucket rotation cur resets to INF; the PREVIOUS bucket's min
        // keeps the baseline so the first post-rotation sample isn't read as 0-
        // delay-by-definition (which would mask a standing queue).
        let (cur, delay) = queue_delay_fold(400.0, f64::INFINITY, 240.0);
        assert_eq!(cur, 400.0); // new bucket min = this sample
        assert!((delay - 160.0).abs() < 1e-9); // still measured against prev
                                               // And a route IMPROVEMENT (samples drop below the old base) reads as 0.
        let (cur2, delay2) = queue_delay_fold(100.0, f64::INFINITY, 240.0);
        assert_eq!(cur2, 100.0);
        assert_eq!(delay2, 0.0);
    }

    #[test]
    fn blank_drop_cap_stops_a_reconnect_storm() {
        // Below the cap: drops allowed.
        assert!(!blank_drop_capped(0, 3));
        assert!(!blank_drop_capped(2, 3));
        // At/over the cap: withhold the drop (stable session + guidance beats
        // an endless drop → auto-reconnect → blank loop).
        assert!(blank_drop_capped(3, 3));
        assert!(blank_drop_capped(7, 3));
        // cap = 0 disables the guard entirely.
        assert!(!blank_drop_capped(100, 0));
    }

    /// The QoE evidence after `reports` (timeDiffEDR values) on a connection
    /// with no recovery attempt yet.
    fn qoe_from(reports: &[u16]) -> QoeEvidence {
        let mut q = QoeEvidence::default();
        for &dr in reports {
            q.record(dr);
        }
        q
    }

    /// Windows 10 mstsc, full screen 1920x1080, moving picture (recorded
    /// 2026-10-21): the first QoE reports of a healthy fresh connect.
    const MSTSC_FS_HEALTHY: [u16; 18] =
        [0, 5, 0, 2, 18, 0, 16, 0, 18, 4, 0, 13, 0, 24, 0, 20, 0, 0];

    #[test]
    fn presented_clean_latches_on_interleaved_nonzero_reports() {
        // Healthy mstsc never has 3 nonzero reports in a row here, but its
        // 3rd nonzero report (the 5th report, ~1 s in) latches.
        assert!(qoe_from(&MSTSC_FS_HEALTHY).max_nonzero_streak < 3);
        let first_latch = (1..=MSTSC_FS_HEALTHY.len())
            .find(|&n| should_latch_presented_clean(&qoe_from(&MSTSC_FS_HEALTHY[..n]), 0, 3, true));
        assert_eq!(first_latch, Some(5));
        // A frozen session (zero on every report) never latches.
        assert!(!should_latch_presented_clean(
            &qoe_from(&[0; 70]),
            0,
            3,
            true
        ));
        // Nonzero reports after a recovery attempt never latch (#172).
        assert!(!should_latch_presented_clean(
            &qoe_from(&MSTSC_FS_HEALTHY),
            1,
            3,
            true
        ));
        // Already latched: nothing to do.
        let mut q = qoe_from(&MSTSC_FS_HEALTHY);
        q.presented_clean = true;
        assert!(!should_latch_presented_clean(&q, 0, 3, true));
        // Without the count (not mstsc), the same reports need a run of 3.
        assert!(!should_latch_presented_clean(
            &qoe_from(&MSTSC_FS_HEALTHY),
            0,
            3,
            false
        ));
        assert!(should_latch_presented_clean(
            &qoe_from(&[0, 4, 9, 6]),
            0,
            3,
            false
        ));
    }

    /// Replay recorded QoE reports `(ms since EGFX ready, timeDiffEDR)` through
    /// the latch and the detector with the production fast-path values, as the
    /// capture loop would (checked every 50 ms, no attempt yet). Returns the
    /// time of the first recovery in ms, or `None` (latched, or no fire
    /// before `end_ms`). The client is mstsc (EGFX V10.6 or older).
    fn replay_first_fire(reports: &[(u64, u16)], end_ms: u64) -> Option<u64> {
        replay_first_fire_as(reports, end_ms, true)
    }

    /// [`replay_first_fire`] for a client that is mstsc (`up_to_v10_6`) or
    /// not; the capture loop drops the lapse for the latter.
    fn replay_first_fire_as(reports: &[(u64, u16)], end_ms: u64, up_to_v10_6: bool) -> Option<u64> {
        let mut p = BlankRecoveryParams {
            min_qoe_reports: 24,
            blank_max_wait: ms(4000),
            blank_min_reports: 1,
            ..blank_params()
        };
        if !up_to_v10_6 {
            p.lapse = (0, Duration::ZERO);
        }
        let mut q = QoeEvidence::default();
        let mut last_nonzero = 0;
        let mut next = 0;
        let mut t = 0;
        while t <= end_ms {
            while next < reports.len() && reports[next].0 <= t {
                let (at, dr) = reports[next];
                q.record(dr);
                if dr > 0 {
                    last_nonzero = at;
                }
                if should_latch_presented_clean(&q, 0, p.min_render_reports, up_to_v10_6) {
                    q.presented_clean = true;
                }
                next += 1;
            }
            if should_blank_recover(
                q,
                true,
                false,
                ms(t),
                ms(t - last_nonzero),
                ms(60_000),
                0,
                false,
                None,
                &p,
            ) {
                return Some(t);
            }
            t += 50;
        }
        None
    }

    // Recorded on Windows 10 mstsc 10.0.19041, full screen 1920x1080,
    // 2026-10-21. All were HEALTHY (picture shown, moving where the Mac screen
    // moved), and each missed a latch on 3 nonzero reports in a row by 4 s.

    /// AVC444, moving picture: reactivated at 4.0 s and dropped at 12 s live.
    const HEALTHY_X45_09: [(u64, u16); 12] = [
        (452, 1),
        (762, 0),
        (1073, 0),
        (1377, 0),
        (1873, 0),
        (2204, 23),
        (2532, 0),
        (2836, 0),
        (3174, 0),
        (3816, 0),
        (4240, 0),
        (4800, 20),
    ];
    /// AVC444, moving picture: 2 nonzero reports in 4 s, latched at 5.3 s.
    const HEALTHY_X46_08: [(u64, u16); 15] = [
        (457, 0),
        (784, 7),
        (1092, 0),
        (1359, 0),
        (1836, 0),
        (2145, 8),
        (2392, 0),
        (2692, 0),
        (2975, 0),
        (3285, 0),
        (3825, 0),
        (4097, 0),
        (4520, 0),
        (4811, 0),
        (5305, 17),
    ];
    /// AVC444, static desktop: of 168 recorded healthy connects, the longest
    /// pre-latch time after a nonzero report with 4 or more zeros in a row
    /// (5.7 s, 10 zeros).
    const HEALTHY_X46S_08: [(u64, u16); 21] = [
        (458, 0),
        (949, 0),
        (1382, 0),
        (1909, 1),
        (2223, 0),
        (2973, 0),
        (3411, 0),
        (3690, 0),
        (4067, 0),
        (4323, 24),
        (5019, 0),
        (5330, 0),
        (6021, 0),
        (6629, 0),
        (7088, 0),
        (7364, 0),
        (7949, 0),
        (8350, 0),
        (8870, 0),
        (9364, 0),
        (10042, 6),
    ];
    /// AVC444, static desktop: the longest pre-latch time since a nonzero
    /// report (18.9 s, with 2 zeros).
    const HEALTHY_X46S_01: [(u64, u16); 6] = [
        (760, 2),
        (1072, 0),
        (19660, 0),
        (19997, 16),
        (20461, 0),
        (20864, 10),
    ];
    /// AVC420, moving picture: 13 zeros in a row, the 3rd nonzero report (the
    /// latch) 3.6 s after the 2nd; the longest pre-latch zero run recorded.
    const HEALTHY_H48_09: [(u64, u16); 19] = [
        (131, 4),
        (487, 6),
        (811, 0),
        (1026, 0),
        (1251, 0),
        (1468, 0),
        (1642, 0),
        (1938, 0),
        (2134, 0),
        (2382, 0),
        (2595, 0),
        (2803, 0),
        (3027, 0),
        (3272, 0),
        (3875, 0),
        (4102, 14),
        (4330, 0),
        (4908, 0),
        (5114, 22),
    ];
    /// AVC420, static key-log page (typing test passed): 2 nonzero reports,
    /// then 4 zeros over 9 s.
    const HEALTHY_KB49B: [(u64, u16); 11] = [
        (301, 0),
        (475, 0),
        (680, 5),
        (878, 0),
        (1467, 0),
        (2881, 0),
        (3070, 18),
        (3322, 0),
        (3524, 0),
        (3750, 0),
        (12_212, 0),
    ];

    /// A frozen start: zero on every report, one report every `interval_ms`.
    /// `first` replaces the first reports.
    fn frozen_start(first: &[u16], interval_ms: u64, count: u64) -> Vec<(u64, u16)> {
        (0..count)
            .map(|i| {
                let dr = first.get(i as usize).copied().unwrap_or(0);
                (121 + i * interval_ms, dr)
            })
            .collect()
    }

    #[test]
    fn healthy_mstsc_with_few_nonzero_reports_is_not_recovered() {
        assert_eq!(replay_first_fire(&HEALTHY_X45_09, 4800), None);
        assert_eq!(replay_first_fire(&HEALTHY_X46_08, 5305), None);
        assert_eq!(replay_first_fire(&HEALTHY_X46S_08, 10_042), None);
        assert_eq!(replay_first_fire(&HEALTHY_X46S_01, 20_864), None);
        assert_eq!(replay_first_fire(&HEALTHY_H48_09, 5114), None);
        // The static key-log page: no more reports for 9 s after the last
        // zero; a (4 zeros, 10 s) rule reactivated it live at 13.4 s.
        assert_eq!(replay_first_fire(&HEALTHY_KB49B, 30_000), None);
    }

    #[test]
    fn frozen_starts_are_recovered_fast() {
        // All zero from the first report: the fast path at 4 s.
        assert_eq!(
            replay_first_fire(&frozen_start(&[], 175, 200), 30_000),
            Some(4000)
        );
        // One stray nonzero report, then zero on every report. At the frozen
        // start's own cadence (~5.7 reports/s) the count path (24 zeros in a
        // row) is first.
        let stray = replay_first_fire(&frozen_start(&[1], 175, 200), 30_000).unwrap();
        assert!((4000..=4500).contains(&stray), "{stray}");
        // At 2.5 reports/s the count path would need ~9.7 s; the lapse
        // (16 zeros, 6 s) fires at the 16th zero.
        let stray = replay_first_fire(&frozen_start(&[1], 400, 100), 30_000).unwrap();
        assert!((6500..=7000).contains(&stray), "{stray}");
        // Presents twice, then freezes before 4 s.
        let twice = replay_first_fire(&frozen_start(&[12, 7], 400, 100), 30_000).unwrap();
        assert!((6900..=7400).contains(&twice), "{twice}");
        // Static screen, one report every ~3.3 s: the 16th zero (~53 s), not
        // the 24th of the count path (~79 s).
        let stat = replay_first_fire(&frozen_start(&[1], 3300, 40), 120_000).unwrap();
        assert!((52_900..=53_500).contains(&stat), "{stat}");
    }

    #[test]
    fn windows_app_blank_with_stray_nonzero_reports_is_recovered() {
        // Windows App for macOS can send stray nonzero reports while its window
        // is black (2026-07-23: 2 before the first attempt). Here: 2 stray
        // reports, zeros, and a third stray report before 4 s.
        let shape = frozen_start(&[0, 9, 0, 0, 6, 0, 0, 0, 0, 0, 5], 300, 100);
        // Not mstsc: no run of 3, so no latch, and the fast path fires at 4 s
        // as on main.
        assert_eq!(replay_first_fire_as(&shape, 30_000, false), Some(4000));
        // As mstsc, the same reports latch (3 in total).
        assert_eq!(replay_first_fire_as(&shape, 30_000, true), None);
        // With only the first 2 stray reports, not mstsc: no lapse wait.
        let two = frozen_start(&[0, 9, 0, 0, 6], 300, 100);
        assert_eq!(replay_first_fire_as(&two, 30_000, false), Some(4000));
    }

    #[test]
    fn egfx_up_to_v10_6_selects_mstsc() {
        // mstsc on Windows 10 22H2 and Windows 11 (logged 2026-12-02).
        let mstsc = [
            0x0008_0004,
            0x0008_0105,
            0x000A_0002,
            0x000A_0100,
            0x000A_0200,
            0x000A_0301,
            0x000A_0400,
            0x000A_0502,
            0x000A_0600,
        ];
        assert!(advertises_egfx_up_to_v10_6(mstsc));
        // Windows App for macOS: up to 0x000B0101.
        assert!(!advertises_egfx_up_to_v10_6([
            0x000A_0600,
            0x000A_0701,
            0x000B_0101
        ]));
        assert!(!advertises_egfx_up_to_v10_6([0x000A_0601]));
        assert!(!advertises_egfx_up_to_v10_6([]));
    }

    #[test]
    fn blank_params_scaled_stretches_the_lapse_time_only() {
        let s = blank_params_scaled(&blank_params(), 2.0);
        assert_eq!(s.lapse, (16, ms(12_000)));
    }

    #[test]
    fn storm_guard_resets_on_a_clean_latch() {
        // Windows 10 mstsc presents with interleaved zero reports, so it rarely
        // reaches ESTABLISHED; its clean latch must still clear the counter.
        let mut q = qoe_from(&MSTSC_FS_HEALTHY);
        assert!(!q.established(50));
        assert!(!storm_guard_should_reset(q, 50, 2));
        q.presented_clean = true;
        assert!(storm_guard_should_reset(q, 50, 2));
        // Nothing to reset.
        assert!(!storm_guard_should_reset(q, 50, 0));
    }

    #[test]
    fn storm_guard_reset_needs_established_not_a_brief_present() {
        // The 2026-07-29 fix: a restart-while-connected reconnect-blank half-heals
        // under the reactivation (a few frames) then relapses + drops, forever.
        // The counter must NOT reset on that brief blip, or the cap never trips.
        let established = 50;

        // Brief post-reactivation run (max nonzero = 4) with drops pending: this
        // is exactly the cycle iteration — it must NOT reset (the old
        // old `min_render_reports=3` bar wrongly did, defeating the cap).
        assert!(qoe(0, 0, 4).max_nonzero_streak >= 3); // cleared the OLD (wrong) bar
        assert!(!qoe(0, 0, 4).established(established)); // but not the new one
        assert!(!storm_guard_should_reset(qoe(0, 0, 4), established, 2));

        // A genuinely-established connection (sustained ~5 s) HAS escaped the
        // blank cycle → reset.
        assert!(storm_guard_should_reset(
            qoe(0, 0, established),
            established,
            2
        ));

        // Nothing to reset when the counter is already zero.
        assert!(!storm_guard_should_reset(
            qoe(0, 0, established),
            established,
            0
        ));
    }

    // ---- P2b: frame_drop_at_floor ----

    #[test]
    fn frame_drop_at_floor_only_when_at_floor_and_congested() {
        let min = Duration::from_millis(100);
        let soon = Duration::from_millis(10); // inside the min-fps spacing
                                              // Both conditions + too-soon → drop.
        assert!(frame_drop_at_floor(true, true, soon, min));
        // Not at floor → never drops (bitrate cuts are still the right lever).
        assert!(!frame_drop_at_floor(false, true, soon, min));
        // Not congested → never drops (link is fine).
        assert!(!frame_drop_at_floor(true, false, soon, min));
        // Neither → never drops.
        assert!(!frame_drop_at_floor(false, false, soon, min));
    }

    #[test]
    fn frame_drop_at_floor_respects_min_fps_spacing() {
        let min = Duration::from_millis(100);
        // A capture that arrives after the spacing elapsed is let through (never zero).
        assert!(!frame_drop_at_floor(
            true,
            true,
            Duration::from_millis(100),
            min
        ));
        assert!(!frame_drop_at_floor(
            true,
            true,
            Duration::from_millis(250),
            min
        ));
        // One arriving sooner is dropped — capping the effective fps.
        assert!(frame_drop_at_floor(
            true,
            true,
            Duration::from_millis(99),
            min
        ));
        assert!(frame_drop_at_floor(true, true, Duration::ZERO, min));
    }

    #[test]
    fn avcc_to_annex_b_rewrites_length_prefixes() {
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&3u32.to_be_bytes());
        avcc.extend_from_slice(&[0xAA, 0xAA, 0xAA]);
        avcc.extend_from_slice(&5u32.to_be_bytes());
        avcc.extend_from_slice(&[0xBB, 0xBB, 0xBB, 0xBB, 0xBB]);
        let out = avcc_to_annex_b(&avcc, &[], false);
        let expected: Vec<u8> = [
            0, 0, 0, 1, 0xAA, 0xAA, 0xAA, 0, 0, 0, 1, 0xBB, 0xBB, 0xBB, 0xBB, 0xBB,
        ]
        .into();
        assert_eq!(out, expected);
    }

    #[test]
    fn avcc_to_annex_b_prepends_parameter_sets_on_keyframe() {
        let sps = vec![0x67, 0x42, 0x00];
        let pps = vec![0x68, 0xCE, 0x06];
        let avcc = {
            let mut v = Vec::new();
            v.extend_from_slice(&2u32.to_be_bytes());
            v.extend_from_slice(&[0x65, 0x88]);
            v
        };
        let out = avcc_to_annex_b(&avcc, &[sps.clone(), pps.clone()], true);
        assert_eq!(&out[0..4], &[0, 0, 0, 1]);
        assert_eq!(&out[4..7], sps.as_slice());
        assert_eq!(&out[7..11], &[0, 0, 0, 1]);
        assert_eq!(&out[11..14], pps.as_slice());
        assert_eq!(&out[14..18], &[0, 0, 0, 1]);
        assert_eq!(&out[18..20], &[0x65, 0x88]);
    }

    /// A real per-connection context, built the way the server builds one: at
    /// TCP accept, through `build_server_with_handle`.
    fn gfx_with_context() -> Gfx {
        let gfx = Gfx::new(
            crate::capture::SharedDesktopSize::new(1920, 1080),
            30,
            5_000_000,
            2.0,
            2,
            0,
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            true,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
        );
        assert!(gfx.build_connection_server().is_some());
        gfx
    }

    /// Put the controller in the state a congested link leaves it in.
    fn congest(ctx: &mut ConnectionContext) {
        let now = Instant::now();
        ctx.adaptive_target_bps = 500_000;
        ctx.adaptive_congested = true;
        ctx.adaptive_delay_ewma = 250.0;
        ctx.adaptive_delay_samples.push_back(300.0);
        ctx.adaptive_congestion_bps = Some(3_000_000);
        ctx.adaptive_in_decrease_episode = true;
        ctx.adaptive_last_decrease_at = Some(now);
        ctx.adaptive_warmup_until = Some(now);
        ctx.idr_backed_off = true;
    }

    /// A live resize used to rebuild the encoder at the controller's current
    /// congestion estimate (0.5-0.88 Mbit/s before each resize mstsc answered
    /// with a reset on the Mac mini). It now starts over as on a new
    /// connection: the configured ceiling, no congestion history.
    #[test]
    fn a_live_resize_restarts_the_adaptive_bitrate() {
        let gfx = gfx_with_context();
        congest(gfx.ctx.lock().unwrap().as_mut().unwrap());
        gfx.reset_for_live_resize();
        let guard = gfx.ctx.lock().unwrap();
        let ctx = guard.as_ref().unwrap();
        assert_eq!(ctx.adaptive_target_bps, 5_000_000);
        assert!(!ctx.adaptive_congested);
        assert_eq!(ctx.adaptive_delay_ewma, 0.0);
        assert!(ctx.adaptive_delay_samples.is_empty());
        assert_eq!(ctx.adaptive_congestion_bps, None);
        assert!(!ctx.adaptive_in_decrease_episode);
        assert_eq!(ctx.adaptive_last_decrease_at, None);
        assert_eq!(
            ctx.adaptive_warmup_until, None,
            "a fresh warmup after the resize"
        );
        assert!(!ctx.idr_backed_off);
        assert!(ctx.encoder.is_none() && ctx.surface_id.is_none());
    }

    /// On a slow link the restart uses the same seed as a new connection
    /// (a third of the ceiling), not the full ceiling.
    #[test]
    fn a_live_resize_on_a_slow_link_restarts_at_the_connect_seed() {
        let gfx = gfx_with_context();
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            congest(ctx);
            ctx.link_rtt_ms = 200;
        }
        gfx.reset_for_live_resize();
        let target = gfx
            .ctx
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .adaptive_target_bps;
        assert_eq!(target, gfx.initial_target_bps(200));
        assert!(target < 5_000_000 && target > 500_000, "{target}");
    }

    /// Every connection-start clock, so a test can't pass by checking only the
    /// one it happened to remember.
    fn clocks(ctx: &ConnectionContext) -> [Instant; 11] {
        [
            ctx.epoch,
            ctx.last_ack_at,
            ctx.last_ack_advance_at,
            ctx.last_ship_at,
            ctx.last_recovery_at,
            ctx.rtt_bucket_started,
            ctx.last_throttle_ship,
            ctx.adaptive_last_control,
            ctx.last_floor_fps_pass,
            ctx.last_nonzero_qoe_at,
            ctx.last_blank_recovery_at,
        ]
    }

    fn avc_ready() -> CapabilitySet {
        CapabilitySet::V8_1 {
            flags: CapabilitiesV81Flags::AVC420_ENABLED,
        }
    }

    /// The bug (live, 2026-10-01): a Windows App login took 7-11 s between
    /// accept and authentication, all counted as connected time, so blank
    /// recovery ran a reactivation ~0.3 s after the first frame. A slow login
    /// must not use up the detector's arm delay.
    #[test]
    fn a_slow_login_does_not_count_toward_the_connection_clocks() {
        let gfx = gfx_with_context();
        let login = Duration::from_secs(8);
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.start_clocks(Instant::now() - login); // built 8 s before ready
            ctx.client_supports_avc = true;
        }
        let ready_at = Instant::now();
        gfx.handler().on_ready(&avc_ready());

        let guard = gfx.ctx.lock().unwrap();
        let ctx = guard.as_ref().unwrap();
        assert!(ctx.is_ready);
        for (i, clock) in clocks(ctx).iter().enumerate() {
            assert!(*clock >= ready_at, "clock {i} still counts the login");
        }
        assert!(ctx.epoch.elapsed() < gfx.blank_params.arm_delay);
    }

    /// The bug (live, 2026-12-01, Windows 10 mstsc): a drop was armed while the
    /// drop-to-latest throttle was dropping captures. The throttle returned
    /// first, so the drop never ran, and the counted attempt kept the detector
    /// from firing it again.
    #[test]
    fn an_armed_blank_drop_runs_when_the_pipeline_is_full() {
        let mut gfx = gfx_with_context();
        gfx.blank_recovery_enabled = true;
        gfx.blank_params.reactivate = false;
        gfx.blank_params.max_attempts = 1; // the first fire is the drop
        let (tx, mut rx) = mpsc::unbounded_channel();
        *gfx.sender.lock().unwrap() = Some(tx);
        let (w, h) = (64u16, 64u16);
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.is_ready = true;
            ctx.client_supports_avc = true;
            ctx.surface_id = Some(1);
            ctx.dims = (w, h);
            ctx.encoder = Some(Encoder::new(w, h, 30, 1_000_000, 2.0).unwrap());
            // A blank client: acks flow, every QoE report is zero, past the
            // wall-clock wait.
            ctx.egfx_acks_seen = true;
            ctx.qoe.zero_streak = 10;
            ctx.qoe.reports_since_reset = 10;
            ctx.qoe.zeros_since_reset = 10;
            let ten_s_ago = Instant::now() - Duration::from_secs(10);
            ctx.first_frame_at = Some(ten_s_ago);
            ctx.last_nonzero_qoe_at = ten_s_ago;
            ctx.last_blank_recovery_at = ten_s_ago;
            // The VT/ship pipeline is full: the throttle drops this capture.
            ctx.submitted
                .store(u64::from(gfx.max_in_flight), Ordering::Relaxed);
            ctx.shipped.store(0, Ordering::Relaxed);
        }
        let bgra = vec![0u8; usize::from(w) * usize::from(h) * 4];
        let stride = usize::from(w) * 4;
        assert!(gfx.submit_bgra(&bgra, stride, false, false).unwrap());
        let attempts = gfx
            .ctx
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .blank_recovery_attempts;
        assert_eq!(attempts, 1);
        assert!(
            matches!(rx.try_recv(), Ok(ServerEvent::Quit(_))),
            "the armed drop did not run"
        );
    }

    /// The bug (live, 2026-11-25): EGFX was ready 6 s before the first frame
    /// (the capture was slow to start after a re-mode), so the detector's arm
    /// delay and wall-clock window had run out and it fired 0.2 s after the
    /// client began presenting. Its clocks start at the first frame.
    /// Before a trend exists, a fast link's start-up burst isn't pressure
    /// below the ceiling (the 2026-11-30 mini case: EWMA 125-133 ms on a 1 ms
    /// LAN); a slow or unmeasured link keeps the level rule, and the ceiling
    /// still backs off any link at once.
    #[test]
    fn a_fast_links_startup_burst_is_not_pressure_before_a_trend() {
        let (high, ceiling) = (100.0, 400.0);
        let pressure = |ewma: f64, rtt: u32| {
            delay_pressure(
                ewma,
                high,
                ceiling,
                startup_trend(DelayTrend::Unknown, rtt, 50),
            )
        };
        assert!(!pressure(130.0, 1), "LAN start-up burst: no back-off");
        assert!(pressure(130.0, 120), "a slow link keeps the level rule");
        assert!(
            pressure(130.0, 0),
            "an unmeasured link keeps the level rule"
        );
        assert!(
            pressure(450.0, 1),
            "above the ceiling: back off on any link"
        );
        // Once a trend exists it is used unchanged.
        for trend in [DelayTrend::Rising, DelayTrend::Falling, DelayTrend::Flat] {
            assert_eq!(startup_trend(trend, 1, 50), trend);
        }
        // A threshold of 0 (the seed disabled) keeps the level rule.
        assert_eq!(
            startup_trend(DelayTrend::Unknown, 1, 0),
            DelayTrend::Unknown
        );
    }

    /// The no-ack grace counts from the first shipped frame: a connection
    /// whose EGFX channel was ready long before its first frame (fast
    /// connect) isn't in distress just after that frame.
    #[test]
    fn no_ack_distress_counts_from_the_first_frame() {
        let secs = Duration::from_secs;
        // No frame yet: never distress, however long since EGFX ready.
        assert!(!no_ack_distress(true, true, false, None));
        // 1 s after the first frame: within the grace.
        assert!(!no_ack_distress(true, true, false, Some(secs(1))));
        // Past the grace, outstanding and shipping: distress.
        assert!(no_ack_distress(true, true, false, Some(secs(4))));
        // Nothing outstanding, not shipping, or in warmup: not distress.
        assert!(!no_ack_distress(false, true, false, Some(secs(4))));
        assert!(!no_ack_distress(true, false, false, Some(secs(4))));
        assert!(!no_ack_distress(true, true, true, Some(secs(4))));
    }

    /// The first shipped frame restarts the ack clocks; later frames don't.
    #[test]
    fn the_first_ship_restarts_the_ack_clocks() {
        let gfx = gfx_with_context();
        let mut guard = gfx.ctx.lock().unwrap();
        let ctx = guard.as_mut().unwrap();
        let ready = Instant::now();
        ctx.start_clocks(ready);
        let first = ready + Duration::from_secs(5);
        ctx.note_ship(first);
        assert_eq!(ctx.first_ship_at, Some(first));
        assert_eq!(ctx.last_ack_advance_at, first);
        assert_eq!(ctx.last_ack_at, first);
        let later = first + Duration::from_secs(1);
        ctx.note_ship(later);
        assert_eq!(ctx.first_ship_at, Some(first));
        assert_eq!(
            ctx.last_ack_advance_at, first,
            "only the first ship resets it"
        );
        assert_eq!(ctx.last_ship_at, later);
    }

    #[test]
    fn the_blank_detector_counts_from_the_first_frame() {
        let gfx = gfx_with_context();
        let mut guard = gfx.ctx.lock().unwrap();
        let ctx = guard.as_mut().unwrap();
        let ready = Instant::now() - Duration::from_secs(6);
        ctx.start_clocks(ready);
        let first = Instant::now();
        assert_eq!(ctx.blank_clock(first), Duration::ZERO);
        assert_eq!(ctx.last_nonzero_qoe_at, first);
        assert_eq!(ctx.last_blank_recovery_at, first);
        // Later frames count from the first one, without moving its clocks.
        let later = first + Duration::from_secs(5);
        assert_eq!(ctx.blank_clock(later), Duration::from_secs(5));
        assert_eq!(ctx.last_blank_recovery_at, first);
    }

    /// After a recovery attempt the detector's own attempt clock is kept: the
    /// first-frame start only applies to a connection that hasn't tried yet.
    #[test]
    fn the_first_frame_keeps_an_earlier_attempt_clock() {
        let gfx = gfx_with_context();
        let mut guard = gfx.ctx.lock().unwrap();
        let ctx = guard.as_mut().unwrap();
        let attempt = Instant::now() - Duration::from_secs(2);
        ctx.blank_recovery_attempts = 1;
        ctx.last_blank_recovery_at = attempt;
        ctx.blank_clock(Instant::now());
        assert_eq!(ctx.last_blank_recovery_at, attempt);
    }

    /// A capabilities re-advertise on a live connection is not a new start:
    /// restarting the clocks then would push detection back by an arm delay.
    #[test]
    fn a_mid_session_ready_keeps_the_connection_clocks() {
        let gfx = gfx_with_context();
        let started = Instant::now() - Duration::from_secs(10);
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.start_clocks(started);
            ctx.client_supports_avc = true;
            ctx.is_ready = true;
        }
        gfx.handler().on_ready(&avc_ready());

        let guard = gfx.ctx.lock().unwrap();
        assert_eq!(clocks(guard.as_ref().unwrap()), [started; 11]);
    }

    /// After a mid-session re-advertise the client has no surfaces: the
    /// context forgets its own so the next frame recreates them, with a
    /// keyframe. The first ready leaves a (not yet created) surface alone.
    #[test]
    fn a_mid_session_readvertise_recreates_the_surfaces() {
        let gfx = gfx_with_context();
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.client_supports_avc = true;
            ctx.is_ready = true;
            ctx.surface_id = Some(1);
            ctx.need_keyframe = false;
        }
        gfx.handler().on_ready(&avc_ready());
        {
            let guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_ref().unwrap();
            assert_eq!(ctx.surface_id, None, "the surfaces are recreated");
            assert!(ctx.need_keyframe, "and the next frame is a keyframe");
        }
        // The first ready of a connection doesn't clear anything.
        let gfx = gfx_with_context();
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.client_supports_avc = true;
            ctx.surface_id = Some(1);
        }
        gfx.handler().on_ready(&avc_ready());
        assert_eq!(
            gfx.ctx.lock().unwrap().as_ref().unwrap().surface_id,
            Some(1)
        );
    }

    /// A declined (no-AVC) client never goes ready, so its clocks are left alone.
    #[test]
    fn a_declined_client_does_not_start_the_clocks() {
        let gfx = gfx_with_context();
        let built = Instant::now() - Duration::from_secs(8);
        gfx.ctx
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .start_clocks(built);
        gfx.handler().on_ready(&avc_ready()); // client_supports_avc is false: declined

        let guard = gfx.ctx.lock().unwrap();
        let ctx = guard.as_ref().unwrap();
        assert!(!ctx.is_ready);
        assert_eq!(clocks(ctx), [built; 11]);
    }

    /// The capture loop holds a pre-EGFX frame only while the pipeline is
    /// still coming: pending until the client's graphics channel is confirmed
    /// (ready) or declined, and never without a connection.
    #[test]
    fn pipeline_state_tracks_the_graphics_channel() {
        let gfx = gfx_with_context();
        assert!(gfx.pipeline_pending());
        assert!(!gfx.pipeline_ready());

        gfx.ctx
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .client_supports_avc = true;
        let mut handler = gfx.handler();
        assert!(handler.accept_capabilities(&avc_ready()));
        handler.on_ready(&avc_ready());
        assert!(gfx.pipeline_ready());
        assert!(!gfx.progressive_active());
        assert!(!gfx.pipeline_pending());

        // A client without AVC420 is declined before `on_ready`: upstream then
        // sends no CapabilitiesConfirm and never calls `on_ready`.
        let declined = gfx_with_context();
        let mut handler = declined.handler();
        assert!(!handler.accept_capabilities(&avc_ready())); // no AVC
        assert!(!declined.pipeline_ready());
        assert!(!declined.pipeline_pending());

        *gfx.ctx.lock().unwrap() = None;
        assert!(!gfx.pipeline_ready());
        assert!(!gfx.pipeline_pending());
    }

    #[test]
    fn progressive_requires_explicit_opt_in() {
        let gfx = gfx_with_context();
        let mut handler = gfx.handler();
        let caps = CapabilitySet::V10_4 {
            flags: CapabilitiesV104Flags::AVC_DISABLED,
        };
        assert!(!handler.accept_capabilities(&caps));
        assert!(!gfx.progressive_active());
        assert!(!gfx.pipeline_ready());
    }

    #[test]
    fn progressive_off_preserves_avc_from_a_lower_capability_set() {
        let gfx = gfx_with_context();
        let mut handler = gfx.handler();
        let negotiated = CapabilitySet::V10_4 {
            flags: CapabilitiesV104Flags::AVC_DISABLED,
        };
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            assert!(!ctx.progressive_allowed);
            ctx.client_supports_avc = caps_indicate_avc(&[negotiated.clone(), avc_ready()]);
        }
        assert!(handler.accept_capabilities(&negotiated));
        handler.on_ready(&negotiated);
        assert!(gfx.pipeline_ready());
        assert!(!gfx.egfx_declined());
        assert!(!gfx.progressive_active());
        assert!(!gfx.progressive_repaint_pending(true));
        assert!(
            gfx.ctx
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .client_supports_avc
        );
    }

    #[test]
    fn ready_without_avc_does_not_enable_progressive_by_itself() {
        // During a re-advertisement the old ready bit can outlive the
        // client's previous AVC signal until accept_capabilities runs.
        let gfx = gfx_with_context();
        gfx.ctx.lock().unwrap().as_mut().unwrap().is_ready = true;
        assert!(!gfx.progressive_active());
        assert!(!gfx.progressive_repaint_pending(true));
    }

    #[test]
    fn negotiated_avc_disabled_overrides_a_lower_caps_avc_signal() {
        let gfx = gfx_with_context();
        let mut handler = gfx.handler();
        let older = CapabilitySet::V10_3 {
            flags: CapabilitiesV103Flags::AVC_DISABLED,
        };
        let supported = CapabilitySet::V10_4 {
            flags: CapabilitiesV104Flags::AVC_DISABLED,
        };
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.progressive_allowed = true;
            ctx.client_supports_avc = caps_indicate_avc(&[older.clone(), avc_ready()]);
            assert!(ctx.client_supports_avc);
        }
        assert!(!handler.accept_capabilities(&older));
        assert!(!gfx.pipeline_ready());
        assert!(handler.accept_capabilities(&supported));
        assert!(!gfx.progressive_active());
        handler.on_ready(&supported);
        assert!(gfx.pipeline_ready());
        assert!(gfx.progressive_active());
        assert!(gfx.progressive_repaint_pending(false));
    }

    /// After the graphics channel closes the client no longer shows our
    /// tiles: nothing is left to refine.
    #[test]
    fn a_closed_channel_has_nothing_to_refine() {
        let gfx = gfx_with_context().with_lossless_text(true);
        {
            let mut guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_mut().unwrap();
            ctx.client_supports_avc = true;
            let mut grid = refine::TileGrid::new(64, 64);
            grid.mark_all();
            ctx.refine
                .lock()
                .unwrap()
                .on_shipped(&Regions::Tiles(grid), Instant::now());
        }
        let handler = || gfx.handler();
        handler().on_ready(&avc_ready());
        assert!(gfx.refine_due(Duration::from_millis(4)).is_some());
        handler().on_close();
        assert!(gfx.refine_due(Duration::from_millis(4)).is_none());
        let due = gfx
            .ctx
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .refine
            .lock()
            .unwrap()
            .due();
        assert!(due.is_none());
    }

    /// The ack of a lossless refinement frame frees the next chunk but is not
    /// H.264 decode progress (the blank detector, the resync drain and the
    /// ack-lag throttle read `last_acked_frame_id` so).
    #[test]
    fn a_refinement_ack_is_not_h264_decode_progress() {
        let gfx = gfx_with_context();
        gfx.ctx
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .refine
            .lock()
            .unwrap()
            .on_chunk_queued(7, Instant::now());
        let mut handler = gfx.handler();
        let acked = |gfx: &Gfx| {
            let guard = gfx.ctx.lock().unwrap();
            let ctx = guard.as_ref().unwrap();
            (
                ctx.last_acked_frame_id.load(Ordering::Relaxed),
                ctx.egfx_acks_seen,
            )
        };
        handler.on_frame_ack(7, 0, 0);
        assert_eq!(acked(&gfx), (0, false));
        handler.on_frame_ack(8, 0, 0);
        assert_eq!(acked(&gfx), (8, true));
    }
}
