// macrdp is a macOS app; the Linux build is only a compile-sanity stub (CI's
// cross-compile check), where the `#[cfg(target_os = "macos")]` paths are gone and
// a large amount of shared code/consts/helpers is naturally unused. Silence that
// class of noise on non-macOS only — the macOS `clippy -D warnings` gate stays
// fully strict (this never relaxes anything on the real build).
#![cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, unused_imports, unused_variables, unused_mut)
)]

mod aac;
mod audin;
mod audio;
mod audio_stale;
mod auth;
mod auth_guard;
mod auth_status;
mod avc444;
mod camera;
mod capture;
#[cfg(target_os = "macos")]
mod capture_multi;
mod clipboard;
mod clipboard_rich;
mod command;
mod config_bool;
mod conn_hooks;
#[cfg(test)]
mod conn_test;
mod cursor;
mod display_awake;
#[cfg(target_os = "macos")]
mod file_promise;
#[cfg(target_os = "macos")]
mod file_promise_lazy;
#[cfg(target_os = "macos")]
mod h264;
mod h264_sps;
mod health;
mod input;
mod keyboard_layout;
mod last_size;
mod local_socket;
mod lock_activity;
mod logging;
mod main_display;
mod mirror_watch;
mod monitor_layout;
mod multi_monitor;
mod multitransport;
#[cfg(any(target_os = "macos", test))]
mod permissions;
mod proxy_v2;
mod rdpdr;
mod reaper;
mod refine;
mod relay_limit;
mod relay_socket;
#[cfg(target_os = "macos")]
mod runloop_thread;
mod shield;
mod stats;
mod switcher_hud;
mod tcp_drop;
#[cfg(any(target_os = "macos", test))]
mod ui_language;
mod usb_redirect;
mod version;
mod videotoolbox;
mod virtual_display;

/// Manual A/V resync hotkey (Ctrl+Alt+Shift+R — handled in `input.rs`). Set true
/// by the input handler on the chord; consumed independently by the video path
/// (`capture.rs` → a bare core reactivation + forced IDR, reusing the
/// blank-recovery machinery) and the audio path (`audio.rs` → an SCK stream
/// rebuild). Two flags so each consumer swaps its own back to false. Lets a user
/// recover a session gone stale after a long idle — a blanked mstsc surface
/// and/or drifted audio — on demand, without disconnecting.
pub(crate) static RESYNC_VIDEO: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static RESYNC_AUDIO: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Audio content-filter bindings so far (`audio.rs` bumps it each time it
/// binds), and the request to bind again, set by `capture.rs` when a binding
/// happened while a deferred display setup was running (fast connect): a
/// stream bound before the display was re-moded or arranged can go on
/// delivering only zeros (live on the mini 2026-11-30: no sound all session).
pub(crate) static AUDIO_STREAM_BUILDS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(crate) static REBIND_AUDIO: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

use std::fs;
use std::io::{BufReader, IsTerminal};
use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use clap::Parser;
use der::Decode;
use ironrdp_pdu::rdp::capability_sets::{
    BitmapCodecs, Codec, CodecProperty, NsCodec, RemoteFxContainer,
};
use ironrdp_server::{Credentials, RdpServer};
use rcgen::CertifiedKey;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;
use tracing::{error, info, warn};
use x509_cert::Certificate;
use zeroize::Zeroizing;

use crate::capture::{primary_display_size, CaptureDisplay};
use crate::input::MacInputHandler;

const FALLBACK_WIDTH: u16 = 1280;
const FALLBACK_HEIGHT: u16 = 720;

/// Codecs advertised to the client. The actual encoder picks the one the
/// client also speaks; on conflict, the negotiation prefers (in order)
/// QOIZ > QOI > RemoteFx > NSCodec.
///
/// NSCodec is here for Microsoft Remote Desktop on macOS, which speaks only
/// NSCodec. The encoder is a Phase-1 stub right now — see CLAUDE.md.
fn bitmap_codecs() -> BitmapCodecs {
    BitmapCodecs(vec![
        // NSCodec — for Microsoft Remote Desktop on macOS.
        Codec {
            id: 0,
            property: CodecProperty::NsCodec(NsCodec {
                is_dynamic_fidelity_allowed: false,
                is_subsampling_allowed: false, // Phase 3 will flip this on.
                color_loss_level: 3,
            }),
        },
        // RemoteFx — what mstsc actually uses.
        Codec {
            id: 0,
            property: CodecProperty::RemoteFx(RemoteFxContainer::ServerContainer(1)),
        },
        Codec {
            id: 0,
            property: CodecProperty::ImageRemoteFx(RemoteFxContainer::ServerContainer(1)),
        },
        // QOI/QOIZ — for FreeRDP and any other client that picks them up.
        Codec {
            id: 0,
            property: CodecProperty::Qoi,
        },
        Codec {
            id: 0,
            property: CodecProperty::QoiZ,
        },
    ])
}

/// Bounds of the user's primary display in macOS's global point-coord
/// space — origin is `(0, 0)` by convention. Used to feed input.rs and
/// cursor.rs when we're capturing the primary panel; the virtual-display
/// path queries `VirtualDisplay::{origin_pts, size_pts}` instead.
#[cfg(target_os = "macos")]
fn primary_screen_geometry() -> ((f64, f64), (f64, f64)) {
    use core_graphics::display::CGDisplay;
    // Size in *logical points* (e.g. 1512×982), matching the virtual-display
    // path and the `CGDisplay::bounds()` scaling in input.rs. The cursor's
    // HiDPI scale factor is derived as framebuffer_pixels / these points, so
    // this MUST be points — NOT `pixels_wide/high` (backing pixels), which
    // would make the ratio 1.0 even at Retina and leave the cursor half-size.
    let b = CGDisplay::main().bounds();
    ((b.origin.x, b.origin.y), (b.size.width, b.size.height))
}

/// Backing (Retina) pixel resolution of the main display, for the HiDPI
/// capture path. `CGDisplayMode::pixel_width/height` is the true backing size
/// (e.g. 3024×1964 on a 14" MBP), distinct from the logical point size
/// (`mode.width/height`, ~1512×982) and from `CGDisplay::pixels_wide/high`
/// (the canonical mode, which equals points on many configs). Returns `None`
/// if the mode can't be read or the size doesn't fit u16.
#[cfg(target_os = "macos")]
fn primary_backing_size() -> Option<(u16, u16)> {
    use core_graphics::display::CGDisplay;
    let mode = CGDisplay::main().display_mode()?;
    let w = u16::try_from(mode.pixel_width()).ok()?;
    let h = u16::try_from(mode.pixel_height()).ok()?;
    Some((w, h))
}

#[cfg(not(target_os = "macos"))]
fn primary_screen_geometry() -> ((f64, f64), (f64, f64)) {
    ((0.0, 0.0), (0.0, 0.0))
}

#[derive(Parser, Debug)]
#[command(
    name = "macrdp",
    about = "Native RDP server for macOS",
    version = version::version(),
    // A flag given twice takes the last value instead of failing. The config
    // loader always passes --bind (and --width/--height with a virtual
    // display), so the same flag in EXTRA_FLAGS used to stop the server from
    // starting, and launchd restarted it in a loop.
    args_override_self = true
)]
struct Args {
    /// Address to bind. Defaults to loopback only. To accept remote connections,
    /// specify a local IP address or use `0.0.0.0:3390` for all IPv4 interfaces.
    /// The standard RDP port (3389) works without root on macOS.
    #[arg(long, default_value = "127.0.0.1:3390")]
    bind: SocketAddr,

    /// Desktop width in pixels. Defaults to the primary display's native width
    /// (queried via ScreenCaptureKit). Overriding to a non-native size makes
    /// SCK scale internally. Single-screen bitmap updates then compare output
    /// pixels because the dirty rectangles are in source coordinates.
    #[arg(long)]
    width: Option<u16>,

    /// Desktop height in pixels. Defaults to the primary display's native height.
    /// Same trade-off as --width when overridden.
    #[arg(long)]
    height: Option<u16>,

    /// Capture the primary display at its backing (Retina) pixel resolution
    /// instead of logical points — e.g. 3024×1964 instead of 1512×982 — so
    /// clients render crisp native pixels instead of upscaling a point-density
    /// frame. Off by default: it's ~4× the pixels (heavier on legacy/slow
    /// links), and the win is biggest with H.264 (compresses cleanly,
    /// the client downscales sharply). Ignored when --width/--height are set or
    /// with --virtual-display (already an explicit resolution). macOS-only.
    #[arg(long)]
    hidpi: bool,

    /// Frame rate cap. Defaults to 60 with H.264 (H.264 over mstsc holds a
    /// ~2-frame presentation buffer, so 60fps keeps that buffer's wall-clock
    /// latency low enough that typing feels immediate — at 30fps it lags ~2
    /// keystrokes), or 15 with --no-h264. Set explicitly to override.
    #[arg(long)]
    fps: Option<u32>,

    /// Cursor size multiplier (default 1.0). At 1.0 the pointer is forwarded at
    /// its native macOS size, matching the cursor on the Mac's own screen with
    /// an exact hotspot. Some RDP clients draw the pointer at 1:1 device pixels
    /// while upscaling the desktop image to their window, which can make the
    /// native-size pointer look small; bump this (e.g. 1.5 or 2.0) to enlarge
    /// it for comfort. The hotspot stays accurate at any value.
    #[arg(long, default_value_t = 1.0)]
    cursor_scale: f64,

    /// Send the Mac pointer position to the client when the pointer moves on
    /// the Mac (a local mouse or trackpad, an app that warps it), not by the
    /// client's input. Off by default: tested with mstsc only. macOS-only.
    #[arg(long)]
    enable_mac_pointer_moves: bool,

    /// Mac account the client authenticates as. Defaults to $USER. The
    /// password is validated against the local account via PAM (checkpw
    /// service) at startup, so this must be a real Mac user.
    #[arg(long)]
    username: Option<String>,

    /// Password to use without an interactive prompt. Discouraged and kept only
    /// for compatibility / scripted tests: a command-line password is visible to
    /// any local user via `ps` and may be saved in shell history. Prefer
    /// `--keychain` (headless) or leaving this unset to enter it at the prompt.
    #[arg(long)]
    password: Option<String>,

    /// Skip the PAM check and use the supplied --password verbatim. Useful
    /// for non-macOS dev or scripted tests; never use on a shared network.
    #[arg(long)]
    skip_auth: bool,

    /// Read the password from the macOS Keychain instead of prompting.
    /// Expects a generic-password entry: service `macrdp`, account = the
    /// resolved username. Create it once with:
    ///   security add-generic-password -s macrdp -a $USER -w
    /// Lets launchd start macrdp without an interactive terminal.
    #[arg(long)]
    keychain: bool,

    /// Read the password from this file instead of prompting (one trailing
    /// newline is stripped). Keeps the password out of `ps` and shell history
    /// for headless / launchd runs where the Keychain is not an option. The
    /// file must belong to the user running macrdp and give no access to
    /// group or others (mode 0600 or 0400); otherwise startup fails.
    #[arg(long, conflicts_with_all = ["password", "keychain"])]
    password_file: Option<PathBuf>,

    /// Directory holding cert.pem / key.pem. Generated on first run and
    /// reused thereafter so clients see a stable fingerprint across restarts.
    /// Defaults to ~/Library/Application Support/macrdp.
    #[arg(long)]
    cert_dir: Option<PathBuf>,

    /// Operator-supplied TLS certificate (PEM; leaf first, then any chain).
    /// Use this to serve a real CA / ACME / Let's Encrypt cert instead of the
    /// self-signed default. Must be given together with --key; when set, macrdp
    /// uses exactly these files and NEVER falls back to self-signed (a missing
    /// file is a hard error). Default (neither flag): auto self-signed in
    /// --cert-dir. A cert change needs a restart.
    #[arg(long)]
    cert: Option<PathBuf>,

    /// Operator-supplied TLS private key (PEM) for --cert. Must be chmod 600 and
    /// readable by the macrdp user. Required together with --cert.
    #[arg(long)]
    key: Option<PathBuf>,

    /// Directory for the rotating log file (`macrdp.log`, size-bounded via
    /// MACRDP_LOG_MAX_BYTES / MACRDP_LOG_MAX_FILES). If unset, logs go to a
    /// rotating file in ~/Library/Logs when running headless (stdout is not a
    /// TTY, e.g. under the LaunchAgent) and to stdout when interactive.
    #[arg(long)]
    log_dir: Option<PathBuf>,

    /// Additionally write the security **audit** events (connection
    /// accept/reject/disconnect) to this file as one JSON object per line, for a
    /// SIEM/SOC log collector (Vector / Fluent Bit / rsyslog / Splunk UF) to tail
    /// and forward. Off by default; the human-readable audit lines still appear in
    /// the main log. The file self-rotates (MACRDP_AUDIT_LOG_MAX_BYTES /
    /// MACRDP_AUDIT_LOG_MAX_FILES). Setting MACRDP_AUDIT_JSON=1 enables it at the
    /// default path `<log-dir>/macrdp-audit.log` without naming a file here. See
    /// docs/siem-forwarding.md. Config key: AUDIT_FILE.
    #[arg(long)]
    audit_file: Option<PathBuf>,

    /// Show debug-level logs from macrdp and the underlying ironrdp / rustls
    /// crates. Without this, known-noisy lines (TLS SNI warnings, the
    /// "Encoding bitmap took N ms" timer, the cert-acceptance "Broken pipe"
    /// from ironrdp_server) are suppressed.
    #[arg(long, short = 'v')]
    verbose: bool,

    /// Don't prevent the Mac from going to sleep / auto-locking while macrdp
    /// is running. By default we spawn `caffeinate` so an idle Mac doesn't
    /// tear down the connection mid-session. Pass this to keep normal power
    /// management on.
    #[arg(long)]
    allow_sleep: bool,

    /// Attach a headless virtual display at --width × --height and serve
    /// THAT to the RDP client instead of mirroring the user's primary
    /// panel. Behaves like plugging in an external monitor — the local
    /// screen stays untouched and you can keep working on the Mac
    /// locally while the remote session uses its own desktop.
    ///
    /// Requires --width and --height (the virtual display has no
    /// "native" size to fall back to). Backed by undocumented
    /// CoreGraphics private API (CGVirtualDisplay*); may break on
    /// future macOS releases.
    #[arg(long)]
    virtual_display: bool,

    /// EXPERIMENTAL, IN PROGRESS: serve one remote monitor per client monitor
    /// (mstsc "Use all my monitors"). The virtual display serves the client's
    /// primary monitor and macrdp adds one virtual display per other monitor,
    /// arranged like the client's. Requires --virtual-display; not yet with
    /// --virtual-display-hidpi, the headless modes (--capture-primary,
    /// --detach-primary, --shield-primary, --make-primary) or
    /// --no-client-resolution. Each monitor gets its own capture and H.264
    /// surface. Not yet: live layout changes, blank recovery. Config:
    /// MULTI_MONITOR=1. See docs/multi-monitor-design.md.
    #[arg(long)]
    multi_monitor: bool,

    /// Make the virtual display a Retina-style HiDPI display: the session
    /// size (--width/--height, or the size the client requests) is its pixel
    /// count, and macOS lays the UI out at HALF that in points — so a client
    /// asking for 3456×2168 gets a sharp desktop that looks like 1728×1084,
    /// instead of tiny UI. Set --width/--height (VD_WIDTH/VD_HEIGHT) to twice
    /// the size you want the UI to look. Costs ~4× the pixels of the same
    /// apparent size without it (heavier encode, decode and bandwidth).
    /// Only valid with --virtual-display. macOS-only.
    /// `auto` keeps the display HiDPI and picks the UI scale per connection
    /// from the desktop scale factor the client announces: a 2× client
    /// (Windows App with "Optimize for Retina displays" sends 200) gets the UI
    /// at half its size, any other client at its own size, captured down from
    /// the 2× backing — normal-size UI either way. Config: VD_HIDPI=1 or
    /// VD_HIDPI=auto.
    #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "on")]
    virtual_display_hidpi: Option<VdHidpiArg>,

    /// Promote the virtual display to be the system's primary display
    /// for the duration of the run — the one with the menu bar, where
    /// new app windows open. Use this when you want to drive the
    /// remote desktop as your "main" workspace (e.g. headless remote
    /// use). Restored on clean exit; the underlying CGConfigure call is
    /// session-scoped so the layout also reverts on user logout if
    /// macrdp exits uncleanly (signal, crash). Only valid with
    /// --virtual-display.
    #[arg(long)]
    make_primary: bool,

    /// While an RDP client is connected, disable every physical display
    /// (built-in panel + any external monitors) so the Mac is headless
    /// via the virtual display alone: backlights off, no menu bar, no
    /// windows can be placed there, cursor can't cross onto them. As
    /// soon as the last client disconnects, the displays come back and
    /// the local workspace is restored. Also restored on clean exit
    /// and — even if Drop doesn't run (signal, crash) — at the next
    /// user logout via the session-scoped CGConfigure. Only valid with
    /// --virtual-display.
    #[arg(long)]
    detach_primary: bool,

    /// Alternative to --detach-primary: while a client is connected,
    /// take **exclusive capture** of every physical display via
    /// CGDisplayCapture. The panels go solid black (backlight stays
    /// on) and the cursor can't be moved onto them. Drops the capture
    /// on last disconnect. Captures are process-scoped, so a signal /
    /// crash auto-releases — no logout dance. Use this when
    /// --detach-primary doesn't actually go headless on your machine
    /// (e.g. the disable transaction succeeds but the panel keeps
    /// showing the desktop). Mutually exclusive with --detach-primary.
    /// Only valid with --virtual-display.
    #[arg(long)]
    capture_primary: bool,

    /// Third headless mechanism, alternative to --detach-primary and
    /// --capture-primary: while a client is connected, cover every physical
    /// display with an opaque **black shield window** (drawn by the bundled
    /// macrdpshield helper). Two advantages over --capture-primary: (1) the
    /// Mac **can still be locked** — capture-primary silently prevents
    /// locking, because loginwindow cannot draw onto a captured display; and
    /// (2) no ~250 ms desktop flash when the client resizes, because a window
    /// survives a display reconfiguration whereas a gamma LUT is reset by it.
    /// The trade-off: without the capture the local pointer is NOT confined,
    /// so someone at the machine can move it and disturb the remote cursor
    /// (their clicks are swallowed by the shield). Mutually exclusive with
    /// --detach-primary and --capture-primary. Only valid with
    /// --virtual-display.
    #[arg(long)]
    shield_primary: bool,

    /// Make windows follow you between the local built-in screen and the
    /// remote virtual display (opt-in; needs --virtual-display, in plain mode
    /// or a headless mode). By default the virtual display
    /// is process-lifetime, so on disconnect its windows stay stranded on
    /// the (now off-screen) virtual display — invisible on a laptop's
    /// built-in panel until you reconnect. With this flag, the last-client
    /// disconnect sweeps those windows back onto the built-in display (so
    /// the Mac is usable locally), and a reconnect auto-gathers them onto
    /// the virtual display the client sees (so you don't need Ctrl+Alt+G).
    /// Reuses the same window-gather machinery as the Ctrl+Alt+G hotkey.
    #[arg(long)]
    restore_windows_on_disconnect: bool,

    /// While a client is connected, make the session's primary display the
    /// Mac's main display (Dock, menu bar, new windows), with the Mac's own
    /// screen moved aside as a secondary display; give it back on the last
    /// disconnect. Plain --virtual-display mode (multi-monitor included);
    /// the headless modes already do this. Config: MAIN_DISPLAY_WHILE_CONNECTED.
    #[arg(long)]
    main_display_while_connected: bool,

    /// Lock the local macOS session when the last RDP client genuinely
    /// disconnects (opt-in; only meaningful with --detach-primary/
    /// --capture-primary/--shield-primary). Fires via `open
    /// ScreenSaverEngine.app` after the existing disconnect-confirmation
    /// grace PLUS an additional tunable safety buffer
    /// (MACRDP_LOCK_ON_DISCONNECT_DELAY_MS / config
    /// LOCK_ON_DISCONNECT_DELAY_MS, default ~25s total) to reduce — not
    /// eliminate — the chance of locking mid a blank-recovery self-heal
    /// reconnect. Only an actual password-required lock if the account has
    /// "require password" set to Immediately; otherwise this just starts
    /// the screensaver. Heuristic, not a guarantee; see
    /// docs/known-quirks.md. Never fires on server shutdown/kill, only on a
    /// genuine watcher-observed last-client-disconnect. With
    /// --shield-primary the shield stays up until the Mac is locked.
    /// macOS-only.
    #[arg(long)]
    lock_on_disconnect: bool,

    /// EXPERIMENTAL, opt-in. Type the account password into the lock screen
    /// when an RDP client connects while the local session is locked — any
    /// lock, any cause (a --lock-on-disconnect lock, one set manually, or
    /// macOS's own idle policy), not just one this project set. Off unless
    /// passed (config AUTO_UNLOCK=1); a no-op when the screen isn't locked,
    /// and skipped entirely under --skip-auth (where the password was never
    /// PAM-validated). Off by default because the effect lands on the
    /// PHYSICAL machine: once it fires, anyone standing at that Mac has a
    /// live desktop, and it undoes a lock it did not set — someone may have
    /// locked it deliberately. Reuses the same credential PAM already
    /// validated at startup, so no fresh keychain read. Verified on one
    /// machine, one macOS version, one keyboard layout; rests on typing
    /// real keycode events into a secure field, a private lock-state check,
    /// and a behavior (synthetic input reaching the lock screen) Apple could
    /// change. See docs/known-quirks.md. macOS-only.
    #[arg(long)]
    auto_unlock: bool,

    /// Expose a loopback (127.0.0.1) read-only live-telemetry endpoint for the
    /// menu-bar controller's Status pane (bitrate/RTT/fps). Default off. No disk
    /// writes. macOS-only concern but cross-platform code.
    #[arg(long)]
    stats_endpoint: bool,

    /// Also accept connections from a relay on this Mac (a tunnel or reverse
    /// proxy) through a private Unix socket, `relay.sock` next to config.env.
    /// Each connection must start with a PROXY protocol v2 header naming the
    /// client, which macrdp then treats as the connection's address (login
    /// lockout, rate limit, audit log). Only the user macrdp runs as can
    /// connect; the TCP listener never reads a PROXY header. Default off.
    /// Config key: RELAY_SOCKET.
    #[arg(long)]
    relay_socket: bool,

    /// Don't report network characteristics to the client. By default macrdp
    /// does (MS-RDPBCGR 2.2.14 auto-detect): RTT probes on the MCS message
    /// channel, bandwidth measured from the first large picture (and later large
    /// ones), and Network Characteristics Result PDUs the client can show, for
    /// example in the Windows connection-quality dialog. Without them mstsc and Windows App can warn
    /// "Your network might be slow" on a fast LAN. IronRDP's own auto-detect
    /// does the work; macrdp ticks it once a second. Only for clients that open
    /// the message channel. Config: NETWORK_AUTODETECT=0.
    #[arg(long = "no-network-autodetect", action = clap::ArgAction::SetTrue)]
    no_network_autodetect: bool,

    /// Deprecated/no-op: network auto-detect is now the default. Accepted so
    /// existing command lines that pass --network-autodetect keep working; use
    /// --no-network-autodetect to disable.
    #[arg(long = "network-autodetect", action = clap::ArgAction::SetTrue, hide = true)]
    #[allow(dead_code)]
    network_autodetect_compat: bool,

    /// Serve legacy RemoteFx/QOI BitmapUpdates only, not H.264. By default the
    /// display is H.264 video over the EGFX virtual channel (MS-RDPEGFX,
    /// AVC420), hardware-encoded via VideoToolbox, and a client that does not
    /// advertise AVC420 gets the legacy path. Config key: ENABLE_H264=0.
    /// macOS-only.
    #[arg(long = "no-h264", action = clap::ArgAction::SetFalse)]
    enable_h264: bool,

    /// No-op: H.264 is on by default. Accepted so existing command lines keep
    /// working; --no-h264 turns H.264 off.
    #[arg(long = "enable-h264", action = clap::ArgAction::SetTrue, hide = true)]
    #[allow(dead_code)]
    enable_h264_compat: bool,

    /// Target H.264 bitrate in megabits/sec (H.264 only).
    /// Default 6. Raising it sharpens detail at the cost of bigger per-frame
    /// writes, which can fill the socket buffer and delay audio on a
    /// constrained link (e.g. Wi-Fi); try 8–12 if you have headroom.
    #[arg(long, default_value_t = 6)]
    bitrate: u32,

    /// H.264 periodic keyframe (IDR) interval in seconds (H.264
    /// only). Default 2. This is a safety net for transient decode
    /// glitches on small changes (e.g. mstsc's lingering garbled text while
    /// typing); large changes (window-to-front, scroll) can also force an
    /// immediate IDR if --keyframe-on-change is set (off by default). Lower self-heals
    /// faster but frequent IDRs cost bandwidth/quality at a fixed bitrate and
    /// can stutter. Fractional values are allowed. First frame is a keyframe.
    #[arg(long, default_value_t = 2.0)]
    keyframe_interval: f32,

    /// Force on-change H.264 keyframes (H.264 only). OFF by
    /// default. When enabled, a keyframe (IDR) is forced when a lot of the
    /// screen changes at once — a window raised to front, a scroll, an app
    /// launch — and briefly after a mouse click, so large updates render
    /// immediately on clients (e.g. mstsc) that apply big P-frames cleanly only
    /// on a keyframe. Left off (the default), the periodic --keyframe-interval
    /// safety net plus the trailing flush-burst (--flush-frames) already drain
    /// mstsc's presentation buffer, so the extra forced IDRs mostly just spend
    /// bitrate/quality at a fixed bitrate for no typing benefit; enable it only
    /// if large updates visibly lag on your client/link.
    #[arg(long = "keyframe-on-change", action = clap::ArgAction::SetTrue)]
    keyframe_on_change: bool,

    /// Deprecated/no-op: on-change keyframes are now OFF by default, so this is
    /// already the default. Accepted so existing command lines that pass
    /// --no-keyframe-on-change keep working; use --keyframe-on-change to enable.
    #[arg(long = "no-keyframe-on-change", action = clap::ArgAction::SetTrue, hide = true)]
    #[allow(dead_code)]
    no_keyframe_on_change_compat: bool,

    /// Dirty-area threshold (percent of the frame) that triggers an on-change
    /// keyframe (H.264 with on-change keyframes only). Lower catches
    /// smaller updates (more IDRs); higher is more conservative. Default 20.
    #[arg(long, default_value_t = 20)]
    keyframe_change_pct: u64,

    /// Lowered dirty-area threshold (percent) used briefly after a mouse click,
    /// to catch moderate click-driven updates (dropdowns, dialogs). Default 5.
    #[arg(long, default_value_t = 5)]
    keyframe_click_pct: u64,

    /// How long (milliseconds) after a click the --keyframe-click-pct threshold
    /// applies. Default 400.
    #[arg(long, default_value_t = 400)]
    keyframe_click_window_ms: u64,

    /// Max H.264 frames in the encode/ship pipeline before the capture loop
    /// drops to the latest frame (H.264 only). Bounds interactive
    /// latency under sustained load: lower drops-to-latest sooner (snappier
    /// typing/window-switching during bursts) at the cost of more frame-skips;
    /// higher buffers more (smoother video) but lets a backlog build up. This
    /// throttles at capture, before encoding — encoded frames are never dropped
    /// (that would break the H.264 reference chain). Default 2; raise to 3–4 if
    /// video looks too skippy under heavy motion.
    #[arg(long, default_value_t = 2)]
    h264_frames_in_flight: u32,

    /// Cap how far the server may run ahead of the client's frame
    /// acknowledgements on the TCP path (H.264 only): once more
    /// than N shipped frames are unacknowledged, captures are dropped (with a
    /// 10 fps trickle so the client keeps presenting) until it catches up.
    /// Without it, a client that decodes at roughly the rate we send builds a
    /// backlog on every burst that can take seconds to drain — felt as
    /// hundreds of ms of input lag. 0 (default) = off, the TCP path relies on
    /// socket backpressure alone. Try 3–4. The --flush-frames re-sends are
    /// exempt, so the last change before a pause still shows. The EGFX-over-UDP
    /// path has its own always-on version (MACRDP_UDP_EGFX_MAX_FRAME_LAG).
    /// Config: H264_MAX_UNACKED_FRAMES.
    #[arg(long, default_value_t = 0)]
    h264_max_unacked_frames: u32,

    /// Number of trailing "flush" frames re-sent after the last on-screen change
    /// (H.264 only). ScreenCaptureKit stops delivering frames on a
    /// static screen, so the last change before a pause (e.g. the final
    /// keystroke) would otherwise sit in mstsc's ~2-frame AVC420 presentation
    /// buffer until the next change or periodic keyframe — the "typing follows
    /// the keyframe" lag. After each change we re-submit the last frame this many
    /// times as cheap skip-P-frames to drain that buffer so the change appears
    /// promptly. mstsc needs ≥2; default 4 gives margin. Raise if a slight
    /// trailing lag remains; set 0 to disable the flush burst entirely.
    #[arg(long, default_value_t = 4)]
    flush_frames: u32,

    /// EXPERIMENTAL (H.264 only): have ScreenCaptureKit deliver
    /// full-range BT.709 NV12 and hand those buffers straight to VideoToolbox,
    /// instead of BGRA that macrdp converts to NV12 on the CPU every frame.
    /// Measured at a 3456x2168 virtual display: 14.3 → 3.3 ms of CPU per
    /// encoded frame. Frames that still go out as legacy bitmaps (before H.264
    /// is up, or a client without AVC) are converted back to BGRA on the CPU.
    /// Config: CAPTURE_NV12.
    #[arg(long)]
    capture_nv12: bool,

    /// Do not send text losslessly (H.264 only). By default each
    /// H.264 frame updates only the 32-px tiles that changed, and 200 ms after
    /// the last frame the changed tiles with few colors (text, UI) are sent
    /// again with ClearCodec, which is lossless: H.264 (4:2:0) blurs colored
    /// text. Not done with --capture-nv12, with several monitors, or while
    /// EGFX is on the lossy UDP tunnel. Config: LOSSLESS_TEXT=0.
    #[arg(long = "no-lossless-text", action = clap::ArgAction::SetTrue)]
    no_lossless_text: bool,

    /// Disable lazy Windows→Mac file paste. Lazy paste is ON by default:
    /// temp files are pre-sized but empty when the Windows copy lands,
    /// and bytes stream only when the user actually pastes in Finder
    /// (macOS shows its native "Preparing to paste" progress dialog).
    /// Handles single files AND folder trees. Uses fewer parallel chunk
    /// requests than the eager path so the RDP session stays responsive
    /// during the on-paste download. Pass this to fall back to the eager
    /// path (downloads every file the moment Windows announces the copy,
    /// then auto-fires Cmd-V into Finder).
    #[cfg(target_os = "macos")]
    #[arg(long = "no-lazy-paste", action = clap::ArgAction::SetTrue)]
    no_lazy_paste: bool,

    /// Copy plain text and images only, without rich text. By default macrdp
    /// also carries formatted text across the clipboard in both directions —
    /// the Windows `HTML Format` / `Rich Text Format` clipboard formats mapped
    /// to the Mac's `public.html` / `public.rtf` — so formatting survives a
    /// copy from Word, Outlook or a browser into Mail, Notes or Pages, and back.
    /// A Windows→Mac copy then fetches the formatted version as well as the
    /// plain text, which is extra traffic on every copy; pass this if that
    /// matters on a thin link. Images embedded in rich text generally don't
    /// survive either way (Word's HTML points at local temp files). Config
    /// key: RICH_CLIPBOARD=0.
    #[arg(long = "no-rich-clipboard", action = clap::ArgAction::SetTrue)]
    no_rich_clipboard: bool,

    /// Deprecated/no-op: lazy paste is now the default. Accepted so
    /// existing command lines that pass --lazy-paste keep working; use
    /// --no-lazy-paste to disable.
    #[cfg(target_os = "macos")]
    #[arg(long = "lazy-paste", action = clap::ArgAction::SetTrue, hide = true)]
    #[allow(dead_code)]
    lazy_paste_compat: bool,

    /// Default-on. While the client has sent `SuppressOutput { None }`
    /// (i.e., mstsc is minimized), stop emitting RDPSND wave PDUs at the
    /// server so the client's audio renderer drains naturally. Without
    /// this, mstsc keeps queueing waves into `audiodg.exe`'s buffer
    /// during the minimize; on refocus that buffer plays out late and
    /// audio drifts by however many seconds were spent minimized. Pass
    /// `--no-mute-on-minimize` to keep audio flowing through a minimize
    /// (preserves "minimized YouTube keeps playing on the Mac speakers")
    /// at the cost of accepting that drift on refocus.
    #[arg(long = "no-mute-on-minimize", action = clap::ArgAction::SetTrue)]
    no_mute_on_minimize: bool,

    /// Compress forwarded audio as AAC-LC over RDPSND (MS-RDPEA
    /// WAVE_FORMAT_AAC_MS) instead of raw 16-bit PCM — ~11x less audio
    /// bandwidth (~128 kbps vs ~1.4 Mbps). Off by default: AAC adds ~40–50 ms
    /// of encoder priming latency, so PCM stays the zero-latency LAN default.
    /// Clients that don't advertise AAC decode fall back to PCM automatically.
    /// AudioToolbox-encoded; macOS-only.
    #[arg(long)]
    enable_aac: bool,

    /// Target AAC bitrate in bits/sec (only with --enable-aac). Default
    /// 128000. 96000 maximizes savings (audible artifacts on music); 192000
    /// is near-transparent. Advertised to the client and used to configure
    /// the encoder.
    #[arg(long, default_value_t = 128_000)]
    aac_bitrate: u32,

    /// Enable RDPDR drive redirection (MS-RDPEFS): the connecting client
    /// redirects its local drive(s) and the Mac mounts each as a real
    /// read-write NFS volume (an in-process NFSv3 server + the built-in
    /// mount_nfs; no root/kext/FUSE), browsable in Finder. Off by default. The
    /// client must opt in too (mstsc: Local Resources → Drives; FreeRDP:
    /// /drive:NAME,PATH). macOS-only.
    #[arg(long)]
    enable_drive_redirection: bool,

    /// Enable RDPDR smart-card redirection (MS-RDPESC): the connecting client
    /// redirects its smart-card reader and macOS apps can use the card through
    /// it. Requires macrdp's PC/SC IFD handler bundle to be installed
    /// (`ifd-macrdp.bundle` in /usr/local/libexec/SmartCardServices/drivers) and
    /// a USB device present to trigger its load. Off by default. The client must
    /// opt in too (mstsc: Local Resources → More → Smart cards; FreeRDP:
    /// /smartcard). macOS-only.
    #[arg(long)]
    enable_smartcard_redirection: bool,

    /// EXPERIMENTAL, opt-in (default OFF). Generic USB redirection (MS-RDPEUSB /
    /// the URBDRC dynamic channel): the connecting client redirects a physical USB
    /// device and macrdp presents it as a REAL local device via a user-space virtual
    /// USB host controller (IOUSBHost UserHCI) — e.g. a redirected flash drive mounts
    /// in Finder. Needs the entitled (signed+provisioned) build (the
    /// com.apple.developer.usb.host-controller-interface entitlement); a plain build
    /// logs "controller unavailable" and no-ops. Mass storage is verified end-to-end;
    /// other device classes are untested. The client must opt in too (FreeRDP: /usb).
    /// mstsc gates USB behind Group Policy: enable "Allow RDP redirection of other
    /// supported RemoteFX USB devices from this computer" (Computer Config -> Admin
    /// Templates -> Windows Components -> Remote Desktop Services -> Remote Desktop
    /// Connection Client -> RemoteFX USB Device Redirection) + reboot, then select the
    /// device under Local Resources -> More -> USB. On mstsc a device now enumerates,
    /// configures, and negotiates its format, but the client doesn't deliver the actual
    /// video/data frames (a webcam's video rides mstsc's separate camera-redirection
    /// channel, not implemented). macOS-only.
    #[arg(long)]
    enable_usb_redirection: bool,

    /// Opt-in (default OFF). Camera redirection (MS-RDPECAM) — the client redirects
    /// its WEBCAM and macrdp presents it as a REAL macOS camera: "macrdp Camera"
    /// becomes selectable in Photo Booth / Zoom / FaceTime / Teams, showing the
    /// client's live video. H.264 samples over the RDCamera DVC -> VideoToolbox
    /// decode -> CoreMediaIO sink (zero-copy) -> a CoreMediaIO Camera system
    /// extension. Live-verified on mstsc at 1080p/~30 fps. The client must opt in
    /// too (mstsc: Local Resources -> More -> "Video capture devices", enabled
    /// BEFORE connecting). REQUIRES the camera system extension to be installed +
    /// activated once (macrdpController.app -> "Enable macrdp Camera...", needs the
    /// signed + notarized build) — without it macrdp still negotiates and decodes,
    /// it just has no camera to feed. Debug: MACRDP_CAMERA_DUMP=1 writes the raw
    /// H.264 + the first decoded frames as PNG to $TMPDIR. macOS-only. See
    /// docs/camera-extension-setup.md.
    #[arg(long)]
    enable_camera_redirection: bool,

    /// EXPERIMENTAL, opt-in (default OFF). Microphone / audio-input redirection
    /// (MS-RDPEAI, the `AUDIO_INPUT` DVC) — the client redirects its MICROPHONE (a
    /// standalone mic, or a webcam's built-in one) and macrdp presents it as a REAL
    /// macOS input device: "macrdp Microphone" appears in System Settings -> Sound
    /// -> Input and in QuickTime / Zoom / Teams, carrying the client's live audio.
    /// Received PCM is fed to a CoreAudio AudioServerPlugIn over a shared-memory
    /// ring; an idle device reads as digital silence and the feed is latency-bounded
    /// at ~100 ms. Live-verified end-to-end on a real Win11 client. The client must
    /// opt in too (mstsc: Remote audio -> Settings -> "Record from this computer";
    /// FreeRDP: /microphone). REQUIRES the "macrdp Microphone" plug-in to be
    /// installed once — the menu-bar controller's Settings -> Redirection ->
    /// Microphone, or macrdp.app/Contents/Resources/install-audio-plugin.sh (a
    /// file copy into the system HAL plug-ins dir + a coreaudiod restart, one admin
    /// prompt, no entitlement); without it macrdp still negotiates and receives the
    /// audio, it just has no device to feed. Only 16-bit PCM at 44.1 kHz is
    /// accepted (a client that can't offer it gets no mic). Other local accounts can read a live
    /// stream (docs/macos-gotchas.md). Debug: MACRDP_MIC_DUMP=1 (config MIC_DUMP=1)
    /// writes the received PCM to a WAV under $TMPDIR INSTEAD of feeding the device.
    /// macOS-only (the device half; the protocol half is cross-platform). See
    /// docs/features.md.
    #[arg(long)]
    enable_microphone_redirection: bool,

    /// Opt-in (default OFF). Offer RDP UDP multitransport
    /// (MS-RDPEMT over reliable RDPEUDP) to clients that advertise it, and bind a
    /// UDP listener on the same address/port as TCP. On its own, EGFX stays on TCP
    /// (the proven safe spike) — pass --udp-migrate-egfx to actually move the
    /// H.264 video onto the reliable UDP tunnel. Input, audio (RDPSND), and
    /// clipboard always ride TCP. macOS-only build; see
    /// docs/rdp-udp-multitransport-feasibility.md.
    #[arg(long)]
    enable_udp_multitransport: bool,

    /// EXPERIMENTAL, opt-in (default OFF; requires --enable-udp-multitransport).
    /// Migrate the EGFX (H.264) channel onto the reliable UDP tunnel via MS-RDPEDYC
    /// Soft-Sync (verified rendering on mstsc). Without it, EGFX stays on TCP even
    /// when multitransport is offered. **Caveat — clean-link feature:** the reliable
    /// tunnel is an ordered stream, so under packet loss it head-of-line-blocks like
    /// TCP. A watchdog detects the wedge (~3 s of silent EGFX acks while shipping)
    /// and moves EGFX back onto TCP for the rest of the session, so video recovers
    /// instead of freezing until reconnect (audio stays on TCP throughout). Best on
    /// a low-loss link. (Promoted from the MACRDP_UDP_MIGRATE_EGFX env var, which
    /// still works as a fallback.) macOS-only build; see
    /// docs/rdp-udp-multitransport-feasibility.md.
    #[arg(long)]
    udp_migrate_egfx: bool,

    /// Opt-in (default OFF). Congestion-responsive H.264 bitrate, on BOTH the TCP
    /// path and the UDP tunnel (H.264 only): an AIMD controller reads
    /// the standing queue delay (each frame's ship→ack round trip minus the
    /// windowed-minimum RTT, EWMA-smoothed) plus reliable-tunnel retransmits, and
    /// moves the VideoToolbox bitrate within [floor, --bitrate] — so --bitrate is a
    /// ceiling. A long but clean link (VPN/ZeroTier) keeps full quality; a thin one
    /// degrades gracefully instead of freezing. Under sustained congestion it also
    /// stretches the periodic keyframe and, once the bitrate is at its floor, caps
    /// the frame rate (default 10 fps, never zero). A link whose measured RTT at
    /// connect is >= MACRDP_ADAPTIVE_SEED_RTT_MS (50) starts at ceiling/3. Tunables:
    /// MACRDP_UDP_ADAPTIVE_{FLOOR_BPS,INCREASE_BPS,DECREASE,INTERVAL_MS,RETX_TOLERANCE},
    /// MACRDP_ADAPTIVE_{QUEUE_HIGH_MS,EWMA_ALPHA,FLOOR_FPS}. macOS-only build; see
    /// docs/cli.md.
    #[arg(long)]
    adaptive_bitrate: bool,

    /// Opt-in (default OFF; implies --enable-udp-multitransport,
    /// requires --enable-aac and H.264). Stream RDPSND audio over a LOSSY
    /// UDP/DTLS tunnel with 1+1 redundancy instead of TCP — the loss-resilient audio
    /// path. The MS-RDPEA format handshake runs on a reliable DVC over TCP; AAC Wave2
    /// data is Soft-Synced onto a lossy (UdpFecL) RDPEUDP flow (deliver-on-arrival, no
    /// retransmit) and each datagram is sent TWICE (the client's DTLS anti-replay
    /// dedups, so audio never double-plays), so an independent-loss link of rate p
    /// drops a payload only at p² — verified smooth on real mstsc at 5/10/15% loss
    /// where the single-send path glitches. Collapses the
    /// MACRDP_UDP_{OFFER_FECL,LOSSY_DELIVERY,LOSSY_AUDIO,LOSSY_AUDIO_DUP} env gates
    /// (which still work as a fallback). macOS-only build; see
    /// docs/rdp-udp-multitransport-feasibility.md.
    #[arg(long)]
    enable_lossy_audio: bool,

    /// Don't adopt the client's requested desktop resolution. By default
    /// macrdp reads the resolution the client asked for while connecting
    /// (e.g. mstsc full-screen on a 1920×1080 monitor) and serves the session
    /// at exactly that size, so the client presents the video 1:1 instead of
    /// rescaling it (client-side rescaling on mstsc costs typing latency and,
    /// with H.264, contributes to audio drift). Applies when mirroring
    /// the primary display without --width/--height/--hidpi, and on
    /// --virtual-display (where the virtual display is re-moded to the
    /// client's size — --width/--height are its initial size, not a pin).
    /// Pass this to always serve the size resolved at startup (the Mac
    /// display's native size, or the --width/--height virtual display size)
    /// and let the client scale.
    #[arg(long = "no-client-resolution", action = clap::ArgAction::SetTrue)]
    no_client_resolution: bool,

    /// On the auto-size path, stretch the Mac screen to fill the client frame
    /// instead of preserving the Mac's aspect ratio. By default, when the client
    /// requests a resolution with a different aspect ratio than the Mac display,
    /// macrdp letterboxes/pillarboxes (keeps the picture undistorted, adds black
    /// bars) and maps mouse input into the centered content area. Pass this to
    /// get the old fill-and-distort behavior (no bars). No effect with
    /// --width/--height (those already stretch) or at a matching aspect ratio.
    #[arg(long)]
    stretch: bool,

    /// Cap the resolution a client can request on the auto-adopt path
    /// (defense-in-depth resource bound; e.g. 2560x1440). A request above the
    /// cap is clamped per-dimension and the session is served at the clamped
    /// size. Default 4096x2304: a larger H.264 frame is above level 5.2 or
    /// wider/taller than mstsc shows (and 8192x8192 is a ~256 MB BGRA
    /// framebuffer).
    /// Each dimension must be in the RDP band [200, 8192]. No effect with
    /// --no-client-resolution, or with an explicit --width/--height/--hidpi
    /// on the mirror-primary path (those pin the size; --virtual-display
    /// adopts, so the cap applies there). Config: MAX_CLIENT_SIZE.
    #[arg(long = "max-client-size", value_name = "WxH", value_parser = parse_max_client_size)]
    max_client_size: Option<(u16, u16)>,

    /// Also restore the minimized windows of the apps passed through while
    /// Cmd+Tab is held. The app you release on has its window restored either
    /// way. Off by default. macOS-only.
    #[arg(long = "unminimize-on-switch")]
    unminimize_on_switch: bool,

    /// Also accept Option+Tab (Alt+Tab from the client) as a trigger for the app
    /// switcher, in addition to Cmd+Tab. Off by default. Useful for clients/
    /// configs that forward Alt+Tab to the session but gate Win+Tab (e.g. mstsc's
    /// "Apply Windows key combinations" when windowed). Same MRU cycle, committing
    /// on Option release; Option+Shift+Tab cycles backward. When off, Option+Tab
    /// reaches remote apps as a normal key. macOS-only.
    #[arg(long = "alt-tab-switch")]
    alt_tab_switch: bool,

    /// Also accept Option+` (Alt+backtick from the client) as a trigger for the
    /// within-app window cycle, in addition to Cmd+`. Off by default. Mirrors
    /// --alt-tab-switch's relationship to Cmd+Tab, for clients/configs that
    /// forward Alt+` but gate the Windows-key combo. Option+Shift+` cycles
    /// backward. When off, Option+` reaches remote apps as a normal key.
    /// macOS-only.
    #[arg(long = "alt-backtick-switch")]
    alt_backtick_switch: bool,

    /// Also accept Option+Space (Alt+Space from the client) as the Spotlight
    /// trigger, in addition to Cmd+Space. Off by default. For macOS clients,
    /// whose own Spotlight takes Cmd+Space before the RDP client sees it. When
    /// off, Option+Space types a non-breaking space. macOS-only.
    #[arg(long = "alt-space-spotlight")]
    alt_space_spotlight: bool,

    /// Deliver Option+Q (Alt+Q from the client) as Cmd+Q, so a Windows client
    /// can quit the focused Mac app without the Windows key. Off by default
    /// (then Option+Q reaches remote apps as a normal key). Plain Option only:
    /// Option+Shift+Q is NOT turned into Cmd+Shift+Q (log out). macOS-only.
    #[arg(long = "alt-q-quit")]
    alt_q_quit: bool,

    /// Show a visual app-switcher overlay (icon row) on the remote during Cmd+Tab
    /// / Option+Tab, like macOS's native switcher. Off by default. macrdp spawns a
    /// small helper process that draws a real on-screen panel; ScreenCaptureKit
    /// captures it, so the client sees it. With it, a Tab press only moves the
    /// highlight and the app switches once, on release (like native Cmd+Tab);
    /// without it, every press switches to the app it lands on. macOS-only.
    #[arg(long = "app-switcher-hud")]
    app_switcher_hud: bool,

    /// Remap a curated set of Windows editing shortcuts from Ctrl to Cmd so
    /// Windows muscle memory drives macOS: Ctrl+C/V/X/A/Z/S/F/N/T/W/O/P/R/G (and
    /// Shift variants, e.g. Ctrl+Shift+Z → Cmd+Shift+Z redo) fire as the Cmd
    /// equivalent. Off by default (then Ctrl reaches remote apps unchanged, so
    /// macOS shortcuts need Cmd, i.e. the client's Windows/Super key). Cmd+Q is
    /// deliberately NOT produced (Q is excluded); nav keys are untouched. Always
    /// suppressed when a terminal is frontmost so Ctrl+C stays SIGINT. macOS-only.
    #[arg(long = "map-ctrl-to-cmd")]
    map_ctrl_to_cmd: bool,

    /// Bundle ids (comma-separated) where --map-ctrl-to-cmd is suppressed, in
    /// addition to the built-in terminal list. Use this for apps with an embedded
    /// terminal that can't be auto-detected (the frontmost app is the IDE, not a
    /// TTY), e.g. `--no-remap-apps com.microsoft.VSCode`. In a listed app, Ctrl
    /// stays Ctrl (its integrated-terminal Ctrl+C = SIGINT works; editor copy is
    /// Cmd+C, the app's native macOS copy). No effect without --map-ctrl-to-cmd.
    #[arg(long = "no-remap-apps", value_delimiter = ',')]
    no_remap_apps: Vec<String>,

    /// Reverse the mouse-wheel direction (vertical and horizontal) for the
    /// remote session. For a Mac with natural scrolling on: macOS applies it to
    /// macrdp's scroll events too, and a local tool that un-reverses the
    /// physical wheel (LinearMouse etc.) doesn't see them. Off by default.
    /// macOS-only.
    #[arg(long = "reverse-scroll")]
    reverse_scroll: bool,

    /// Keyboard layout to interpret the client's keystrokes as, for non-US
    /// clients. By default the layout is **auto-detected** from the client's
    /// announced KLID (US/unknown keep the plain positional-keycode path, so
    /// the US majority is unaffected); pass this only to force a specific
    /// layout, or `none`/`off` to disable translation entirely. macrdp
    /// translates each key against the layout via `UCKeyTranslate` and posts
    /// the resulting character — without changing the Mac's own input source.
    /// Cmd/Ctrl shortcuts stay on the keycode path. Accepts a macOS
    /// input-source id (`com.apple.keylayout.French`), a short name (`french`,
    /// `de`, `azerty`, `swissgerman`), or a Windows KLID (`0x040C`). The layout
    /// must be installed on the Mac. macOS-only.
    #[arg(long)]
    keyboard_layout: Option<String>,

    /// Read all settings from a `key=value` config file (the same `config.env`
    /// the menu-bar controller writes) instead of from individual flags. When
    /// present, every other flag is ignored and the effective settings come
    /// entirely from the file — this is what the LaunchAgent passes so launchd
    /// runs THIS signed binary directly (stable Background-Task-Management
    /// identity, no unsigned wrapper script). See packaging/config.env.example
    /// for the recognized keys; an unknown key is logged as a warning.
    #[arg(long)]
    config: Option<PathBuf>,

    /// EXPERIMENTAL research spike (not a real feature): instantiate a user-space
    /// USB host controller via IOUSBHostControllerInterface to prove the
    /// generic-USB-redirection route works, print GO/NO-GO, then exit. Requires a
    /// signed+provisioned build carrying the com.apple.developer.usb.host-controller-
    /// interface entitlement (packaging/make-app.sh PROVISION_PROFILE=...). macOS-only.
    #[arg(long = "usb-spike")]
    usb_spike: bool,
}

/// Prevent macOS from going to sleep, dimming/sleeping the display, idle-
/// locking, or spinning down disks while macrdp is running. `caffeinate
/// -w PID` exits automatically when the supplied PID exits, so there's
/// nothing to clean up on shutdown.
#[cfg(target_os = "macos")]
fn prevent_sleep() {
    let pid = std::process::id().to_string();
    let res = std::process::Command::new("/usr/bin/caffeinate")
        .args(["-dimsu", "-w", &pid])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match res {
        Ok(child) => info!(caffeinate_pid = child.id(), "preventing sleep / auto-lock"),
        Err(e) => warn!("could not spawn caffeinate to prevent sleep: {e}"),
    }
}

/// The largest message a client may send on a static channel. Without it a
/// message is bounded only by its declared length, up to 4 GiB. The largest
/// legitimate ones are clipboard content, which arrives whole (an 8K
/// screenshot as a DIB is about 127 MiB); drive reads (at most the 256 KiB NFS
/// read size) and clipboard file chunks (at most 1 MiB) are far smaller. A
/// larger message ends the session.
const MAX_STATIC_CHANNEL_MESSAGE: usize = 256 * 1024 * 1024;

/// The largest message a client may send on a dynamic channel. The largest
/// legitimate ones are a raw camera frame (about 4 MB at 1080p), a USB
/// transfer and an EGFX cache import offer (65,542 bytes). A larger message
/// closes its channel; the session goes on.
const MAX_DYNAMIC_CHANNEL_MESSAGE: usize = 64 * 1024 * 1024;

// The caps must stay above the largest legitimate messages named above.
const _: () = {
    assert!(MAX_STATIC_CHANNEL_MESSAGE > 7680 * 4320 * 4 + 124); // an 8K DIB
    assert!(MAX_STATIC_CHANNEL_MESSAGE > 1024 * 1024); // a clipboard file chunk
    assert!(MAX_DYNAMIC_CHANNEL_MESSAGE > 1920 * 1080 * 2); // a raw 1080p frame
    assert!(MAX_DYNAMIC_CHANNEL_MESSAGE > 65_542); // an EGFX cache import offer
};

/// Locate the `macrdphud` app-switcher overlay helper; see [`locate_helper`].
#[cfg(target_os = "macos")]
fn locate_hud_helper() -> Option<std::path::PathBuf> {
    locate_helper("macrdphud", "MACRDP_HUD_HELPER")
}

/// Locate the `macrdpshield` blanking helper; see [`locate_helper`].
#[cfg(target_os = "macos")]
fn locate_shield_helper() -> Option<std::path::PathBuf> {
    locate_helper("macrdpshield", "MACRDP_SHIELD_HELPER")
}

/// Locate a helper binary `name`, which macrdp runs as its child, so it gets
/// macrdp's Screen Recording and Accessibility permissions. The search is:
/// the bundled copy next to us (`../Resources/<name>` from
/// `Contents/MacOS/macrdp`), else, for a Cargo build in `target/<profile>/`,
/// the dev build (`gui/.build/release/<name>` in the repo). The `env_override`
/// variable names a path to use instead, honoured in debug builds only: in a
/// release build anything that could set the server's environment (the
/// LaunchAgent plist) could otherwise point it at any program.
#[cfg(target_os = "macos")]
fn locate_helper(name: &str, env_override: &str) -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os(env_override) {
        if cfg!(debug_assertions) {
            let p = std::path::PathBuf::from(p);
            if p.is_file() {
                return Some(p);
            }
        } else {
            warn!(
                var = env_override,
                "ignoring the helper path override: release builds use the bundled helper"
            );
        }
    }
    let exe = std::env::current_exe().ok()?;
    helper_candidates(&exe, name)
        .into_iter()
        .find(|p| p.is_file())
}

/// Where [`locate_helper`] looks for `name`, given the server's own path: the
/// bundle's `Contents/Resources`, and only when `exe` is a Cargo build
/// (`<repo>/target/<profile>/<exe>`) the repo's `gui/.build/release`. The
/// installed app is never a Cargo build, so a directory an admin could
/// create next to it (`/Applications/gui/...`) is never consulted. Pure.
#[cfg(target_os = "macos")]
fn helper_candidates(exe: &std::path::Path, name: &str) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Some(exe_dir) = exe.parent() else {
        return out;
    };
    if exe_dir.file_name().is_some_and(|n| n == "MacOS") {
        out.push(exe_dir.join("../Resources").join(name));
    }
    let profile_dir = exe_dir;
    if let Some(target) = profile_dir.parent() {
        if target.file_name().is_some_and(|n| n == "target") {
            if let Some(repo) = target.parent() {
                out.push(repo.join("gui/.build/release").join(name));
            }
        }
    }
    out
}

/// Spawn the shield helper. Unlike the HUD helper (cosmetic, so a miss is a
/// warning), this one is **required** for `--shield-primary`: without it there is
/// nothing to blank the panel with, so a miss is a hard error and the server
/// refuses to start rather than running a "headless" session over a fully visible
/// desktop.
#[cfg(target_os = "macos")]
fn spawn_shield_helper() -> Result<std::process::Child> {
    let path = locate_shield_helper().ok_or_else(|| {
        anyhow!(
            "--shield-primary needs the macrdpshield helper, which was not found. \
             Set MACRDP_SHIELD_HELPER, or build it with gui/make-shield-helper.sh. \
             Refusing to start: without the helper the physical display would stay \
             fully visible while the session claims to be headless."
        )
    })?;
    // The helper's only channel is its stdin: one end of a socket pair whose
    // other end shield.rs keeps. Nothing listens on a port.
    let (ours, theirs) = std::os::unix::net::UnixStream::pair()
        .context("creating the shield helper's socket pair")?;
    let mut cmd = std::process::Command::new(&path);
    cmd.env("MACRDP_SHIELD_PARENT", std::process::id().to_string());
    // stderr is INHERITED, not nulled (the HUD helper nulls all three). Every
    // helper-side diagnostic — bind failure, a display it could not shield, the
    // achieved count — goes to stderr, and nulling it made macrdp structurally
    // blind to exactly the failures that leave the desktop visible. Inheriting
    // lands them in macrdp.err.log under the LaunchAgent.
    cmd.stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
        theirs,
    )))
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::inherit());
    let child = cmd
        .spawn()
        .with_context(|| format!("spawning the shield helper {}", path.display()))?;
    shield::set_stream(ours);
    info!(
        shield_pid = child.id(),
        helper = %path.display(),
        "shield helper spawned"
    );
    Ok(child)
}

/// Spawn the app-switcher HUD helper, with one end of a socket pair as its
/// stdin (its only channel; switcher_hud.rs keeps the other end) and our pid
/// (so it self-exits if we die). Returns the child handle to hold for our lifetime.
#[cfg(target_os = "macos")]
fn spawn_hud_helper() -> Option<std::process::Child> {
    let Some(path) = locate_hud_helper() else {
        warn!(
            "--app-switcher-hud set but the macrdphud helper was not found \
             (set MACRDP_HUD_HELPER, or build it: gui/make-hud-helper.sh); \
             the switcher works, just without the on-screen HUD"
        );
        return None;
    };
    let (ours, theirs) = match std::os::unix::net::UnixStream::pair() {
        Ok(pair) => pair,
        Err(e) => {
            warn!("could not create the app-switcher HUD helper's socket pair: {e}");
            return None;
        }
    };
    let mut cmd = std::process::Command::new(&path);
    cmd.env("MACRDP_HUD_PARENT", std::process::id().to_string());
    cmd.stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(
        theirs,
    )))
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(child) => {
            switcher_hud::set_stream(ours);
            info!(hud_pid = child.id(), helper = %path.display(), "app-switcher HUD helper spawned");
            Some(child)
        }
        Err(e) => {
            warn!(
                "could not spawn app-switcher HUD helper {}: {e}",
                path.display()
            );
            None
        }
    }
}

/// Largest password file `--password-file` accepts.
const MAX_PASSWORD_FILE_BYTES: usize = 4096;

/// Read the password from `--password-file`. The file must belong to the
/// user that runs macrdp and must give no access to group or others (mode
/// 0600 or 0400), as ssh requires for private keys, and on macOS must have no
/// access control list; otherwise it is refused.
/// Trailing line endings (`\n`, `\r\n`, `\r`, any number) and a UTF-8
/// byte-order mark at the start are stripped, as editors add them; an empty
/// password is an error.
/// The bytes are read into one buffer of a fixed size that is never
/// reallocated, so no unzeroized copy of the password is left on the heap.
fn read_password_file(path: &Path) -> Result<Zeroizing<String>> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    // O_NONBLOCK: opening a FIFO without a writer would otherwise block
    // startup with no log line; it is refused below as not a regular file.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("opening password file {}", path.display()))?;
    // Check the opened file, not the path, so a swap between check and read
    // cannot pass a different file.
    let meta = file
        .metadata()
        .with_context(|| format!("reading metadata of password file {}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(anyhow!(
            "password file {} is not a regular file",
            path.display()
        ));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    check_password_file_access(meta.mode(), meta.uid(), euid)
        .with_context(|| format!("password file {}", path.display()))?;
    // A macOS ACL can grant access that the mode bits do not show, for
    // example one inherited from the parent folder.
    #[cfg(target_os = "macos")]
    if has_extended_acl(&file).with_context(|| format!("password file {}", path.display()))? {
        return Err(anyhow!(
            "password file {} has an access control list; remove it with `chmod -N {}`",
            path.display(),
            path.display()
        ));
    }

    let mut buf = Zeroizing::new(vec![0u8; MAX_PASSWORD_FILE_BYTES + 1]);
    let mut len = 0;
    loop {
        let n = file
            .read(&mut buf[len..])
            .with_context(|| format!("reading password file {}", path.display()))?;
        if n == 0 {
            break;
        }
        len += n;
        if len == buf.len() {
            return Err(anyhow!(
                "password file {} is larger than {MAX_PASSWORD_FILE_BYTES} bytes",
                path.display()
            ));
        }
    }
    buf.truncate(len); // keeps the allocation
    let bytes = std::mem::take(&mut *buf);
    let mut s = match String::from_utf8(bytes) {
        Ok(s) => Zeroizing::new(s),
        Err(e) => {
            drop(Zeroizing::new(e.into_bytes()));
            return Err(anyhow!(
                "password file {} is not valid UTF-8",
                path.display()
            ));
        }
    };
    while s.ends_with(['\n', '\r']) {
        s.pop();
    }
    if s.starts_with('\u{feff}') {
        // In place: no copy of the password is made.
        s.remove(0);
    }
    if s.is_empty() {
        return Err(anyhow!("password file {} is empty", path.display()));
    }
    Ok(s)
}

/// Whether the open file has an extended access control list (any entry).
#[cfg(target_os = "macos")]
fn has_extended_acl(file: &fs::File) -> Result<bool> {
    use std::os::fd::AsRawFd;

    // <sys/acl.h>; the libc crate does not declare these.
    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
        fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
    }

    // SAFETY: the fd stays open while `file` is borrowed; a non-null result is
    // freed once below.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let err = std::io::Error::last_os_error();
        // ENOENT: no ACL. ENOTSUP: the file system has no ACLs.
        return match err.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTSUP) => Ok(false),
            _ => Err(err).context("reading its access control list"),
        };
    }
    // SAFETY: `acl` came from acl_get_fd_np and is not used after this.
    unsafe { acl_free(acl) };
    Ok(true)
}

/// The access rule for `--password-file`: owned by `euid` and no permission
/// bits for group or others.
fn check_password_file_access(mode: u32, owner: u32, euid: u32) -> Result<()> {
    if owner != euid {
        return Err(anyhow!(
            "is owned by uid {owner}, not by the user running macrdp (uid {euid})"
        ));
    }
    if mode & 0o077 != 0 {
        return Err(anyhow!(
            "has mode {:04o}; group and others must have no access (chmod 600)",
            mode & 0o7777
        ));
    }
    Ok(())
}

/// Shell out to `security find-generic-password -s macrdp -a <user> -w`,
/// which prints the password on stdout. The Keychain entry has to be
/// created out-of-band; this never prompts the user interactively.
fn read_password_from_keychain(username: &str) -> Result<Zeroizing<String>> {
    let out = std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            "macrdp",
            "-a",
            username,
            "-w",
        ])
        .output()
        .context("invoke security(1)")?;
    if !out.status.success() {
        return Err(anyhow!(
            "keychain entry not found (run: security add-generic-password -s macrdp -a {username} -w)"
        ));
    }
    // Wrap as soon as we touch the bytes so the underlying allocation is
    // zeroed when this scope drops. `security` appends a single \n.
    let mut s = Zeroizing::new(
        String::from_utf8(out.stdout).map_err(|_| anyhow!("keychain returned non-UTF8 bytes"))?,
    );
    if s.ends_with('\n') {
        s.pop();
    }
    if s.is_empty() {
        return Err(anyhow!("keychain entry for macrdp is empty"));
    }
    Ok(s)
}

fn default_cert_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/macrdp"))
}

fn load_pem_cert_and_key(
    cert_path: &Path,
    key_path: &Path,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let cert_file =
        fs::File::open(cert_path).with_context(|| format!("open cert {}", cert_path.display()))?;
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut BufReader::new(cert_file))
        .collect::<std::io::Result<_>>()
        .with_context(|| format!("parse cert {}", cert_path.display()))?;
    if certs.is_empty() {
        return Err(anyhow!("no certificates in {}", cert_path.display()));
    }

    let key_meta =
        fs::metadata(key_path).with_context(|| format!("stat key {}", key_path.display()))?;
    let mode = key_meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(anyhow!(
            "private key {} is group/world-accessible (mode {:o}); refusing to use it. \
             Fix with: chmod 600 {}",
            key_path.display(),
            mode,
            key_path.display(),
        ));
    }

    let key_file =
        fs::File::open(key_path).with_context(|| format!("open key {}", key_path.display()))?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_file))
        .with_context(|| format!("parse key {}", key_path.display()))?
        .ok_or_else(|| anyhow!("no private key in {}", key_path.display()))?;

    Ok((certs, key))
}

/// What a generated self-signed certificate names (#310): the Mac's host
/// name as the common name, and as subject alternative names that name with
/// and without `.local`, `localhost`, the loopback addresses and `ips` (the
/// Mac's other addresses when the certificate is made; one that changes
/// later just stops matching). Self-signed, it can't be validated, but a
/// client that checks or pins names now has the host's to check.
fn cert_names(
    hostname: Option<&str>,
    ips: &[std::net::IpAddr],
) -> (String, Vec<String>, Vec<std::net::IpAddr>) {
    let host = hostname.map(str::trim).filter(|h| !h.is_empty());
    let mut dns: Vec<String> = Vec::new();
    let mut push = |name: String| {
        if !dns.iter().any(|d| d.eq_ignore_ascii_case(&name)) {
            dns.push(name);
        }
    };
    if let Some(h) = host {
        push(h.to_string());
        match h.strip_suffix(".local") {
            Some(short) if !short.is_empty() => push(short.to_string()),
            _ if !h.contains('.') => push(format!("{h}.local")),
            _ => {}
        }
    }
    push("localhost".to_string());
    let mut addrs = vec![
        std::net::IpAddr::from(std::net::Ipv4Addr::LOCALHOST),
        std::net::IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
    ];
    for ip in ips {
        let usable = match ip {
            std::net::IpAddr::V4(v4) => {
                !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified()
            }
            std::net::IpAddr::V6(v6) => {
                !v6.is_loopback() && !v6.is_unspecified() && (v6.segments()[0] & 0xffc0) != 0xfe80
            }
        };
        if usable && !addrs.contains(ip) {
            addrs.push(*ip);
        }
    }
    (host.unwrap_or("localhost").to_string(), dns, addrs)
}

/// How long a generated self-signed certificate is valid. When it expires,
/// macrdp makes a new one on the next start (see `make_tls_acceptor`).
const SELF_SIGNED_VALIDITY_DAYS: i64 = 3650;

/// This Mac's host name, if the system will say.
fn host_name() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer and its length are valid; gethostname writes at most
    // that many bytes.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec()).ok()
}

/// This Mac's interface addresses (an empty list if the query fails).
fn interface_addrs() -> Vec<std::net::IpAddr> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free with freeifaddrs;
    // each entry's ifa_addr is null or points at a sockaddr of the family it
    // names.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let addr = (*cur).ifa_addr;
            if !addr.is_null() {
                match i32::from((*addr).sa_family) {
                    libc::AF_INET => {
                        let sin = &*(addr as *const libc::sockaddr_in);
                        out.push(std::net::IpAddr::from(
                            u32::from_be(sin.sin_addr.s_addr).to_be_bytes(),
                        ));
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(addr as *const libc::sockaddr_in6);
                        out.push(std::net::IpAddr::from(sin6.sin6_addr.s6_addr));
                    }
                    _ => {}
                }
            }
            cur = (*cur).ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

/// A self-signed certificate naming this Mac (see [`cert_names`]), valid for
/// [`SELF_SIGNED_VALIDITY_DAYS`].
fn generate_host_cert() -> Result<CertifiedKey> {
    let (common_name, dns, ips) = cert_names(host_name().as_deref(), &interface_addrs());
    let mut params = rcgen::CertificateParams::new(dns)?;
    params
        .subject_alt_names
        .extend(ips.into_iter().map(rcgen::SanType::IpAddress));
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, common_name);
    let now = time::OffsetDateTime::now_utc();
    // A day back, for a client whose clock is a little behind.
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(SELF_SIGNED_VALIDITY_DAYS);
    let key_pair = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key_pair)?;
    Ok(CertifiedKey { cert, key_pair })
}

/// Whether the persisted self-signed certificate at `cert_path` has expired
/// (false if it can't be read: loading it reports that).
fn self_signed_expired(cert_path: &Path) -> bool {
    let Ok(pem) = fs::read(cert_path) else {
        return false;
    };
    let Some(Ok(der)) = rustls_pemfile::certs(&mut BufReader::new(pem.as_slice())).next() else {
        return false;
    };
    let Ok(parsed) = Certificate::from_der(der.as_ref()) else {
        return false;
    };
    let not_after = parsed.tbs_certificate.validity.not_after.to_system_time();
    classify_expiry(not_after, std::time::SystemTime::now(), 0) == CertExpiry::Expired
}

fn generate_and_persist(
    cert_dir: &Path,
    cert_path: &Path,
    key_path: &Path,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    fs::create_dir_all(cert_dir)
        .with_context(|| format!("create cert dir {}", cert_dir.display()))?;

    let CertifiedKey { cert, key_pair } =
        generate_host_cert().context("generate self-signed cert")?;

    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();

    fs::write(cert_path, &cert_pem)
        .with_context(|| format!("write cert {}", cert_path.display()))?;

    // Create key with 0600 from the start — never let it briefly exist 0644.
    {
        use std::io::Write as _;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(key_path)
            .with_context(|| format!("create key {}", key_path.display()))?;
        f.write_all(key_pem.as_bytes())
            .with_context(|| format!("write key {}", key_path.display()))?;
    }
    // If the file pre-existed with looser perms, OpenOptions::mode is a no-op
    // on truncate — re-assert 0600 explicitly.
    fs::set_permissions(key_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod key {}", key_path.display()))?;

    let cert_der = CertificateDer::from(cert.der().to_vec());
    let key_der = PrivateKeyDer::try_from(key_pair.serialize_der())
        .map_err(|e| anyhow!("convert key DER: {e}"))?;
    Ok((vec![cert_der], key_der))
}

/// The TLS material derived from the persisted cert/key, shared across the TCP
/// connection and the UDP multitransport flows.
struct TlsMaterial {
    /// rustls acceptor for the main TCP RDP connection.
    acceptor: TlsAcceptor,
    /// Raw `subjectPublicKey` BIT STRING for CredSSP channel binding.
    spki_der: Vec<u8>,
    /// rustls config reused to secure the reliable (`UdpFecR`) UDP flow.
    config: Arc<ServerConfig>,
    /// Cert DER, for building the lossy (`UdpFecL`) flow's DTLS context (Phase 2).
    cert_der: Vec<u8>,
    /// Private-key DER, same purpose as `cert_der`.
    key_der: Vec<u8>,
}

/// `--virtual-display-hidpi` values (the bare flag means `on`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum VdHidpiArg {
    /// Always HiDPI.
    On,
    /// HiDPI only for a client that announces a 2× desktop scale factor.
    Auto,
}

/// Expiry classification for an operator-supplied cert. Pure (testable) split
/// from the logging in [`warn_if_expiring`].
#[derive(Debug, PartialEq, Eq)]
enum CertExpiry {
    Expired,
    /// Within the warn window; carries days remaining.
    Soon(u64),
    Ok,
}

fn classify_expiry(
    not_after: std::time::SystemTime,
    now: std::time::SystemTime,
    warn_days: u64,
) -> CertExpiry {
    match not_after.duration_since(now) {
        Err(_) => CertExpiry::Expired,
        Ok(remaining) => {
            let days = remaining.as_secs() / 86_400;
            if days <= warn_days {
                CertExpiry::Soon(days)
            } else {
                CertExpiry::Ok
            }
        }
    }
}

/// Warn (never refuse) if an operator's leaf cert is expired or near expiry.
/// Refusing would risk locking an operator out of their own box over a stale
/// cert; a loud warning is the right call. Best-effort: a parse failure is
/// silently skipped (the cert already loaded into rustls, so it's structurally
/// fine; only the validity read is advisory).
fn warn_if_expiring(certs: &[CertificateDer<'static>]) {
    let Some(leaf) = certs.first() else { return };
    let Ok(parsed) = Certificate::from_der(leaf.as_ref()) else {
        return;
    };
    let not_after = parsed.tbs_certificate.validity.not_after.to_system_time();
    match classify_expiry(not_after, std::time::SystemTime::now(), 14) {
        CertExpiry::Expired => warn!(
            "operator TLS certificate has EXPIRED — clients will reject it; renew it and restart macrdp"
        ),
        CertExpiry::Soon(days) => warn!(
            days_left = days,
            "operator TLS certificate expires soon — renew before it lapses"
        ),
        CertExpiry::Ok => {}
    }
}

/// Build the TLS material. With `cert`/`key` set (operator-supplied), load
/// exactly those files — a missing/unreadable/bad-permission file is a hard
/// error, NEVER a silent self-signed fallback. With neither set, use the
/// self-signed default in `cert_dir` (load if present, else generate+persist).
/// Callers must validate the both-or-neither invariant first.
fn make_tls_acceptor(
    cert_dir: &Path,
    cert: Option<&Path>,
    key: Option<&Path>,
) -> Result<TlsMaterial> {
    let (certs, key) = match (cert, key) {
        (Some(c), Some(k)) => {
            info!(cert = %c.display(), key = %k.display(), "loading operator-supplied TLS cert");
            let loaded = load_pem_cert_and_key(c, k)?;
            warn_if_expiring(&loaded.0);
            loaded
        }
        (None, None) => {
            let cert_path = cert_dir.join("cert.pem");
            let key_path = cert_dir.join("key.pem");
            if cert_path.exists() && key_path.exists() && self_signed_expired(&cert_path) {
                // Clients would show it as expired; a new one costs them one
                // more "trust this certificate?" prompt.
                warn!(dir = %cert_dir.display(), "the self-signed TLS cert has expired; generating a new one");
                generate_and_persist(cert_dir, &cert_path, &key_path)?
            } else if cert_path.exists() && key_path.exists() {
                info!(dir = %cert_dir.display(), "loading persisted TLS cert");
                load_pem_cert_and_key(&cert_path, &key_path)?
            } else {
                info!(dir = %cert_dir.display(), "generating new self-signed TLS cert");
                generate_and_persist(cert_dir, &cert_path, &key_path)?
            }
        }
        _ => anyhow::bail!("--cert and --key must be supplied together (or neither)"),
    };

    // CredSSP's public-key channel-binding hashes the raw `subjectPublicKey`
    // BIT STRING contents from the X.509 cert — i.e. the DER-encoded
    // RSAPublicKey itself, NOT the full SubjectPublicKeyInfo wrapper. See
    // sspi's `raw_peer_public_key()`. Re-deriving from a keypair, or
    // passing the SPKI sequence, both produce different bytes and the
    // server/client hashes disagree.
    let cert_der_bytes = certs
        .first()
        .ok_or_else(|| anyhow!("empty cert chain"))?
        .as_ref();
    let parsed = Certificate::from_der(cert_der_bytes).context("parse cert DER for SPKI")?;
    let spki_der = parsed
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .raw_bytes()
        .to_vec();

    // Capture the cert + key DER before they're moved into the rustls config —
    // the lossy UDP flow's DTLS server (Phase 2) is built from the same bytes.
    let cert_der = cert_der_bytes.to_vec();
    let key_der = key.secret_der().to_vec();

    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("build rustls ServerConfig")?;
    // Honor SSLKEYLOGFILE (Wireshark TLS decryption) for protocol debugging.
    // KeyLogFile is a no-op unless the env var is set. Covers the TCP RDP
    // connection AND the reliable-UDP multitransport flow (same config); the
    // lossy flow's DTLS (boring) is not covered.
    config.key_log = Arc::new(rustls::KeyLogFile::new());
    if std::env::var_os("SSLKEYLOGFILE").is_some() {
        warn!(
            "SSLKEYLOGFILE is set — TLS session keys are being written to that file for \
             debugging; unset it outside of protocol-capture sessions"
        );
    }
    let config = Arc::new(config);
    // The same cert/config also secures the auxiliary UDP multitransport (MS-RDPEMT
    // over TLS for the reliable flow; DTLS for the lossy flow) — the client trusts
    // it via the main connection's TOFU. Returned so the UDP listener can reuse it
    // without re-loading the cert.
    Ok(TlsMaterial {
        acceptor: TlsAcceptor::from(Arc::clone(&config)),
        spki_der,
        config,
        cert_der,
        key_der,
    })
}

/// Spawn the session-transition watcher used by `--detach-primary`
/// and `--capture-primary`. On the 0→≥1 client transition (after a
/// short debounce that absorbs mstsc's cert-trust flap) it calls
/// `install(vd_id)` and stows the returned guard in `slot`; on
/// ≥1→0 it takes the guard back out and drops it (which is what
/// runs the actual re-enable / release). Edge-triggered: changes
/// between two non-zero counts are no-ops.
/// cfg-safe wrapper around the macOS-only window-gather so the cross-platform
/// overlay watcher compiles on Linux CI. Returns the number of windows moved.
#[cfg(target_os = "macos")]
fn restore_gather_windows(display_id: u32) -> usize {
    input::gather_windows_onto_display(display_id)
}
#[cfg(not(target_os = "macos"))]
fn restore_gather_windows(_display_id: u32) -> usize {
    0
}

/// Extra safety buffer on top of the overlay watcher's `REACTIVATION_GRACE`
/// before `--lock-on-disconnect` actually locks the screen. Default chosen to
/// clear the documented blank-recovery worst case (~12-15s drop-then-ARC-
/// reconnect cycle, see docs/known-quirks.md) with real margin — a false-
/// positive lock mid a legitimate self-heal is a worse outcome than staying
/// unlocked a bit longer than strictly necessary after a genuine disconnect.
/// Tunable via MACRDP_LOCK_ON_DISCONNECT_DELAY_MS / config
/// LOCK_ON_DISCONNECT_DELAY_MS.
const LOCK_ON_DISCONNECT_DELAY_DEFAULT_MS: u64 = 22_500; // + 2.5s grace ≈ 25s total

fn parse_lock_on_disconnect_delay_ms(env_override: Option<&str>) -> u64 {
    env_override
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(LOCK_ON_DISCONNECT_DELAY_DEFAULT_MS)
}

fn lock_on_disconnect_delay_ms() -> u64 {
    parse_lock_on_disconnect_delay_ms(
        std::env::var("MACRDP_LOCK_ON_DISCONNECT_DELAY_MS")
            .ok()
            .as_deref(),
    )
}

/// Lock the local macOS session by launching `ScreenSaverEngine.app`
/// (no special TCC/entitlement needed beyond what `open` itself needs).
/// **Note the older `CGSession -suspend` menu-extra trick documented widely
/// online does NOT work here** — as of macOS 26 the `Menu Extras/User.menu`
/// bundle that historically shipped `CGSession` no longer exists (confirmed
/// live: only `AirPort.menu`/`VPN.menu`/etc. remain under `Menu Extras/`).
/// `open -a ScreenSaverEngine` engages the screensaver, which macOS then
/// treats as an actual password-required lock **only if the account has
/// "require password" set to Immediately** (`sysadminctl -screenLock
/// status`) — macrdp does not check or change that setting (changing
/// security settings is out of scope), so this is a best-effort action: on
/// an account configured with a delayed password requirement, this merely
/// starts the screensaver rather than truly locking. Returns whether the
/// launch command itself succeeded (best-effort — we can't independently
/// confirm the screen actually locked, only that `open` didn't fail).
#[cfg(target_os = "macos")]
fn lock_session() -> bool {
    const SCREEN_SAVER_ENGINE: &str = "/System/Library/CoreServices/ScreenSaverEngine.app";
    if !std::path::Path::new(SCREEN_SAVER_ENGINE).exists() {
        tracing::warn!(
            path = SCREEN_SAVER_ENGINE,
            "lock-on-disconnect: ScreenSaverEngine not found — cannot lock the screen"
        );
        return false;
    }
    match std::process::Command::new("/usr/bin/open")
        .arg(SCREEN_SAVER_ENGINE)
        .status()
    {
        Ok(status) if status.success() => true,
        Ok(status) => {
            tracing::warn!(
                ?status,
                "lock-on-disconnect: open ScreenSaverEngine.app exited non-zero"
            );
            false
        }
        Err(e) => {
            tracing::warn!("lock-on-disconnect: failed to launch ScreenSaverEngine.app: {e}");
            false
        }
    }
}
#[cfg(not(target_os = "macos"))]
fn lock_session() -> bool {
    false
}

/// Best-effort check of whether this account's "require password after
/// sleep or screen saver begins" delay is set to Immediately —
/// `--lock-on-disconnect`'s `open ScreenSaverEngine.app` is only a true,
/// password-required lock under that setting; otherwise it just starts the
/// screen saver, so the flag's name would silently overpromise. Returns
/// `None` when the check itself couldn't be run (parse the output loosely
/// rather than fail the whole startup over a diagnostic). macrdp
/// deliberately does not check or change this setting on its own — see
/// docs/known-quirks.md.
#[cfg(target_os = "macos")]
fn screen_lock_delay_is_immediate() -> Option<bool> {
    let output = std::process::Command::new("/usr/sbin/sysadminctl")
        .args(["-screenLock", "status"])
        .output()
        .ok()?;
    // sysadminctl logs its answer to stderr via NSLog, e.g. "screenLock
    // delay is immediate" or "screenLock delay is N seconds" — match
    // loosely rather than parse a brittle exact format.
    let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase()
        + &String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if !output.status.success() || text.trim().is_empty() {
        return None;
    }
    Some(text.contains("immediate"))
}
#[cfg(not(target_os = "macos"))]
fn screen_lock_delay_is_immediate() -> Option<bool> {
    None
}

/// Bumped on every disconnect edge that arms a `--lock-on-disconnect` lock, so
/// a pending lock from an earlier disconnect stands down in favour of the
/// latest one (which is timed from its own edge).
static LOCK_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Total Return-keypress SUBMISSIONS sent while trying to auto-unlock the
/// CURRENT lock cycle — reset to 0 the moment the screen is observed
/// unlocked (a fresh lock cycle starts with a fresh budget) and on a
/// successful unlock. This tracks actual submissions, NOT calls to
/// [`attempt_auto_unlock`]: a single call's internal Return-retry loop
/// draws from this same shared pool as every other call for this lock and
/// stops the instant the pool is empty, rather than each call getting its
/// own private allowance of retries. That distinction is load-bearing — see
/// [`AUTO_UNLOCK_MAX_SUBMISSIONS`].
static AUTO_UNLOCK_SUBMISSIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Set while an auto-unlock attempt runs. Each reconnect starts an attempt on
/// its own thread, so two reconnects close together would otherwise type over
/// each other: both submissions wrong, and the budget spent.
static AUTO_UNLOCK_IN_FLIGHT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Holds a flag such as [`AUTO_UNLOCK_IN_FLIGHT`] for one attempt, and clears it
/// when dropped (on every return path).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct InFlight<'a>(&'a std::sync::atomic::AtomicBool);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl<'a> InFlight<'a> {
    /// `None` when an attempt already holds the flag.
    fn take(flag: &'a std::sync::atomic::AtomicBool) -> Option<Self> {
        use std::sync::atomic::Ordering::SeqCst;
        flag.compare_exchange(false, true, SeqCst, SeqCst)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Whether auto-unlock may send its next key: only while the screen is still
/// confirmed locked. If someone unlocks the Mac at the keyboard mid-attempt,
/// or the lock can't be read, the rest of the Backspaces, the password and
/// Return would land in whatever app is in front.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn may_keep_typing(locked: Option<bool>) -> bool {
    locked == Some(true)
}
/// Whether the "gave up" alert has already fired for the current lock cycle
/// (reset alongside [`AUTO_UNLOCK_SUBMISSIONS`]) — so a client that keeps
/// reconnecting after the budget is spent gets one loud alert, not one per
/// reconnect.
static AUTO_UNLOCK_GAVE_UP: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Every Return pressed while the correct password sits in a secure field is
/// potentially scored by macOS's PAM/OpenDirectory throttle as a real
/// authentication attempt — indistinguishable, from the outside, from "the
/// field wasn't focused yet and ignored it" (both leave the screen locked).
/// Capped at 2: a failure here is far more likely a wake/timing mechanical
/// issue than a wrong password (the password is the same one PAM already
/// validated at startup and every connecting RDP client has proven
/// knowledge of via CredSSP), so one retry is worth allowing — but macOS's
/// PAM throttle gives only 3 free attempts before an escalating delay, so 2
/// stays inside that margin rather than risking real lockout escalation
/// from a stuck bug. **This must cap actual submissions, not calls** — an
/// earlier version capped calls to [`attempt_auto_unlock`] while each call
/// internally retried Return up to 3 times, so two calls could submit up to
/// 6 times against a comment promising fewer than 3.
const AUTO_UNLOCK_MAX_SUBMISSIONS: u32 = 2;
// Compile-time guarantee that the cap above never regresses past macOS's
// 3-free-attempts PAM/OpenDirectory throttle margin.
const _: () = assert!(AUTO_UNLOCK_MAX_SUBMISSIONS < 3);

/// Try to reserve one submission from a budget of `max`, tracked by
/// `counter`. Returns `true` if the caller may proceed (and the reservation
/// is already recorded), `false` if `max` submissions are already spent.
/// Pure and independent of which atomic is passed in, so it's unit-testable
/// without touching the real shared [`AUTO_UNLOCK_SUBMISSIONS`] counter.
fn try_reserve_submission(counter: &std::sync::atomic::AtomicU32, max: u32) -> bool {
    counter
        .fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |n| (n < max).then_some(n + 1),
        )
        .is_ok()
}

/// Outcome of one [`attempt_auto_unlock`] call.
enum AutoUnlockOutcome {
    /// The screen wasn't locked (or, on non-macOS, locking doesn't apply
    /// here) — nothing was attempted, and the per-lock budget/alert state
    /// was reset since a lock cycle boundary was just observed.
    NotLocked,
    /// A password was submitted and the screen is now unlocked.
    Unlocked,
    /// Nothing was typed because doing so wasn't safe right now (the lock
    /// state couldn't be determined, Caps Lock is on, the active layout
    /// can't produce every character, or the layout couldn't be read) —
    /// no submission was spent, so the next reconnect simply tries again.
    SkippedUnsafe,
    /// The shared submission budget for this lock is exhausted (by this
    /// call, or an earlier one) — no further Return presses will be sent
    /// until the lock cycle resets (screen observed unlocked) or macrdp
    /// restarts.
    BudgetExhausted,
    /// Typing stopped partway because the screen was no longer confirmed
    /// locked (someone unlocked it at the Mac, or its state couldn't be
    /// read), or another attempt was already running.
    StoppedTyping,
}

/// Best-effort, loud alert that auto-unlock has given up for this lock —
/// deliberately NOT just a log line, since this is exactly the moment the
/// user needs to know they may have to unlock manually. Layered the way
/// this project already handles unreliable notification delivery for the
/// self-signed build (see `file_promise.rs`'s afplay + best-effort osascript
/// combo): a system alert SOUND is the reliable channel here, a notification
/// banner is attempted best-effort on top of it.
#[cfg(target_os = "macos")]
fn alert_auto_unlock_gave_up() {
    let _ = std::process::Command::new("/usr/bin/afplay")
        .arg("/System/Library/Sounds/Basso.aiff")
        .status();
    let _ = std::process::Command::new("/usr/bin/osascript")
        // Keep localized text out of the AppleScript source.
        .args([
            "-e",
            r#"on run argv
display notification (item 1 of argv) with title "macrdp" sound name "Basso"
end run"#,
            "--",
        ])
        .arg(ui_language::unlock_alert())
        .status();
}
#[cfg(not(target_os = "macos"))]
fn alert_auto_unlock_gave_up() {}

/// The lock state auto-unlock may act on: the screen's, but only while
/// macrdp's session is confirmed to be the one on it. Auto-unlock types as
/// hardware, which reaches the session on the screen; with fast user switching
/// that can be another account, which would get the password
/// (GHSA-fqq4-j52r-g448). Anything else is `None`, which stops the typing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn lock_state_for_typing(
    session_on_console: Option<bool>,
    screen_is_locked: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    if session_on_console == Some(true) {
        screen_is_locked()
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn auto_unlock_lock_state() -> Option<bool> {
    lock_state_for_typing(
        virtual_display::session_on_console(),
        virtual_display::screen_is_locked,
    )
}

/// Attempt to unlock the local session by typing `password` into the
/// screensaver lock screen, if (and only if) it's currently locked
/// ([`virtual_display::screen_is_locked`]). Types it as REAL per-character
/// keycode events (see below) followed by Return. This is the same class of
/// mechanism Apple's own Screen Sharing/VNC and Apple Remote Desktop use to
/// unlock a screensaver-locked Mac remotely — see docs/known-quirks.md for
/// the SecureEventInput research behind why synthetic input is accepted here
/// at all. Returns `true` if nothing needed to be done or the unlock
/// succeeded; `false` if it was locked and is still locked afterward.
///
/// **Three failed live iterations are baked into the current shape — read
/// before changing any of it (full write-up in docs/known-quirks.md):**
/// 1. Leading with a synthetic Return as a "wake gesture" before typing
///    submitted an EMPTY password (field visibly shook) and left the real
///    password landing in a still-settling field. Never reintroduce a
///    keypress before the password.
/// 2. Filling the field with one bulk `set_string_from_utf16_unchecked`
///    event then posting Return did nothing — retried Returns and longer
///    settle delays did not help either, because…
/// 3. …the bulk fill leaves the field INERT: the text is displayed but the
///    field's own text-change bookkeeping never fires, so it ignores every
///    subsequent Return — **including a REAL Return typed on the physical
///    keyboard**, until a character was manually added and deleted. That
///    observation is what ruled out timing entirely and forced the current
///    approach: only genuine per-character keycode events (what a physical
///    keyboard sends, and what the original successful manual test used)
///    make the field accept a submit.
#[cfg(target_os = "macos")]
fn attempt_auto_unlock(password: &str) -> AutoUnlockOutcome {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, CGEventType};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    // `CGEventSourceFlagsState` isn't wrapped by the `core-graphics` crate,
    // so declare it directly — same pattern the project already uses for
    // small FFI surfaces (see input.rs's ApplicationServices AX block).
    // `CGEventSourceStateID`/`CGEventFlags` are both `#[repr(C)]`/bitflags
    // types the crate itself passes across this exact boundary (see
    // `CGEventSourceCreate`/`CGEventGetFlags`), so they're safe to reuse
    // here as the parameter/return types.
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceFlagsState(state_id: CGEventSourceStateID) -> CGEventFlags;
    }

    // macOS virtual keycode for Return (matches the constant already named
    // in the keyboard-layout translation notes in known-quirks.md).
    const VK_RETURN: u16 = 0x24;

    let Some(_in_flight) = InFlight::take(&AUTO_UNLOCK_IN_FLIGHT) else {
        tracing::info!("auto-unlock: an attempt is already running; not starting another");
        return AutoUnlockOutcome::StoppedTyping;
    };
    match auto_unlock_lock_state() {
        Some(true) => {}
        Some(false) => {
            // CONFIRMED not locked — a lock-cycle boundary. Clear the shared
            // submission/alert state so the NEXT lock starts with a full
            // budget rather than inheriting whatever a previous, unrelated
            // lock spent.
            use std::sync::atomic::Ordering as AtomicOrdering;
            AUTO_UNLOCK_SUBMISSIONS.store(0, AtomicOrdering::SeqCst);
            AUTO_UNLOCK_GAVE_UP.store(false, AtomicOrdering::SeqCst);
            return AutoUnlockOutcome::NotLocked;
        }
        None => {
            // The lookup itself failed — genuinely unknown, NOT "not
            // locked." Must not reset the budget here: a flaky lookup
            // resetting it on every failure would defeat the cap
            // AUTO_UNLOCK_MAX_SUBMISSIONS exists to enforce. Skip this
            // attempt (safe direction); the next reconnect tries again.
            warn!(
                "auto-unlock: this session isn't confirmed on the Mac's screen, or \
                 could not determine whether it is locked — skipping this attempt"
            );
            return AutoUnlockOutcome::SkippedUnsafe;
        }
    }
    // The submission budget is shared across every call for this lock (see
    // AUTO_UNLOCK_SUBMISSIONS's docs) — if an earlier call already spent it,
    // don't even wake/type; there is nothing left to safely submit with.
    if AUTO_UNLOCK_SUBMISSIONS.load(std::sync::atomic::Ordering::SeqCst)
        >= AUTO_UNLOCK_MAX_SUBMISSIONS
    {
        return AutoUnlockOutcome::BudgetExhausted;
    }
    // Caps Lock inverts letter case; `reverse_map` below always resolves
    // assuming Caps is OFF, and whether a posted synthetic CGEvent honors or
    // ignores the Mac's hardware Caps Lock state is unconfirmed (flagged in
    // review; verifying it needs the live rig). Rather than gamble on which
    // way that resolves and possibly submit an inverted-case password, skip
    // the attempt entirely while Caps Lock is on — this check runs before
    // anything is typed, so no submission budget is spent, and the next
    // reconnect tries again for free once Caps Lock is off.
    let caps_lock_on = unsafe { CGEventSourceFlagsState(CGEventSourceStateID::HIDSystemState) }
        .contains(CGEventFlags::CGEventFlagAlphaShift);
    if caps_lock_on {
        warn!(
            "auto-unlock: Caps Lock is on — skipping the attempt rather than \
             risking an inverted-case password"
        );
        return AutoUnlockOutcome::SkippedUnsafe;
    }
    let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
        warn!("auto-unlock: CGEventSource::new failed");
        return AutoUnlockOutcome::SkippedUnsafe;
    };
    // Modifier state has to be posted on both sources — see `post_flags` below.
    let Ok(source_hid) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        warn!("auto-unlock: CGEventSource::new (HID) failed");
        return AutoUnlockOutcome::SkippedUnsafe;
    };

    // Resolve EVERY character to a real keystroke before typing anything —
    // if any character can't be produced on this Mac's active layout, bail
    // without typing rather than submit a partial/wrong password (which
    // would shake the field and burn one of macOS's 3 free PAM attempts).
    let Some(mut layout) = keyboard_layout::KeyboardLayout::current() else {
        warn!("auto-unlock: could not read the Mac's active keyboard layout — skipping");
        return AutoUnlockOutcome::SkippedUnsafe;
    };
    let map = layout.reverse_map();
    let mut plan: Vec<(u16, bool, bool)> = Vec::with_capacity(password.len());
    for ch in password.chars() {
        let Some(&keystroke) = map.get(&ch) else {
            // Deliberately does NOT log the character — it's password material.
            warn!(
                "auto-unlock: a password character has no keystroke on the Mac's \
                 active keyboard layout — skipping the attempt rather than \
                 submitting an incomplete password"
            );
            return AutoUnlockOutcome::SkippedUnsafe;
        };
        plan.push(keystroke);
    }

    // Wake/focus the field BEFORE typing. LIVE-TESTED 2026-08-28 (round 5):
    // with per-character typing the field finally accepted a submit, but the
    // password arrived one character SHORT (8 of 9) — the first keystroke is
    // consumed waking/focusing the lock screen instead of entering text.
    // Round 1's mistake was using RETURN as that wake (it submitted an empty
    // password); a bare SHIFT tap cannot insert text and cannot submit, so
    // it wakes the field harmlessly. Posted as FlagsChanged on both event
    // sources, as live-tested; the lock screen ignores the doubled tap that
    // `input.rs::post_flags_changed` now avoids for apps.
    const VK_SHIFT: u16 = 0x38;
    let post_flags = |flags: CGEventFlags| {
        for src in [&source, &source_hid] {
            if let Ok(ev) = CGEvent::new_keyboard_event(src.clone(), VK_SHIFT, true) {
                ev.set_flags(flags);
                ev.set_type(CGEventType::FlagsChanged);
                ev.post(CGEventTapLocation::HID);
            }
        }
    };
    post_flags(CGEventFlags::CGEventFlagShift);
    post_flags(CGEventFlags::empty());
    std::thread::sleep(std::time::Duration::from_millis(250));

    // Clear anything the wake (or a previous rejected attempt) may have left
    // behind, so a stray character can't corrupt the password we're about to
    // type. Backspace on an empty field is a harmless no-op, which is why
    // this is safe to do unconditionally.
    const VK_DELETE: u16 = 0x33;
    // Before every key below: stop the moment the screen isn't confirmed
    // locked any more (see `may_keep_typing`).
    let stopped = |stage: &str| {
        tracing::info!(
            stage,
            "auto-unlock: the screen is no longer confirmed locked; stopped typing"
        );
        AutoUnlockOutcome::StoppedTyping
    };
    for _ in 0..(plan.len() + 4).min(64) {
        if !may_keep_typing(auto_unlock_lock_state()) {
            return stopped("clearing the field");
        }
        if let Ok(down) = CGEvent::new_keyboard_event(source.clone(), VK_DELETE, true) {
            down.post(CGEventTapLocation::HID);
        }
        if let Ok(up) = CGEvent::new_keyboard_event(source.clone(), VK_DELETE, false) {
            up.post(CGEventTapLocation::HID);
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    std::thread::sleep(std::time::Duration::from_millis(150));

    // Type it as real per-character keycode events. LIVE-TESTED 2026-08-28:
    // a single bulk `set_string_from_utf16_unchecked` event fills the field
    // VISIBLY but leaves it inert — even a REAL Return on the physical
    // keyboard was then ignored, until a character was manually added and
    // deleted. So the field's text-change bookkeeping only fires for genuine
    // keystrokes; no amount of settle delay or Return-retry fixes a bulk
    // fill. Modifiers are held across runs via real FlagsChanged events (not
    // just per-event flags) so a shifted character can't come out unshifted
    // — same reasoning as `input.rs::post_flags_changed`.
    let mut shift_held = false;
    let mut option_held = false;
    let flags_for = |shift: bool, option: bool| {
        let mut f = CGEventFlags::empty();
        if shift {
            f |= CGEventFlags::CGEventFlagShift;
        }
        if option {
            f |= CGEventFlags::CGEventFlagAlternate;
        }
        f
    };
    for (vk, shift, option) in &plan {
        if !may_keep_typing(auto_unlock_lock_state()) {
            if shift_held || option_held {
                post_flags(CGEventFlags::empty());
            }
            return stopped("typing");
        }
        let (shift, option) = (*shift, *option);
        if shift != shift_held || option != option_held {
            post_flags(flags_for(shift, option));
            shift_held = shift;
            option_held = option;
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let flags = flags_for(shift, option);
        if let Ok(down) = CGEvent::new_keyboard_event(source.clone(), *vk, true) {
            down.set_flags(flags);
            down.post(CGEventTapLocation::HID);
        }
        if let Ok(up) = CGEvent::new_keyboard_event(source.clone(), *vk, false) {
            up.set_flags(flags);
            up.post(CGEventTapLocation::HID);
        }
        // Inter-key gap so the field processes each keystroke in order and
        // two identical adjacent characters aren't coalesced into one.
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if shift_held || option_held {
        post_flags(CGEventFlags::empty());
    }
    std::thread::sleep(std::time::Duration::from_millis(150));

    // LIVE-TESTED 2026-08-28 (round 2): a single Return here is flaky — one
    // connect unlocked cleanly, the next (same code, same settle) left the
    // password visibly typed-but-not-submitted again. So the "field not
    // ready yet" window isn't reliably cleared by any one fixed delay before
    // Return; retry the SUBMIT keypress itself instead of chasing a bigger
    // magic number. Deliberately does NOT retype the password (which is
    // already sitting correctly in the field per the observed symptom) —
    // just re-sends Return a few times with its own settle between
    // attempts, polling `screen_is_locked()` throughout so a successful
    // attempt (whichever one it is) resolves immediately rather than
    // waiting out the rest of the budget. Same backoff-retry shape already
    // used for exactly this class of "helper/field needs more time"
    // flakiness in ShieldedPrimary::install's SHOW_BACKOFF_MS loop.
    //
    // Each Return below is a genuine PAM submission from the OS's point of
    // view — the loop cannot tell "ignored" from "submitted and rejected"
    // apart, both leave the screen locked — so every iteration reserves one
    // unit from the SHARED per-lock budget before pressing anything, and
    // stops the moment that budget (spent by this call or an earlier one)
    // is empty, rather than always spending its own private allowance of
    // retries. That is what keeps the total across every call for this lock
    // under AUTO_UNLOCK_MAX_SUBMISSIONS.
    //
    // LIVE-TESTED 2026-09-25 on a Mac mini over ZeroTier: 400ms was too
    // tight a window for `screen_is_locked()` to observe a real, successful
    // unlock — 2 of 3 attempts spent their SECOND submission on a Return
    // that landed after the first had already unlocked the desktop (a
    // wasted/risky keypress into a live session), then reported a false
    // `BudgetExhausted` because neither poll caught the `Some(false)` flip
    // in time, even though the unlock had genuinely succeeded. Raised to
    // 3s per the live-verified fix suggestion so a slower link/lookup has
    // real room to register before the next Return is spent.
    const RETURN_ATTEMPT_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
    const UNLOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
    loop {
        match auto_unlock_lock_state() {
            Some(true) => {}
            // Unlocked since the last look: by the last Return after its poll
            // window, or by someone at the Mac. Either way, done.
            Some(false) => {
                use std::sync::atomic::Ordering as AtomicOrdering;
                AUTO_UNLOCK_SUBMISSIONS.store(0, AtomicOrdering::SeqCst);
                AUTO_UNLOCK_GAVE_UP.store(false, AtomicOrdering::SeqCst);
                return AutoUnlockOutcome::Unlocked;
            }
            None => return stopped("submitting"),
        }
        if !try_reserve_submission(&AUTO_UNLOCK_SUBMISSIONS, AUTO_UNLOCK_MAX_SUBMISSIONS) {
            tracing::debug!(
                "auto-unlock: submission budget exhausted — stopping without a \
                 further Return"
            );
            return AutoUnlockOutcome::BudgetExhausted;
        }
        if let Ok(down) = CGEvent::new_keyboard_event(source.clone(), VK_RETURN, true) {
            down.post(CGEventTapLocation::HID);
        }
        if let Ok(up) = CGEvent::new_keyboard_event(source.clone(), VK_RETURN, false) {
            up.post(CGEventTapLocation::HID);
        }
        let deadline = std::time::Instant::now() + RETURN_ATTEMPT_BUDGET;
        loop {
            // Only a CONFIRMED `Some(false)` counts as success. `None`
            // (lookup failed) must NOT be read as "unlocked" — that would
            // both falsely report success and reset the submission budget,
            // silently defeating the cap on a flaky lookup. Treat it the
            // same as "still locked": keep polling within this Return's
            // budget, then fall through to retry (which still costs a
            // real reserved submission, so this can't loop forever).
            if auto_unlock_lock_state() == Some(false) {
                use std::sync::atomic::Ordering as AtomicOrdering;
                AUTO_UNLOCK_SUBMISSIONS.store(0, AtomicOrdering::SeqCst);
                AUTO_UNLOCK_GAVE_UP.store(false, AtomicOrdering::SeqCst);
                return AutoUnlockOutcome::Unlocked;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(UNLOCK_POLL_INTERVAL);
        }
        tracing::debug!("auto-unlock: Return not acknowledged yet — retrying");
    }
}
#[cfg(not(target_os = "macos"))]
fn attempt_auto_unlock(_password: &str) -> AutoUnlockOutcome {
    AutoUnlockOutcome::NotLocked
}

/// Exit code used when a stuck `--detach-primary` disconnect bounces the process
/// so launchd restarts it (#168). **Deliberately non-zero** (`EX_UNAVAILABLE`,
/// distinct from the health watchdog's `70`): with the shipped LaunchAgent
/// (`KeepAlive = true`, unconditional) any exit restarts, but a non-zero code
/// also restarts under a `KeepAlive = { SuccessfulExit: false }` plist — so the
/// fix doesn't silently depend on KeepAlive being unconditional — and it makes
/// the intentional bounce distinguishable from a clean shutdown in telemetry.
const DETACH_STUCK_EXIT_CODE: i32 = 69;

/// Whether a `--detach-primary` disconnect that couldn't re-enable the physical
/// panel should `process::exit` so launchd restarts a fresh process (which is
/// the only thing that reverts the CGS disable on macOS 26.x — see #168).
///
/// Mirrors [`health::should_arm`]: an explicit `MACRDP_DETACH_RESTART_ON_STUCK=
/// 1/0` wins; otherwise **on when headless** (stdout not a TTY ⇒ under launchd,
/// which will restart the bounce) and **off** interactively (a `cargo run`
/// session has nothing to restart it, so self-exiting would just kill the dev
/// server and leave the panel stuck anyway — strictly worse). Pure + unit-tested.
fn detach_restart_on_stuck(stdout_is_tty: bool, env_override: Option<&str>) -> bool {
    match env_override
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1") | Some("on") | Some("true") | Some("yes") => true,
        Some("0") | Some("off") | Some("false") | Some("no") => false,
        _ => !stdout_is_tty,
    }
}

/// Installs the overlay, waking the displays between attempts (CGError 1014 while asleep).
async fn install_overlay<T>(
    label: &'static str,
    install: fn(u32) -> Result<T>,
    vd_id: u32,
) -> Result<T> {
    const ATTEMPTS: u32 = 3;
    let mut attempt = 1;
    loop {
        match install(vd_id) {
            Ok(ovr) => return Ok(ovr),
            Err(e) if attempt < ATTEMPTS => {
                warn!(label, attempt, error = %e, "headless overlay install failed; waking the displays and retrying");
                tokio::task::spawn_blocking(|| {
                    virtual_display::wake_displays_and_wait(std::time::Duration::from_secs(3))
                })
                .await
                .ok();
                tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                    .await;
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// What came of a pending `--lock-on-disconnect` lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockOutcome {
    /// The lock was requested. macOS may still be putting it up.
    Requested,
    /// Not locked: a client came back, a later disconnect took over, or it failed.
    NotLocked,
}

/// The end of the `--lock-on-disconnect` buffer: locks the session, unless a
/// client came back. Blocks while a reconnect holds the lock.
fn lock_when_due(
    label: &'static str,
    tracker: &capture::SessionTracker,
    activity: &lock_activity::ConnectionActivity,
    generation: u64,
    disconnect_ms: u64,
) -> LockOutcome {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    // A client reconnecting late in the buffer only
    // counts as live once FULLY connected (~10 s over
    // ZeroTier), so hold the lock while a reconnect
    // is still handshaking — capped, so a peer that
    // merely opens connections can only delay it.
    let due_ms = activity.now_ms();
    let mut holding = false;
    loop {
        if LOCK_GENERATION.load(Ordering::SeqCst) != generation {
            tracing::debug!(
                label,
                "lock-on-disconnect: superseded by a later disconnect"
            );
            return LockOutcome::NotLocked;
        }
        let live = tracker.count.load(Ordering::SeqCst) > 0;
        match activity.decide(live, disconnect_ms, due_ms) {
            lock_activity::LockDecision::Skip => {
                info!(
                    label,
                    "lock-on-disconnect: session came back during \
                     the safety buffer — skipping lock (treating \
                     as a delayed reconnect/self-heal)"
                );
                return LockOutcome::NotLocked;
            }
            lock_activity::LockDecision::Hold => {
                if !holding {
                    info!(
                        label,
                        "lock-on-disconnect: a client is reconnecting — \
                         holding the lock until it connects (capped)"
                    );
                    holding = true;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            lock_activity::LockDecision::Lock => break,
        }
    }
    // Reset the auto-unlock submission budget/alert
    // latch HERE, not just on an observed unlock —
    // this is a point where the screen is USUALLY
    // unlocked (we're about to lock it), and it's
    // the fix for a real live-reproduced lockout:
    // if a prior auto-unlock attempt actually
    // succeeded but a too-tight detection window
    // (see RETURN_ATTEMPT_BUDGET above) missed the
    // `Some(false)` flip and reported a false
    // BudgetExhausted, nothing would otherwise ever
    // reset the shared budget — the NEXT lock
    // cycle would start pre-exhausted and refuse to
    // even attempt an unlock, indefinitely, on a
    // Mac nobody is physically at to recover.
    //
    // GATED on a CONFIRMED `Some(false)` read —
    // caught in review: an unconditional reset
    // assumed the screen is unlocked here without
    // checking, which breaks if it's actually
    // already locked (e.g. the account password
    // changed while macrdp kept running: RDP still
    // accepts the cached old password via NLA, but
    // auto-unlock keeps typing that same stale
    // password and genuinely fails every time).
    // Without the gate, every disconnect/reconnect
    // cycle would hand that genuinely-failing
    // attempt a fresh budget and burn 2 more real
    // PAM submissions against a lock that will
    // never clear — exactly the macOS
    // escalating-lockout risk the cap exists to
    // prevent. `Some(true)` (still locked) or
    // `None` (unknown) leaves the budget/latch
    // alone, so a persistently-wrong password
    // stays given-up rather than retrying forever.
    if virtual_display::screen_is_locked() == Some(false) {
        use std::sync::atomic::Ordering as AtomicOrdering;
        AUTO_UNLOCK_SUBMISSIONS.store(0, AtomicOrdering::SeqCst);
        AUTO_UNLOCK_GAVE_UP.store(false, AtomicOrdering::SeqCst);
    }
    info!(label, "lock-on-disconnect: locking the local session");
    if lock_session() {
        LockOutcome::Requested
    } else {
        warn!(
            label,
            "lock-on-disconnect: failed to lock the session (see warning above)"
        );
        LockOutcome::NotLocked
    }
}

/// `--shield-primary` with `--lock-on-disconnect`: waits out the buffer and
/// locks with the shield still up, so the unlocked desktop is never shown or
/// usable at the Mac in between. Returns false when a client came back, which
/// needs the shield left up. True means lower it: the screen is locked, or
/// couldn't be (then a black screen would only shut the user out). Blocking.
fn lock_behind_shield(
    label: &'static str,
    tracker: &capture::SessionTracker,
    activity: &lock_activity::ConnectionActivity,
) -> bool {
    use lock_activity::ShieldStep;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    const POLL: Duration = Duration::from_millis(250);
    /// How long macOS gets to put the lock up once asked.
    const LOCK_CONFIRM: Duration = Duration::from_secs(10);

    let live = || tracker.count.load(Ordering::SeqCst) > 0;
    let locked = || virtual_display::screen_is_locked() == Some(true);
    let generation = LOCK_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let disconnect_ms = activity.now_ms();
    let due = Instant::now() + Duration::from_millis(lock_on_disconnect_delay_ms());
    info!(
        label,
        "lock-on-disconnect: keeping the shield up until the Mac is locked"
    );
    loop {
        let left = due.saturating_duration_since(Instant::now());
        match lock_activity::shield_step(live(), locked(), left.is_zero()) {
            ShieldStep::KeepUp => {
                info!(
                    label,
                    "lock-on-disconnect: a client came back; the shield stays up"
                );
                return false;
            }
            ShieldStep::Lower => {
                info!(
                    label,
                    "lock-on-disconnect: already locked; lowering the shield"
                );
                return true;
            }
            ShieldStep::Wait => std::thread::sleep(POLL.min(left)),
            ShieldStep::LockNow => break,
        }
    }
    if lock_when_due(label, tracker, activity, generation, disconnect_ms) == LockOutcome::NotLocked
    {
        return !live();
    }
    let asked = Instant::now();
    // Even if a client comes back now: its auto-unlock has to see the lock.
    while !locked() {
        if asked.elapsed() >= LOCK_CONFIRM {
            warn!(
                label,
                "lock-on-disconnect: macOS didn't report the screen as locked; lowering \
                 the shield anyway, so the desktop may be visible at the Mac"
            );
            return !live();
        }
        std::thread::sleep(POLL);
    }
    info!(
        label,
        after_ms = asked.elapsed().as_millis() as u64,
        "lock-on-disconnect: the Mac is locked"
    );
    !live()
}

/// One auto-unlock attempt, logged. Blocks for its settle delays.
fn run_auto_unlock(label: &'static str, password: &str) {
    use std::sync::atomic::Ordering as AtomicOrdering;
    match attempt_auto_unlock(password) {
        AutoUnlockOutcome::NotLocked
        | AutoUnlockOutcome::SkippedUnsafe
        | AutoUnlockOutcome::StoppedTyping => {}
        AutoUnlockOutcome::Unlocked => {
            info!(label, "auto-unlock: succeeded");
        }
        AutoUnlockOutcome::BudgetExhausted => {
            // Fire the loud alert exactly once per lock
            // cycle — a client that keeps reconnecting
            // while still locked and out of budget would
            // otherwise re-trigger it on every attempt.
            if !AUTO_UNLOCK_GAVE_UP.swap(true, AtomicOrdering::SeqCst) {
                error!(
                    label,
                    max = AUTO_UNLOCK_MAX_SUBMISSIONS,
                    "auto-unlock: exhausted its submission \
                     budget for this lock without \
                     unlocking the screen — giving up \
                     until it's unlocked another way (or \
                     macrdp restarts), to avoid tripping \
                     macOS's password-retry lockout"
                );
                alert_auto_unlock_gave_up();
            } else {
                warn!(
                    label,
                    "auto-unlock: still locked and out of \
                     submission budget for this lock"
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_primary_overlay_watcher<T: Send + 'static>(
    label: &'static str,
    vd: Arc<std::sync::Mutex<virtual_display::VirtualDisplay>>,
    tracker: capture::SessionTracker,
    slot: Arc<std::sync::Mutex<Option<T>>>,
    install: fn(u32) -> Result<T>,
    // (--restore-windows-on-disconnect) When true, make windows follow the
    // session: sweep them onto `physical_main_id` on real disconnect (so the
    // Mac is usable locally) and auto-gather them onto the virtual display on
    // reconnect (so the client sees them without Ctrl+Alt+G). No-op otherwise.
    restore_windows: bool,
    physical_main_id: u32,
    // (--lock-on-disconnect) When set, lock the local session on a genuine
    // last-client-disconnect (after an extra safety buffer beyond the
    // REACTIVATION_GRACE poll above), holding it while a reconnect is still
    // handshaking (see lock_activity). None = feature off.
    lock_on_disconnect: Option<Arc<lock_activity::ConnectionActivity>>,
    // Keep the overlay up until that lock is on (--shield-primary).
    hold_until_locked: bool,
    // (--auto-unlock) When true, try to unlock the local session on
    // reconnect using the exact same validated credential used for RDP
    // auth. A no-op if the screen isn't locked.
    password: Arc<Zeroizing<String>>,
    auto_unlock: bool,
    // Run when a connection ends within the connect debounce, before its
    // guard was installed. None: nothing to undo.
    on_flap: Option<fn()>,
    // Run off-thread after the last client disconnects, once the overlay is
    // restored: puts the virtual display back at its configured size when the
    // Mac's own screen mirrors it. None: nothing to do.
    on_idle: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let vd_id = vd.lock().unwrap_or_else(|e| e.into_inner()).display_id();
    tokio::spawn(async move {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        // Minimum dwell time on the engaged state before honoring a
        // re-attach. The WindowServer commits configure transactions
        // asynchronously — a disable→enable cycle that races the
        // first commit's propagation through SkyLight can be rejected
        // with CGError 1001 by the second tx. Conservative for capture
        // too where the API is synchronous; unifies the loop shape.
        const ENGAGED_SETTLE: Duration = Duration::from_secs(3);
        // mstsc's cert-trust handshake does a 0→1→0→1 flap within a
        // few seconds. Waiting briefly before acting on a 0→≥1
        // notification lets that bounce collapse to a no-op so we
        // don't kick off a 10-second blocking install for a session
        // that's already gone.
        const CONNECT_DEBOUNCE: Duration = Duration::from_millis(750);
        // Disconnect-side flap absorber. A core deactivation–reactivation (a live
        // resize on maximize, or blank recovery) briefly drops the session count
        // to 0 and right back to 1 as the vendored server drops the old
        // `CountedUpdates` and builds a new one — a flap, not a real disconnect.
        // Without absorbing it, the headless `CapturedPrimary` drops (restore
        // gamma) and re-engages (re-blank) on every resize — a visible flicker,
        // and the session re-cycle restarts audio. The gap is VARIABLE (observed
        // ~0.5–0.9 s) because it includes the virtual-display re-mode, which
        // blocks a variable amount — so a single fixed sleep can't reliably cover
        // it. Instead POLL for the session to come back, up to REACTIVATION_GRACE,
        // and skip the teardown as soon as it does; only a count that STAYS 0 for
        // the whole window is a real disconnect (then teardown is delayed by at
        // most the grace — a couple seconds of extra gamma-blank, harmless).
        const REACTIVATION_GRACE: Duration = Duration::from_millis(2500);
        const REACTIVATION_POLL: Duration = Duration::from_millis(75);
        let mut was_zero = true;
        let mut installed_at: Option<Instant> = None;
        let mut overlay_work = None;
        loop {
            tracker.notify.notified().await;
            let count = tracker.count.load(Ordering::SeqCst);
            let now_zero = count == 0;
            info!(label, was_zero, now_zero, count, "overlay watcher woke");
            match (was_zero, now_zero) {
                (true, false) => {
                    let lease = Arc::new(tracker.overlay_work.clone().read_owned().await);
                    tokio::time::sleep(CONNECT_DEBOUNCE).await;
                    if tracker.count.load(Ordering::SeqCst) == 0 {
                        info!(
                            label,
                            "connection flapped during debounce — skipping install"
                        );
                        // Undo what the connection did before the guard was
                        // installed (--main-display-while-connected arranges
                        // the displays as the capture starts).
                        if let Some(cleanup) = on_flap {
                            tokio::task::spawn_blocking(move || {
                                let _lease = lease;
                                cleanup();
                            });
                        }
                        was_zero = true;
                        continue;
                    }
                    overlay_work = Some(lease);
                    match install_overlay(label, install, virtual_display::current_id(vd_id)).await
                    {
                        Ok(ovr) => {
                            installed_at = Some(Instant::now());
                            info!(label, "RDP client connected");
                            *slot.lock().expect("overlay mutex poisoned") = Some(ovr);
                            // (--restore-windows-on-disconnect) Auto-gather any
                            // windows stranded on the built-in panel (e.g. swept
                            // there by a previous disconnect) onto the virtual
                            // display the client now sees — the reconnect half of
                            // "follow me". Off-thread; the install's reposition has
                            // already settled, so the vd's live bounds are correct.
                            if restore_windows {
                                let vd_id = virtual_display::current_id(vd_id);
                                let task_work = overlay_work.clone();
                                std::thread::spawn(move || {
                                    let _lease = task_work;
                                    let moved = restore_gather_windows(vd_id);
                                    if moved > 0 {
                                        info!(
                                            label,
                                            moved,
                                            display_id = vd_id,
                                            "restore-windows: gathered windows onto the \
                                             virtual display on connect"
                                        );
                                    }
                                });
                            }
                            // Auto-unlock: if the screen happens to be locked
                            // (for any reason — a lock-on-disconnect lock, one
                            // set manually, or macOS's own idle policy), try to
                            // unlock it now that a client is connected. No-op
                            // instantly if it isn't locked. Off-thread so the
                            // watcher loop isn't blocked by the settle delays
                            // inside attempt_auto_unlock.
                            if auto_unlock {
                                let password = Arc::clone(&password);
                                let task_work = overlay_work.clone();
                                std::thread::spawn(move || {
                                    let _lease = task_work;
                                    run_auto_unlock(label, password.as_str());
                                });
                            }
                        }
                        Err(e) => warn!(
                            label,
                            "could not engage headless overlay on client connect: {e:#}"
                        ),
                    }
                }
                (false, true) => {
                    // Absorb a transient count→0: a core deactivation–reactivation
                    // (a live resize on maximize, or blank recovery) flaps 1→0→1
                    // as the vendored server rebuilds `CountedUpdates`. Poll for
                    // the session to come back (up to REACTIVATION_GRACE); if it
                    // does, keep the headless overlay engaged so it doesn't drop +
                    // re-capture (the visible flicker) and doesn't restart audio.
                    // Only a count that STAYS 0 for the whole window is a real
                    // disconnect. `was_zero` is left false on the skip (overlay
                    // still engaged), so the paired count→1 `enter` notification
                    // lands as a no-op (false, false).
                    let deadline = Instant::now() + REACTIVATION_GRACE;
                    let mut came_back = false;
                    while Instant::now() < deadline {
                        tokio::time::sleep(REACTIVATION_POLL).await;
                        if tracker.count.load(Ordering::SeqCst) > 0 {
                            came_back = true;
                            break;
                        }
                    }
                    if came_back {
                        info!(
                            label,
                            "session flapped during grace (reactivation) — keeping \
                             headless overlay engaged"
                        );
                        continue;
                    }
                    if let Some(installed) = installed_at {
                        let elapsed = installed.elapsed();
                        if elapsed < ENGAGED_SETTLE {
                            let wait = ENGAGED_SETTLE - elapsed;
                            info!(
                                label,
                                ?wait,
                                "waiting for WindowServer to settle before disengaging"
                            );
                            tokio::time::sleep(wait).await;
                        }
                    }
                    // (--shield-primary) Lock before lowering the shield. Only
                    // the shield: a captured display can't show a lock screen
                    // and a detached one is off, so those lock after teardown.
                    let mut lock_pending = lock_on_disconnect.clone();
                    let engaged = slot.lock().expect("overlay mutex poisoned").is_some();
                    if hold_until_locked && engaged {
                        if let Some(activity) = lock_pending.take() {
                            let sessions = tracker.clone();
                            let lower = tokio::task::spawn_blocking(move || {
                                lock_behind_shield(label, &sessions, &activity)
                            })
                            .await
                            .unwrap_or(true);
                            if !lower {
                                // `was_zero` stays false, as for a flap. The
                                // connect arm is skipped, so unlock here in
                                // case the lock went up as the client returned.
                                if auto_unlock {
                                    let password = Arc::clone(&password);
                                    let task_work = overlay_work.clone();
                                    std::thread::spawn(move || {
                                        let _lease = task_work;
                                        run_auto_unlock(label, password.as_str());
                                    });
                                }
                                continue;
                            }
                        }
                    }
                    // Take it out first: in an `if let`, the guard would stay
                    // held through the restore below (a shield hide, a
                    // re-mirror, sleeps), and the RDP server thread locks this
                    // slot after a re-mode.
                    let taken = slot.lock().expect("overlay mutex poisoned").take();
                    if let Some(ovr) = taken {
                        // Drop runs the actual restore + emits its own
                        // success/warn logs; don't claim a result here.
                        drop(ovr);
                        installed_at = None;
                        info!(label, "last RDP client disconnected");
                        // If the virtual display was un-mirrored (it had
                        // become a mirror of the built-in panel when the lid
                        // opened), mirror it back so the panel is main again:
                        // macOS draws the lock screen on the main display, and
                        // the lock below must land where it can be seen. After
                        // the drop, which may have set a mirror of its own.
                        // Without an overlay, or with a client connecting
                        // again already, mirror_watch does this.
                        let (vd, sessions) = (Arc::clone(&vd), tracker.clone());
                        tokio::task::spawn_blocking(move || {
                            mirror_watch::restore_if_idle(&vd, &sessions);
                        })
                        .await
                        .ok();
                        if let Some(on_idle) = on_idle.clone() {
                            let task_work = overlay_work.clone();
                            std::thread::spawn(move || {
                                let _lease = task_work;
                                on_idle();
                            });
                        }

                        // #168: on --detach-primary, macOS 26.x can't re-enable
                        // the physical panel in-process — only process exit
                        // reverts the CGS disable. If Drop just flagged that
                        // failure, restart (under launchd) so the panel comes
                        // back, rather than leaving it dark until the next manual
                        // kickstart. Only DetachedPrimary::drop sets the flag, so
                        // this is a guaranteed no-op for --capture-primary (and
                        // off macOS, where the stub returns false). The take_*
                        // read clears the flag.
                        if virtual_display::take_detach_reenable_failed() {
                            if detach_restart_on_stuck(
                                std::io::stdout().is_terminal(),
                                std::env::var("MACRDP_DETACH_RESTART_ON_STUCK")
                                    .ok()
                                    .as_deref(),
                            ) {
                                warn!(
                                    label,
                                    "detach could not re-enable the built-in display \
                                     (macOS won't do it in-process, #168) — exiting so \
                                     launchd restarts a fresh process to restore it. \
                                     Set MACRDP_DETACH_RESTART_ON_STUCK=0 to disable."
                                );
                                // Mirror the signal handler's cleanup before a
                                // process::exit (which bypasses Drop): flush lazy-
                                // paste state + unmount RDPDR NFS volumes. On this
                                // disconnect edge the per-connection Drops have
                                // usually already run, so these are near-no-ops —
                                // but they keep the bounce as clean as the signal
                                // path, and the startup reaper backstops anything
                                // that slips through on the relaunch.
                                #[cfg(target_os = "macos")]
                                file_promise_lazy::shutdown_cleanup();
                                rdpdr::shutdown_cleanup();
                                std::process::exit(DETACH_STUCK_EXIT_CODE);
                            } else {
                                warn!(
                                    label,
                                    "detach could not re-enable the built-in display \
                                     (#168) and restart-on-stuck is off — the panel \
                                     stays dark until macrdp restarts (launchctl \
                                     kickstart -k, or quit + relaunch)."
                                );
                            }
                        }
                        // (--restore-windows-on-disconnect) Sweep windows off the
                        // virtual display back onto the built-in panel so the Mac
                        // is usable locally. MUST run AFTER `drop(ovr)` — that's
                        // what restores the physical panel to main and repositions
                        // the vd off (0,0); the gather reads each display's live
                        // bounds. Off-thread so the watcher loop isn't blocked.
                        if restore_windows {
                            let task_work = overlay_work.clone();
                            std::thread::spawn(move || {
                                let _lease = task_work;
                                let moved = restore_gather_windows(physical_main_id);
                                if moved > 0 {
                                    info!(
                                        label,
                                        moved,
                                        display_id = physical_main_id,
                                        "restore-windows: swept windows back onto the \
                                         built-in display on disconnect"
                                    );
                                }
                            });
                        }
                        // (--lock-on-disconnect) Lock the local session after an
                        // EXTRA safety buffer on top of the REACTIVATION_GRACE poll
                        // above. That poll only absorbs a fast in-place flap (a core
                        // reactivation); it can't distinguish a genuine disconnect
                        // from blank-recovery's slower fallback (a full connection
                        // drop + ARC auto-reconnect, documented up to ~12-15s worst
                        // case) — so this waits longer still and re-checks
                        // `tracker.count` before actually locking, canceling if the
                        // session came back. Off-thread so the watcher loop isn't
                        // blocked; naturally abandoned (never fires) if the process
                        // exits in the meantime (e.g. the #168 restart-on-stuck
                        // path) — lock-on-disconnect only ever fires on a genuine
                        // watcher-observed last-client-disconnect, never on server
                        // shutdown/kill. Heuristic, not a guarantee — see
                        // docs/known-quirks.md.
                        if let Some(activity) = lock_pending {
                            let tracker_for_lock = tracker.clone();
                            // A later disconnect supersedes this one's pending
                            // lock (it arms its own, timed from ITS edge).
                            let generation = LOCK_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
                            let disconnect_ms = activity.now_ms();
                            let lock_work = overlay_work.clone();
                            std::thread::spawn(move || {
                                let _lease = lock_work;
                                let delay = Duration::from_millis(lock_on_disconnect_delay_ms());
                                std::thread::sleep(delay);
                                lock_when_due(
                                    label,
                                    &tracker_for_lock,
                                    &activity,
                                    generation,
                                    disconnect_ms,
                                );
                            });
                        }
                    }
                }
                _ => {}
            }
            if now_zero {
                drop(overlay_work.take());
            }
            was_zero = now_zero;
        }
    });
}

/// Boost the calling pthread to `QOS_CLASS_USER_INITIATED` so the macOS
/// scheduler keeps macrdp's worker threads ahead of background work
/// (rustc, Spotlight indexer, Time Machine, etc.) under CPU contention.
/// Without this, running a heavy compile on the same host produces
/// audible audio glitches on the RDP session because tokio's
/// default-QoS workers lose CPU time to nice-0 background processes.
///
/// USER_INITIATED is the right level here, not USER_INTERACTIVE —
/// macrdp is an interactive server the user is actively engaged with,
/// but USER_INTERACTIVE is reserved for UI animation / hard real-time
/// (e.g. WindowServer) and would starve the OS itself under contention.
///
/// **Important:** this is applied to tokio worker threads ONLY, not to
/// the main thread. An earlier attempt boosted the main thread too;
/// `CGVirtualDisplay initWithDescriptor:` runs on that thread, and
/// boosting it broke SCK's display enumeration — SCK couldn't see the
/// freshly-registered virtual display for up to a minute on mstsc
/// connection attempts. Note that the RDP server future itself is not on a
/// worker: `block_on` polls it on the main thread, so the accept loop, the
/// client loops (wire writes included) and the input handler run there,
/// unboosted. Tasks spawned onto the runtime run on the boosted workers.
///
/// `pthread_set_qos_class_self_np` has been stable since macOS 10.10
/// (2014). Best-effort: errors are silently ignored — losing the boost
/// is degraded behavior, not a failure.
#[cfg(target_os = "macos")]
fn boost_thread_qos() {
    use std::os::raw::{c_int, c_uint};
    // From <sys/qos.h>:
    //   QOS_CLASS_USER_INTERACTIVE = 0x21
    //   QOS_CLASS_USER_INITIATED   = 0x19
    //   QOS_CLASS_DEFAULT          = 0x15
    //   QOS_CLASS_UTILITY          = 0x11
    //   QOS_CLASS_BACKGROUND       = 0x09
    const QOS_CLASS_USER_INITIATED: c_uint = 0x19;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: c_uint, relative_priority: c_int) -> c_int;
    }
    unsafe {
        let _ = pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
    }
}

fn main() -> Result<()> {
    // One-shot helpers exit before config, credentials, runtime or server setup.
    #[cfg(target_os = "macos")]
    {
        let mut argv = std::env::args().skip(1);
        match argv.next().as_deref() {
            Some(virtual_display::SELECT_MODE_ARG) => {
                let spec = argv.next().unwrap_or_default();
                std::process::exit(virtual_display::run_select_mode_helper(&spec));
            }
            Some(permissions::PROBE_ARG) => std::process::exit(permissions::run_probe()),
            // --multi-monitor's display arrangement (see
            // `virtual_display::arrange_displays`).
            Some(virtual_display::ARRANGE_ARG) => {
                let spec = argv.next().unwrap_or_default();
                let for_session = argv.next().as_deref() == Some(virtual_display::FOR_SESSION_ARG);
                std::process::exit(virtual_display::run_arrange_helper(&spec, for_session));
            }
            Some(virtual_display::MIRROR_ARG) => {
                let spec = argv.next().unwrap_or_default();
                std::process::exit(virtual_display::run_mirror_helper(&spec));
            }
            _ => {}
        }
    }
    // Build the tokio runtime explicitly so every worker thread starts
    // at boosted QoS (see `boost_thread_qos`). `#[tokio::main]`'s
    // generated runtime gives us no hook for this. Crucially: the main
    // thread itself is NOT boosted — see the warning in
    // `boost_thread_qos` about CGVirtualDisplay + SCK enumeration.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .on_thread_start(|| {
            #[cfg(target_os = "macos")]
            boost_thread_qos();
        })
        .build()?;
    let result = rt.block_on(async_main());
    if let Err(e) = &result {
        // In macrdp.log too, not only on stderr (under launchd a separate
        // file). Before the log is set up, this does nothing.
        tracing::error!(error = format!("{e:#}"), "macrdp server stopped");
    }
    result
}

/// Largest client-requested session without `--max-client-size`, clamped per
/// dimension like the option. Both limits are measured:
/// - 36 864 macroblocks (H.264 level 5.2 MaxFS): FreeRDP failed to decode
///   5120x2880 and showed a black screen; 4096x2304 is exactly the limit.
/// - 4096 per side: mstsc (Windows 10 19041) showed a black screen at 4112x720
///   and 1440x4112, and the desktop at 4096x1440 and 1440x4096.
///
/// So 3456x2168 (Windows App, Retina, 16-inch MacBook Pro) is kept, and
/// 5120x2880 becomes 4096x2304.
const DEFAULT_MAX_CLIENT_SIZE: (u16, u16) = (4096, 2304);

/// Parse a `--max-client-size` spec ("WxH", e.g. "2560x1440") into a
/// per-dimension cap, validating each dimension against the RDP desktop band
/// [200, 8192] (MS-RDPBCGR) — the same band the acceptor's sanity check uses,
/// so a clamped size can never fall below the protocol minimum.
fn parse_max_client_size(spec: &str) -> Result<(u16, u16), String> {
    let lower = spec.trim().to_ascii_lowercase();
    let (w, h) = lower
        .split_once('x')
        .ok_or_else(|| format!("expected WxH (e.g. 2560x1440), got '{spec}'"))?;
    let parse_dim = |s: &str, name: &str| -> Result<u16, String> {
        let v: u16 = s
            .trim()
            .parse()
            .map_err(|_| format!("{name} '{}' is not a number in 0..=65535", s.trim()))?;
        if !(200..=8192).contains(&v) {
            return Err(format!(
                "{name} {v} is outside the RDP desktop band 200..=8192 (MS-RDPBCGR)"
            ));
        }
        Ok(v)
    };
    Ok((parse_dim(w, "width")?, parse_dim(h, "height")?))
}

/// Translate a `config.env` (plain `key=value`, the format the menu-bar
/// controller writes and `packaging/config.env.example` documents) into the
/// equivalent CLI argv and parse it back into `Args`. This lets the LaunchAgent
/// launch the *signed* `macrdp` binary directly with a single `--config <file>`
/// argument — giving macOS Background Task Management a stable Developer-ID
/// identity to approve once — instead of going through an unsigned wrapper
/// script that BTM re-flags on every rebuild. Mirrors the old
/// `packaging/macrdp-launch` translation exactly (same keys, same defaults).
#[cfg(test)]
fn args_from_config(path: &Path) -> Result<Args> {
    args_from_config_with_notes(path).map(|(args, _)| args)
}

/// [`args_from_config`], plus what's worth warning about in the file: keys
/// macrdp doesn't read (a typo, a removed key, or one from a newer release
/// that this binary would otherwise drop silently) and deprecated keys and
/// flags. Logging isn't set up yet when the config is read, so the caller logs
/// these afterwards.
fn args_from_config_with_notes(path: &Path) -> Result<(Args, Vec<String>)> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("reading config file {}", path.display()))?;

    let cfg = ConfigFile::parse(&text);

    // Values worth a warning, collected while the keys are read.
    let value_notes = std::cell::RefCell::new(Vec::<String>::new());
    let note = |n: String| {
        let mut notes = value_notes.borrow_mut();
        if !notes.contains(&n) {
            notes.push(n);
        }
    };
    // An on/off key: 1/true/yes/on or 0/false/no/off (any case). Empty means
    // not set; anything else is warned about and also means not set. Before
    // 0.19.3 only `1` was on, so `ENABLE_H264=true` turned H.264 off.
    let on = |key: &str, default: bool| match cfg.get(key).map(|v| v.trim()) {
        None | Some("") => default,
        Some(v) => config_bool::parse(v).unwrap_or_else(|| {
            note(format!(
                "config.env key {key}={v} is neither on nor off (use 1/0, true/false, \
                 yes/no or on/off); using the default"
            ));
            default
        }),
    };
    let get =
        |key: &str, default: &str| cfg.get(key).cloned().unwrap_or_else(|| default.to_string());

    let mut argv: Vec<String> = vec!["macrdp".to_string()];
    argv.push("--bind".into());
    argv.push(get("BIND", "127.0.0.1:3390"));

    // USERNAME defaults to $USER, matching the wrapper.
    let username = cfg
        .get("USERNAME")
        .cloned()
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_default());
    if !username.is_empty() {
        argv.push("--username".into());
        argv.push(username);
    }

    // PASSWORD_FILE replaces the Keychain, so USE_KEYCHAIN then defaults off.
    let password_file = cfg.get("PASSWORD_FILE").filter(|p| !p.is_empty());
    if let Some(p) = password_file {
        argv.push("--password-file".into());
        argv.push(p.clone());
    }
    if on("USE_KEYCHAIN", password_file.is_none()) {
        if password_file.is_some() {
            // Both set: say which line to change instead of clap's generic
            // "cannot be used with" error.
            return Err(anyhow!(
                "{}: PASSWORD_FILE and USE_KEYCHAIN=1 are both set; set USE_KEYCHAIN=0 \
                 (or remove that line) to read the password from the file",
                path.display()
            ));
        }
        argv.push("--keychain".into());
    }
    if !on("ENABLE_H264", true) {
        argv.push("--no-h264".into());
    }
    if on("ENABLE_AAC", false) {
        argv.push("--enable-aac".into());
    }
    if on("HIDPI", false) {
        argv.push("--hidpi".into());
    }
    if on("UNMINIMIZE", false) {
        argv.push("--unminimize-on-switch".into());
    }
    if on("ALT_TAB_SWITCH", false) {
        argv.push("--alt-tab-switch".into());
    }
    if on("ALT_BACKTICK_SWITCH", false) {
        argv.push("--alt-backtick-switch".into());
    }
    if on("ENABLE_MAC_POINTER_MOVES", false) {
        argv.push("--enable-mac-pointer-moves".into());
    }
    if on("ALT_SPACE_SPOTLIGHT", false) {
        argv.push("--alt-space-spotlight".into());
    }
    if on("ALT_Q_QUIT", false) {
        argv.push("--alt-q-quit".into());
    }
    if on("APP_SWITCHER_HUD", false) {
        argv.push("--app-switcher-hud".into());
    }
    if on("RESTORE_WINDOWS_ON_DISCONNECT", false) {
        argv.push("--restore-windows-on-disconnect".into());
    }
    if on("MAIN_DISPLAY_WHILE_CONNECTED", false) {
        argv.push("--main-display-while-connected".into());
    }
    if on("LOCK_ON_DISCONNECT", false) {
        argv.push("--lock-on-disconnect".into());
    }
    if on("AUTO_UNLOCK", false) {
        argv.push("--auto-unlock".into());
    }
    if !on("RICH_CLIPBOARD", true) {
        argv.push("--no-rich-clipboard".into());
    }
    if on("STATS_ENDPOINT", false) {
        argv.push("--stats-endpoint".into());
    }
    if on("RELAY_SOCKET", false) {
        argv.push("--relay-socket".into());
    }
    if !on("NETWORK_AUTODETECT", true) {
        argv.push("--no-network-autodetect".into());
    }
    if on("CAPTURE_NV12", false) {
        argv.push("--capture-nv12".into());
    }
    if !on("LOSSLESS_TEXT", true) {
        argv.push("--no-lossless-text".into());
    }
    if on("MAP_CTRL_TO_CMD", false) {
        argv.push("--map-ctrl-to-cmd".into());
    }
    if on("REVERSE_SCROLL", false) {
        argv.push("--reverse-scroll".into());
    }
    if let Some(list) = cfg.get("NO_REMAP_APPS") {
        if !list.is_empty() {
            argv.push("--no-remap-apps".into());
            argv.push(list.clone());
        }
    }
    if on("ENABLE_DRIVE_REDIRECTION", false) {
        argv.push("--enable-drive-redirection".into());
    }
    if on("ENABLE_SMARTCARD_REDIRECTION", false) {
        argv.push("--enable-smartcard-redirection".into());
    }
    if on("ENABLE_USB_REDIRECTION", false) {
        argv.push("--enable-usb-redirection".into());
    }
    if on("ENABLE_CAMERA_REDIRECTION", false) {
        argv.push("--enable-camera-redirection".into());
    }
    if on("ENABLE_MICROPHONE_REDIRECTION", false) {
        argv.push("--enable-microphone-redirection".into());
    }
    if on("ENABLE_UDP_MULTITRANSPORT", false) {
        argv.push("--enable-udp-multitransport".into());
    }
    if on("UDP_MIGRATE_EGFX", false) {
        argv.push("--udp-migrate-egfx".into());
    }
    if on("ADAPTIVE_BITRATE", false) {
        argv.push("--adaptive-bitrate".into());
    }
    if on("ENABLE_LOSSY_AUDIO", false) {
        argv.push("--enable-lossy-audio".into());
    }
    if on("MULTI_MONITOR", false) {
        argv.push("--multi-monitor".into());
    }
    if on("VIRTUAL_DISPLAY", false) {
        argv.push("--virtual-display".into());
        argv.push("--width".into());
        argv.push(get("VD_WIDTH", "1920"));
        argv.push("--height".into());
        argv.push(get("VD_HEIGHT", "1080"));
        if get("VD_HIDPI", "0").eq_ignore_ascii_case("auto") {
            argv.push("--virtual-display-hidpi=auto".into());
        } else if on("VD_HIDPI", false) {
            argv.push("--virtual-display-hidpi".into());
        }
        // Back-compat: old configs set CAPTURE_PRIMARY=1 with no PRIMARY_MODE
        // (or with PRIMARY_MODE=none, as the example config has it).
        let mut primary_mode = get("PRIMARY_MODE", "none").trim().to_ascii_lowercase();
        if primary_mode.is_empty() {
            primary_mode = "none".to_string();
        }
        if primary_mode == "none" && on("CAPTURE_PRIMARY", false) {
            primary_mode = "capture".to_string();
        }
        match primary_mode.as_str() {
            "detach" => argv.push("--detach-primary".into()),
            "capture" => argv.push("--capture-primary".into()),
            "shield" => argv.push("--shield-primary".into()),
            "none" => {}
            other => note(format!(
                "config.env key PRIMARY_MODE={other} is not one of none, detach, \
                 capture or shield; no primary-screen mode is used"
            )),
        }
    }
    if let Some(layout) = cfg.get("KEYBOARD_LAYOUT") {
        if !layout.is_empty() {
            argv.push("--keyboard-layout".into());
            argv.push(layout.clone());
        }
    }
    if let Some(dir) = cfg.get("LOG_DIR") {
        if !dir.is_empty() {
            argv.push("--log-dir".into());
            argv.push(dir.clone());
        }
    }
    if let Some(path) = cfg.get("AUDIT_FILE") {
        if !path.is_empty() {
            argv.push("--audit-file".into());
            argv.push(path.clone());
        }
    }
    if let Some(path) = cfg.get("TLS_CERT") {
        if !path.is_empty() {
            argv.push("--cert".into());
            argv.push(path.clone());
        }
    }
    if let Some(path) = cfg.get("TLS_KEY") {
        if !path.is_empty() {
            argv.push("--key".into());
            argv.push(path.clone());
        }
    }
    if let Some(n) = cfg.get("H264_MAX_UNACKED_FRAMES").filter(|n| !n.is_empty()) {
        argv.push("--h264-max-unacked-frames".into());
        argv.push(n.clone());
    }
    if let Some(sz) = cfg.get("MAX_CLIENT_SIZE") {
        if !sz.is_empty() {
            argv.push("--max-client-size".into());
            argv.push(sz.clone());
        }
    }
    // Env-only tunables (auth guard, health-check watchdog, blank recovery,
    // auto-reconnect cookie — each read lazily after this point). Bridge the
    // friendly config.env keys to their MACRDP_* env vars here so menu-bar /
    // LaunchAgent users can tune them via config.env without editing the
    // plist's EnvironmentVariables. Unset keys keep the on-by-default defaults.
    for (cfg_key, env_var) in [
        ("CONN_GUARD", "MACRDP_CONN_GUARD"),
        ("AUDIT_LOG", "MACRDP_AUDIT_LOG"),
        ("GUARD_RL_MAX", "MACRDP_GUARD_RL_MAX"),
        ("GUARD_RL_WINDOW_SECS", "MACRDP_GUARD_RL_WINDOW_SECS"),
        ("GUARD_FAIL_THRESHOLD", "MACRDP_GUARD_FAIL_THRESHOLD"),
        ("GUARD_FAILFAST_SECS", "MACRDP_GUARD_FAILFAST_SECS"),
        (
            "GUARD_COOLDOWN_BASE_SECS",
            "MACRDP_GUARD_COOLDOWN_BASE_SECS",
        ),
        ("GUARD_COOLDOWN_MAX_SECS", "MACRDP_GUARD_COOLDOWN_MAX_SECS"),
        ("GUARD_MAX_PENDING", "MACRDP_GUARD_MAX_PENDING"),
        ("GUARD_EXEMPT_LOOPBACK", "MACRDP_GUARD_EXEMPT_LOOPBACK"),
        // --relay-socket: refused relayed logons, capped across all addresses.
        ("RELAY_MAX_FAILURES", "MACRDP_RELAY_MAX_FAILURES"),
        (
            "RELAY_FAILURE_WINDOW_SECS",
            "MACRDP_RELAY_FAILURE_WINDOW_SECS",
        ),
        // Health-check watchdog (env-driven like the auth guard; on by default
        // when headless). See src/health.rs.
        ("HEALTH_CHECK", "MACRDP_HEALTHCHECK"),
        (
            "HEALTHCHECK_INTERVAL_SECS",
            "MACRDP_HEALTHCHECK_INTERVAL_SECS",
        ),
        (
            "HEALTHCHECK_TIMEOUT_SECS",
            "MACRDP_HEALTHCHECK_TIMEOUT_SECS",
        ),
        ("HEALTHCHECK_FAILURES", "MACRDP_HEALTHCHECK_FAILURES"),
        // Blank recovery (the mstsc reconnect-blank auto-heal, needs
        // H.264) + the auto-reconnect cookie. Env-driven like the
        // guard (read in h264.rs per connection / main.rs at server build,
        // both after this bridge runs). BLANK_RECOVERY=0 is the ask that
        // motivated bridging: disabling the detector for an overlay-link
        // profile used to need a plist EnvironmentVariables edit.
        ("BLANK_RECOVERY", "MACRDP_BLANK_RECOVERY"),
        (
            "BLANK_RECOVERY_REACTIVATE",
            "MACRDP_BLANK_RECOVERY_REACTIVATE",
        ),
        (
            "BLANK_RECOVERY_MAX_RTT_MS",
            "MACRDP_BLANK_RECOVERY_MAX_RTT_MS",
        ),
        ("BLANK_RECOVERY_MIN_QOE", "MACRDP_BLANK_RECOVERY_MIN_QOE"),
        (
            "BLANK_RECOVERY_MIN_RENDER_REPORTS",
            "MACRDP_BLANK_RECOVERY_MIN_RENDER_REPORTS",
        ),
        (
            "BLANK_RECOVERY_ESTABLISHED_REPORTS",
            "MACRDP_BLANK_RECOVERY_ESTABLISHED_REPORTS",
        ),
        (
            "BLANK_RECOVERY_ESTABLISHED_MIN_QOE",
            "MACRDP_BLANK_RECOVERY_ESTABLISHED_MIN_QOE",
        ),
        (
            "BLANK_RECOVERY_ESTABLISHED_MAX_WAIT_MS",
            "MACRDP_BLANK_RECOVERY_ESTABLISHED_MAX_WAIT_MS",
        ),
        (
            "BLANK_RECOVERY_ESTABLISHED_WALL_REPORTS",
            "MACRDP_BLANK_RECOVERY_ESTABLISHED_WALL_REPORTS",
        ),
        (
            "BLANK_RECOVERY_MAX_WAIT_MS",
            "MACRDP_BLANK_RECOVERY_MAX_WAIT_MS",
        ),
        (
            "BLANK_RECOVERY_MIN_WALL_REPORTS",
            "MACRDP_BLANK_RECOVERY_MIN_WALL_REPORTS",
        ),
        (
            "BLANK_RECOVERY_HEAL_CONFIRM_MS",
            "MACRDP_BLANK_RECOVERY_HEAL_CONFIRM_MS",
        ),
        (
            "BLANK_RECOVERY_POST_ATTEMPT_ZEROS",
            "MACRDP_BLANK_RECOVERY_POST_ATTEMPT_ZEROS",
        ),
        (
            "BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS",
            "MACRDP_BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS",
        ),
        ("BLANK_RECOVERY_ARM_MS", "MACRDP_BLANK_RECOVERY_ARM_MS"),
        ("BLANK_RECOVERY_RETRY_MS", "MACRDP_BLANK_RECOVERY_RETRY_MS"),
        (
            "BLANK_RECOVERY_MAX_ATTEMPTS",
            "MACRDP_BLANK_RECOVERY_MAX_ATTEMPTS",
        ),
        (
            "BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS",
            "MACRDP_BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS",
        ),
        ("AUTO_RECONNECT", "MACRDP_AUTO_RECONNECT"),
        // USB-redirection read-ahead tunables (--enable-usb-redirection). These
        // are env-only, read via getenv() in usb_spike.m; bridging them lets the
        // webcam knobs be set from config.env instead of the plist's
        // EnvironmentVariables (which a `kickstart -k` won't even pick up).
        ("USB_PREFETCH_DEPTH", "MACRDP_USB_PREFETCH_DEPTH"),
        ("USB_STREAM_STALL_MS", "MACRDP_USB_STREAM_STALL_MS"),
        // Camera-redirection decode diagnostics (--enable-camera-redirection): raw
        // H.264 + PNG frame dumps to $TMPDIR. Env-only like the USB knobs above;
        // bridged so it can be flipped in config.env when debugging the camera.
        ("CAMERA_DUMP", "MACRDP_CAMERA_DUMP"),
        ("MIC_DUMP", "MACRDP_MIC_DUMP"),
        // #168 stopgap: when --detach-primary can't re-enable the physical panel
        // on disconnect (macOS 26.x won't do it in-process), restart under
        // launchd to restore it. Env-read at the disconnect edge.
        ("DETACH_RESTART_ON_STUCK", "MACRDP_DETACH_RESTART_ON_STUCK"),
        // Extra safety-buffer delay (--lock-on-disconnect) on top of the
        // overlay watcher's REACTIVATION_GRACE before actually locking the
        // screen. Env-read at the disconnect edge via lock_on_disconnect_delay_ms().
        (
            "LOCK_ON_DISCONNECT_DELAY_MS",
            "MACRDP_LOCK_ON_DISCONNECT_DELAY_MS",
        ),
        // How soon a connection whose network is gone is dropped (tcp_drop.rs).
        ("TCP_DROP_SECS", "MACRDP_TCP_DROP_SECS"),
        // --multi-monitor: the most monitors a mid-session layout may have
        // (CaptureDisplay::monitor_count).
        ("MULTI_MONITOR_MAX", "MACRDP_MULTI_MONITOR_MAX"),
        // The audit-file switches, documented in config.env.example under
        // their environment names. Before 0.19.3 they had no effect there.
        ("MACRDP_AUDIT_JSON", "MACRDP_AUDIT_JSON"),
        ("MACRDP_AUDIT_LOG_MAX_BYTES", "MACRDP_AUDIT_LOG_MAX_BYTES"),
        ("MACRDP_AUDIT_LOG_MAX_FILES", "MACRDP_AUDIT_LOG_MAX_FILES"),
    ] {
        let Some(val) = cfg.get(cfg_key).filter(|v| !v.is_empty()) else {
            continue;
        };
        // On/off keys are passed on as 1 or 0, so every reader sees the same
        // spellings as the keys above; an unrecognised value is left unset.
        if BRIDGED_ON_OFF_KEYS.contains(&cfg_key) {
            match config_bool::parse(val) {
                Some(b) => std::env::set_var(env_var, if b { "1" } else { "0" }),
                None => note(format!(
                    "config.env key {cfg_key}={val} is neither on nor off (use 1/0, \
                     true/false, yes/no or on/off); using the default"
                )),
            }
        } else {
            std::env::set_var(env_var, val);
        }
    }

    // BITRATE (H.264 ceiling, Mbit/s), the dedicated key. When set it is
    // AUTHORITATIVE: any `--bitrate N` left in EXTRA_FLAGS is dropped below, so
    // clap never sees a duplicated `--bitrate` (which it rejects with an error
    // rather than taking the last). Unset/empty → EXTRA_FLAGS or the default (6).
    let bitrate = cfg.get("BITRATE").filter(|b| !b.is_empty());

    // CURSOR_SCALE (pointer size multiplier), same rule as BITRATE: when set,
    // drop any `--cursor-scale <v>` or `--cursor-scale=<v>` from EXTRA_FLAGS so
    // clap never rejects a duplicate and crash-loops the LaunchAgent.
    let cursor_scale = cfg
        .get("CURSOR_SCALE")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    // EXTRA_FLAGS: space-separated escape hatch, appended verbatim — except
    // dedicated-key flags are skipped when their dedicated key is set.
    if let Some(extra) = cfg.get("EXTRA_FLAGS") {
        let mut toks = extra.split_whitespace();
        while let Some(tok) = toks.next() {
            if bitrate.is_some() && tok == "--bitrate" {
                toks.next(); // consume its value so it isn't pushed either
                continue;
            }
            if cursor_scale.is_some() {
                if tok == "--cursor-scale" {
                    toks.next(); // consume its value so it isn't pushed either
                    continue;
                }
                if tok.starts_with("--cursor-scale=") {
                    continue;
                }
            }
            argv.push(tok.to_string());
        }
    }
    if let Some(bitrate) = bitrate {
        argv.push("--bitrate".into());
        argv.push(bitrate.clone());
    }
    if let Some(scale) = cursor_scale {
        argv.push("--cursor-scale".into());
        argv.push(scale.to_string());
    }

    let mut notes = cfg.notes(CONFIG_KEYS, DEPRECATED_CONFIG_KEYS);
    notes.extend(deprecated_flag_notes(&argv, DEPRECATED_FLAGS));
    notes.extend(value_notes.into_inner());

    // Re-parse through clap so every value is validated exactly as a CLI arg
    // would be (SocketAddr, numeric ranges, mutually-exclusive checks).
    let args = Args::try_parse_from(&argv)
        .with_context(|| format!("config file {} produced invalid settings", path.display()))?;
    Ok((args, notes))
}

/// Bridged `config.env` keys that are on/off switches (see
/// `args_from_config_with_notes`).
const BRIDGED_ON_OFF_KEYS: &[&str] = &[
    "AUTO_RECONNECT",
    "BLANK_RECOVERY",
    "BLANK_RECOVERY_REACTIVATE",
    "CAMERA_DUMP",
    "CONN_GUARD",
    "DETACH_RESTART_ON_STUCK",
    "GUARD_EXEMPT_LOOPBACK",
    "HEALTH_CHECK",
    "MACRDP_AUDIT_JSON",
    "MIC_DUMP",
];

/// Every `config.env` key the loader can read. A key is read only in some
/// configurations (`VD_WIDTH` only with a virtual display, `CAPTURE_PRIMARY`
/// only without `PRIMARY_MODE`), so "unknown" means "not in this list", not
/// "not looked up this time". A test keeps it equal to the keys the loader
/// reads; add a new key here when the loader starts reading it.
const CONFIG_KEYS: &[&str] = &[
    "ADAPTIVE_BITRATE",
    "ALT_BACKTICK_SWITCH",
    "ALT_Q_QUIT",
    "ALT_SPACE_SPOTLIGHT",
    "ALT_TAB_SWITCH",
    "APP_SWITCHER_HUD",
    "AUDIT_FILE",
    "AUDIT_LOG",
    "AUTO_RECONNECT",
    "AUTO_UNLOCK",
    "BIND",
    "BITRATE",
    "BLANK_RECOVERY",
    "BLANK_RECOVERY_ARM_MS",
    "BLANK_RECOVERY_ESTABLISHED_MAX_WAIT_MS",
    "BLANK_RECOVERY_ESTABLISHED_MIN_QOE",
    "BLANK_RECOVERY_ESTABLISHED_REPORTS",
    "BLANK_RECOVERY_ESTABLISHED_WALL_REPORTS",
    "BLANK_RECOVERY_HEAL_CONFIRM_MS",
    "BLANK_RECOVERY_MAX_ATTEMPTS",
    "BLANK_RECOVERY_MAX_CONSECUTIVE_DROPS",
    "BLANK_RECOVERY_MAX_RTT_MS",
    "BLANK_RECOVERY_MAX_WAIT_MS",
    "BLANK_RECOVERY_MIN_QOE",
    "BLANK_RECOVERY_MIN_RENDER_REPORTS",
    "BLANK_RECOVERY_MIN_WALL_REPORTS",
    "BLANK_RECOVERY_POST_ATTEMPT_WINDOW_MS",
    "BLANK_RECOVERY_POST_ATTEMPT_ZEROS",
    "BLANK_RECOVERY_REACTIVATE",
    "BLANK_RECOVERY_RETRY_MS",
    "CAMERA_DUMP",
    "CAPTURE_NV12",
    "CAPTURE_PRIMARY",
    "CONN_GUARD",
    "CURSOR_SCALE",
    "DETACH_RESTART_ON_STUCK",
    "ENABLE_AAC",
    "ENABLE_CAMERA_REDIRECTION",
    "ENABLE_DRIVE_REDIRECTION",
    "ENABLE_H264",
    "ENABLE_LOSSY_AUDIO",
    "ENABLE_MAC_POINTER_MOVES",
    "ENABLE_MICROPHONE_REDIRECTION",
    "ENABLE_SMARTCARD_REDIRECTION",
    "ENABLE_UDP_MULTITRANSPORT",
    "ENABLE_USB_REDIRECTION",
    "EXTRA_FLAGS",
    "GUARD_COOLDOWN_BASE_SECS",
    "GUARD_COOLDOWN_MAX_SECS",
    "GUARD_EXEMPT_LOOPBACK",
    "GUARD_FAILFAST_SECS",
    "GUARD_FAIL_THRESHOLD",
    "GUARD_MAX_PENDING",
    "GUARD_RL_MAX",
    "GUARD_RL_WINDOW_SECS",
    "H264_MAX_UNACKED_FRAMES",
    "HEALTHCHECK_FAILURES",
    "HEALTHCHECK_INTERVAL_SECS",
    "HEALTHCHECK_TIMEOUT_SECS",
    "HEALTH_CHECK",
    "HIDPI",
    "KEYBOARD_LAYOUT",
    "LOCK_ON_DISCONNECT",
    "LOCK_ON_DISCONNECT_DELAY_MS",
    "LOG_DIR",
    "LOSSLESS_TEXT",
    "MACRDP_AUDIT_JSON",
    "MACRDP_AUDIT_LOG_MAX_BYTES",
    "MACRDP_AUDIT_LOG_MAX_FILES",
    "MAIN_DISPLAY_WHILE_CONNECTED",
    "MAP_CTRL_TO_CMD",
    "MAX_CLIENT_SIZE",
    "MIC_DUMP",
    "MULTI_MONITOR",
    "MULTI_MONITOR_MAX",
    "NETWORK_AUTODETECT",
    "NO_REMAP_APPS",
    "PASSWORD_FILE",
    "PRIMARY_MODE",
    "RELAY_FAILURE_WINDOW_SECS",
    "RELAY_MAX_FAILURES",
    "RELAY_SOCKET",
    "RESTORE_WINDOWS_ON_DISCONNECT",
    "REVERSE_SCROLL",
    "RICH_CLIPBOARD",
    "STATS_ENDPOINT",
    "TCP_DROP_SECS",
    "TLS_CERT",
    "TLS_KEY",
    "UDP_MIGRATE_EGFX",
    "UNMINIMIZE",
    "USB_PREFETCH_DEPTH",
    "USB_STREAM_STALL_MS",
    "USERNAME",
    "USE_KEYCHAIN",
    "VD_HEIGHT",
    "VD_HIDPI",
    "VD_WIDTH",
    "VIRTUAL_DISPLAY",
];

/// Deprecated `config.env` keys and what to use instead (docs/compatibility.md,
/// "How something is deprecated"). A deprecated key keeps working; startup
/// logs a warning naming the replacement. Remove an entry only together with
/// the key, in a major release.
const DEPRECATED_CONFIG_KEYS: &[(&str, &str)] = &[];

/// Deprecated command-line flags (also when given through `EXTRA_FLAGS`) and
/// what to use instead; same rules as [`DEPRECATED_CONFIG_KEYS`].
const DEPRECATED_FLAGS: &[(&str, &str)] = &[];

/// A parsed `config.env`.
struct ConfigFile {
    values: std::collections::HashMap<String, String>,
    /// In file order, for stable warnings.
    order: Vec<String>,
}

impl ConfigFile {
    /// Parse `key=value` lines: blank lines and `#` lines are skipped, a
    /// leading `export ` is allowed (the file used to be shell-sourced), one
    /// layer of matching quotes is removed, and, as in a shell, `#` after
    /// whitespace starts a comment unless it is inside the quotes. Before
    /// 0.19.3 such a comment became part of the value, so `KEY=1  # note` read
    /// as something other than 1 and an on/off key silently stayed off.
    ///
    /// Lines may end in `\n`, `\r\n` or `\r`, and a UTF-8 byte-order mark at
    /// the start is ignored (some Windows editors write one; it used to hide
    /// the first key).
    fn parse(text: &str) -> Self {
        let mut values = std::collections::HashMap::new();
        let mut order = Vec::new();
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        for line in text.split(['\n', '\r']) {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_string();
            let val = config_value(val.trim());
            if !values.contains_key(&key) {
                order.push(key.clone());
            }
            values.insert(key, val);
        }
        Self { values, order }
    }

    fn get(&self, key: &str) -> Option<&String> {
        self.values.get(key)
    }

    /// Warnings for keys not in `known` and for deprecated keys present.
    fn notes(&self, known: &[&str], deprecated: &[(&str, &str)]) -> Vec<String> {
        let mut notes = Vec::new();
        for key in &self.order {
            if let Some((_, instead)) = deprecated.iter().find(|(k, _)| k == key) {
                notes.push(format!("config.env key {key} is deprecated; use {instead}"));
            } else if !known.contains(&key.as_str()) {
                notes.push(format!(
                    "config.env key {key} is not one this version of macrdp reads; it has no \
                     effect (a typo, a removed key, or one from a newer release?)"
                ));
            }
        }
        notes
    }
}

/// One `config.env` value: surrounding quotes removed, and a trailing
/// `# comment` (after whitespace, outside the quotes) dropped. Pure;
/// unit-tested.
fn config_value(raw: &str) -> String {
    for q in ['"', '\''] {
        if let Some(rest) = raw.strip_prefix(q) {
            if let Some(end) = rest.find(q) {
                let after = rest[end + q.len_utf8()..].trim_start();
                if after.is_empty() || after.starts_with('#') {
                    return rest[..end].to_string();
                }
            }
            // An unmatched or mid-value quote: keep the value as written.
            return raw.to_string();
        }
    }
    let mut prev_space = false;
    for (i, c) in raw.char_indices() {
        if c == '#' && prev_space {
            return raw[..i].trim_end().to_string();
        }
        prev_space = c.is_whitespace();
    }
    raw.to_string()
}

/// Warnings for deprecated flags in `argv` (`--flag` or `--flag=value`).
fn deprecated_flag_notes(argv: &[String], deprecated: &[(&str, &str)]) -> Vec<String> {
    let mut notes = Vec::new();
    for (flag, instead) in deprecated {
        let used = argv
            .iter()
            .any(|a| a == flag || a.strip_prefix(flag).is_some_and(|r| r.starts_with('=')));
        if used {
            notes.push(format!("flag {flag} is deprecated; use {instead}"));
        }
    }
    notes
}

/// Log a startup credential failure once and write the auth-status file the
/// controller reads (#266). The caller then waits and re-reads the password
/// instead of exiting into a launchd KeepAlive restart loop.
fn report_auth_failure(
    err: &anyhow::Error,
    failure: auth_status::Failure,
    username: &str,
    status_dir: &Option<PathBuf>,
) {
    error!(
        error = format!("{err:#}"),
        reason = failure.code(),
        user = %username,
        "cannot start: no valid password for this Mac account. Waiting, and checking \
         again only when the stored password changes, so the account doesn't collect \
         failed logins. Re-enter it in the macrdp menu-bar controller, or fix the \
         Keychain entry"
    );
    if let Some(dir) = status_dir.as_deref() {
        if let Err(e) = auth_status::write(dir, failure, username) {
            warn!(error = %e, "could not write the auth-status file for the controller");
        }
    }
}

/// How often network auto-detect ticks IronRDP's auto-detect. Each tick
/// sends one RTT probe; every 8th starts a bandwidth measurement over the next
/// 4 ticks; a Network Characteristics Result goes out at most once a second.
const AUTODETECT_TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// Send `ServerEvent::AutoDetectRttRequest` every `period` until the server's
/// event channel closes. A tick sent while no session is served is discarded by
/// the server's accept loop (and by the drain before a takeover), so ticks
/// can't pile up and reach the next client as a burst of probes.
fn spawn_autodetect_ticker(
    events: tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>,
    period: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(period);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if events
                .send(ironrdp_server::ServerEvent::AutoDetectRttRequest)
                .is_err()
            {
                break;
            }
        }
    })
}

async fn async_main() -> Result<()> {
    let mut args = Args::parse();
    // Where the auth-status file goes for the controller (#266): beside the
    // config file when there is one, else the default config directory.
    let status_dir: Option<PathBuf> = args
        .config
        .as_deref()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| default_cert_dir().ok());
    // If launched with `--config <file>` (the LaunchAgent path), the file is the
    // sole source of truth — rebuild Args from it.
    let mut config_notes = Vec::new();
    if let Some(cfg_path) = args.config.clone() {
        (args, config_notes) = args_from_config_with_notes(&cfg_path)?;
    }
    // Deprecated flags given directly on the command line.
    config_notes.extend(deprecated_flag_notes(
        &std::env::args().collect::<Vec<_>>(),
        DEPRECATED_FLAGS,
    ));

    // Research spike (Phase-1b USB-redirection go/no-go): run the UserHCI probe
    // and exit before any server/auth/capture setup. Requires the signed+
    // provisioned entitled build; see src/usb_redirect/.
    if args.usb_spike {
        std::process::exit(usb_redirect::run_spike());
    }

    // RUST_LOG (if set and valid) always wins; see `logging::build_filter`.
    let mut log_notices = Vec::new();
    let filter = logging::build_filter(
        std::env::var("RUST_LOG").ok().as_deref(),
        args.verbose,
        &mut log_notices,
    );
    // Resolve the JSON audit-stream sink (SIEM/SOC): an explicit --audit-file /
    // AUDIT_FILE wins; otherwise MACRDP_AUDIT_JSON=1 enables it at the default
    // `<log-dir-or-~/Library/Logs>/macrdp-audit.log`. Off (None) by default, so the
    // logging setup is byte-identical unless an operator opts in.
    let audit_json_env = std::env::var("MACRDP_AUDIT_JSON").ok().is_some_and(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    });
    let audit_file: Option<PathBuf> = args.audit_file.clone().or_else(|| {
        if audit_json_env {
            let dir = args
                .log_dir
                .clone()
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Logs")))
                .unwrap_or_else(|| PathBuf::from("."));
            Some(dir.join("macrdp-audit.log"))
        } else {
            None
        }
    });
    logging::init(filter, args.log_dir.as_deref(), audit_file.as_deref());
    for note in &config_notes {
        warn!("{note}");
    }
    info!(version = version::version(), "macrdp starting");
    for w in &log_notices {
        warn!("{w}");
    }

    // Sweep leftovers from a PRIOR macrdp that died uncleanly (SIGKILL / panic /
    // power-loss skip Drop AND the signal handler, stranding NFS mounts + paste
    // temp dirs). Dead-pid-gated so it's safe with another instance live; on a
    // detached thread so a stale `umount` can never delay startup.
    #[cfg(target_os = "macos")]
    std::thread::spawn(|| {
        rdpdr::reap_stale();
        file_promise::reap_stale();
        file_promise_lazy::reap_stale();
    });

    // Arm the health-check watchdog on the long-lived, launchd-watched process
    // so a hung-but-alive runtime — which KeepAlive can't tell from a healthy
    // one — gets bounced into a restart. Skipped by default when interactive
    // (stdout is a TTY, e.g. `cargo run`, where nothing would restart a bounce).
    // MACRDP_HEALTHCHECK=0/1 overrides; see src/health.rs.
    if health::should_arm(
        std::io::stdout().is_terminal(),
        std::env::var("MACRDP_HEALTHCHECK").ok().as_deref(),
    ) {
        health::spawn(
            tokio::runtime::Handle::current(),
            health::HealthConfig::from_env(),
        );
    }

    // Opt-in loopback read-only live-telemetry endpoint (--stats-endpoint,
    // default OFF). When off, stats::global() returns None and every encode-path
    // update site is a no-op, so the default runtime path is unchanged.
    if args.stats_endpoint {
        let stats = crate::stats::enable();
        // The h264 path can't see the audio codec; seed it here from the args.
        stats
            .aac
            .store(args.enable_aac, std::sync::atomic::Ordering::Relaxed);
        match crate::stats::socket_path() {
            Some(path) => {
                tokio::spawn(crate::stats::serve(path, stats));
            }
            None => warn!("stats endpoint: HOME is not set, so there is no socket path"),
        }
    }

    if args.multi_monitor {
        let conflict = if !args.virtual_display {
            Some("needs --virtual-display")
        } else if args.capture_primary
            || args.detach_primary
            || args.shield_primary
            || args.make_primary
        {
            Some("doesn't work with the headless modes (--capture-primary, --detach-primary, --shield-primary, --make-primary) yet")
        } else if args.no_client_resolution {
            Some("needs the client's resolution (drop --no-client-resolution)")
        } else {
            None
        };
        if let Some(why) = conflict {
            return Err(anyhow!("--multi-monitor {why}"));
        }
        warn!(
            "--multi-monitor is EXPERIMENTAL: a multi-monitor client gets one virtual display, \
             capture and H.264 surface per monitor"
        );
    }
    if args.virtual_display_hidpi.is_some() && !args.virtual_display {
        return Err(anyhow!(
            "--virtual-display-hidpi requires --virtual-display"
        ));
    }
    if args.make_primary && !args.virtual_display {
        return Err(anyhow!(
            "--make-primary requires --virtual-display (it promotes the \
             virtual display to be the system's primary)"
        ));
    }
    if args.detach_primary && !args.virtual_display {
        return Err(anyhow!(
            "--detach-primary requires --virtual-display (you'd be left \
             with no usable display otherwise)"
        ));
    }
    if args.capture_primary && !args.virtual_display {
        return Err(anyhow!(
            "--capture-primary requires --virtual-display (you'd be left \
             with no usable display otherwise)"
        ));
    }
    if args.shield_primary && !args.virtual_display {
        return Err(anyhow!(
            "--shield-primary requires --virtual-display (you'd be left \
             with no usable display otherwise)"
        ));
    }
    // All three headless mechanisms fight over the same display arrangement,
    // so exactly one may be active. Checked pairwise so the error names the
    // actual conflict.
    if args.capture_primary && args.detach_primary {
        return Err(anyhow!(
            "--capture-primary and --detach-primary are mutually exclusive \
             (pick one mechanism for going headless)"
        ));
    }
    if args.shield_primary && args.detach_primary {
        return Err(anyhow!(
            "--shield-primary and --detach-primary are mutually exclusive \
             (pick one mechanism for going headless)"
        ));
    }
    if args.shield_primary && args.capture_primary {
        return Err(anyhow!(
            "--shield-primary and --capture-primary are mutually exclusive \
             (pick one mechanism for going headless)"
        ));
    }
    if args.main_display_while_connected {
        if !args.virtual_display {
            return Err(anyhow!(
                "--main-display-while-connected needs --virtual-display"
            ));
        }
        if args.detach_primary || args.capture_primary || args.shield_primary || args.make_primary {
            return Err(anyhow!(
                "--main-display-while-connected is for plain --virtual-display mode: the \
                 headless modes (and --make-primary) already make the virtual display main"
            ));
        }
    }
    if args.restore_windows_on_disconnect && !args.virtual_display {
        warn!("--restore-windows-on-disconnect has no effect without --virtual-display; ignoring");
    }
    if (args.lock_on_disconnect || args.auto_unlock)
        && !(args.detach_primary || args.capture_primary || args.shield_primary)
    {
        warn!(
            "--lock-on-disconnect / --auto-unlock have no effect without \
             --detach-primary, --capture-primary or --shield-primary (they need \
             the headless session watcher); ignoring"
        );
    }
    if args.lock_on_disconnect {
        match screen_lock_delay_is_immediate() {
            Some(false) => warn!(
                "--lock-on-disconnect is set, but this account's \"require \
                 password after sleep or screen saver begins\" delay is not \
                 Immediately — `open ScreenSaverEngine.app` will start the \
                 screen saver without actually requiring a password to get \
                 back in, so the Mac won't really be locked. Set it with \
                 System Settings, or `sudo sysadminctl -screenLock \
                 immediate -password <password>`; macrdp does not change \
                 this setting itself."
            ),
            Some(true) => {}
            None => warn!(
                "--lock-on-disconnect is set, but macrdp couldn't confirm \
                 this account's screen-lock delay is Immediately (the \
                 `sysadminctl -screenLock status` check failed) — if it \
                 isn't, the Mac won't really be locked. See \
                 docs/known-quirks.md."
            ),
        }
    }

    // Shared slots so the signal handler and the session-transition
    // watcher can drop the display RAII guards before process::exit and
    // actually restore the user's setup. Populated later if the
    // corresponding flag is set.
    let primary_override: std::sync::Arc<
        std::sync::Mutex<Option<virtual_display::PrimaryOverride>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));
    let detached_primary: std::sync::Arc<
        std::sync::Mutex<Option<virtual_display::DetachedPrimary>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));
    let captured_primary: std::sync::Arc<
        std::sync::Mutex<Option<virtual_display::CapturedPrimary>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));
    let shielded_primary: std::sync::Arc<
        std::sync::Mutex<Option<virtual_display::ShieldedPrimary>>,
    > = std::sync::Arc::new(std::sync::Mutex::new(None));

    // Install signal handling before anything touches ScreenCaptureKit. Once an
    // SCK capture stream is live, macOS framework threads can leave the process
    // unkillable by Ctrl-C; a forced exit on SIGINT/SIGTERM sidesteps that — and
    // any other non-cooperative native threads — instead of relying on the
    // tokio runtime to unwind cleanly.
    //
    // The display RAII guards (PrimaryOverride / DetachedPrimary) are
    // dropped here first so the user's layout is restored before exit.
    // Without this, Ctrl-C would leave the virtual display promoted or
    // the built-in panel disabled until logout.
    let cleanup_primary = primary_override.clone();
    let cleanup_detach = detached_primary.clone();
    let cleanup_capture = captured_primary.clone();
    let cleanup_shield = shielded_primary.clone();
    // Signal and idle permission restarts can race. Run the same cleanup
    // exactly once, before process::exit bypasses the display guards' Drop.
    let cleanup = move || {
        if let Some(ovr) = cleanup_detach.lock().expect("detach mutex poisoned").take() {
            drop(ovr); // re-enables the built-in display
        }
        if let Some(ovr) = cleanup_capture
            .lock()
            .expect("capture mutex poisoned")
            .take()
        {
            drop(ovr); // releases captured displays
        }
        if let Some(ovr) = cleanup_shield.lock().expect("shield mutex poisoned").take() {
            drop(ovr); // lowers the shield windows
        }
        if let Some(ovr) = cleanup_primary
            .lock()
            .expect("primary mutex poisoned")
            .take()
        {
            drop(ovr); // restores display arrangement
        }
        // Lazy paste leaves NSFilePresenters registered + a temp dir on
        // disk + URLs on NSPasteboard. Process::exit skips Drop on the
        // cliprdr backend, so flush that state explicitly. No-op if
        // MacCliprdr was never constructed.
        #[cfg(target_os = "macos")]
        file_promise_lazy::shutdown_cleanup();
        // RDPDR NFS volumes are unmounted on disconnect by Surface::Drop, but
        // process::exit (below) skips Drop — so unmount any still-mounted ones
        // here, or a signal stop strands them pointing at the dead server.
        rdpdr::shutdown_cleanup();
        std::process::exit(0);
    };
    let once = std::sync::Once::new();
    let shutdown = Arc::new(move || once.call_once(&cleanup));
    let on_signal = shutdown.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        info!("shutdown signal received — exiting");
        on_signal();
    });

    // Credentials first (#266): read and check the password BEFORE any setup
    // with side effects (sleep blocker, virtual display, helper processes), so a
    // wrong password costs nothing but the check itself. Under launchd a failure
    // does not exit: KeepAlive would restart it every ~10 s, each restart another
    // failed check against the Mac account. See src/auth_status.rs.
    let username = args
        .username
        .clone()
        .or_else(|| std::env::var("USER").ok())
        .ok_or_else(|| anyhow!("no username: pass --username or set $USER"))?;
    // Only the Keychain and a password file can change while we wait; the
    // terminal prompt and --password are one-shot, so they never wait.
    let pollable = args.keychain || args.password_file.is_some();
    let park = pollable
        && auth_status::should_park(
            std::io::stdout().is_terminal(),
            std::env::var("MACRDP_PARK_ON_AUTH_FAILURE").ok().as_deref(),
        );
    let mut cli_password = args.password.take();
    // The password the account check last rejected. While parked, PAM runs
    // again only once the stored password differs from it, so waiting adds no
    // failed logins; a missing or unreadable password is re-read with no PAM.
    let mut rejected: Option<Zeroizing<String>> = None;
    let mut reported: Option<auth_status::Failure> = None;
    let password: Zeroizing<String> = loop {
        let read: Result<Zeroizing<String>> = if args.keychain {
            read_password_from_keychain(&username)
        } else if let Some(path) = args.password_file.as_deref() {
            read_password_file(path)
        } else if let Some(p) = cli_password.take() {
            warn!(
                "--password is visible to any local user via `ps` and may be saved in \
                 shell history; prefer --keychain (headless) or the interactive prompt. \
                 Kept only for compatibility / scripted tests."
            );
            Ok(Zeroizing::new(p))
        } else {
            rpassword::prompt_password(format!("Password for {username}: "))
                .map(Zeroizing::new)
                .context("read password from terminal")
        };
        let (failure, err) = match read {
            Err(e) => (auth_status::Failure::NoPassword, e),
            Ok(p) => {
                if !auth_status::should_check(rejected.as_ref().map(|r| r.as_str()), &p) {
                    // Same password the check already rejected: no new check,
                    // keep waiting (the report below runs only on a change of
                    // reason, e.g. after the entry briefly went missing).
                    (
                        auth_status::Failure::WrongPassword,
                        anyhow!("the stored password is still the one the account check rejected"),
                    )
                } else if args.skip_auth {
                    break p;
                } else {
                    if rejected.is_some() {
                        info!(user = %username, "the stored password changed — checking it again");
                    }
                    match auth::authenticate(&username, p.as_str())
                        .with_context(|| format!("PAM auth failed for {username}"))
                    {
                        Ok(()) => {
                            info!(user = %username, "PAM auth ok");
                            break p;
                        }
                        Err(e) => {
                            rejected = Some(p);
                            (auth_status::Failure::WrongPassword, e)
                        }
                    }
                }
            }
        };
        if !park {
            return Err(err);
        }
        if reported != Some(failure) {
            report_auth_failure(&err, failure, &username, &status_dir);
            reported = Some(failure);
        }
        tokio::time::sleep(auth_status::POLL_INTERVAL).await;
    };
    if reported.is_some() {
        info!(user = %username, "a valid password is available now — starting");
    }
    // Arc'd so the reconnect-time auto-unlock watcher (below) can reuse this
    // exact validated credential without a second Keychain read — works
    // identically regardless of which branch above produced it.
    let password: Arc<Zeroizing<String>> = Arc::new(password);
    if args.skip_auth {
        // --skip-auth is a dev-only escape hatch. Refuse it whenever the
        // listener is reachable beyond loopback so a fat-fingered config
        // can't accidentally expose an unauth'd RDP server to the LAN.
        if !args.bind.ip().is_loopback() {
            return Err(anyhow!(
                "--skip-auth refused on non-loopback bind {} — \
                 remove --skip-auth or rebind to 127.0.0.1",
                args.bind,
            ));
        }
        warn!(
            "--skip-auth set; using the given password verbatim without PAM check (loopback only)"
        );
    }
    if let Some(dir) = status_dir.as_deref() {
        if let Err(e) = auth_status::clear(dir) {
            warn!(error = %e, "could not remove the stale auth-status file");
        }
    }

    let session_tracker = capture::SessionTracker::default();
    #[cfg(target_os = "macos")]
    let permission_activity = permissions::ActivityHook::default();
    #[cfg(target_os = "macos")]
    {
        if !args.allow_sleep {
            prevent_sleep();
        }
        permissions::start(
            session_tracker.clone(),
            permission_activity.clone(),
            shutdown,
        );
    }
    #[cfg(not(target_os = "macos"))]
    tracing::warn!("Built for a non-macOS target — capture is a static-rectangle stub.");

    // Allocate the virtual display BEFORE anything else queries SCK, so
    // it's visible in SCShareableContent's enumeration when capture
    // resolves the displayID. Held in main's scope so its Drop runs on
    // normal exit (signal-driven exit goes through std::process::exit
    // and skips Drop, but macOS reaps virtual displays when the owning
    // process dies, so cleanup still happens — just not via Drop).
    // Arc<Mutex<>> because the display is shared with `CaptureDisplay` for
    // live client-driven resize: the capture side re-modes it via
    // `VirtualDisplay::resize` when the client's window size changes. This
    // scope still holds a clone for the lifetime/teardown semantics
    // described above.
    // Capture the built-in/physical main display id BEFORE the virtual display
    // exists — at this point CGMainDisplayID is the physical panel (the vd is
    // created next and, under --capture-primary, only becomes main mid-session).
    // Used as the sweep target for --restore-windows-on-disconnect. macOS-only.
    #[cfg(target_os = "macos")]
    let physical_main_id: u32 = core_graphics::display::CGDisplay::main().id;
    #[cfg(not(target_os = "macos"))]
    let physical_main_id: u32 = 0;
    main_display::set_physical_main(physical_main_id);

    // Where the last session size is remembered (virtual display with
    // client-resolution auto-adopt only; src/last_size.rs).
    let last_size_path = (args.virtual_display && !args.no_client_resolution)
        .then(default_cert_dir)
        .and_then(Result::ok)
        .map(|dir| last_size::path_in(&dir));

    // The client's desktop scale factor, filled by the server per connection;
    // only consulted (and only wired to the server) for --virtual-display-hidpi=auto.
    let client_scale_factor = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let vd_hidpi = match args.virtual_display_hidpi {
        None => virtual_display::HidpiPolicy::Off,
        Some(VdHidpiArg::On) => virtual_display::HidpiPolicy::On,
        Some(VdHidpiArg::Auto) => virtual_display::HidpiPolicy::Auto(client_scale_factor.clone()),
    };
    let mut vd_configured: Option<(u16, u16)> = None;
    let virtual_display: Option<Arc<std::sync::Mutex<virtual_display::VirtualDisplay>>> =
        if args.virtual_display {
            let w = args
                .width
                .ok_or_else(|| anyhow!("--virtual-display requires --width"))?;
            let h = args
                .height
                .ok_or_else(|| anyhow!("--virtual-display requires --height"))?;
            // With client-resolution auto-adopt, start at the size the last
            // client was served, so its next first connect needs no re-mode
            // (src/last_size.rs).
            let remembered = last_size_path.as_deref().and_then(|p| {
                last_size::load(p, args.max_client_size.unwrap_or(DEFAULT_MAX_CLIENT_SIZE))
            });
            // A HiDPI panel's shape stays that of the configured size.
            virtual_display::set_panel_size_px(u32::from(w), u32::from(h));
            let configured = (w, h);
            vd_configured = Some(configured);
            let (w, h) = match remembered {
                Some((rw, rh)) if (rw, rh) != (w, h) => {
                    info!(
                        width = rw,
                        height = rh,
                        configured_width = w,
                        configured_height = h,
                        "virtual display starts at the last session's size"
                    );
                    (rw, rh)
                }
                _ => (w, h),
            };
            // 60 Hz: real displays bottom out around 24 Hz. Refresh rate is
            // metadata here (capture cadence is governed by --fps); pass a
            // safe value so CGVirtualDisplay doesn't reject the mode.
            // Before any client: --width/--height are Retina pixels (the UI at
            // half that), for `auto` too. Each connection then picks its own
            // UI scale in `CaptureDisplay::sync_virtual_display`.
            let create = |(w, h): (u16, u16)| {
                virtual_display::VirtualDisplay::new(
                    u32::from(w),
                    u32::from(h),
                    60,
                    vd_hidpi.capable(),
                    if vd_hidpi.capable() { 2 } else { 1 },
                )
            };
            // The remembered size came from a client: if the display can't be
            // created at it, forget it and use the configured size, rather
            // than failing every start until someone deletes the file.
            let vd = match create((w, h)) {
                Ok(vd) => vd,
                Err(e) if (w, h) != configured => {
                    warn!(
                        error = format!("{e:#}"),
                        width = w,
                        height = h,
                        "couldn't create the virtual display at the last session's size; \
                         using the configured size"
                    );
                    if let Some(p) = last_size_path.as_deref() {
                        let _ = std::fs::remove_file(p);
                    }
                    create(configured).context("attaching virtual display")?
                }
                Err(e) => return Err(e).context("attaching virtual display"),
            };
            info!(
                display_id = vd.display_id(),
                origin = ?vd.origin_pts(),
                size = ?vd.size_pts(),
                hidpi = virtual_display::is_hidpi_virtual_display(vd.display_id()),
                "virtual display attached — the RDP session uses this surface; \
                 your primary panel is untouched"
            );
            Some(Arc::new(std::sync::Mutex::new(vd)))
        } else {
            None
        };
    // (headless modes) After the last client leaves, put the virtual display
    // back at its configured size when the Mac's own screen mirrors it, so
    // that screen (and its lock screen) isn't left at a phone's size.
    let vd_idle_restore: Option<Arc<dyn Fn() + Send + Sync>> = match (
        virtual_display.clone(),
        vd_configured,
    ) {
        (Some(vd), Some((w, h))) => {
            let ui_scale = if vd_hidpi.capable() { 2 } else { 1 };
            let sessions = session_tracker.clone();
            let last_size_path = last_size_path.clone();
            Some(Arc::new(move || {
                // Held for the whole re-mode (usually about 2 s, up to ~15 s
                // when macOS is slow to take it). A client connecting now
                // waits for it in capture setup; one that got there first is
                // seen by `in_use`, and keeps its size.
                let mut vd = vd.lock().unwrap_or_else(|e| e.into_inner());
                if sessions.in_use() {
                    return;
                }
                match vd.restore_idle_size(u32::from(w), u32::from(h), ui_scale) {
                    Ok(true) => {
                        // So a restart doesn't bring the client's size back.
                        if let Some(p) = last_size_path.as_deref() {
                            last_size::save(p, w, h);
                        }
                        info!(
                            width = w,
                            height = h,
                            ui_scale,
                            "virtual display back at its configured size while no client is connected"
                        );
                    }
                    Ok(false) => {}
                    Err(e) => warn!(
                        error = format!("{e:#}"),
                        "couldn't put the virtual display back at its configured size"
                    ),
                }
            }))
        }
        _ => None,
    };

    if let Some(vd) = &virtual_display {
        mirror_watch::spawn(
            Arc::clone(vd),
            session_tracker.clone(),
            args.shield_primary && virtual_display::shield_keeps_physical_main(),
        );
        if args.shield_primary {
            mirror_watch::spawn_shield_watch(shielded_primary.clone());
        }
    }

    // --detach-primary / --capture-primary are lazy: the headless
    // mechanism is only engaged once a client actually connects. A
    // session-transition watcher installs the corresponding RAII
    // guard on 0→≥1 client transitions and drops it on ≥1→0. Both
    // flags subsume --make-primary (each puts the virtual display
    // at (0,0)), so if both are set, only the lazy path runs.

    let headless = args.detach_primary || args.capture_primary || args.shield_primary;
    // (--lock-on-disconnect) Connection activity the pending lock consults so
    // it doesn't fire under a reconnect's handshake. None when the flag is off.
    let lock_activity = args
        .lock_on_disconnect
        .then(|| Arc::new(lock_activity::ConnectionActivity::default()));
    // Auto-unlock is opt-in (--auto-unlock / config AUTO_UNLOCK=1), and
    // additionally skipped entirely under --skip-auth, since in that mode
    // `password` was never validated by PAM and isn't trustworthy to
    // auto-type (see attempt_auto_unlock's docs).
    let auto_unlock = args.auto_unlock && !args.skip_auth;
    if args.auto_unlock && args.skip_auth {
        warn!("--auto-unlock has no effect under --skip-auth; ignoring");
    }
    if args.detach_primary {
        let vd = Arc::clone(
            virtual_display
                .as_ref()
                .expect("checked above when --detach-primary"),
        );
        spawn_primary_overlay_watcher(
            "detach",
            vd,
            session_tracker.clone(),
            detached_primary.clone(),
            virtual_display::DetachedPrimary::install,
            args.restore_windows_on_disconnect,
            physical_main_id,
            lock_activity.clone(),
            false,
            Arc::clone(&password),
            auto_unlock,
            None,
            vd_idle_restore.clone(),
        );
    } else if args.capture_primary {
        let vd = Arc::clone(
            virtual_display
                .as_ref()
                .expect("checked above when --capture-primary"),
        );
        spawn_primary_overlay_watcher(
            "capture",
            vd,
            session_tracker.clone(),
            captured_primary.clone(),
            virtual_display::CapturedPrimary::install,
            args.restore_windows_on_disconnect,
            physical_main_id,
            lock_activity.clone(),
            false,
            Arc::clone(&password),
            auto_unlock,
            None,
            vd_idle_restore.clone(),
        );
    } else if args.shield_primary {
        let vd = Arc::clone(
            virtual_display
                .as_ref()
                .expect("checked above when --shield-primary"),
        );
        spawn_primary_overlay_watcher(
            "shield",
            vd,
            session_tracker.clone(),
            shielded_primary.clone(),
            virtual_display::ShieldedPrimary::install,
            args.restore_windows_on_disconnect,
            physical_main_id,
            lock_activity.clone(),
            true,
            Arc::clone(&password),
            auto_unlock,
            None,
            vd_idle_restore.clone(),
        );
    } else if args.virtual_display
        && (args.restore_windows_on_disconnect || args.main_display_while_connected)
    {
        // Plain --virtual-display: nothing to install on connect; the watcher
        // moves windows (onto the virtual display on connect, back to the Mac's
        // screen on disconnect) and, with --main-display-while-connected, gives
        // the main display back on disconnect (src/main_display.rs; the session
        // arrangement itself happens when its displays are set up). Lock and
        // auto-unlock stay headless-only.
        let vd = Arc::clone(
            virtual_display
                .as_ref()
                .expect("checked: --virtual-display"),
        );
        fn no_overlay(_vd_id: u32) -> Result<()> {
            Ok(())
        }
        if args.main_display_while_connected {
            spawn_primary_overlay_watcher(
                "windows",
                vd,
                session_tracker.clone(),
                Arc::new(std::sync::Mutex::new(None::<main_display::Guard>)),
                main_display::Guard::install,
                // Windows open on the virtual display while it's main; bring
                // them back to the Mac's screen on disconnect (and onto the
                // virtual display on connect), or they'd be stranded there.
                true,
                physical_main_id,
                None,
                false,
                Arc::clone(&password),
                false,
                Some(main_display::restore),
                None,
            );
        } else {
            spawn_primary_overlay_watcher(
                "windows",
                vd,
                session_tracker.clone(),
                Arc::new(std::sync::Mutex::new(None::<()>)),
                no_overlay,
                true,
                physical_main_id,
                None,
                false,
                Arc::clone(&password),
                false,
                None,
                None,
            );
        }
        if args.make_primary {
            warn!("--make-primary is ignored with --restore-windows-on-disconnect in plain mode");
        }
    } else if args.make_primary {
        let vd_id = virtual_display
            .as_ref()
            .expect("checked above when --make-primary")
            .lock()
            .expect("virtual display mutex poisoned")
            .display_id();
        match virtual_display::PrimaryOverride::install(vd_id)
            .context("promoting virtual display to primary")?
        {
            Some(ovr) => {
                info!(
                    "virtual display promoted to primary — menu bar and new \
                     windows move there. Original layout restored on exit \
                     (or at next logout)."
                );
                *primary_override.lock().expect("override mutex poisoned") = Some(ovr);
            }
            None => {
                info!(
                    "virtual display is already the system primary (macOS \
                     auto-placed it at origin) — no override needed"
                );
            }
        }
    }

    let cert_dir = match args.cert_dir.clone() {
        Some(p) => p,
        None => default_cert_dir()?,
    };
    // Operator-supplied cert/key are all-or-nothing: one without the other is a
    // config error (we won't guess the missing half or silently self-sign).
    if args.cert.is_some() != args.key.is_some() {
        return Err(anyhow!(
            "--cert and --key must be supplied together (or neither, for the self-signed default)"
        ));
    }
    let TlsMaterial {
        acceptor: tls,
        spki_der,
        config: udp_tls_config,
        cert_der: udp_cert_der,
        key_der: udp_key_der,
    } = make_tls_acceptor(&cert_dir, args.cert.as_deref(), args.key.as_deref())?;

    // Resolve desktop dimensions + geometry. Three paths:
    //   - virtual display: width/height are already enforced as required
    //     above; geometry comes from the vdisplay's CGDisplayBounds.
    //   - primary panel, no --width/--height override: query SCK for
    //     native size and use CGDisplay::main() for the point-space bounds.
    //   - primary panel with override: use the override + main geometry.
    let (width, height, capture_display_id, screen_size_pts) = if let Some(vd) = &virtual_display {
        let vd = vd.lock().expect("virtual display mutex poisoned");
        // The size the display was created at: the last session's (see
        // last_size.rs) or --width/--height, both required earlier.
        let (w, h) = match vd.mode_px() {
            (pw, ph) if pw > 0 && ph > 0 => (
                u16::try_from(pw).unwrap_or(u16::MAX),
                u16::try_from(ph).unwrap_or(u16::MAX),
            ),
            _ => (
                args.width
                    .expect("checked above when --virtual-display set"),
                args.height
                    .expect("checked above when --virtual-display set"),
            ),
        };
        // Re-query CGDisplayBounds rather than trusting the cached
        // values from VirtualDisplay creation: if --make-primary
        // moved the display to (0, 0), the cached size is fine but
        // we want a fresh read for parity with the input handler.
        #[cfg(target_os = "macos")]
        let size = {
            let b = core_graphics::display::CGDisplay::new(vd.display_id()).bounds();
            (b.size.width, b.size.height)
        };
        #[cfg(not(target_os = "macos"))]
        let size = vd.size_pts();
        info!(
            width = w,
            height = h,
            display_id = vd.display_id(),
            "desktop size (virtual display)"
        );
        (w, h, Some(vd.display_id()), size)
    } else {
        let detected = primary_display_size().await?;
        let mut w = args
            .width
            .or(detected.map(|(w, _)| w))
            .unwrap_or(FALLBACK_WIDTH);
        let mut h = args
            .height
            .or(detected.map(|(_, h)| h))
            .unwrap_or(FALLBACK_HEIGHT);
        // --hidpi: capture at the display's backing (Retina) pixel resolution
        // instead of logical points, unless the user pinned an explicit
        // --width/--height (in which case they've chosen the size themselves).
        #[cfg(target_os = "macos")]
        if args.hidpi && args.width.is_none() && args.height.is_none() {
            if let Some((bw, bh)) = primary_backing_size() {
                info!(
                    points_w = w,
                    points_h = h,
                    backing_w = bw,
                    backing_h = bh,
                    "--hidpi: capturing at backing pixel resolution"
                );
                w = bw;
                h = bh;
            } else {
                warn!("--hidpi: could not read backing pixel size; staying at logical points");
            }
        }
        if let Some((dw, dh)) = detected {
            info!(
                width = w,
                height = h,
                detected_w = dw,
                detected_h = dh,
                "desktop size"
            );
        } else {
            info!(width = w, height = h, "desktop size (no display detected)");
        }
        let (_origin, size) = primary_screen_geometry();
        (w, h, None, size)
    };

    // Frame rate: explicit --fps wins; otherwise 60 for H.264 (mstsc holds a
    // ~2-frame presentation buffer, so 60fps keeps typing latency low) or 15 for
    // the legacy bitmap path (which has no such buffer and is bandwidth-heavier).
    let fps = args.fps.unwrap_or(if args.enable_h264 { 60 } else { 15 });

    // Live session desktop size, shared by capture, input scaling, and the
    // H.264 pipeline. Starts at the size resolved above; when `auto_size`
    // is on, `CaptureDisplay::request_initial_size` overwrites it with the
    // client's requested resolution at connect time.
    let desktop_size = capture::SharedDesktopSize::new(width, height);

    // Adopt the client's requested resolution at connect (and re-mode to
    // match on a live resize). Two cases:
    //   - Virtual display: --width/--height are the display's INITIAL size,
    //     not a pin — adopt the client's request and re-mode the virtual
    //     display to match, so a phone and a laptop each get a crisp 1:1
    //     desktop (and their mouse coords, sent in the client's own size,
    //     map correctly). --hidpi is inert on this path.
    //   - Mirror-primary: adopt only when nothing pins the size
    //     (--width/--height pin a size, --hidpi pins backing pixels).
    // --no-client-resolution opts out in both cases — the virtual display
    // then stays fixed at --width/--height; mirror-primary serves native.
    let auto_size = !args.no_client_resolution
        && if args.virtual_display {
            true
        } else {
            !args.hidpi && args.width.is_none() && args.height.is_none()
        };
    if auto_size {
        info!(
            "client-resolution auto-adopt enabled — the session will be served at \
             the resolution the client requests{} (--no-client-resolution disables)",
            if args.virtual_display {
                ", re-moding the virtual display to match"
            } else {
                ""
            }
        );
    }

    // Video-path heads-up. With H.264 (the default) the active vs AVC420-fallback cases
    // are logged later (h264.rs, once the client's EGFX caps are known); the only
    // gap is the h264-disabled case, which never reaches that code — so name the
    // legacy path and point at the crisp option here. Answers the common "the
    // picture is grainy / not sure what codec it negotiated" question.
    if !args.enable_h264 {
        info!(
            "video codec: legacy bitmap path (RemoteFX/QOI/NSCodec/raw, client-negotiated), \
             because H.264 is off (--no-h264 or ENABLE_H264=0). Without it, capable clients \
             (mstsc, Microsoft Remote Desktop, FreeRDP, Thincast) get H.264 (AVC420 over EGFX)."
        );
        if args.capture_nv12 {
            warn!("--capture-nv12 has no effect with --no-h264; capturing BGRA");
        }
    }

    // Lossless text refinement (src/refine.rs): H.264 only, and not with NV12
    // capture (the picture is 4:2:0 already).
    let lossless_text = args.enable_h264 && !args.no_lossless_text && !args.capture_nv12;
    let lossless_why = if lossless_text {
        "text and UI tiles are sent again with ClearCodec when the screen is quiet \
         (single-monitor sessions; --no-lossless-text turns it off)"
    } else if !args.enable_h264 {
        "needs H.264 (off: --no-h264)"
    } else if args.no_lossless_text {
        "--no-lossless-text"
    } else {
        "--capture-nv12 delivers 4:2:0 pictures"
    };
    info!(
        on = lossless_text,
        "lossless text refinement: {lossless_why}"
    );

    crate::input::set_unminimize_on_switch(args.unminimize_on_switch);
    crate::input::set_alt_tab_switch(args.alt_tab_switch);
    crate::input::set_alt_backtick_switch(args.alt_backtick_switch);
    crate::input::set_alt_space_spotlight(args.alt_space_spotlight);
    crate::cursor::moves::set_enabled(args.enable_mac_pointer_moves);
    crate::input::set_alt_q_quit(args.alt_q_quit);
    crate::input::set_app_switcher_hud(args.app_switcher_hud);
    crate::input::set_map_ctrl_to_cmd(args.map_ctrl_to_cmd);
    crate::input::set_no_remap_apps(args.no_remap_apps.clone());
    crate::input::set_reverse_scroll(args.reverse_scroll);
    if args.reverse_scroll {
        info!("mouse-wheel direction reversed (--reverse-scroll)");
    }
    if args.map_ctrl_to_cmd {
        info!(
            no_remap_apps = ?args.no_remap_apps,
            "Ctrl→Cmd Windows-shortcut remap enabled (--map-ctrl-to-cmd)"
        );
    }
    // Event-driven frontmost-app tracking (catches activations AX polling
    // misses). Feeds the Ctrl→Cmd terminal suppression AND the app switcher's
    // MRU, so it's armed regardless of --map-ctrl-to-cmd.
    crate::input::init_focus_observer();
    // Early in startup: a hung app must not hold up the RDP server thread for
    // macOS's default 6 s per Accessibility call.
    crate::input::bound_ax_calls();

    // App-switcher HUD overlay helper (macOS-only). Tell it which display to
    // center on (the captured one) and spawn it; it idles until a Cmd+Tab. Held
    // for the process lifetime; the helper also self-exits if we die.
    // Shield helper (macOS-only). Spawned eagerly at startup rather than lazily
    // on first connect, so a missing/broken helper is a loud startup failure
    // instead of a silently-visible desktop at the moment a client arrives.
    // Held for the process lifetime; it also self-exits if we die.
    #[cfg(target_os = "macos")]
    let _shield_helper = if args.shield_primary {
        Some(spawn_shield_helper()?)
    } else {
        None
    };

    #[cfg(target_os = "macos")]
    let _hud_helper = if args.app_switcher_hud {
        let did =
            capture_display_id.unwrap_or_else(|| core_graphics::display::CGDisplay::main().id);
        crate::switcher_hud::set_display_id(did);
        spawn_hud_helper()
    } else {
        None
    };

    // Shared flag flipped true when EGFX is Soft-Synced onto a LOSSY UDP tunnel
    // (UDPFECL). The H.264 pipeline reads it to arm ack-driven IDR recovery; the
    // server flips it at the migration site. Cross-platform so the UDP listener
    // wiring below (which hands the same clone to the server) compiles on CI.
    let egfx_on_lossy_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Companion flag: EGFX migrated onto ANY UDP tunnel (reliable or lossy). The
    // H.264 pipeline reads it to enable frame-ack-lag backpressure (the UDP tunnel
    // has no socket pacing); the server flips it at the same migration site.
    let egfx_on_udp_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // EGFX-over-UDP → TCP watchdog request: the H.264 pipeline sets it true when the
    // reliable UDP tunnel wedges (acks silent while shipping); the server reads it to
    // flip EGFX routing back to TCP. Reset on reconnect (server side).
    let egfx_demigrate_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Adaptive-bitrate loss signal: cumulative reliable-tunnel retransmit count the
    // UDP listener bumps and the H.264 controller samples (deltas) to drive
    // congestion-responsive bitrate. Cross-platform so the listener wiring compiles
    // on CI; only read on the macOS H.264 path.
    let congestion_retransmits = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Kernel-measured TCP RTT (ms) of the most recently accepted connection,
    // written by the vendored server at accept (divergence 15). Drives the
    // link-aware blank-recovery gate + the adaptive-bitrate seed in h264.rs.
    // 0 = unknown.
    let link_rtt_ms = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));

    // EGFX/H.264 video pipeline (macOS-only; on unless --no-h264). One
    // clone drives the builder's GfxServerFactory (protocol side); another
    // rides on CaptureDisplay, where the capture loop feeds it BGRA frames.
    // --multi-monitor: written by `MonitorLayoutHook` when a client connects.
    let session_layout: multi_monitor::SessionLayout = Arc::default();
    let active_monitors: multi_monitor::ActiveMonitors = Arc::default();
    // Written by `MacClientHook` per connection, read by blank recovery.
    let mac_client = Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(target_os = "macos")]
    let gfx = args.enable_h264.then(|| {
        h264::Gfx::new(
            desktop_size.clone(),
            fps,
            args.bitrate.max(1).saturating_mul(1_000_000),
            args.keyframe_interval,
            args.h264_frames_in_flight.max(1),
            args.h264_max_unacked_frames,
            egfx_on_lossy_flag.clone(),
            egfx_on_udp_flag.clone(),
            egfx_demigrate_flag.clone(),
            args.adaptive_bitrate,
            congestion_retransmits.clone(),
            link_rtt_ms.clone(),
        )
        .with_session_layout(session_layout.clone())
        .with_mac_client(mac_client.clone())
        .with_lossless_text(lossless_text)
    });

    // On-change keyframes are off by default; --keyframe-on-change opts in.
    let keyframe_on_change = crate::capture::KeyframeOnChange {
        enabled: args.keyframe_on_change,
        change_pct: args.keyframe_change_pct,
        click_pct: args.keyframe_click_pct,
        click_window: std::time::Duration::from_millis(args.keyframe_click_window_ms),
    };

    // Mouse-click hint shared by the input handler (which records clicks) and
    // the H.264 capture path (which lowers its keyframe threshold briefly after
    // a click). Only allocated when the on-demand-keyframe feature is enabled.
    let click_signal =
        (args.enable_h264 && keyframe_on_change.enabled).then(crate::capture::ClickSignal::new);

    // Shared "client minimized / SuppressOutput" flag, read by the capture
    // backend (to gate frame emission) and the audio capture (to mute). The
    // server writes a new flag for each connection; `CaptureDisplay::updates`
    // puts that connection's flag into this slot.
    let display_suppressed = capture::SuppressedFlag::default();

    // Armed by the capture loop before a reactivation it triggers; cleared per
    // connection by `conn_hooks::AdoptResetHook` so a flag the previous client
    // left behind can't leak into the next one.
    let suppress_next_adopt = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Fast connect (`MACRDP_FAST_CONNECT`, default on): see
    // `CaptureDisplay::deferred_setup`. The disconnect handle is set once the
    // server is built, below.
    let deferred_setup = capture::fast_connect_enabled().then(capture::DeferredSetup::default);
    let display = CaptureDisplay {
        deferred_setup: deferred_setup.clone(),
        desktop_size: desktop_size.clone(),
        auto_size,
        stretch: args.stretch,
        fps,
        display_id: capture_display_id,
        screen_size_pts,
        // Virtual-display sessions drive the cursor into the virtual display's
        // off-panel coordinate region; warp it back to the primary on
        // disconnect so the local Mac mouse isn't stranded.
        warp_cursor_home: virtual_display.is_some(),
        cursor_scale: args.cursor_scale,
        // Every --virtual-display mode counts sessions: for its overlay or
        // windows watcher if it has one, and for mirror_watch.
        session_tracker: args.virtual_display.then(|| session_tracker.clone()),
        headless,
        #[cfg(target_os = "macos")]
        gfx: gfx.clone(),
        keyframe_on_change,
        click_signal: click_signal.clone(),
        flush_frames: args.flush_frames,
        capture_nv12: args.capture_nv12,
        display_suppressed: Some(display_suppressed.clone()),
        // Live in-session resize (client drags its window, sending an
        // MS-RDPEDISP monitor-layout PDU) — the counterpart to the
        // connect-time auto-adopt above. See `CaptureDisplay::request_layout`.
        pending_resize: capture::PendingResize::new(),
        max_client_size: {
            let (width, height) = args.max_client_size.unwrap_or(DEFAULT_MAX_CLIENT_SIZE);
            Some(ironrdp_server::DesktopSize { width, height })
        },
        suppress_next_adopt: Arc::clone(&suppress_next_adopt),
        // Shared so a live client resize can re-mode the display; None on
        // the mirror-primary path (no virtual display to re-mode).
        virtual_display: virtual_display.clone(),
        vd_hidpi: vd_hidpi.clone(),
        session_layout: session_layout.clone(),
        last_size_path: last_size_path.clone(),
        active_monitors: active_monitors.clone(),
        extra_displays: args.multi_monitor.then(|| {
            Arc::new(std::sync::Mutex::new(
                multi_monitor::ExtraDisplays::default()
                    .with_main_while_connected(args.main_display_while_connected),
            ))
        }),
        main_display_while_connected: args.main_display_while_connected,
        pointer_ui_scale: Arc::new(std::sync::atomic::AtomicU32::new(vd_hidpi.ui_scale())),
        // Shared so a live re-mode can re-assert the gamma blanking (a re-mode
        // resets gamma → the panel un-blanks). Only for --capture-primary.
        captured_primary: if args.capture_primary {
            Some(captured_primary.clone())
        } else {
            None
        },
        // Shared so a live re-mode can re-fit the shield windows to the panels'
        // new frames. Only for --shield-primary.
        shielded_primary: if args.shield_primary {
            Some(shielded_primary.clone())
        } else {
            None
        },
    };

    // Shared cell the server fills with the connecting client's keyboard-layout
    // id, for auto-detecting a non-US layout when --keyboard-layout isn't given.
    let keyboard_layout_klid: crate::input::SharedKeyboardLayout = Default::default();
    let input_handler = MacInputHandler::new(
        desktop_size.clone(),
        capture_display_id,
        click_signal,
        args.keyboard_layout.clone(),
        Some(keyboard_layout_klid.clone()),
    )?
    .with_active_monitors(active_monitors.clone());
    let release_handle = input_handler.release_handle();
    let cliprdr: Box<dyn ironrdp_server::CliprdrServerFactory> = {
        #[cfg(target_os = "macos")]
        {
            Box::new(clipboard::MacCliprdr::new(
                !args.no_lazy_paste,
                !args.no_rich_clipboard,
            ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Box::new(clipboard::MacCliprdr::new())
        }
    };
    let sound: Box<dyn ironrdp_server::SoundServerFactory> = Box::new(audio::MacRdpsnd::new(
        Some(display_suppressed.clone()),
        !args.no_mute_on_minimize,
        args.enable_aac,
        args.aac_bitrate,
        // Bind audio to the same display the video captures so --detach-primary
        // / --capture-primary (which disable/capture the physical panel) don't
        // kill the audio stream's content source.
        capture_display_id,
    ));

    // with_hybrid advertises HYBRID | HYBRID_EX so clients run CredSSP/NLA
    // over TLS. ironrdp_acceptor's accept_credssp reads our set_credentials
    // and validates the client's NTLM response against it.
    #[cfg(target_os = "macos")]
    let gfx_factory: Option<Box<dyn ironrdp_server::GfxServerFactory>> =
        gfx.map(|g| Box::new(g) as Box<dyn ironrdp_server::GfxServerFactory>);
    #[cfg(not(target_os = "macos"))]
    let gfx_factory: Option<Box<dyn ironrdp_server::GfxServerFactory>> = None;

    // RDPDR is opt-in. Drive redirection (--enable-drive-redirection) lets the
    // Mac browse/read the client's redirected drive; smart-card redirection
    // (--enable-smartcard-redirection) lets macOS apps use the client's reader.
    // Both ride the one RDPDR channel, so attach the factory if either is on.
    let rdpdr_factory: Option<Box<dyn ironrdp_server::RdpdrDriveServerFactory>> =
        if args.enable_drive_redirection || args.enable_smartcard_redirection {
            Some(Box::new(rdpdr::MacRdpdr::new(
                args.enable_drive_redirection,
                args.enable_smartcard_redirection,
            )))
        } else {
            None
        };

    // Server-direction USB redirection (--enable-usb-redirection, opt-in). Phase
    // 3.0 installs the observe-only URBDRC DVC processor (capability exchange +
    // device-announce logging). Ships inert when the flag is off.
    let usb_factory: Option<Box<dyn ironrdp_server::UrbdrcServerFactory>> =
        if args.enable_usb_redirection {
            Some(Box::new(usb_redirect::MacUsb::new()))
        } else {
            None
        };

    // Camera redirection (--enable-camera-redirection, opt-in) — Phase 0 protocol
    // gate. Installs the MS-RDPECAM enumeration processor that advertises
    // RDCamera_Device_Enumerator and logs the client's camera announcement. Ships
    // inert when the flag is off.
    let camera_factory: Option<Box<dyn ironrdp_server::RdCameraServerFactory>> =
        if args.enable_camera_redirection {
            Some(Box::new(camera::MacCamera::new()))
        } else {
            None
        };

    // MS-RDPEAI microphone / audio-input redirection (Phase-0 gate). The AUDIO_INPUT
    // DVC is advertised only when the flag is set; inert (byte-identical) when off.
    let audin_factory: Option<Box<dyn ironrdp_server::AudinServerFactory>> =
        if args.enable_microphone_redirection {
            Some(Box::new(audin::MacAudin::new()))
        } else {
            None
        };

    // The server's connection-lifecycle hooks, run in this order (the first
    // rejection stops the rest seeing the connection):
    // - auth hardening (Tier 1.2): per-IP rate-limit + lockout + audit log. On by
    //   default (MACRDP_CONN_GUARD=0 disables);
    // - an authenticated client keeps the displays awake ahead of its session;
    // - with --lock-on-disconnect, reconnect activity, so a pending lock holds for
    //   a client still handshaking;
    // - the client's keyboard-layout id, for the input handler to auto-select a
    //   matching non-US layout when --keyboard-layout is unset.
    // - the input-reset flag, so the input handler clears held modifiers and
    //   buttons once per served connection;
    // - the input release, so keys, buttons and modifiers still down are
    //   released when a connection ends.
    let mut hooks: Vec<Box<dyn ironrdp_server::ConnectionHandler>> = Vec::new();
    // Loopback is exempt from the guard only when nothing but local programs
    // can reach the server. A relay can name 127.0.0.1 as the client (HAProxy
    // does for a local tunnel's connections), so with --relay-socket a
    // loopback address may be anyone and counts like any other.
    hooks.extend(auth_guard::AuthGuardHandler::from_env(
        args.bind.ip().is_loopback() && !args.relay_socket,
    ));
    #[cfg(target_os = "macos")]
    hooks.push(Box::new(permission_activity));
    hooks.push(Box::new(conn_hooks::FingerprintLogHook));
    // --relay-socket: refused relayed logons are capped across all addresses.
    let relay_limit = relay_limit::RelayLimit::from_env();
    if args.relay_socket {
        hooks.push(Box::new(relay_limit::RelayLimitHook(Arc::clone(
            &relay_limit,
        ))));
    }
    hooks.push(Box::new(display_awake::AwakeHook));
    if let Some(activity) = &lock_activity {
        hooks.push(Box::new(lock_activity::ActivityHook(Arc::clone(activity))));
    }
    hooks.push(Box::new(conn_hooks::KeyboardLayoutHook(
        keyboard_layout_klid,
    )));
    hooks.push(Box::new(conn_hooks::MacClientHook(mac_client)));
    hooks.push(Box::new(conn_hooks::InputResetHook(
        input::modifier_reset_handle(),
    )));
    hooks.push(Box::new(conn_hooks::InputReleaseHook(release_handle)));
    hooks.push(Box::new(conn_hooks::AdoptResetHook(suppress_next_adopt)));
    // `--virtual-display-hidpi=auto` sizes the virtual display from the
    // desktop scale factor the connecting client announces.
    if matches!(vd_hidpi, virtual_display::HidpiPolicy::Auto(_)) {
        hooks.push(Box::new(conn_hooks::DesktopScaleHook(client_scale_factor)));
    }
    // --multi-monitor: the layout each connection adopted, for the display.
    if args.multi_monitor {
        hooks.push(Box::new(conn_hooks::MonitorLayoutHook(
            session_layout.clone(),
        )));
    }
    // With --stats-endpoint, clear the per-session stats when a connection ends.
    if let Some(stats) = stats::global() {
        hooks.push(Box::new(conn_hooks::StatsHook(Arc::clone(stats))));
    }

    // Client-resolution auto-adopt: the acceptor reads the desktop size the
    // client requests in its GCC Client Core Data and negotiates the session at
    // that size from the start (Demand Active); the CaptureDisplay's
    // `request_initial_size` then adopts it into the shared `desktop_size` that
    // capture, input scaling, and the H.264 pipeline all read. The value is the
    // ceiling (--max-client-size, or DEFAULT_MAX_CLIENT_SIZE; the clamp is per
    // dimension).
    let honor_client_size = auto_size.then(|| {
        let (width, height) = args.max_client_size.unwrap_or(DEFAULT_MAX_CLIENT_SIZE);
        info!(
            max_w = width,
            max_h = height,
            "client-requested session size capped"
        );
        ironrdp_server::DesktopSize { width, height }
    });
    if args.max_client_size.is_some() && !auto_size {
        warn!(
            "--max-client-size has no effect: client-resolution auto-adopt is off \
             (--no-client-resolution, or an explicit --width/--height/--hidpi \
             without --virtual-display)"
        );
    }

    // Server Auto-Reconnect Cookie (MS-RDPBCGR ARC): provision it so a client
    // (mstsc) auto-reconnects on an ungraceful drop instead of showing
    // "disconnected". This is what makes the EGFX blank-recovery connection drop
    // (src/h264.rs, when a reconnect lands on mstsc's stale surface and never
    // presents) heal seamlessly — the client re-establishes on its own. Default
    // on (standard RDP server behavior); MACRDP_AUTO_RECONNECT=0 disables. The
    // server verifies the cookie a client returns, replaces it after every
    // connection and hourly, and invalidates it when a session is taken over.
    let auto_reconnect = config_bool::env("MACRDP_AUTO_RECONNECT", true);
    let auto_reconnect_cookie = auto_reconnect.then(|| {
        let mut random_bits = [0u8; 16];
        match getrandom::getrandom(&mut random_bits) {
            Ok(()) => {
                info!("server auto-reconnect cookie provisioned (clients auto-reconnect on an ungraceful drop)");
                // logon_id is informational for us; a stable per-process id.
                Some(ironrdp_server::ServerAutoReconnect {
                    logon_id: std::process::id(),
                    random_bits,
                })
            }
            Err(e) => {
                warn!(error = %e, "could not generate auto-reconnect cookie random bits — skipping");
                None
            }
        }
    });

    let mut server = RdpServer::builder()
        .with_addr(args.bind)
        .with_hybrid(tls, spki_der)
        .with_input_handler(input_handler)
        .with_display_handler(display)
        .with_cliprdr_factory(Some(cliprdr))
        .with_sound_factory(Some(sound))
        .with_rdpdr_drive_factory(rdpdr_factory)
        .with_urbdrc_factory(usb_factory)
        .with_camera_factory(camera_factory)
        .with_audin_factory(audin_factory)
        .with_bitmap_codecs(bitmap_codecs())
        .with_gfx_factory(gfx_factory)
        .with_connection_handler(Some(Box::new(conn_hooks::ConnectionHooks::new(hooks))))
        .with_honor_client_desktop_size(honor_client_size)
        .with_honor_client_monitor_layout(args.multi_monitor)
        .with_auto_reconnect_cookie(auto_reconnect_cookie.flatten())
        // macrdp is a single console session: a new authenticated client takes it
        // over. Without this the default (Queue) leaves the second client hanging
        // in the listen backlog until the first disconnects.
        .with_connection_policy(ironrdp_server::ConnectionPolicy::Preempt)
        .with_max_static_channel_message_size(MAX_STATIC_CHANNEL_MESSAGE)
        .with_max_dynamic_channel_message_size(MAX_DYNAMIC_CHANNEL_MESSAGE)
        .build();
    if let Some(deferred) = &deferred_setup {
        let _ = deferred
            .disconnect
            .set(server.error_info_disconnect_handle());
    }

    // The server samples the kernel's smoothed TCP RTT for each accepted
    // connection (divergence 15) into this cell; the H.264 pipeline reads it
    // for link-aware blank-recovery gating + adaptive-bitrate seeding.
    server.set_link_rtt_handle(link_rtt_ms.clone());

    // UDP multitransport (MS-RDPEMT). When enabled, install the
    // provider so the server offers reliable UDP to clients that advertise it,
    // and (M3) bind a real UDP listener on the same address/port as TCP — the
    // client reuses the server address for the auxiliary UDP flow. The handle is
    // held in `_udp_listener` for the process lifetime (Drop aborts its task).
    //
    // M3 scope: the listener answers the RDPEUDP SYN→SYN+ACK handshake (V3/EUDP2
    // negotiation); cookie validation is soft and there's no TLS/EMT tunnel or
    // channel migration yet, so a client that completes the handshake still runs
    // the session over TCP.
    //
    // `--enable-lossy-audio` is the one-switch promotion of the verified lossy-audio
    // path: it bridges the three expert env gates the vendored listener + provider
    // read (offer the lossy UdpFecL transport, use lossy deliver-on-arrival delivery,
    // and 1+1 duplicate sends), and implies the UDP listener below. The macrdp-side
    // `MACRDP_UDP_LOSSY_AUDIO` gate is OR'd directly at the registration site. Setting
    // env here (single-threaded, before the listener task spawns + before any
    // connection reads the provider) is the minimal bridge — no vendored signature
    // change. The env gates still work standalone as a fallback.
    if args.enable_lossy_audio {
        std::env::set_var("MACRDP_UDP_OFFER_FECL", "1");
        std::env::set_var("MACRDP_UDP_LOSSY_DELIVERY", "1");
        std::env::set_var("MACRDP_UDP_LOSSY_AUDIO_DUP", "1");
        if !args.enable_aac || !args.enable_h264 {
            warn!(
                enable_aac = args.enable_aac,
                enable_h264 = args.enable_h264,
                "--enable-lossy-audio needs --enable-aac (MS-RDPEA requires AAC for the lossy DVC) \
                 AND H.264, not --no-h264 (the lossy-audio Soft-Sync rides the EGFX dispatch path); without \
                 both, audio stays on TCP"
            );
        }
    }
    let _udp_listener = if args.enable_udp_multitransport || args.enable_lossy_audio {
        // A fallback only: the listener gives each peer a random ISN (the RDPEUDP
        // open completes when the peer acknowledges it), and uses this seed only
        // if the OS RNG fails.
        let isn_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let cfg = ironrdp_server::ListenerConfig {
            server_isn_seed: isn_seed,
            ..Default::default()
        };
        // M5a: a shared cookie registry binds an inbound UDP tunnel to a real TCP
        // session. The server registers each issued cookie here; the listener
        // accepts a tunnel CREATEREQUEST only if its echoed cookie matches.
        let cookie_registry = ironrdp_server::CookieRegistry::new();
        // M5c: the server→listener handoff. The server pushes EGFX frames (when
        // migrated onto the tunnel) through the sender; the listener owns the rx
        // and ships them as RDP_TUNNEL_DATA over the bound peer's UDP tunnel.
        let (tunnel_sender, tunnel_rx) = ironrdp_server::tunnel_channel();
        // Phase 2 (P2.1a): a DTLS 1.2 server context for the LOSSY (UdpFecL) flow,
        // built from the same cert as the TCP/reliable path. Non-fatal if it fails
        // to build (the lossy flow then falls back to observe-only); the reliable
        // flow is unaffected.
        let udp_dtls_config = match ironrdp_server::DtlsServerContext::from_der(
            &udp_cert_der,
            &udp_key_der,
        ) {
            Ok(ctx) => Some(ctx),
            Err(e) => {
                warn!(error = %e, "could not build DTLS server context for the lossy UDP flow; lossy stays observe-only");
                None
            }
        };
        match ironrdp_server::UdpMultitransportListener::bind(
            args.bind,
            cfg,
            Some(udp_tls_config.clone()),
            Some(cookie_registry.clone()),
            Some(tunnel_rx),
            udp_dtls_config,
            Some(congestion_retransmits.clone()),
        )
        .await
        {
            Ok(listener) => {
                // EGFX migration is controlled by --udp-migrate-egfx; the legacy
                // MACRDP_UDP_MIGRATE_EGFX env var still works as a fallback (the
                // lossy-isolation test MACRDP_UDP_MIGRATE_EGFX_LOSSY relies on it).
                let migrate_egfx =
                    args.udp_migrate_egfx || multitransport::env_truthy("MACRDP_UDP_MIGRATE_EGFX");
                info!(
                    addr = %args.bind,
                    migrate_egfx,
                    "UDP multitransport listener bound — EGFX migrates to the reliable UDP tunnel \
                     when --udp-migrate-egfx is set (otherwise EGFX stays on TCP); \
                     input/audio/clipboard always ride TCP"
                );
                server
                    .set_multitransport_provider(Some(Box::new(multitransport::MacMultitransport)));
                server.set_migrate_egfx(migrate_egfx);
                server.set_multitransport_cookie_registry(Some(cookie_registry));
                server.set_multitransport_tunnel_sender(Some(tunnel_sender));
                // Ack-driven IDR recovery (EGFX-on-lossy): hand the server the same
                // flag the H.264 pipeline reads. The server flips it true only when
                // it migrates EGFX onto the LOSSY tunnel.
                server.set_egfx_on_lossy_handle(Some(egfx_on_lossy_flag.clone()));
                // Frame-ack-lag backpressure: the server flips this true whenever it
                // migrates EGFX onto a UDP tunnel (reliable or lossy), and the H.264
                // pipeline drops captures when the client's decode backlog runs away.
                server.set_egfx_on_udp_handle(Some(egfx_on_udp_flag.clone()));
                // EGFX-over-UDP → TCP watchdog: the H.264 pipeline sets this true when
                // the reliable UDP tunnel wedges; the server reads it to de-migrate
                // EGFX back to TCP (mstsc renders it post-Soft-Sync). Reset on reconnect.
                server.set_demigrate_request_handle(Some(egfx_demigrate_flag.clone()));
                // (P2.4b) Register the lossy-UDP audio DVC (AUDIO_PLAYBACK_LOSSY_DVC),
                // driven by `--enable-lossy-audio` (or the legacy `MACRDP_UDP_LOSSY_AUDIO`
                // env fallback). Requires AAC (the lossy DVC needs version >= 8 + AAC,
                // MS-RDPEA Appendix A note <2>). Advertises the SAME format list the
                // static RDPSND path encodes; the lossy 1+1 transport is enabled by the
                // env bridge above. Verified on mstsc smooth at 5/10/15% loss.
                if (args.enable_lossy_audio || multitransport::env_truthy("MACRDP_UDP_LOSSY_AUDIO"))
                    && args.enable_aac
                {
                    let formats = audio::server_audio_formats(args.enable_aac, args.aac_bitrate);
                    info!(
                        formats = formats.len(),
                        "P2.4b lossy-UDP audio (--enable-lossy-audio): offering AUDIO_PLAYBACK_LOSSY_DVC \
                         with 1+1 redundancy — AAC negotiation over TCP"
                    );
                    server.set_multitransport_lossy_audio_formats(Some(formats));
                }
                Some(listener)
            }
            Err(e) => {
                // Non-fatal: fall back to TCP-only. Most common cause is the UDP
                // port already being in use.
                warn!(error = %e, addr = %args.bind, "could not bind UDP multitransport listener; continuing TCP-only");
                None
            }
        }
    } else {
        None
    };

    // Network auto-detect (default on; --no-network-autodetect). IronRDP's AutoDetectManager
    // sends the RTT probes, brackets ordinary traffic for the bandwidth
    // measurement and reports the results; it only needs a periodic tick.
    if !args.no_network_autodetect {
        server.enable_autodetect();
        spawn_autodetect_ticker(server.event_sender().clone(), AUTODETECT_TICK);
        info!(
            tick_ms = AUTODETECT_TICK.as_millis() as u64,
            "network auto-detect enabled (default; --no-network-autodetect to disable): RTT and bandwidth are measured and \
             reported to clients that open the message channel"
        );
    }

    // ironrdp_server::Credentials holds a plain String, so this copy is
    // outside our control and won't be zeroed when the server shuts down.
    // Our Zeroizing<String> still wipes its own allocation at scope exit.
    server.set_credentials(Some(Credentials {
        username: username.clone(),
        password: (**password).clone(),
        domain: None,
    }));

    // How soon a connection whose network is gone is dropped (TCP_DROP_SECS).
    // On by default only with lock-on-disconnect in effect (it needs a blanking
    // mode): there a dead connection keeps the Mac from locking. A blanking mode
    // alone keeps its screen hidden while the connection lives, and dropping it
    // early would show the unlocked desktop until the client reconnects.
    let tcp_drop = tcp_drop::configured(
        args.lock_on_disconnect
            && (args.detach_primary || args.capture_primary || args.shield_primary),
    );
    if let Some(drop) = tcp_drop {
        info!(
            secs = drop.as_secs(),
            "connections are dropped after about this long without hearing from the client \
             (TCP_DROP_SECS)"
        );
    }
    let mut relay_source = if args.relay_socket {
        let path = local_socket::app_support_path(relay_socket::SOCKET_NAME)
            .context("--relay-socket: no home directory for the socket")?;
        Some(relay_socket::RelaySource::bind(
            args.bind,
            &path,
            relay_limit,
            tcp_drop,
        )?)
    } else {
        None
    };
    // Without --relay-socket, the TCP listener RdpServer::run would bind,
    // with the drop time set on each connection.
    let mut tcp_source = match relay_source {
        Some(_) => None,
        None => Some(tcp_drop::TcpDropSource::new(
            ironrdp_server::TcpConnectionSource::bind(args.bind)
                .with_context(|| format!("bind {}", args.bind))?,
            tcp_drop,
        )),
    };
    info!(
        addr = %args.bind,
        user = %username,
        "macrdp listening — connect with: mstsc / xfreerdp at port {} as {}",
        args.bind.port(),
        username,
    );
    let serve = async {
        match (relay_source.as_mut(), tcp_source.as_mut()) {
            (Some(source), _) => server.serve(source).await,
            (None, Some(source)) => server.serve(source).await,
            (None, None) => unreachable!("one of the two sources is bound"),
        }
    };
    // The server future runs on this (the main) thread; the heartbeat beside
    // it lets the health watchdog see a call on it that never returns.
    tokio::select! {
        result = serve => Ok(result?),
        never = health::server_heartbeat() => match never {},
    }
}

/// Resolves when the process receives SIGINT (Ctrl-C) or, on Unix, SIGTERM.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(e) => {
                warn!("could not install SIGTERM handler: {e}");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod detach_restart_tests {
    use super::detach_restart_on_stuck;

    #[test]
    fn explicit_override_wins_over_tty() {
        // Forced on even interactively (for testing on a TTY).
        assert!(detach_restart_on_stuck(true, Some("1")));
        assert!(detach_restart_on_stuck(true, Some("on")));
        assert!(detach_restart_on_stuck(true, Some("TRUE")));
        // Forced off even headless.
        assert!(!detach_restart_on_stuck(false, Some("0")));
        assert!(!detach_restart_on_stuck(false, Some("off")));
        assert!(!detach_restart_on_stuck(false, Some(" no ")));
    }

    #[test]
    fn defaults_on_when_headless_off_interactively() {
        // Headless (not a TTY, i.e. under launchd) ⇒ default on.
        assert!(detach_restart_on_stuck(false, None));
        // Interactive (a TTY, e.g. `cargo run`) ⇒ default off (nothing to
        // restart it, so self-exit would just kill the dev server).
        assert!(!detach_restart_on_stuck(true, None));
        // An unrecognized value falls back to the headless default.
        assert!(detach_restart_on_stuck(false, Some("maybe")));
        assert!(!detach_restart_on_stuck(true, Some("maybe")));
    }
}

#[cfg(test)]
mod lock_on_disconnect_tests {

    #[cfg(target_os = "macos")]
    #[test]
    fn helpers_are_found_only_in_the_bundle_or_a_cargo_build() {
        use std::path::{Path, PathBuf};
        assert_eq!(
            super::helper_candidates(
                Path::new("/Applications/macrdp.app/Contents/MacOS/macrdp"),
                "macrdphud"
            ),
            vec![PathBuf::from(
                "/Applications/macrdp.app/Contents/MacOS/../Resources/macrdphud"
            )],
            "the installed app never looks outside its bundle"
        );
        assert_eq!(
            super::helper_candidates(
                Path::new("/src/macrdp/target/release/macrdp"),
                "macrdpshield"
            ),
            vec![PathBuf::from("/src/macrdp/gui/.build/release/macrdpshield")]
        );
        assert!(
            super::helper_candidates(Path::new("/usr/local/bin/macrdp"), "macrdphud").is_empty()
        );
    }

    use super::{parse_lock_on_disconnect_delay_ms, LOCK_ON_DISCONNECT_DELAY_DEFAULT_MS};

    #[test]
    fn defaults_when_unset_or_garbage() {
        assert_eq!(
            parse_lock_on_disconnect_delay_ms(None),
            LOCK_ON_DISCONNECT_DELAY_DEFAULT_MS
        );
        assert_eq!(
            parse_lock_on_disconnect_delay_ms(Some("not-a-number")),
            LOCK_ON_DISCONNECT_DELAY_DEFAULT_MS
        );
        assert_eq!(
            parse_lock_on_disconnect_delay_ms(Some("")),
            LOCK_ON_DISCONNECT_DELAY_DEFAULT_MS
        );
    }

    #[test]
    fn honors_a_valid_override() {
        assert_eq!(parse_lock_on_disconnect_delay_ms(Some("5000")), 5000);
        // Surrounding whitespace tolerated (matches env_u64 elsewhere).
        assert_eq!(parse_lock_on_disconnect_delay_ms(Some(" 100 ")), 100);
        assert_eq!(parse_lock_on_disconnect_delay_ms(Some("0")), 0);
    }

    #[test]
    fn lock_on_disconnect_alone_parses_without_a_headless_mode() {
        // The flag is accepted by clap on its own; the no-headless-mode case
        // is a runtime warn!, not a parse error (mirrors
        // --restore-windows-on-disconnect's validation).
        use clap::Parser;
        let args = super::Args::try_parse_from(["macrdp", "--lock-on-disconnect"]);
        assert!(args.is_ok());
        assert!(args.unwrap().lock_on_disconnect);
    }
}

#[cfg(test)]
mod auto_unlock_flag_tests {
    #[test]
    fn parses_as_a_plain_opt_in_flag() {
        use clap::Parser;
        let args = super::Args::try_parse_from(["macrdp", "--auto-unlock"]);
        assert!(args.is_ok());
        assert!(args.unwrap().auto_unlock);

        let args = super::Args::try_parse_from(["macrdp"]);
        assert!(args.is_ok());
        assert!(!args.unwrap().auto_unlock);
    }
}

#[cfg(test)]
mod auto_unlock_submission_budget_tests {
    use super::try_reserve_submission;

    /// GHSA-fqq4-j52r-g448: auto-unlock reads the lock only while its own
    /// session is on the screen; otherwise the state is unknown, which skips
    /// or stops the typing, and the lock isn't even asked.
    #[test]
    fn auto_unlock_acts_only_from_the_session_on_the_screen() {
        use super::lock_state_for_typing;
        assert_eq!(lock_state_for_typing(Some(true), || Some(true)), Some(true));
        assert_eq!(
            lock_state_for_typing(Some(true), || Some(false)),
            Some(false)
        );
        assert_eq!(lock_state_for_typing(Some(true), || None), None);
        let never = || -> Option<bool> { panic!("read the lock") };
        assert_eq!(lock_state_for_typing(Some(false), never), None);
        assert_eq!(lock_state_for_typing(None, never), None);
    }
    use std::sync::atomic::AtomicU32;

    #[test]
    fn reserves_up_to_the_max_then_refuses() {
        let counter = AtomicU32::new(0);
        assert!(try_reserve_submission(&counter, 2));
        assert!(try_reserve_submission(&counter, 2));
        // The budget of 2 is now spent — a THIRD reservation must be
        // refused regardless of whether it comes from the same call's
        // internal Return-retry loop or a brand-new call for the same lock.
        // This is exactly the bug the fix guards against: capping CALLS
        // rather than actual submissions let a single call's internal
        // retries alone exceed the documented budget.
        assert!(!try_reserve_submission(&counter, 2));
        assert!(!try_reserve_submission(&counter, 2));
    }

    #[test]
    fn zero_budget_never_reserves() {
        let counter = AtomicU32::new(0);
        assert!(!try_reserve_submission(&counter, 0));
    }

    /// Only a confirmed lock lets the next key go: unlocked (someone at the
    /// Mac) or unknown stops the attempt.
    #[test]
    fn typing_goes_on_only_while_confirmed_locked() {
        assert!(super::may_keep_typing(Some(true)));
        assert!(!super::may_keep_typing(Some(false)));
        assert!(!super::may_keep_typing(None));
    }

    /// One attempt at a time; the next can start once the first ends,
    /// whichever way it returned.
    #[test]
    fn one_attempt_at_a_time() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        let first = super::InFlight::take(&flag).expect("the first attempt runs");
        assert!(
            super::InFlight::take(&flag).is_none(),
            "a second must not start"
        );
        drop(first);
        let again = super::InFlight::take(&flag);
        assert!(again.is_some(), "free again once the first ended");
    }
}

#[cfg(test)]
mod max_client_size_tests {
    use super::{parse_max_client_size, DEFAULT_MAX_CLIENT_SIZE};

    #[test]
    fn the_default_cap_fits_h264_level_5_2() {
        // Level 5.2 MaxFS: 36 864 macroblocks of 16x16.
        let (w, h) = DEFAULT_MAX_CLIENT_SIZE;
        let mbs = u32::from(w).div_ceil(16) * u32::from(h).div_ceil(16);
        assert!(mbs <= 36_864, "{w}x{h} = {mbs} macroblocks");
        // mstsc (Windows 10) shows no frame wider or taller than 4096.
        assert!(w <= 4096 && h <= 4096);
        // A 5K client (the broken case) is clamped to it; a Retina 16-inch
        // MacBook Pro request is kept.
        assert_eq!((5120u16.min(w), 2880u16.min(h)), (4096, 2304));
        assert_eq!((3456u16.min(w), 2168u16.min(h)), (3456, 2168));
    }

    #[test]
    fn parses_wxh() {
        assert_eq!(parse_max_client_size("2560x1440"), Ok((2560, 1440)));
        // Case-insensitive separator + surrounding whitespace tolerated.
        assert_eq!(parse_max_client_size(" 1920X1080 "), Ok((1920, 1080)));
        // Band edges are inclusive.
        assert_eq!(parse_max_client_size("200x200"), Ok((200, 200)));
        assert_eq!(parse_max_client_size("8192x8192"), Ok((8192, 8192)));
    }

    #[test]
    fn rejects_out_of_band_and_garbage() {
        // Below the protocol minimum (would let the clamp produce an
        // un-servable size) and above the protocol maximum (meaningless).
        assert!(parse_max_client_size("199x1080").is_err());
        assert!(parse_max_client_size("1920x8193").is_err());
        // Not WxH at all.
        assert!(parse_max_client_size("1920").is_err());
        assert!(parse_max_client_size("axb").is_err());
        assert!(parse_max_client_size("1920x").is_err());
        assert!(parse_max_client_size("-1x1080").is_err());
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    fn write_temp(name: &str, body: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "macrdp-cfgtest-{}-{}.env",
            std::process::id(),
            name
        ));
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn parses_full_config_into_flags() {
        let path = write_temp(
            "full",
            "# a comment, then a blank line\n\
             \n\
             export BIND=0.0.0.0:3390\n\
             USERNAME=alice\n\
             ENABLE_H264=1\n\
             ENABLE_AAC=0\n\
             HIDPI=1\n\
             UNMINIMIZE=1\n\
             VIRTUAL_DISPLAY=1\n\
             VD_WIDTH=2560\n\
             VD_HEIGHT=1440\n\
             PRIMARY_MODE=detach\n\
             ENABLE_UDP_MULTITRANSPORT=1\n\
             UDP_MIGRATE_EGFX=1\n\
             MAX_CLIENT_SIZE=2560x1440\n\
             EXTRA_FLAGS=\"--fps 30\"\n",
        );
        let args = args_from_config(&path).unwrap();
        fs::remove_file(&path).ok();

        assert_eq!(args.bind.to_string(), "0.0.0.0:3390");
        assert_eq!(args.username.as_deref(), Some("alice"));
        assert!(args.enable_h264);
        assert!(!args.enable_aac);
        assert!(args.hidpi);
        assert!(args.unminimize_on_switch);
        assert!(args.virtual_display);
        assert_eq!(args.width, Some(2560));
        assert_eq!(args.height, Some(1440));
        assert!(args.detach_primary);
        assert!(!args.capture_primary);
        assert!(args.enable_udp_multitransport);
        assert!(args.udp_migrate_egfx);
        assert_eq!(args.max_client_size, Some((2560, 1440)));
        // USE_KEYCHAIN defaults on (matches the old wrapper).
        assert!(args.keychain);
        // EXTRA_FLAGS is parsed as real CLI tokens.
        assert_eq!(args.fps, Some(30));
    }

    #[test]
    fn reverse_scroll_config_bridge() {
        let p = write_temp("rs1", "REVERSE_SCROLL=1\n");
        assert!(args_from_config(&p).unwrap().reverse_scroll);
        fs::remove_file(&p).ok();
        let p = write_temp("rs0", "REVERSE_SCROLL=0\n");
        assert!(!args_from_config(&p).unwrap().reverse_scroll);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn config_value_drops_trailing_comments_like_a_shell() {
        assert_eq!(config_value("1"), "1");
        assert_eq!(config_value("1  # was 0"), "1");
        assert_eq!(config_value("1\t# note"), "1");
        // `#` not after whitespace is part of the value.
        assert_eq!(config_value("a#b"), "a#b");
        assert_eq!(config_value("\"--fps 24\""), "--fps 24");
        assert_eq!(config_value("\"--fps 24\"  # flags"), "--fps 24");
        assert_eq!(config_value("'/tmp/a #b'"), "/tmp/a #b");
        assert_eq!(config_value("'it''s'"), "'it''s'");
        assert_eq!(config_value("\"unterminated"), "\"unterminated");
        assert_eq!(config_value(""), "");
    }

    /// The line the 2026-12-17 trial used: before inline comments were
    /// handled, it read as "1  # TEMP …" and the setting silently stayed off.
    #[test]
    fn an_on_key_with_a_trailing_comment_is_on() {
        let p = write_temp(
            "inline_comment",
            "ALT_BACKTICK_SWITCH=1  # TEMP #405 trial (was 0)\nALT_SPACE_SPOTLIGHT=1 # note\n",
        );
        let (a, notes) = args_from_config_with_notes(&p).unwrap();
        assert!(a.alt_backtick_switch);
        assert!(a.alt_space_spotlight);
        assert!(notes.is_empty(), "{notes:?}");
        fs::remove_file(&p).ok();
    }

    #[test]
    fn unknown_and_deprecated_keys_are_reported() {
        let cfg = ConfigFile::parse("BIND=0.0.0.0:3390\nBITRAT=8\nOLD_KEY=1\n");
        assert_eq!(cfg.get("BIND").map(String::as_str), Some("0.0.0.0:3390"));
        let notes = cfg.notes(&["BIND"], &[("OLD_KEY", "NEW_KEY")]);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("BITRAT") && notes[0].contains("not one this version"));
        assert!(notes[1].contains("OLD_KEY is deprecated; use NEW_KEY"));
    }

    #[test]
    fn deprecated_flags_are_found_in_both_forms() {
        let argv: Vec<String> = ["macrdp", "--old-flag", "--other=1", "--gone=2"]
            .map(String::from)
            .to_vec();
        let notes = deprecated_flag_notes(
            &argv,
            &[
                ("--old-flag", "--new-flag"),
                ("--gone", "--here"),
                ("--absent", "--x"),
            ],
        );
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("--old-flag") && notes[1].contains("--gone"));
        // `--other` isn't `--o`'s `=` form.
        assert!(deprecated_flag_notes(&argv, &[("--o", "--x")]).is_empty());
    }

    /// A key read only in some configurations isn't "unknown" in the others
    /// (seen on the Mac mini: `CAPTURE_PRIMARY` with `PRIMARY_MODE` set).
    #[test]
    fn keys_read_only_in_other_configurations_are_not_unknown() {
        let p = write_temp(
            "conditional_keys",
            "VIRTUAL_DISPLAY=0\nVD_WIDTH=1920\nVD_HEIGHT=1080\nVD_HIDPI=1\n\
             PRIMARY_MODE=shield\nCAPTURE_PRIMARY=1\nFORK_WORKERS=1\n",
        );
        let (_, notes) = args_from_config_with_notes(&p).unwrap();
        fs::remove_file(&p).ok();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("FORK_WORKERS"));
    }

    /// `CONFIG_KEYS` is exactly the set of keys the loader reads (through
    /// `cfg.get`, `on`, `get`, or the environment bridge table), so a new key
    /// can't be reported as unknown and a removed one can't linger.
    #[test]
    fn config_keys_list_matches_the_loader() {
        let source = include_str!("main.rs");
        let begin = source
            .find("fn args_from_config_with_notes(")
            .expect("loader");
        let loader = &source[begin..];
        let loader = &loader[..loader.find("\n}\n").expect("loader end")];
        let mut found = std::collections::BTreeSet::new();
        let key_at = |rest: &str| -> Option<String> {
            let rest = rest.trim_start().strip_prefix('"')?;
            let key = &rest[..rest.find('"')?];
            (!key.is_empty()
                && key.starts_with(|c: char| c.is_ascii_uppercase())
                && key
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            .then(|| key.to_string())
        };
        for opener in ["on(", "get("] {
            for (i, _) in loader.match_indices(opener) {
                // Not the tail of a longer name (`target(`); `.get(` is fine.
                let before = loader[..i].chars().last();
                if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    continue;
                }
                if let Some(k) = key_at(&loader[i + opener.len()..]) {
                    found.insert(k);
                }
            }
        }
        // The environment bridge: ("KEY", "MACRDP_…"), however rustfmt wraps it.
        for (i, _) in loader.match_indices('(') {
            let rest = &loader[i + 1..];
            if let Some(k) = key_at(rest) {
                let after = rest.trim_start()[k.len() + 2..].trim_start();
                if after
                    .strip_prefix(',')
                    .is_some_and(|a| a.trim_start().starts_with("\"MACRDP_"))
                {
                    found.insert(k);
                }
            }
        }
        let listed: std::collections::BTreeSet<String> =
            CONFIG_KEYS.iter().map(|k| k.to_string()).collect();
        assert_eq!(
            listed, found,
            "CONFIG_KEYS differs from the keys the loader reads"
        );
    }

    /// Every key `packaging/config.env.example` documents (commented or not)
    /// is one the config loader reads: otherwise setting it silently does
    /// nothing, as `MACRDP_AUDIT_JSON` did before 0.19.3. Checked against the
    /// loader's source rather than by running it, because loading sets
    /// process environment variables that other tests read.
    #[test]
    fn every_key_in_the_example_config_is_read() {
        let example = include_str!("../packaging/config.env.example");
        let source = include_str!("main.rs");
        let begin = source
            .find("fn args_from_config_with_notes(")
            .expect("loader");
        let loader = &source[begin..];
        let loader = &loader[..loader.find("\n}\n").expect("loader end")];
        let mut missing = Vec::new();
        let mut count = 0;
        for line in example.lines() {
            let l = line.trim_start_matches('#').trim();
            let Some((key, _)) = l.split_once('=') else {
                continue;
            };
            if key.is_empty()
                || !key
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                continue;
            }
            count += 1;
            if !loader.contains(&format!("\"{key}\"")) {
                missing.push(key.to_string());
            }
        }
        assert!(count > 40, "found only {count} keys");
        missing.dedup();
        assert!(missing.is_empty(), "documented but never read: {missing:?}");
    }

    #[test]
    fn cursor_scale_config_bridge() {
        // Unset → default (1.0).
        let p = write_temp("cs_default", "ENABLE_H264=1\n");
        assert!((args_from_config(&p).unwrap().cursor_scale - 1.0).abs() < 1e-9);
        fs::remove_file(&p).ok();

        // CURSOR_SCALE alone maps to --cursor-scale.
        let p = write_temp("cs_15", "CURSOR_SCALE=1.5\n");
        assert!((args_from_config(&p).unwrap().cursor_scale - 1.5).abs() < 1e-9);
        fs::remove_file(&p).ok();

        // Empty CURSOR_SCALE is ignored and lets EXTRA_FLAGS through.
        let p = write_temp(
            "cs_empty",
            "CURSOR_SCALE=\nEXTRA_FLAGS=\"--cursor-scale 1.75\"\n",
        );
        assert!((args_from_config(&p).unwrap().cursor_scale - 1.75).abs() < 1e-9);
        fs::remove_file(&p).ok();

        // CURSOR_SCALE wins over a stale `--cursor-scale <v>` in EXTRA_FLAGS
        // without eating unrelated flags.
        let p = write_temp(
            "cs_dedup_space",
            "EXTRA_FLAGS=\"--fps 24 --cursor-scale 1.25\"\nCURSOR_SCALE=2.0\n",
        );
        let a = args_from_config(&p).unwrap();
        assert!((a.cursor_scale - 2.0).abs() < 1e-9);
        assert_eq!(a.fps, Some(24));
        fs::remove_file(&p).ok();

        // CURSOR_SCALE also wins over `--cursor-scale=<v>` in EXTRA_FLAGS.
        let p = write_temp(
            "cs_dedup_eq",
            "EXTRA_FLAGS=\"--fps 30 --cursor-scale=1.25\"\nCURSOR_SCALE=2.5\n",
        );
        let a = args_from_config(&p).unwrap();
        assert!((a.cursor_scale - 2.5).abs() < 1e-9);
        assert_eq!(a.fps, Some(30));
        fs::remove_file(&p).ok();
    }

    #[test]
    fn multi_monitor_config_bridge() {
        let p = write_temp("mm1", "MULTI_MONITOR=1\nVIRTUAL_DISPLAY=1\n");
        let a = args_from_config(&p).unwrap();
        assert!(a.multi_monitor && a.virtual_display);
        fs::remove_file(&p).ok();
        let p = write_temp("mm0", "VIRTUAL_DISPLAY=1\n");
        assert!(!args_from_config(&p).unwrap().multi_monitor);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn lossless_text_is_on_unless_the_config_turns_it_off() {
        for (name, body, off) in [
            ("lt-unset", "ENABLE_H264=1\n", false),
            ("lt-1", "LOSSLESS_TEXT=1\n", false),
            ("lt-0", "LOSSLESS_TEXT=0\n", true),
        ] {
            let p = write_temp(name, body);
            assert_eq!(
                args_from_config(&p).unwrap().no_lossless_text,
                off,
                "{body}"
            );
            fs::remove_file(&p).ok();
        }
    }

    #[test]
    fn network_autodetect_is_on_unless_the_config_turns_it_off() {
        for (name, body, off) in [
            ("na-unset", "ENABLE_H264=1\n", false),
            ("na-1", "NETWORK_AUTODETECT=1\n", false),
            ("na-0", "NETWORK_AUTODETECT=0\n", true),
        ] {
            let p = write_temp(name, body);
            assert_eq!(
                args_from_config(&p).unwrap().no_network_autodetect,
                off,
                "{body}"
            );
            fs::remove_file(&p).ok();
        }
        // The old opt-in flag still parses, and changes nothing.
        let p = write_temp("na-flag", "EXTRA_FLAGS=\"--network-autodetect\"\n");
        assert!(!args_from_config(&p).unwrap().no_network_autodetect);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn bitrate_config_bridge() {
        // BITRATE alone maps to --bitrate.
        let p = write_temp("br1", "BITRATE=8\n");
        assert_eq!(args_from_config(&p).unwrap().bitrate, 8);
        fs::remove_file(&p).ok();

        // BITRATE wins over a stale `--bitrate` in EXTRA_FLAGS (which is dropped
        // so clap never sees a duplicate) WITHOUT eating the other EXTRA_FLAGS.
        let p = write_temp("br2", "EXTRA_FLAGS=\"--fps 24 --bitrate 6\"\nBITRATE=12\n");
        let a = args_from_config(&p).unwrap();
        assert_eq!(a.bitrate, 12);
        assert_eq!(a.fps, Some(24)); // the non-bitrate flag survived the strip
        fs::remove_file(&p).ok();

        // Unset → the server default (6).
        let p = write_temp("br3", "ENABLE_H264=1\n");
        assert_eq!(args_from_config(&p).unwrap().bitrate, 6);
        fs::remove_file(&p).ok();

        // Empty BITRATE is ignored (no arg pushed) → default, not an error.
        let p = write_temp("br4", "BITRATE=\n");
        assert_eq!(args_from_config(&p).unwrap().bitrate, 6);
        fs::remove_file(&p).ok();
    }

    #[test]
    fn password_file_config_bridge() {
        // PASSWORD_FILE maps to --password-file and turns the Keychain default off.
        let p = write_temp("pwf1", "PASSWORD_FILE=/tmp/x/pw\n");
        let a = args_from_config(&p).unwrap();
        fs::remove_file(&p).ok();
        assert_eq!(a.password_file.as_deref(), Some(Path::new("/tmp/x/pw")));
        assert!(!a.keychain);

        // Both set explicitly is a conflict, not a silent pick, and the
        // error says how to fix the config.
        let p = write_temp("pwf2", "PASSWORD_FILE=/tmp/x/pw\nUSE_KEYCHAIN=1\n");
        let e = args_from_config(&p).unwrap_err().to_string();
        fs::remove_file(&p).ok();
        assert!(e.contains("USE_KEYCHAIN=0"), "{e}");

        // PASSWORD_FILE with USE_KEYCHAIN=0 (as config.env.example says).
        let p = write_temp("pwf2b", "PASSWORD_FILE=/tmp/x/pw\nUSE_KEYCHAIN=0\n");
        let a = args_from_config(&p).unwrap();
        fs::remove_file(&p).ok();
        assert!(a.password_file.is_some() && !a.keychain);

        // Empty PASSWORD_FILE is ignored → Keychain default as before.
        let p = write_temp("pwf3", "PASSWORD_FILE=\n");
        let a = args_from_config(&p).unwrap();
        fs::remove_file(&p).ok();
        assert!(a.password_file.is_none());
        assert!(a.keychain);
    }

    /// A 0600 password file for the tests.
    fn write_pw(name: &str, body: &str) -> PathBuf {
        let p = write_temp(name, body);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        p
    }

    #[test]
    fn password_file_access_rule() {
        assert!(check_password_file_access(0o100600, 501, 501).is_ok());
        assert!(check_password_file_access(0o100400, 501, 501).is_ok());
        // Any group/other bit is refused, not only read.
        for mode in [0o100644, 0o100640, 0o100620, 0o100601, 0o100610] {
            let e = check_password_file_access(mode, 501, 501)
                .unwrap_err()
                .to_string();
            assert!(e.contains(&format!("{:04o}", mode & 0o7777)), "{e}");
        }
        let e = check_password_file_access(0o100600, 0, 501)
            .unwrap_err()
            .to_string();
        assert!(e.contains("uid 0"), "{e}");
    }

    #[test]
    fn password_file_refuses_open_permissions() {
        let p = write_pw("pwf7", "s3cret\n");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        let e = format!("{:#}", read_password_file(&p).unwrap_err());
        fs::remove_file(&p).ok();
        assert!(e.contains("chmod 600"), "{e}");
        assert!(!e.contains("s3cret"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn password_file_refuses_an_acl() {
        let p = write_pw("pwf-acl", "s3cret\n");
        let status = std::process::Command::new("chmod")
            .args(["+a", "everyone allow read"])
            .arg(&p)
            .status()
            .unwrap();
        assert!(status.success());
        let e = format!("{:#}", read_password_file(&p).unwrap_err());
        // Without the ACL the same file is accepted.
        let status = std::process::Command::new("chmod")
            .arg("-N")
            .arg(&p)
            .status()
            .unwrap();
        assert!(status.success());
        let ok = read_password_file(&p);
        fs::remove_file(&p).ok();
        assert!(
            e.contains("access control list") && e.contains("chmod -N"),
            "{e}"
        );
        assert!(!e.contains("s3cret"));
        assert_eq!(ok.unwrap().as_str(), "s3cret");
    }

    #[test]
    fn password_file_must_be_a_regular_file() {
        // A FIFO without a writer must not block startup.
        let p = std::env::temp_dir().join(format!("macrdp-pwfifo-{}", std::process::id()));
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let e = format!("{:#}", read_password_file(&p).unwrap_err());
        fs::remove_file(&p).ok();
        assert!(e.contains("not a regular file"), "{e}");
        // A directory neither.
        let e = format!(
            "{:#}",
            read_password_file(&std::env::temp_dir()).unwrap_err()
        );
        assert!(e.contains("not a regular file"), "{e}");
    }

    #[test]
    fn password_file_size_and_encoding() {
        let p = write_pw("pwf8", &"x".repeat(MAX_PASSWORD_FILE_BYTES));
        assert_eq!(
            read_password_file(&p).unwrap().len(),
            MAX_PASSWORD_FILE_BYTES
        );
        fs::remove_file(&p).ok();

        let p = write_pw("pwf9", &"x".repeat(MAX_PASSWORD_FILE_BYTES + 1));
        assert!(read_password_file(&p).is_err());
        fs::remove_file(&p).ok();

        let p = write_temp("pwf10", "");
        fs::write(&p, [0x73u8, 0xff, 0x0a]).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        let e = format!("{:#}", read_password_file(&p).unwrap_err());
        fs::remove_file(&p).ok();
        assert!(e.contains("not valid UTF-8"), "{e}");
    }

    #[test]
    fn password_file_reads_and_strips_line_endings() {
        let p = write_pw("pwf4", "s3cret\r\n");
        assert_eq!(read_password_file(&p).unwrap().as_str(), "s3cret");
        fs::remove_file(&p).ok();

        // Any number and kind of line endings, and a byte-order mark, as
        // editors write them; the rest of the password is kept as is.
        for (i, body) in ["two\n\n", "two\r", "\u{feff}two\r\n", "two"]
            .iter()
            .enumerate()
        {
            let p = write_pw(&format!("pwf5-{i}"), body);
            assert_eq!(read_password_file(&p).unwrap().as_str(), "two", "{body:?}");
            fs::remove_file(&p).ok();
        }
        let p = write_pw("pwf11", " sp ace\t\n");
        assert_eq!(read_password_file(&p).unwrap().as_str(), " sp ace\t");
        fs::remove_file(&p).ok();

        let p = write_pw("pwf6", "\n");
        assert!(read_password_file(&p).is_err());
        fs::remove_file(&p).ok();

        assert!(read_password_file(Path::new("/nonexistent/macrdp-pw")).is_err());
    }

    /// A flag set both by a key and in EXTRA_FLAGS takes the last value
    /// instead of failing (the server used to refuse to start and launchd
    /// restarted it in a loop).
    #[test]
    fn a_flag_given_twice_takes_the_last_value() {
        let path = write_temp(
            "dupflags",
            "BIND=127.0.0.1:3390\nBITRATE=8\nENABLE_AAC=1\n\
             EXTRA_FLAGS=\"--bind 0.0.0.0:3391 --bitrate=10 --enable-aac\"\n",
        );
        let args = args_from_config(&path).unwrap();
        fs::remove_file(&path).ok();
        assert_eq!(
            args.bind.to_string(),
            "0.0.0.0:3391",
            "EXTRA_FLAGS comes later"
        );
        assert_eq!(args.bitrate, 8, "the BITRATE key is passed last");
        assert!(args.enable_aac);

        // A list flag still collects every value.
        let args =
            Args::try_parse_from(["macrdp", "--no-remap-apps", "a,b", "--no-remap-apps", "c"])
                .unwrap();
        assert_eq!(args.no_remap_apps, ["a", "b", "c"]);
    }

    #[test]
    fn a_byte_order_mark_and_any_line_ending_are_read() {
        let path = write_temp(
            "bom",
            "\u{feff}BIND=0.0.0.0:3390\rENABLE_AAC=1\r\nHIDPI=1\n",
        );
        let (args, notes) = args_from_config_with_notes(&path).unwrap();
        fs::remove_file(&path).ok();
        assert_eq!(args.bind.to_string(), "0.0.0.0:3390");
        assert!(args.enable_aac);
        assert!(args.hidpi);
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn on_off_keys_take_every_common_spelling() {
        let path = write_temp(
            "onoff",
            "ENABLE_H264=true\nENABLE_AAC=Yes\nHIDPI=on\nRICH_CLIPBOARD=off\n\
             NETWORK_AUTODETECT=\nLOSSLESS_TEXT=2\n",
        );
        let (args, notes) = args_from_config_with_notes(&path).unwrap();
        fs::remove_file(&path).ok();
        assert!(args.enable_h264, "true is on (it used to turn H.264 off)");
        assert!(args.enable_aac);
        assert!(args.hidpi);
        assert!(args.no_rich_clipboard, "off is off");
        assert!(!args.no_network_autodetect, "empty means the default");
        assert!(!args.no_lossless_text, "an unknown value means the default");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("LOSSLESS_TEXT=2"), "{notes:?}");
    }

    #[test]
    fn primary_mode_is_read_the_same_whatever_its_case() {
        let mode = |body: &str| {
            let path = write_temp("pmode", &format!("VIRTUAL_DISPLAY=1\n{body}"));
            let (args, notes) = args_from_config_with_notes(&path).unwrap();
            fs::remove_file(&path).ok();
            let m = if args.capture_primary {
                "capture"
            } else if args.shield_primary {
                "shield"
            } else if args.detach_primary {
                "detach"
            } else {
                "none"
            };
            (m, notes)
        };
        assert_eq!(mode("PRIMARY_MODE=Shield\n").0, "shield");
        assert_eq!(mode("PRIMARY_MODE= detach\n").0, "detach");
        // The old key still applies when the mode is none, empty or absent.
        assert_eq!(mode("PRIMARY_MODE=none\nCAPTURE_PRIMARY=1\n").0, "capture");
        assert_eq!(mode("PRIMARY_MODE=\nCAPTURE_PRIMARY=1\n").0, "capture");
        assert_eq!(mode("CAPTURE_PRIMARY=1\n").0, "capture");
        assert_eq!(mode("PRIMARY_MODE=shield\nCAPTURE_PRIMARY=1\n").0, "shield");
        let (m, notes) = mode("PRIMARY_MODE=sheild\n");
        assert_eq!(m, "none");
        assert!(
            notes.iter().any(|n| n.contains("PRIMARY_MODE=sheild")),
            "{notes:?}"
        );
    }

    /// Bridged on/off keys reach their readers as 1 or 0. (Only runtime code
    /// reads MACRDP_DETACH_RESTART_ON_STUCK, so setting it here is safe.)
    #[test]
    fn bridged_on_off_keys_are_passed_on_as_1_or_0() {
        const VAR: &str = "MACRDP_DETACH_RESTART_ON_STUCK";
        std::env::remove_var(VAR);
        let path = write_temp("bridge1", "DETACH_RESTART_ON_STUCK=maybe\n");
        let (_, notes) = args_from_config_with_notes(&path).unwrap();
        fs::remove_file(&path).ok();
        assert!(
            std::env::var(VAR).is_err(),
            "an unknown value is not passed on"
        );
        assert!(notes
            .iter()
            .any(|n| n.contains("DETACH_RESTART_ON_STUCK=maybe")));

        let path = write_temp("bridge2", "DETACH_RESTART_ON_STUCK=Off\n");
        args_from_config_with_notes(&path).unwrap();
        fs::remove_file(&path).ok();
        assert_eq!(std::env::var(VAR).as_deref(), Ok("0"));
        std::env::remove_var(VAR);

        for key in BRIDGED_ON_OFF_KEYS {
            assert!(CONFIG_KEYS.contains(key), "{key} is not a known key");
        }
    }

    #[test]
    fn password_file_conflicts_with_password_flag() {
        assert!(
            Args::try_parse_from(["macrdp", "--password-file", "/tmp/pw", "--password", "x"])
                .is_err()
        );
        assert!(
            Args::try_parse_from(["macrdp", "--password-file", "/tmp/pw", "--keychain"]).is_err()
        );
        assert!(Args::try_parse_from(["macrdp", "--password-file", "/tmp/pw"]).is_ok());
    }

    #[test]
    fn h264_is_on_unless_turned_off() {
        let p = write_temp("h1", "ENABLE_H264=0\n");
        assert!(!args_from_config(&p).unwrap().enable_h264);
        fs::remove_file(&p).ok();
        let p = write_temp("h2", "ENABLE_H264=1\n");
        assert!(args_from_config(&p).unwrap().enable_h264);
        fs::remove_file(&p).ok();
        assert!(Args::try_parse_from(["macrdp"]).unwrap().enable_h264);
        assert!(
            !Args::try_parse_from(["macrdp", "--no-h264"])
                .unwrap()
                .enable_h264
        );
        // The old opt-in flag is still accepted.
        assert!(
            Args::try_parse_from(["macrdp", "--enable-h264"])
                .unwrap()
                .enable_h264
        );
    }

    #[test]
    fn empty_config_matches_wrapper_defaults() {
        let path = write_temp("empty", "\n# nothing set\n");
        let args = args_from_config(&path).unwrap();
        fs::remove_file(&path).ok();

        assert_eq!(args.bind.to_string(), "127.0.0.1:3390");
        assert!(args.keychain);
        assert!(!args.virtual_display);
        assert!(args.enable_h264, "H.264 is on by default");
        assert!(!args.enable_udp_multitransport);
        assert!(!args.udp_migrate_egfx);
    }

    #[test]
    fn capture_primary_backcompat() {
        let path = write_temp(
            "bc",
            "VIRTUAL_DISPLAY=1\n\
             VD_WIDTH=1920\n\
             VD_HEIGHT=1080\n\
             CAPTURE_PRIMARY=1\n\
             USE_KEYCHAIN=0\n",
        );
        let args = args_from_config(&path).unwrap();
        fs::remove_file(&path).ok();

        assert!(args.capture_primary);
        assert!(!args.detach_primary);
        assert!(!args.keychain);
    }

    #[test]
    fn primary_mode_wins_over_legacy_capture_primary() {
        let path = write_temp(
            "winner",
            "VIRTUAL_DISPLAY=1\nVD_WIDTH=1920\nVD_HEIGHT=1080\nPRIMARY_MODE=detach\nCAPTURE_PRIMARY=1\n",
        );
        let args = args_from_config(&path).unwrap();
        fs::remove_file(&path).ok();

        assert!(args.detach_primary);
        assert!(!args.capture_primary);
    }

    #[test]
    fn config_maps_tls_cert_and_key() {
        let path = write_temp(
            "tls",
            "TLS_CERT=/etc/ssl/macrdp.pem\nTLS_KEY=/etc/ssl/macrdp.key\n",
        );
        let args = args_from_config(&path).unwrap();
        fs::remove_file(&path).ok();
        assert_eq!(args.cert.as_deref(), Some(Path::new("/etc/ssl/macrdp.pem")));
        assert_eq!(args.key.as_deref(), Some(Path::new("/etc/ssl/macrdp.key")));
    }
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "macrdp-tlstest-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write a fresh self-signed cert+key as operator-style PEM files (key 0600,
    /// as `load_pem_cert_and_key` requires). Returns (cert_path, key_path).
    fn write_operator_pem(dir: &Path) -> (PathBuf, PathBuf) {
        let ck = rcgen::generate_simple_self_signed(vec!["macrdp.example".to_string()])
            .expect("gen cert");
        let cert_path = dir.join("operator-cert.pem");
        let key_path = dir.join("operator-key.pem");
        fs::write(&cert_path, ck.cert.pem()).unwrap();
        fs::write(&key_path, ck.key_pair.serialize_pem()).unwrap();
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
        (cert_path, key_path)
    }

    #[test]
    fn a_generated_cert_names_the_host() {
        use std::net::IpAddr;
        let lan: IpAddr = "192.168.0.228".parse().unwrap();
        let zt: IpAddr = "10.241.176.121".parse().unwrap();
        let v6: IpAddr = "2001:db8::5".parse().unwrap();
        let skipped: [IpAddr; 4] = [
            "127.0.0.1".parse().unwrap(),
            "169.254.3.4".parse().unwrap(),
            "fe80::1".parse().unwrap(),
            "0.0.0.0".parse().unwrap(),
        ];
        let mut ips = vec![lan, zt, v6, lan];
        ips.extend(skipped);
        let (cn, dns, addrs) = cert_names(Some("Clints-Mac-mini.local"), &ips);
        assert_eq!(cn, "Clints-Mac-mini.local");
        assert_eq!(
            dns,
            ["Clints-Mac-mini.local", "Clints-Mac-mini", "localhost"]
        );
        assert_eq!(
            addrs,
            [
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                "::1".parse().unwrap(),
                lan,
                zt,
                v6
            ]
        );
        // A bare name gets its .local form; no name falls back to localhost.
        assert_eq!(
            cert_names(Some("mini"), &[]).1,
            ["mini", "mini.local", "localhost"]
        );
        let (cn, dns, _) = cert_names(None, &[]);
        assert_eq!(
            (cn.as_str(), dns),
            ("localhost", vec!["localhost".to_string()])
        );
    }

    #[test]
    fn the_generated_cert_carries_the_names_and_a_finite_life() {
        let ck = generate_host_cert().expect("generate");
        let parsed = Certificate::from_der(ck.cert.der().as_ref()).expect("parse");
        let validity = &parsed.tbs_certificate.validity;
        let life = validity
            .not_after
            .to_system_time()
            .duration_since(validity.not_before.to_system_time())
            .unwrap();
        let days = life.as_secs() / 86_400;
        assert!((3650..=3652).contains(&days), "validity {days} days");
        let pem = ck.cert.pem();
        let der = rustls_pemfile::certs(&mut BufReader::new(pem.as_bytes()))
            .next()
            .unwrap()
            .unwrap();
        let text = String::from_utf8_lossy(der.as_ref()).into_owned();
        assert!(text.contains("localhost"), "no localhost SAN");
        // iPAddress SAN [7] for 127.0.0.1: tag 0x87, length 4, the address.
        assert!(
            der.as_ref()
                .windows(6)
                .any(|w| w == [0x87, 4, 127, 0, 0, 1]),
            "no 127.0.0.1 address SAN"
        );
        if let Some(host) = host_name() {
            assert!(
                text.contains(host.trim()),
                "the host name {host} is missing"
            );
        }
    }

    #[test]
    fn an_expired_self_signed_cert_is_noticed() {
        let dir = unique_dir("expired");
        let write = |name: &str, not_after: time::OffsetDateTime| {
            let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
            params.not_before = not_after - time::Duration::days(30);
            params.not_after = not_after;
            let key = rcgen::KeyPair::generate().unwrap();
            let path = dir.join(name);
            fs::write(&path, params.self_signed(&key).unwrap().pem()).unwrap();
            path
        };
        let now = time::OffsetDateTime::now_utc();
        assert!(self_signed_expired(&write(
            "old.pem",
            now - time::Duration::days(1)
        )));
        assert!(!self_signed_expired(&write(
            "new.pem",
            now + time::Duration::days(1)
        )));
        assert!(!self_signed_expired(&dir.join("missing.pem")));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn classify_expiry_covers_expired_soon_ok() {
        let now = SystemTime::now();
        assert_eq!(
            classify_expiry(now - Duration::from_secs(60), now, 14),
            CertExpiry::Expired
        );
        assert_eq!(
            classify_expiry(now + Duration::from_secs(3 * 86_400), now, 14),
            CertExpiry::Soon(3)
        );
        assert_eq!(
            classify_expiry(now + Duration::from_secs(60 * 86_400), now, 14),
            CertExpiry::Ok
        );
    }

    #[test]
    fn operator_cert_loads_without_self_signing() {
        let store = unique_dir("op");
        let (cert, key) = write_operator_pem(&store);
        // cert_dir is a DIFFERENT, empty dir — proving we don't touch it.
        let cert_dir = unique_dir("op-certdir");

        let mat = make_tls_acceptor(&cert_dir, Some(&cert), Some(&key)).expect("operator load");
        assert!(
            !mat.spki_der.is_empty(),
            "SPKI must be extracted for CredSSP"
        );
        assert!(!mat.cert_der.is_empty() && !mat.key_der.is_empty());
        // No self-signed material written into cert_dir.
        assert!(!cert_dir.join("cert.pem").exists());
        assert!(!cert_dir.join("key.pem").exists());

        fs::remove_dir_all(&store).ok();
        fs::remove_dir_all(&cert_dir).ok();
    }

    #[test]
    fn operator_missing_file_is_hard_error_not_self_sign() {
        let cert_dir = unique_dir("op-missing");
        let missing_cert = cert_dir.join("nope-cert.pem");
        let missing_key = cert_dir.join("nope-key.pem");
        let res = make_tls_acceptor(&cert_dir, Some(&missing_cert), Some(&missing_key));
        assert!(
            res.is_err(),
            "a missing operator cert must error, never self-sign"
        );
        // And it must NOT have generated a fallback self-signed cert.
        assert!(!cert_dir.join("cert.pem").exists());
        fs::remove_dir_all(&cert_dir).ok();
    }

    #[test]
    fn operator_cert_without_key_is_error() {
        let store = unique_dir("op-onearg");
        let (cert, _key) = write_operator_pem(&store);
        let cert_dir = unique_dir("op-onearg-certdir");
        // Only --cert, no --key: make_tls_acceptor rejects (defensive; async_main
        // also validates before calling).
        let res = make_tls_acceptor(&cert_dir, Some(&cert), None);
        assert!(res.is_err());
        fs::remove_dir_all(&store).ok();
        fs::remove_dir_all(&cert_dir).ok();
    }

    #[test]
    fn default_path_still_generates_self_signed() {
        let cert_dir = unique_dir("default");
        let mat = make_tls_acceptor(&cert_dir, None, None).expect("default self-signed");
        assert!(!mat.spki_der.is_empty());
        // Default path persists into cert_dir for stable TOFU.
        assert!(cert_dir.join("cert.pem").exists());
        assert!(cert_dir.join("key.pem").exists());
        fs::remove_dir_all(&cert_dir).ok();
    }
}
