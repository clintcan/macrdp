//! Input forwarding: RDP keyboard/mouse PDUs → macOS CGEvents.
//!
//! `ironrdp_server` hands us scancodes (PS/2 Set 1) and absolute mouse coords
//! in desktop-pixel space. We translate to macOS virtual keycodes and post via
//! `CGEventPost(kCGHIDEventTap)`. Non-macOS targets get a logging stub.

use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent, RdpServerInputHandler};
#[cfg(not(target_os = "macos"))]
use tracing::trace;

/// What the connected client announced about its keyboard, filled per
/// connection by `conn_hooks::KeyboardLayoutHook`. Read by the input handler to
/// auto-select a non-US layout when `--keyboard-layout` isn't given.
#[derive(Debug, Default)]
pub struct ClientKeyboard {
    /// The client's Windows keyboard-layout identifier (KLID); 0 = unknown /
    /// not announced.
    pub klid: std::sync::atomic::AtomicU32,
    /// The client runs on macOS (General capability set platform), so its
    /// keyboard has Mac key labels.
    pub mac_client: std::sync::atomic::AtomicBool,
}

pub type SharedKeyboardLayout = std::sync::Arc<ClientKeyboard>;

pub struct MacInputHandler {
    /// Live session desktop size, shared with `CaptureDisplay`. Read per
    /// mouse event (not copied at construction) so coordinate scaling stays
    /// correct when the client-resolution auto-adopt resizes the session.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    desktop_size: crate::capture::SharedDesktopSize,
    /// Records mouse-button-down timestamps so the H.264 path can lower its
    /// keyframe threshold briefly after a click. `None` with `--no-h264`.
    click_signal: Option<crate::capture::ClickSignal>,
    /// Shared with `InputRelease`, so the connection hook can release what a
    /// connection left pressed when it ends (the server owns this handler).
    #[cfg(target_os = "macos")]
    inner: std::sync::Arc<std::sync::Mutex<macos::Inner>>,
}

/// Releases the keys, buttons and modifiers the ended connection left pressed
/// on the Mac. `conn_hooks::InputReleaseHook` calls it from `on_disconnected`.
#[derive(Clone)]
pub struct InputRelease {
    #[cfg(target_os = "macos")]
    inner: std::sync::Arc<std::sync::Mutex<macos::Inner>>,
}

impl InputRelease {
    pub fn release_all(&self, why: &'static str) {
        #[cfg(target_os = "macos")]
        objc2::rc::autoreleasepool(|_| lock_inner(&self.inner).release_all(why));
        #[cfg(not(target_os = "macos"))]
        let _ = why;
    }
}

/// A panic while the lock was held leaves the state as it was; input goes on.
#[cfg(target_os = "macos")]
fn lock_inner(inner: &std::sync::Mutex<macos::Inner>) -> std::sync::MutexGuard<'_, macos::Inner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl MacInputHandler {
    /// `target_display_id` identifies the macOS display we're posting
    /// events into: `None` means the current primary panel; `Some(id)`
    /// is the `CGDirectDisplayID` we should re-query bounds for on
    /// every event. Re-querying matters because the target's global
    /// origin can move *after* this handler is constructed — e.g.
    /// `--detach-primary` disables the built-in panel mid-session,
    /// which shifts the virtual display to `(0, 0)`.
    pub fn new(
        desktop_size: crate::capture::SharedDesktopSize,
        target_display_id: Option<u32>,
        click_signal: Option<crate::capture::ClickSignal>,
        keyboard_layout: Option<String>,
        keyboard_layout_klid: Option<SharedKeyboardLayout>,
    ) -> anyhow::Result<Self> {
        #[cfg(target_os = "macos")]
        let inner = macos::Inner::new(
            target_display_id,
            keyboard_layout.as_deref(),
            keyboard_layout_klid,
        )?;
        #[cfg(not(target_os = "macos"))]
        {
            let _ = target_display_id;
            let _ = keyboard_layout;
            let _ = keyboard_layout_klid;
        }
        Ok(Self {
            desktop_size,
            click_signal,
            #[cfg(target_os = "macos")]
            inner: std::sync::Arc::new(std::sync::Mutex::new(inner)),
        })
    }

    /// The handle `conn_hooks::InputReleaseHook` uses when a connection ends.
    pub fn release_handle(&self) -> InputRelease {
        InputRelease {
            #[cfg(target_os = "macos")]
            inner: std::sync::Arc::clone(&self.inner),
        }
    }
}

impl MacInputHandler {
    /// --multi-monitor: share the cell the multi-monitor capture fills, so a
    /// pointer event goes to the monitor it lands on.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn with_active_monitors(self, monitors: crate::multi_monitor::ActiveMonitors) -> Self {
        #[cfg(target_os = "macos")]
        {
            lock_inner(&self.inner).active_monitors = monitors;
        }
        self
    }
}

/// Each event is handled inside its own autorelease pool. The threads that run
/// the server never drain one, and `CGEventPost` autoreleases about 560 bytes
/// per event, so without the pool that memory is never freed.
impl RdpServerInputHandler for MacInputHandler {
    fn keyboard(&mut self, event: KeyboardEvent) {
        #[cfg(target_os = "macos")]
        objc2::rc::autoreleasepool(|_| lock_inner(&self.inner).keyboard(event));
        #[cfg(not(target_os = "macos"))]
        trace!(?event, "keyboard event (stub)");
    }

    fn mouse(&mut self, event: MouseEvent) {
        // A button-down is the "user intent" signal the H.264 path uses to lower
        // its keyframe threshold for a moment (a click usually precedes a UI
        // change). Record before delegating, since `inner.mouse` takes `event`.
        if let Some(sig) = &self.click_signal {
            if matches!(
                event,
                MouseEvent::Button {
                    button: MouseButton::Left | MouseButton::Right | MouseButton::Middle,
                    pressed: true,
                    ..
                }
            ) {
                sig.record_click();
            }
        }
        #[cfg(target_os = "macos")]
        {
            let (width, height) = self.desktop_size.get();
            let letterbox = self.desktop_size.letterbox();
            objc2::rc::autoreleasepool(|_| {
                lock_inner(&self.inner).mouse(event, width, height, letterbox);
            });
        }
        #[cfg(not(target_os = "macos"))]
        trace!(?event, "mouse event (stub)");
    }
}

/// Map an RDP client coordinate (`x`,`y` in a `dw`×`dh` client frame) to a point
/// *offset* within the target Mac display (`sw`×`sh` points; caller adds the
/// display origin).
///
/// - `letterbox = false` (stretch/fill): the whole client frame maps linearly
///   onto the whole Mac screen.
/// - `letterbox = true`: the Mac occupies a centered, aspect-preserved sub-rect
///   of the client frame (matching capture's `preserves_aspect_ratio`), so we map
///   into that sub-rect; coords landing in the black bars clamp to the nearest
///   screen edge rather than off-screen.
///
/// Pure (no platform deps) so it's unit-tested on every target.
/// --multi-monitor: desktop point `(x, y)` on monitor `(mx, my, mw, mh)`
/// (desktop pixels), mapped onto that monitor's display at global bounds
/// `(ox, oy, w, h)` (points). A point off the monitor (in a gap) is clamped to
/// its nearest edge.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn map_onto_monitor(
    (x, y): (u16, u16),
    (mx, my, mw, mh): (u16, u16, u16, u16),
    (ox, oy, w, h): (f64, f64, f64, f64),
) -> (f64, f64) {
    let local = |p: u16, start: u16, len: u16| {
        f64::from(p.saturating_sub(start).min(len.saturating_sub(1)))
    };
    let sx = w / f64::from(mw.max(1));
    let sy = h / f64::from(mh.max(1));
    (ox + local(x, mx, mw) * sx, oy + local(y, my, mh) * sy)
}

fn map_client_to_display(
    x: u16,
    y: u16,
    dw: u16,
    dh: u16,
    sw: f64,
    sh: f64,
    letterbox: bool,
) -> (f64, f64) {
    let dwf = f64::from(dw.max(1));
    let dhf = f64::from(dh.max(1));
    let (mx, my) = if letterbox {
        let mac_aspect = sw / sh.max(1.0);
        let out_aspect = dwf / dhf;
        let (cw, ch) = if out_aspect > mac_aspect {
            (dhf * mac_aspect, dhf) // pillarbox: bars left/right
        } else {
            (dwf, dwf / mac_aspect) // letterbox: bars top/bottom
        };
        let off_x = (dwf - cw) / 2.0;
        let off_y = (dhf - ch) / 2.0;
        let fx = ((f64::from(x) - off_x) / cw).clamp(0.0, 1.0);
        let fy = ((f64::from(y) - off_y) / ch).clamp(0.0, 1.0);
        (fx * sw, fy * sh)
    } else {
        (f64::from(x) * sw / dwf, f64::from(y) * sh / dhf)
    };
    // Clamp the result INTO the display, on both paths.
    //
    // Why the direct-scale path needs it at all: some clients (observed: iOS
    // Windows App in "Mouse pointer" mode, whose touch-to-cursor math
    // rubber-bands past the desktop bounds when the user keeps dragging beyond
    // where the on-screen cursor visually stops) report x/y well outside
    // [0,dw)x[0,dh) — e.g. y=549 against a negotiated desktop_h of 505.
    //
    // Why the bound is `s - 1` and not `s`: a display of height `sh` covers
    // rows 0..=sh-1, so `sh` itself is the first row PAST it. That one pixel is
    // load-bearing on a headless-vd layout, where the vd sits at (0,0) and the
    // physical panel is parked beside it at (sw, 0): a point at y == sh is dead
    // space owned by NO display (so macOS's edge-triggered UI — Dock and
    // menu-bar auto-reveal — never fires), and x == sw is the physical panel's
    // first column (so the cursor teleports off the display the client is
    // watching). The letterbox path reached the same two values via its
    // clamp-to-1.0 fraction, so it gets the same treatment.
    (
        mx.clamp(0.0, (sw - 1.0).max(0.0)),
        my.clamp(0.0, (sh - 1.0).max(0.0)),
    )
}

/// The inverse of [`map_client_to_display`]: a point offset `(mx, my)` in the
/// `sw`x`sh` display (points) to the client frame (`dw`x`dh` pixels), for a
/// Pointer Position Update. Rounded and clamped into the frame.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn map_display_to_client(
    mx: f64,
    my: f64,
    dw: u16,
    dh: u16,
    sw: f64,
    sh: f64,
    letterbox: bool,
) -> (u16, u16) {
    let dwf = f64::from(dw.max(1));
    let dhf = f64::from(dh.max(1));
    let sw = sw.max(1.0);
    let sh = sh.max(1.0);
    let (x, y) = if letterbox {
        let mac_aspect = sw / sh;
        let (cw, ch) = if dwf / dhf > mac_aspect {
            (dhf * mac_aspect, dhf)
        } else {
            (dwf, dwf / mac_aspect)
        };
        let off_x = (dwf - cw) / 2.0;
        let off_y = (dhf - ch) / 2.0;
        (mx / sw * cw + off_x, my / sh * ch + off_y)
    } else {
        (mx * dwf / sw, my * dhf / sh)
    };
    (
        x.round().clamp(0.0, dwf - 1.0) as u16,
        y.round().clamp(0.0, dhf - 1.0) as u16,
    )
}

/// macOS virtual keycodes whose `Ctrl+<key>` combo is remapped to `Cmd+<key>`
/// under --map-ctrl-to-cmd: C V X A Z S F N T W O P R G , (copy / paste / cut /
/// select-all / undo / save / find / new / new-tab / close / open / print /
/// reload / find-next / preferences). Deliberately EXCLUDES Q (`Cmd+Q` quits — a nasty
/// surprise from `Ctrl+Q`) and all nav keys (Mac word-nav is Option+arrow, not
/// Cmd+arrow). Windows redo (`Ctrl+Y`) is intentionally not here — Mac redo is
/// `Cmd+Shift+Z`, reachable via `Ctrl+Shift+Z` through the Z mapping.
///
/// Pure (no platform deps) so it lives at file scope and is unit-tested on
/// every target; `mod macos` reaches it via `use super::is_remappable_shortcut`.
fn is_remappable_shortcut(vk: u16) -> bool {
    matches!(
        vk,
        0x08 // C
            | 0x09 // V
            | 0x07 // X
            | 0x00 // A
            | 0x06 // Z
            | 0x01 // S
            | 0x03 // F
            | 0x2D // N
            | 0x11 // T
            | 0x0D // W
            | 0x1F // O
            | 0x23 // P
            | 0x0F // R
            | 0x05 // G
            | 0x2B // , (Cmd+, = Preferences)
    )
}

/// Pure decision table for the MOUSE half of the Ctrl→Cmd remap: should a
/// left click's Control be delivered to macOS as Command?
///
/// Mirrors the keyboard gate in `key()` minus the per-key
/// `is_remappable_shortcut` test (a click has no vk). Evaluated ONCE per
/// gesture — at button-down — and the verdict is latched for the matching drag
/// and up (see `Inner::left_click_remapped`). Split out pure so the whole table
/// (remap × ctrl × cmd × alt × excluded) is unit-tested on every target, the
/// way `map_client_to_display` is; the impure inputs are gathered by
/// `Inner::click_remap_active`, which checks the cheap flags through this
/// function first and only then pays for the frontmost-app lookup.
/// How `Inner::key` handles a key in the translated block while a non-US
/// layout is active.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum LayoutRoute {
    /// Translate the key-down to a character and post it as a string. With
    /// `release_keycode`, the key is down as a keycode (an earlier Ctrl+K
    /// down or repeat): post that keycode's up first.
    Translate { release_keycode: bool },
    /// Post the keycode, as with no layout.
    Keycode,
    /// Swallow the key-up of a translated key-down (its string already went
    /// out as a key-down and key-up of keycode 0).
    Swallow,
}

/// The route of one event of a key in the translated block under a non-US
/// layout. `plain` means no Cmd/Ctrl is held now; `keycode_held` means the
/// key's last key-down went out as a keycode. The key-up follows the last
/// key-down, not the modifiers held at the key-up: Ctrl+K down goes out as a
/// keycode, so its up must too, also when Ctrl is released first. An
/// auto-repeat down after Ctrl is released is translated, so the keycode is
/// released first and the up is swallowed.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn layout_route(down: bool, plain: bool, keycode_held: bool) -> LayoutRoute {
    match (down, plain, keycode_held) {
        (true, true, held) => LayoutRoute::Translate {
            release_keycode: held,
        },
        (true, false, _) | (false, _, true) => LayoutRoute::Keycode,
        (false, _, false) => LayoutRoute::Swallow,
    }
}

fn should_remap_click(remap_on: bool, ctrl: bool, cmd: bool, alt: bool, excluded: bool) -> bool {
    remap_on && ctrl && !cmd && !alt && !excluded
}

/// A left-button event against the app-switcher HUD click latch: whether to
/// swallow it, and the latch afterwards. A down on the switcher is swallowed
/// and latched so its up is swallowed too. Any other down clears the latch, so
/// a latch left by a lost up can't swallow a normal click's up (which would
/// leave the button held on the Mac). An up is swallowed iff latched.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn switcher_click_step(latched: bool, down: bool, on_switcher: bool) -> (bool, bool) {
    match (down, on_switcher) {
        (true, true) => (true, true),
        (true, false) => (false, false),
        (false, _) => (latched, false),
    }
}

/// Does a button-down bring the app under the cursor to the front? Only a
/// plain left click does: right/middle clicks open menus in place, Cmd+click
/// on a background window acts on it without activating its app, and
/// Ctrl+click is a secondary click (or, under --map-ctrl-to-cmd, a Cmd+click).
/// Gates the click hit-test's feed into the app switcher's focus tracking.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_activating_click(left_button: bool, cmd: bool, ctrl: bool) -> bool {
    left_button && !cmd && !ctrl
}

/// Non-modifier keys this server posted a key-down for on the Mac and no
/// key-up yet, by macOS virtual keycode.
///
/// No key-up comes for a key that was down when the connection ended (a
/// dropped link, a killed client, a takeover): the Mac keeps it pressed until
/// the same key is pressed again, for the local user and the next client.
/// `Inner::release_all` posts a key-up for each key in this set. Modifiers are
/// tracked apart, in `ModifierState`, because they are posted as FlagsChanged.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Default)]
struct HeldKeys {
    down: std::collections::BTreeSet<u16>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl HeldKeys {
    /// Record a posted key-down (`down`) or key-up of `vk`.
    fn note(&mut self, vk: u16, down: bool) {
        if down {
            self.down.insert(vk);
        } else {
            self.down.remove(&vk);
        }
    }

    /// Forget every held key; returns them (ascending) for the caller to post
    /// a key-up each.
    fn take_all(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.down).into_iter().collect()
    }
}

/// What releases held input on the Mac (see `resync_plan`).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum ResyncTrigger {
    /// A connection ended or a new one began.
    ConnectionEdge,
    /// The client's window got the focus back (`keystate::FocusIn`).
    FocusIn,
    /// No input for `mods_resync_idle_ms()`.
    IdleGap,
}

/// What `resync_modifiers_if_stale` must do for one trigger. Split out pure —
/// like `should_remap_click` — so the decision table is unit-tested on every
/// target; the method itself only gathers the inputs and performs the effects.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct ResyncPlan {
    /// Buttons to release with a synthetic Up (left, right, middle). Only on a
    /// connection edge: an idle gap must never drop a drag in progress, and
    /// mstsc sends the button-down of the click that gives it the focus
    /// before its focus-in Synchronize.
    release_buttons: [bool; 3],
    /// Post a key-up for each held key and remapped key, and forget the
    /// per-key state. On a connection edge and a focus-in: no key-up comes
    /// for a key released in another window.
    release_keys: bool,
    /// Drop the click latch. Connection edge only — clearing it while a
    /// button can still be down would undo the down/up consistency fix.
    clear_click_latch: bool,
    /// Post the `FlagsChanged` that releases held modifiers. Gated on a
    /// modifier actually being held, so a clean reconnect doesn't bother macOS.
    post_flags_changed: bool,
}

/// `buttons_down`: left, right, middle as currently tracked. `mods_held`: any
/// non-lock modifier is held.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn resync_plan(trigger: ResyncTrigger, buttons_down: [bool; 3], mods_held: bool) -> ResyncPlan {
    let edge = trigger == ResyncTrigger::ConnectionEdge;
    ResyncPlan {
        release_buttons: if edge { buttons_down } else { [false; 3] },
        release_keys: trigger != ResyncTrigger::IdleGap,
        clear_click_latch: edge,
        post_flags_changed: mods_held,
    }
}

/// When true, invert the client's wheel direction (both axes) before posting.
/// For a Mac with natural scrolling on, where a local tool such as LinearMouse
/// un-reverses the physical wheel but can't see macrdp's synthetic scroll
/// events (#240). Opt-in via `--reverse-scroll`; off by default.
static REVERSE_SCROLL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_reverse_scroll(on: bool) {
    REVERSE_SCROLL.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The whole-point delta to stamp on a mouse move from `from` to `to`. The
/// difference of the rounded positions, not the rounded difference: positions
/// are fractional on a HiDPI or scaled session, and this way the deltas of a
/// slow drag still add up to the distance moved.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// macOS's button number for a mouse's side button: the client's back (X1)
/// and forward (X2) buttons are macOS buttons 3 and 4, which browsers and
/// Finder take as back and forward. `None` for the other buttons.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn side_button_number(button: MouseButton) -> Option<i64> {
    match button {
        MouseButton::X1 => Some(3),
        MouseButton::X2 => Some(4),
        _ => None,
    }
}

fn move_delta(from: (f64, f64), to: (f64, f64)) -> (i64, i64) {
    let step = |a: f64, b: f64| b.round() as i64 - a.round() as i64;
    (step(from.0, to.0), step(from.1, to.1))
}

/// Where a mouse move starts from, for its delta. Normally `last`, the point
/// we posted last. The Mac's cursor (`cursor`) can be elsewhere: at startup,
/// after a disconnect warped it home, or after the Mac's own mouse moved it.
/// Then the move starts there, or an app that moves by the delta would see one
/// large jump. A cursor still at one of our `recent` moves is only the
/// WindowServer catching up with what we posted, and starting from there would
/// count that distance twice.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn move_origin(
    last: (f64, f64),
    cursor: Option<(f64, f64)>,
    recent: &crate::cursor::moves::ClientMoves,
    now: std::time::Instant,
) -> (f64, f64) {
    match cursor {
        Some(at) if !recent.is_client_move_at(at, now) => at,
        _ => last,
    }
}

/// The client's wheel delta, inverted when `reverse` is set.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn wheel_delta(raw: i32, reverse: bool) -> i32 {
    if reverse {
        raw.saturating_neg()
    } else {
        raw
    }
}

/// Wheel units per posted scroll line; see `Inner::scroll`.
const SCROLL_UNITS_PER_LINE: i32 = 60;

/// Adds a wheel delta to the running total and returns the lines to post (at
/// most 5 per event) and the new total. Whatever the cap cuts off is dropped,
/// and a reversal starts from zero.
fn scroll_lines(accum: i32, delta: i32) -> (i32, i32) {
    let accum = if delta != 0 && accum != 0 && (accum < 0) != (delta < 0) {
        delta
    } else {
        accum.saturating_add(delta)
    };
    let lines = accum / SCROLL_UNITS_PER_LINE;
    (lines.clamp(-5, 5), accum - lines * SCROLL_UNITS_PER_LINE)
}

/// One wheel unit in an ainput wheel value. FreeRDP's ainput channel sends
/// wheel values in 16.16 fixed point: one notch (120 units) is `120 << 16`
/// (FreeRDP 3 `freerdp_client_send_wheel_event`).
const AINPUT_WHEEL_ONE: i64 = 1 << 16;

/// Converts an ainput wheel value to whole wheel units, as the normal input
/// path sends them. Returns the units and the fraction to keep for the next
/// event. A reversal starts from zero.
fn ainput_wheel_units(rest: i32, value: i32) -> (i32, i32) {
    let total = if value != 0 && rest != 0 && (rest < 0) != (value < 0) {
        i64::from(value)
    } else {
        i64::from(rest) + i64::from(value)
    };
    let units = total / AINPUT_WHEEL_ONE;
    let rest = total - units * AINPUT_WHEEL_ONE;
    // |total| <= 2^32, so |units| <= 2^16 and |rest| < 2^16: both fit.
    (
        i32::try_from(units).unwrap_or_default(),
        i32::try_from(rest).unwrap_or_default(),
    )
}

#[cfg(test)]
mod input_tap_tests {
    use super::posts_as_hardware;

    /// GHSA-fqq4-j52r-g448: hardware posting only from the session on the
    /// Mac's screen; another session, or not knowing, posts to macrdp's own.
    #[test]
    fn input_goes_out_as_hardware_only_from_the_session_on_the_screen() {
        assert!(posts_as_hardware(Some(true)));
        assert!(!posts_as_hardware(Some(false)));
        assert!(!posts_as_hardware(None));
    }
}

#[cfg(test)]
mod coord_tests {
    use super::{
        ainput_wheel_units, is_remappable_shortcut, layout_route, map_client_to_display,
        map_display_to_client, move_delta, move_origin, remove_switcher_selection, resync_plan,
        scroll_lines, should_alt_q_quit, should_remap_click, side_button_number,
        switcher_click_step, wheel_delta, HeldKeys, LayoutRoute, ResyncPlan, ResyncTrigger,
    };

    #[test]
    fn a_point_maps_onto_its_monitors_display() {
        // The secondary monitor (1366x768) at desktop (1920,0); its display at
        // global (3840,0), 1:1.
        let secondary = (1920, 0, 1366, 768);
        let display = (3840.0, 0.0, 1366.0, 768.0);
        assert_eq!(
            super::map_onto_monitor((1920, 0), secondary, display),
            (3840.0, 0.0)
        );
        assert_eq!(
            super::map_onto_monitor((3285, 767), secondary, display),
            (5205.0, 767.0)
        );
        // A point in the gap under it clamps to its bottom edge.
        assert_eq!(
            super::map_onto_monitor((2000, 900), secondary, display),
            (3920.0, 767.0)
        );
        // A 2x HiDPI display: half the pixels in points.
        assert_eq!(
            super::map_onto_monitor((100, 50), (0, 0, 1920, 1080), (0.0, 0.0, 960.0, 540.0)),
            (50.0, 25.0)
        );
    }

    #[test]
    fn side_buttons_are_macos_buttons_3_and_4() {
        use ironrdp_server::MouseButton;
        assert_eq!(side_button_number(MouseButton::X1), Some(3));
        assert_eq!(side_button_number(MouseButton::X2), Some(4));
        assert_eq!(side_button_number(MouseButton::Left), None);
        assert_eq!(side_button_number(MouseButton::Right), None);
        assert_eq!(side_button_number(MouseButton::Middle), None);
    }

    #[test]
    fn move_delta_is_the_signed_distance() {
        assert_eq!(move_delta((100.0, 50.0), (137.0, 29.0)), (37, -21));
        assert_eq!(move_delta((100.0, 50.0), (100.0, 50.0)), (0, 0));
        // A display left of or above the main one has negative coordinates.
        assert_eq!(move_delta((-10.0, -5.0), (-14.0, 3.0)), (-4, 8));
    }

    #[test]
    fn move_deltas_of_a_slow_drag_add_up() {
        // Half a point at a time, as on a 2x session.
        for dir in [0.5, -0.5] {
            let (mut pos, mut sum) = ((200.0, 200.0), (0, 0));
            for _ in 0..40 {
                let next = (pos.0 + dir, pos.1 - dir);
                let d = move_delta(pos, next);
                sum = (sum.0 + d.0, sum.1 + d.1);
                pos = next;
            }
            let moved = (dir * 40.0) as i64;
            assert_eq!(sum, (moved, -moved));
        }
    }

    #[test]
    fn a_move_starts_where_the_cursor_really_is() {
        use std::time::{Duration, Instant};
        let mut recent = crate::cursor::moves::ClientMoves::new();
        let t0 = Instant::now();
        // The first move after startup: nothing posted yet.
        let at = (800.0, 500.0);
        assert_eq!(move_origin((0.0, 0.0), Some(at), &recent, t0), at);

        let (a, b) = ((100.0, 100.0), (140.0, 100.0));
        recent.note_at(a, t0);
        recent.note_at(b, t0 + Duration::from_millis(5));
        let soon = t0 + Duration::from_millis(10);
        // The cursor is where we put it, or still catching up with our moves.
        assert_eq!(move_origin(b, Some(b), &recent, soon), b);
        assert_eq!(move_origin(b, Some(a), &recent, soon), b);
        // Rounded by the WindowServer: our exact point, so deltas add up.
        assert_eq!(move_origin(b, Some((140.4, 99.6)), &recent, soon), b);
        // Moved by the Mac's own mouse, or warped home on a disconnect.
        assert_eq!(move_origin(b, Some(at), &recent, soon), at);
        // Unreadable cursor position.
        assert_eq!(move_origin(b, None, &recent, soon), b);
    }

    #[test]
    fn reverse_scroll_inverts_the_wheel_only_when_on() {
        assert_eq!(wheel_delta(120, false), 120);
        assert_eq!(wheel_delta(-3, false), -3);
        assert_eq!(wheel_delta(120, true), -120);
        assert_eq!(wheel_delta(-3, true), 3);
        assert_eq!(wheel_delta(0, true), 0);
        assert_eq!(wheel_delta(i32::MIN, true), i32::MAX);
    }

    #[test]
    fn scroll_drops_what_the_cap_cuts_off() {
        assert_eq!(scroll_lines(0, -1236), (-5, -36));
        assert_eq!(scroll_lines(0, 30), (0, 30));
        assert_eq!(scroll_lines(30, 30), (1, 0));
    }

    #[test]
    fn scroll_saturates_instead_of_overflowing() {
        assert_eq!(scroll_lines(59, i32::MAX), (5, i32::MAX % 60));
    }

    /// FreeRDP's ainput channel sends one notch as `120 << 16`: it must
    /// scroll as far as one notch from the normal input path (2 lines).
    #[test]
    fn an_ainput_notch_scrolls_like_a_normal_notch() {
        assert_eq!(ainput_wheel_units(0, 120 << 16), (120, 0));
        assert_eq!(ainput_wheel_units(0, -120 << 16), (-120, 0));
        let (units, _) = ainput_wheel_units(0, 120 << 16);
        assert_eq!(scroll_lines(0, units), (2, 0));
    }

    #[test]
    fn ainput_fractions_add_up_and_reset_on_reversal() {
        assert_eq!(ainput_wheel_units(0, 1 << 15), (0, 1 << 15));
        assert_eq!(ainput_wheel_units(1 << 15, 1 << 15), (1, 0));
        assert_eq!(ainput_wheel_units(1 << 15, -(3 << 15)), (-1, -(1 << 15)));
        assert_eq!(ainput_wheel_units(0, i32::MIN), (-32768, 0));
        assert_eq!(ainput_wheel_units(65535, i32::MAX), (32768, 65534));
    }

    #[test]
    fn scroll_reversal_ignores_the_previous_direction() {
        let (_, accum) = scroll_lines(0, -1236);
        assert_eq!(scroll_lines(accum, 120), (2, 0));
    }

    /// A key that went down and not up is released by `take_all`; a key that
    /// went down and up is not; auto-repeat downs count once; after `take_all`
    /// nothing is held.
    #[test]
    fn held_keys_tracks_downs_without_ups() {
        let mut h = HeldKeys::default();
        h.note(0x28, true); // K down
        h.note(0x28, true); // auto-repeat
        h.note(0x00, true); // A down
        h.note(0x00, false); // A up
        h.note(0x31, true); // Space down
        assert_eq!(h.take_all(), vec![0x28, 0x31]);
        assert!(h.take_all().is_empty(), "take_all forgets the keys");
        h.note(0x07, false); // a stray key-up (its down was before a reset)
        assert!(h.take_all().is_empty());
    }

    /// Under a non-US layout the key-up follows the key's last key-down.
    #[test]
    fn layout_key_up_follows_its_last_key_down() {
        use LayoutRoute::*;
        // Plain typing: translate the down, swallow the up.
        assert_eq!(
            layout_route(true, true, false),
            Translate {
                release_keycode: false
            }
        );
        assert_eq!(layout_route(false, true, false), Swallow);
        // Ctrl+K, Ctrl released before K: the up goes out as a keycode (it was
        // swallowed, and K stayed down on the Mac).
        assert_eq!(layout_route(true, false, false), Keycode);
        assert_eq!(layout_route(false, true, true), Keycode);
        // Ctrl+K held, Ctrl released, K repeats: release the keycode first,
        // then translate; the up is then swallowed.
        assert_eq!(
            layout_route(true, true, true),
            Translate {
                release_keycode: true
            }
        );
        // K translated, then Ctrl pressed before the K up: still swallowed.
        assert_eq!(layout_route(false, false, false), Swallow);
        // Ctrl held for the whole key: keycodes.
        assert_eq!(layout_route(false, false, true), Keycode);
    }

    /// Connection edge: every tracked button and key is released, the click
    /// latch is cleared, and `FlagsChanged` is posted only if a modifier was
    /// held.
    #[test]
    fn resync_plan_connection_edge_releases_everything() {
        use ResyncTrigger::ConnectionEdge;
        // Mid-drag disconnect: left held, no modifier left.
        assert_eq!(
            resync_plan(ConnectionEdge, [true, false, false], false),
            ResyncPlan {
                release_buttons: [true, false, false],
                release_keys: true,
                clear_click_latch: true,
                post_flags_changed: false,
            },
            "keys and the latch are cleared even though no modifier was held"
        );
        // Every button + a held modifier.
        assert_eq!(
            resync_plan(ConnectionEdge, [true, true, true], true),
            ResyncPlan {
                release_buttons: [true, true, true],
                release_keys: true,
                clear_click_latch: true,
                post_flags_changed: true,
            }
        );
        // Clean reconnect: nothing to release, nothing to post — but state
        // is still cleared.
        assert_eq!(
            resync_plan(ConnectionEdge, [false; 3], false),
            ResyncPlan {
                release_buttons: [false; 3],
                release_keys: true,
                clear_click_latch: true,
                post_flags_changed: false,
            }
        );
    }

    /// Focus-in Synchronize: keys and modifiers go up, buttons and the click
    /// latch stay. mstsc sends the button-down of the focus click before the
    /// Synchronize, so releasing it would end that click and break a drag.
    #[test]
    fn resync_plan_focus_in_releases_keys_not_buttons() {
        assert_eq!(
            resync_plan(ResyncTrigger::FocusIn, [true, true, true], true),
            ResyncPlan {
                release_buttons: [false; 3],
                release_keys: true,
                clear_click_latch: false,
                post_flags_changed: true,
            }
        );
        assert!(!resync_plan(ResyncTrigger::FocusIn, [false; 3], false).post_flags_changed);
    }

    /// Idle gap: modifiers only. A drag/click in progress inside a live
    /// connection is legitimate state, and the latch must survive.
    #[test]
    fn resync_plan_idle_gap_touches_modifiers_only() {
        use ResyncTrigger::IdleGap;
        assert_eq!(
            resync_plan(IdleGap, [true, true, true], true),
            ResyncPlan {
                release_buttons: [false; 3],
                release_keys: false,
                clear_click_latch: false,
                post_flags_changed: true,
            },
            "buttons, keys and latch survive an idle gap"
        );
        assert!(!resync_plan(IdleGap, [false; 3], false).post_flags_changed);
    }

    /// Quitting from the switcher keeps the selection in place (the next app
    /// slides under it), wraps when the last entry goes, and ends at empty.
    #[test]
    fn switcher_quit_moves_selection_to_the_next_app() {
        let mut apps = vec!["A", "B", "C"];
        assert_eq!(remove_switcher_selection(&mut apps, 1), Some(1));
        assert_eq!(apps, ["A", "C"]);
        // Quitting the last entry stays on the new last entry, not the first.
        assert_eq!(remove_switcher_selection(&mut apps, 1), Some(0));
        assert_eq!(apps, ["A"]);
        let mut apps = vec!["A", "B", "C"];
        assert_eq!(remove_switcher_selection(&mut apps, 2), Some(1));
        assert_eq!(apps, ["A", "B"]);
        let mut apps = vec!["A", "B"];
        assert_eq!(remove_switcher_selection(&mut apps, 1), Some(0));
        assert_eq!(apps, ["A"]);
        let mut apps = vec!["A", "B", "C"];
        assert_eq!(remove_switcher_selection(&mut apps, 1), Some(1));
        assert_eq!(remove_switcher_selection(&mut apps, 1), Some(0));
        assert_eq!(apps, ["A"]);
        assert_eq!(remove_switcher_selection(&mut apps, 0), None);
        assert!(apps.is_empty());
    }

    /// `--alt-q-quit` fires for exactly one row: flag on + plain Option. In
    /// particular Option+Shift+Q must NOT become Cmd+Shift+Q (log out).
    #[test]
    fn alt_q_quit_decision_table() {
        // (on, opt, cmd, ctrl, shift) -> expected
        let only_quitting_row = (true, true, false, false, false);
        for on in [false, true] {
            for opt in [false, true] {
                for cmd in [false, true] {
                    for ctrl in [false, true] {
                        for shift in [false, true] {
                            let row = (on, opt, cmd, ctrl, shift);
                            assert_eq!(
                                should_alt_q_quit(on, opt, cmd, ctrl, shift),
                                row == only_quitting_row,
                                "unexpected verdict for {row:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The full mouse Ctrl→Cmd decision table. Exactly one row remaps: the
    /// flag is on, a plain Ctrl is held (no Cmd, no Alt), and the frontmost app
    /// is not excluded. Every other combination must leave the click alone.
    #[test]
    fn mouse_remap_decision_table() {
        // (remap_on, ctrl, cmd, alt, excluded) -> expected
        let only_remapping_row = (true, true, false, false, false);
        for remap_on in [false, true] {
            for ctrl in [false, true] {
                for cmd in [false, true] {
                    for alt in [false, true] {
                        for excluded in [false, true] {
                            let row = (remap_on, ctrl, cmd, alt, excluded);
                            assert_eq!(
                                should_remap_click(remap_on, ctrl, cmd, alt, excluded),
                                row == only_remapping_row,
                                "unexpected verdict for {row:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Spot-check the rows that each guard exists for, so a future edit that
    /// drops one is caught by name rather than by a table diff.
    #[test]
    fn mouse_remap_guards_each_hold_independently() {
        // Flag off → never, even with a perfect Ctrl.
        assert!(!should_remap_click(false, true, false, false, false));
        // No Ctrl held → nothing to swap.
        assert!(!should_remap_click(true, false, false, false, false));
        // Ctrl+Cmd combo passes through unchanged (matches the keyboard gate).
        assert!(!should_remap_click(true, true, true, false, false));
        // Ctrl+Alt combo passes through unchanged (matches the keyboard gate).
        assert!(!should_remap_click(true, true, false, true, false));
        // Excluded app (terminal / --no-remap-apps) keeps a REAL Ctrl+click.
        assert!(!should_remap_click(true, true, false, false, true));
        // The one remapping case.
        assert!(should_remap_click(true, true, false, false, false));
    }

    #[test]
    fn switcher_click_latch_never_swallows_a_normal_clicks_up() {
        // A click on the switcher: down and up both swallowed.
        assert_eq!(switcher_click_step(false, true, true), (true, true));
        assert_eq!(switcher_click_step(true, false, false), (true, false));
        // The up after a switcher click was lost: the next normal down goes
        // through and clears the latch, so its own up isn't swallowed.
        assert_eq!(switcher_click_step(true, true, false), (false, false));
        assert_eq!(switcher_click_step(false, false, false), (false, false));
        // An up arriving over the switcher with no latch goes through.
        assert_eq!(switcher_click_step(false, false, true), (false, false));
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.5
    }

    #[test]
    fn curated_keys_remap_and_q_does_not() {
        // Curated editing keys (C, V, X, A, Z, S) + comma (Cmd+, = Preferences) remap.
        for vk in [0x08u16, 0x09, 0x07, 0x00, 0x06, 0x01, 0x2B] {
            assert!(is_remappable_shortcut(vk), "vk {vk:#x} should remap");
        }
        // Q (0x0C) is deliberately excluded so Ctrl+Q can't become Cmd+Q.
        assert!(!is_remappable_shortcut(0x0C));
        // Arrows / nav keys are untouched (e.g. left arrow 0x7B).
        assert!(!is_remappable_shortcut(0x7B));
    }

    #[test]
    fn stretch_maps_full_frame() {
        // 16:9 client onto a 16:10 Mac, fill mode: corners map to corners.
        // The far corner clamps to the LAST pixel (1511,981), not the size
        // (1512,982) — see the `s - 1` note in map_client_to_display.
        let (mx, my) = map_client_to_display(1920, 1080, 1920, 1080, 1512.0, 982.0, false);
        assert!(approx(mx, 1511.0) && approx(my, 981.0));
        let (mx, my) = map_client_to_display(960, 540, 1920, 1080, 1512.0, 982.0, false);
        assert!(approx(mx, 756.0) && approx(my, 491.0)); // center
    }

    #[test]
    fn stretch_clamps_a_client_coordinate_past_its_own_desktop_bounds() {
        // A 1:1 client/Mac size (the client-resolution auto-adopt path,
        // which forces letterbox=false since there's no aspect mismatch to
        // bar). Some clients (iOS Windows App's "Mouse pointer" mode) report
        // y past their own negotiated desktop_h when the user keeps dragging
        // beyond where their on-screen cursor visually stopped. Unclamped,
        // that posts the Mac cursor below the display's real bottom edge
        // instead of pinned at it.
        // Clamped to the LAST ROW (504), not the height (505) — y == sh is the
        // first row past the display, which on a headless-vd layout is dead
        // space owned by no display, so the Dock's edge trigger never fires.
        let (_, my) = map_client_to_display(356, 549, 944, 505, 944.0, 505.0, false);
        assert!(approx(my, 504.0));
        // Same one-pixel rule horizontally: x == sw would be the physical
        // panel's first column when it's parked at (sw, 0).
        let (mx, _) = map_client_to_display(1200, 300, 944, 505, 944.0, 505.0, false);
        assert!(approx(mx, 943.0));
    }

    #[test]
    fn pillarbox_when_client_wider_than_mac() {
        // Mac 1512x982 (~1.54) into 1920x1080 (~1.78, wider) → bars left/right.
        // content_w = 1080 * 1.54 = 1663.7, off_x = (1920-1663.7)/2 = 128.1.
        let sw = 1512.0;
        let sh = 982.0;
        // center stays center
        let (mx, my) = map_client_to_display(960, 540, 1920, 1080, sw, sh, true);
        assert!(approx(mx, sw / 2.0) && approx(my, sh / 2.0));
        // left bar (x=50 < off_x) clamps to the left edge
        let (mx, _) = map_client_to_display(50, 540, 1920, 1080, sw, sh, true);
        assert!(approx(mx, 0.0));
        // right bar clamps to the right edge
        let (mx, _) = map_client_to_display(1900, 540, 1920, 1080, sw, sh, true);
        assert!(approx(mx, sw - 1.0));
        // top/bottom fill the height → no vertical clamp at extremes
        let (_, my) = map_client_to_display(960, 0, 1920, 1080, sw, sh, true);
        assert!(approx(my, 0.0));
        let (_, my) = map_client_to_display(960, 1080, 1920, 1080, sw, sh, true);
        assert!(approx(my, sh - 1.0));
    }

    /// A Mac point maps to the client frame and back to (about) the same
    /// point; the black bands are outside the picture.
    #[test]
    fn display_to_client_is_the_inverse_of_client_to_display() {
        // 1:1, stretch and letterbox (16:9 Mac in a 4:3 frame), pillarbox.
        for (dw, dh, letterbox) in [
            (1280u16, 720u16, false),
            (1920, 1080, false),
            (1024, 768, false),
            (1024, 768, true),
            (1440, 720, true),
        ] {
            for (mx, my) in [(0.0, 0.0), (640.0, 360.0), (1279.0, 719.0), (100.5, 600.25)] {
                let (x, y) = map_display_to_client(mx, my, dw, dh, 1280.0, 720.0, letterbox);
                let (bx, by) = map_client_to_display(x, y, dw, dh, 1280.0, 720.0, letterbox);
                let tol = (1280.0 / f64::from(dw)).max(720.0 / f64::from(dh)).max(1.0);
                assert!(
                    (bx - mx).abs() <= tol && (by - my).abs() <= tol,
                    "{dw}x{dh} lb={letterbox} ({mx},{my}) -> ({x},{y}) -> ({bx},{by})"
                );
            }
        }
        // 1:1 is exact.
        assert_eq!(
            map_display_to_client(500.0, 287.0, 1280, 720, 1280.0, 720.0, false),
            (500, 287)
        );
        // Letterbox: a 16:9 picture in 1024x768 has bands of 96 rows.
        assert_eq!(
            map_display_to_client(0.0, 0.0, 1024, 768, 1280.0, 720.0, true),
            (0, 96)
        );
        assert_eq!(
            map_display_to_client(1280.0, 720.0, 1024, 768, 1280.0, 720.0, true),
            (1023, 672)
        );
    }

    #[test]
    fn letterbox_when_client_taller_than_mac() {
        // Mac 1512x982 (~1.54) into 1280x1024 (1.25, taller) → bars top/bottom.
        let sw = 1512.0;
        let sh = 982.0;
        let (mx, my) = map_client_to_display(640, 512, 1280, 1024, sw, sh, true);
        assert!(approx(mx, sw / 2.0) && approx(my, sh / 2.0)); // center
        let (_, my) = map_client_to_display(640, 5, 1280, 1024, sw, sh, true);
        assert!(approx(my, 0.0)); // top bar clamps up
        let (mx, _) = map_client_to_display(0, 512, 1280, 1024, sw, sh, true);
        assert!(approx(mx, 0.0)); // full width → left edge maps to 0
    }
}

/// When true, Cmd+Tab un-minimizes the target app's window (sets `AXMinimized`
/// to false) instead of leaving it minimized in the Dock. Off by default, which
/// matches native macOS Cmd+Tab (it activates the app but doesn't restore a
/// minimized window). Set once at startup from `--unminimize-on-switch`.
static UNMINIMIZE_ON_SWITCH: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_unminimize_on_switch(on: bool) {
    UNMINIMIZE_ON_SWITCH.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// When true, Option+Tab (i.e. Alt+Tab forwarded from the client) is accepted as
/// an *additional* trigger for the same app-cycle as Cmd+Tab — for clients/configs
/// that pass Alt+Tab through to the session but gate Win+Tab (mstsc's "Apply
/// Windows key combinations"). Opt-in via `--alt-tab-switch`; off by default so
/// Option+Tab otherwise reaches remote apps as a normal key. Cmd+Tab is
/// unaffected and always works. Reuses the same MRU session, committing on
/// Option release instead of Cmd release.
static ALT_TAB_SWITCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_alt_tab_switch(on: bool) {
    ALT_TAB_SWITCH.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// When true, Option+` (i.e. Alt+backtick forwarded from the client) is
/// accepted as an *additional* trigger for the same within-app window-cycle
/// that Cmd+` drives — mirrors `ALT_TAB_SWITCH`'s relationship to Cmd+Tab,
/// but for the window cycle instead of the app cycle. Opt-in via
/// `--alt-backtick-switch`; off by default so Option+` otherwise reaches
/// remote apps as a normal key. Cmd+` is unaffected and always works. Unlike
/// Opt+Tab there is no release-commit bookkeeping —
/// `ax_cycle_windows_of_front` acts immediately on each press.
static ALT_BACKTICK_SWITCH: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_alt_backtick_switch(on: bool) {
    ALT_BACKTICK_SWITCH.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// When true, Option+Space opens Spotlight like Cmd+Space, for macOS clients
/// whose own OS takes Cmd+Space before the RDP client sees it. Opt-in via
/// `--alt-space-spotlight`; off by default so Option+Space still types a
/// non-breaking space.
static ALT_SPACE_SPOTLIGHT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_alt_space_spotlight(on: bool) {
    ALT_SPACE_SPOTLIGHT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// When true, Option+Q (i.e. Alt+Q forwarded from the client) is delivered to
/// the focused app as Cmd+Q, so a Windows client can quit Mac apps without the
/// Windows key (which mstsc gates when windowed, and which the macOS Windows
/// App forwards only as a tap). Opt-in via `--alt-q-quit`; off by default so
/// Option+Q otherwise reaches remote apps as a normal key (it types `œ` on the
/// US layout). Plain Option only — see `should_alt_q_quit`.
static ALT_Q_QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_alt_q_quit(on: bool) {
    ALT_Q_QUIT.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Pure decision table for `--alt-q-quit`: should this Q key-down be posted
/// as Cmd+Q? Only for a PLAIN Option — Shift is excluded because the result
/// would be Cmd+Shift+Q (log out), and Cmd/Ctrl combos are left alone so
/// they keep their own meaning. Unit-tested on every target.
fn should_alt_q_quit(on: bool, opt: bool, cmd: bool, ctrl: bool, shift: bool) -> bool {
    on && opt && !cmd && !ctrl && !shift
}

/// Drop the switcher's selected entry at `idx` (Q pressed in the switcher) and
/// return the index the selection moves to: the entry that slid into `idx`,
/// or the new last entry when the last one was removed (no wrap to the first
/// app, like the native Cmd+Tab switcher). `None` once the list is empty. Pure, so it's unit-tested on
/// every target.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn remove_switcher_selection<T>(items: &mut Vec<T>, idx: usize) -> Option<usize> {
    items.remove(idx);
    if items.is_empty() {
        None
    } else {
        Some(idx.min(items.len() - 1))
    }
}

/// When true, drive the `macrdphud` overlay helper so the remote client sees a
/// visual app switcher during Cmd+Tab / Option+Tab. Opt-in via
/// `--app-switcher-hud`; off by default. The switch itself works the same either
/// way — this only adds the (best-effort) on-screen HUD.
static APP_SWITCHER_HUD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_app_switcher_hud(on: bool) {
    APP_SWITCHER_HUD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// When true, rewrite a curated set of `Ctrl+<key>` editing shortcuts to
/// `Cmd+<key>` so Windows muscle memory (Ctrl+C/V/X/…) drives macOS copy/paste.
/// Opt-in via `--map-ctrl-to-cmd`; off by default (the default keeps Ctrl as Ctrl,
/// so the US majority + Ctrl-based shortcuts are unaffected). Suppressed when a
/// terminal app is frontmost (see `NO_REMAP_APPS`).
static MAP_CTRL_TO_CMD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_map_ctrl_to_cmd(on: bool) {
    MAP_CTRL_TO_CMD.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Shared per-SERVED-connection reset flag for held-modifier + button state.
///
/// Modifier state lives in `Inner`, which is constructed ONCE for the process,
/// so a modifier whose key-up never arrived — the classic case being the client
/// losing focus while Ctrl is held — used to persist across disconnect AND
/// reconnect, clearing only on a server restart. That was survivable while mouse
/// events ignored `mods`; now that clicks carry the modifier flags, a stuck Ctrl
/// turns every left click into a secondary click, so it needs a way out. The
/// MS-RDPBCGR Synchronize PDU can't provide one — it carries only lock keys
/// (Caps/Num/Scroll/Kana), never Ctrl/Shift/Alt/Cmd — hence this out-of-band
/// flag. The same reset also clears button-down tracking, which fixes a
/// pre-existing hazard: a connection dropped between a left-down and its up
/// left `left_down` stuck, so every move on the next connection posted as
/// `LeftMouseDragged`.
///
/// **Who raises it matters.** `RdpServerInputHandler` has only
/// `keyboard`/`mouse`, so the connection edge has to come from the server:
/// `conn_hooks::InputResetHook` raises it in `on_connection_info`, which the
/// server calls once per served connection and not on a reactivation. Two
/// tempting seams were rejected: the display `updates()` path (re-runs on every
/// live resize and blank-recovery reactivation, so it would clear a held
/// modifier — and, once button state is included, break a drag — with no user
/// action), and `on_accept` (runs for preemption *candidates* while the live
/// session is still being served, so a mere connection attempt could clear the
/// live session's modifiers).
static MODS_RESET_REQUEST: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
    std::sync::OnceLock::new();

/// The shared reset flag. `conn_hooks::InputResetHook` raises it; the input handler drains it on its next
/// event. Idempotent — every call returns the same `Arc`.
pub fn modifier_reset_handle() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    MODS_RESET_REQUEST
        .get_or_init(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
        .clone()
}

/// Bundle ids whose frontmost focus suppresses the Ctrl→Cmd remap, in ADDITION to
/// the built-in standalone-terminal list. The lever for embedded terminals that the
/// front-app check can't auto-detect (e.g. add `com.microsoft.VSCode`). Set once at
/// startup from `--no-remap-apps`.
static NO_REMAP_APPS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

pub fn set_no_remap_apps(bundles: Vec<String>) {
    let _ = NO_REMAP_APPS.set(bundles);
}

/// Start the event-driven frontmost-app observer used by the Ctrl→Cmd remap's
/// terminal/app suppression. Call once at startup when `--map-ctrl-to-cmd` is on.
/// See `macos::init_focus_observer`.
#[cfg(target_os = "macos")]
pub fn init_focus_observer() {
    macos::init_focus_observer();
}

#[cfg(not(target_os = "macos"))]
pub fn init_focus_observer() {}

/// Bounds how long every Accessibility call waits for its target app. Call
/// once at startup. See `macos::bound_ax_calls`.
#[cfg(target_os = "macos")]
pub fn bound_ax_calls() {
    macos::bound_ax_calls();
}

#[cfg(not(target_os = "macos"))]
pub fn bound_ax_calls() {}

#[cfg(target_os = "macos")]
mod scancodes;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod unicode_keys;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod keystate;

// Re-export the gather-windows sweep so the capture path can trigger it
// automatically after a live virtual-display re-mode (see
// `capture.rs::sync_virtual_display`), the same routine the Ctrl+Alt+G hotkey
// runs on demand.
#[cfg(target_os = "macos")]
pub(crate) use macos::gather_windows_onto_display;

/// Whether input may be posted as hardware (`kCGHIDEventTap`), which reaches
/// the session on the Mac's screen: only while macrdp's own session is
/// confirmed to be that one. Pure, unit-tested; see `macos::input_tap`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn posts_as_hardware(session_on_console: Option<bool>) -> bool {
    session_on_console == Some(true)
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::HashSet;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::is_remappable_shortcut;
    use super::keystate::{FocusIn, KeypadKeys, NumLock, SCANCODE_NUM_LOCK};
    use super::scancodes::{
        is_function_key_vk, is_numeric_pad_vk, keypad_navigation_vk, scancode_to_cgkeycode,
        to_iso_key_order,
    };
    use super::unicode_keys::{UnicodeAction, UnicodeKeys};

    use anyhow::{anyhow, Result};
    use core_graphics::display::CGDisplay;
    use core_graphics::event::{
        CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
        ScrollEventUnit,
    };

    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;
    use ironrdp_pdu::input::fast_path::SynchronizeFlags;
    use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent};
    use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
    use tracing::{debug, trace, warn};

    /// The flags a Mac keyboard puts on `vk` whatever modifiers are held:
    /// numeric pad on the keypad and the arrows, Fn on the F-keys and the
    /// navigation keys. Some apps (Finder's arrow navigation, games) key off
    /// them, and an app matching "no modifiers" by the exact flags hardware
    /// sends doesn't recognise a key without them.
    fn hardware_key_flags(vk: u16) -> CGEventFlags {
        let mut flags = CGEventFlags::empty();
        if is_numeric_pad_vk(vk) {
            flags |= CGEventFlags::CGEventFlagNumericPad;
        }
        if is_function_key_vk(vk) {
            flags |= CGEventFlags::CGEventFlagSecondaryFn;
        }
        flags
    }

    /// Where to post input so it reaches macrdp's own login session. The
    /// hardware tap (where a real keyboard's events enter) feeds the session
    /// on the Mac's screen, which with fast user switching can be another
    /// account's: that account would get the client's clicks and keys
    /// (GHSA-fqq4-j52r-g448). So the hardware tap is used only while
    /// macrdp's session is confirmed on the screen, asked for every event
    /// (a remembered answer could send a key to the next account), and the
    /// session tap otherwise, unknown included.
    fn input_tap() -> CGEventTapLocation {
        use std::sync::atomic::{AtomicBool, Ordering};
        static BEHIND: AtomicBool = AtomicBool::new(false);
        let hardware = super::posts_as_hardware(crate::virtual_display::session_on_console());
        if BEHIND.swap(!hardware, Ordering::Relaxed) == hardware {
            if hardware {
                tracing::info!(
                    "this session is on the Mac's screen again: posting input as hardware"
                );
            } else {
                tracing::info!(
                    "this session isn't the one on the Mac's screen (fast user switching): \
                     posting input to it only"
                );
            }
        }
        if hardware {
            CGEventTapLocation::HID
        } else {
            CGEventTapLocation::Session
        }
    }

    // kVK_* constants we match on for symbolic-hotkey interception.
    const VK_TAB: u16 = 0x30;
    const VK_SPACE: u16 = 0x31;
    const VK_3: u16 = 0x14;
    const VK_4: u16 = 0x15;
    const VK_5: u16 = 0x17;
    const VK_GRAVE: u16 = 0x32;
    const VK_CAPS_LOCK: u16 = 0x39;
    const VK_G: u16 = 0x05; // kVK_ANSI_G — the on-demand "gather windows" chord
    const VK_R: u16 = 0x0F; // kVK_ANSI_R — the on-demand "A/V resync" chord
    const VK_Q: u16 = 0x0C; // kVK_ANSI_Q — Option+Q → Cmd+Q under --alt-q-quit
    const VK_LEFT: u16 = 0x7B; // kVK_LeftArrow — step the app switcher backward while it's up
    const VK_RIGHT: u16 = 0x7C; // kVK_RightArrow — step the app switcher forward while it's up

    // macOS virtual keycodes for the left/right halves of each modifier.
    // Used by ModifierState to track which physical key is held so we can
    // accurately re-derive both the masked CGEventFlag bits (Shift, Ctrl,
    // …) and the device-dependent NX_DEVICE{L,R}*KEYMASK bits a real
    // keyboard would put on a flagsChanged event.
    const VK_LSHIFT: u16 = 0x38;
    const VK_RSHIFT: u16 = 0x3C;
    const VK_LCTRL: u16 = 0x3B;
    const VK_RCTRL: u16 = 0x3E;
    const VK_LALT: u16 = 0x3A;
    const VK_RALT: u16 = 0x3D;
    const VK_LCMD: u16 = 0x37;
    const VK_RCMD: u16 = 0x36;

    // Device-dependent modifier bits — lifted from <IOKit/hidsystem/IOLLEvent.h>
    // (NX_DEVICE{L,R}{SHIFT,CTL,ALT,CMD}KEYMASK). They sit below the public
    // CGEventFlag bits (which start at 0x0100), so `from_bits_retain` keeps them
    // through CGEventFlags. Apps that distinguish left vs. right modifiers
    // (Karabiner, some games, accessibility tools) read these — a real
    // keyboard's flagsChanged event has them set; ours wouldn't without this.
    const NX_DEVICE_L_CTRL: u64 = 0x0001;
    const NX_DEVICE_L_SHIFT: u64 = 0x0002;
    const NX_DEVICE_R_SHIFT: u64 = 0x0004;
    const NX_DEVICE_L_CMD: u64 = 0x0008;
    const NX_DEVICE_R_CMD: u64 = 0x0010;
    const NX_DEVICE_L_ALT: u64 = 0x0020;
    const NX_DEVICE_R_ALT: u64 = 0x0040;
    const NX_DEVICE_R_CTRL: u64 = 0x2000;

    /// macOS's default `NSEvent.doubleClickInterval` is 0.5 s. We don't read
    /// the per-user setting (would need a CFPreferences call) — the default
    /// matches what most users have, and using less than the real threshold
    /// just means an aggressive double-click occasionally counts as two
    /// single clicks (the worse alternative is missing all double-clicks).
    const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
    /// Pixels of cursor movement allowed between consecutive clicks for them
    /// to still count as a multi-click. macOS's slop is a few px; 5 is safe.
    const DOUBLE_CLICK_SLOP_PX: f64 = 5.0;

    #[derive(Clone, Copy)]
    struct ClickState {
        time: Instant,
        x: f64,
        y: f64,
        count: i64,
    }

    // CGEventSource wraps a thread-safe Core Foundation object; Apple documents
    // CF types as safe to send between threads. The crate doesn't impl Send
    // because the raw NonNull pointer isn't, but our usage is single-threaded
    // anyway (RdpServer serializes input callbacks).
    unsafe impl Send for Inner {}

    /// Per-side modifier state. We track left/right halves of each modifier
    /// separately for two reasons:
    ///   1) When the user holds *both* left and right Shift and releases
    ///      one, the masked `CGEventFlagShift` bit must stay set. A single
    ///      `flags |= / -= CGEventFlagShift` toggle can't represent that —
    ///      releasing one half wrongly drops the bit while the other half
    ///      is still down.
    ///   2) Real keyboards include device-dependent left/right bits on
    ///      `flagsChanged` events (`NX_DEVICE{L,R}*KEYMASK`). Apps that
    ///      key off left-only vs. right-only modifiers (Karabiner,
    ///      remappers, some games) read those. Without per-side tracking
    ///      we can't produce them.
    ///
    /// `caps_lock` is a *toggle*, not a held-down bool: pressing the key
    /// flips it; the release is a no-op. That matches how real Mac
    /// keyboards report Caps Lock and what Cocoa apps assume when they
    /// check `CGEventFlagAlphaShift`.
    #[derive(Default, Clone, Copy)]
    struct ModifierState {
        l_shift: bool,
        r_shift: bool,
        l_ctrl: bool,
        r_ctrl: bool,
        l_alt: bool,
        r_alt: bool,
        l_cmd: bool,
        r_cmd: bool,
        caps_lock: bool,
    }

    impl ModifierState {
        /// Bitfield to put on every CGEvent. Combines the public masked
        /// bits (the ones apps query via `[NSEvent modifierFlags] &
        /// NSEventModifierFlagShift` and friends) with the
        /// device-dependent NX_DEVICE* left/right bits below 0x100.
        fn cg_flags(&self) -> CGEventFlags {
            let mut bits = 0u64;
            if self.l_shift || self.r_shift {
                bits |= CGEventFlags::CGEventFlagShift.bits();
            }
            if self.l_ctrl || self.r_ctrl {
                bits |= CGEventFlags::CGEventFlagControl.bits();
            }
            if self.l_alt || self.r_alt {
                bits |= CGEventFlags::CGEventFlagAlternate.bits();
            }
            if self.l_cmd || self.r_cmd {
                bits |= CGEventFlags::CGEventFlagCommand.bits();
            }
            if self.caps_lock {
                bits |= CGEventFlags::CGEventFlagAlphaShift.bits();
            }
            if self.l_shift {
                bits |= NX_DEVICE_L_SHIFT;
            }
            if self.r_shift {
                bits |= NX_DEVICE_R_SHIFT;
            }
            if self.l_ctrl {
                bits |= NX_DEVICE_L_CTRL;
            }
            if self.r_ctrl {
                bits |= NX_DEVICE_R_CTRL;
            }
            if self.l_alt {
                bits |= NX_DEVICE_L_ALT;
            }
            if self.r_alt {
                bits |= NX_DEVICE_R_ALT;
            }
            if self.l_cmd {
                bits |= NX_DEVICE_L_CMD;
            }
            if self.r_cmd {
                bits |= NX_DEVICE_R_CMD;
            }
            CGEventFlags::from_bits_retain(bits)
        }

        fn has_shift(&self) -> bool {
            self.l_shift || self.r_shift
        }
        fn has_ctrl(&self) -> bool {
            self.l_ctrl || self.r_ctrl
        }
        fn has_alt(&self) -> bool {
            self.l_alt || self.r_alt
        }
        fn has_cmd(&self) -> bool {
            self.l_cmd || self.r_cmd
        }

        /// True if `vk` is a known modifier (incl. Caps Lock). The caller
        /// uses this to branch into the FlagsChanged path.
        fn is_modifier_vk(vk: u16) -> bool {
            matches!(
                vk,
                VK_LSHIFT
                    | VK_RSHIFT
                    | VK_LCTRL
                    | VK_RCTRL
                    | VK_LALT
                    | VK_RALT
                    | VK_LCMD
                    | VK_RCMD
                    | VK_CAPS_LOCK
            )
        }

        /// Update state for a press/release of a modifier or Caps Lock.
        /// Returns true if anything changed (callers skip emitting a
        /// FlagsChanged event when nothing did — e.g. a Caps Lock release).
        fn apply(&mut self, vk: u16, down: bool) -> bool {
            // Caps Lock is a toggle: flip on press, ignore release. This is
            // what real Mac keyboards do — the up event carries no new
            // information, and emitting one would unset AlphaShift mid-press.
            if vk == VK_CAPS_LOCK {
                if down {
                    self.caps_lock = !self.caps_lock;
                    return true;
                }
                return false;
            }
            let slot = match vk {
                VK_LSHIFT => &mut self.l_shift,
                VK_RSHIFT => &mut self.r_shift,
                VK_LCTRL => &mut self.l_ctrl,
                VK_RCTRL => &mut self.r_ctrl,
                VK_LALT => &mut self.l_alt,
                VK_RALT => &mut self.r_alt,
                VK_LCMD => &mut self.l_cmd,
                VK_RCMD => &mut self.r_cmd,
                _ => return false,
            };
            if *slot == down {
                return false; // idempotent — auto-repeat of a held modifier
            }
            *slot = down;
            true
        }

        /// True if any held (non-lock) modifier is currently asserted.
        fn any_held(&self) -> bool {
            self.l_shift
                || self.r_shift
                || self.l_ctrl
                || self.r_ctrl
                || self.l_alt
                || self.r_alt
                || self.l_cmd
                || self.r_cmd
        }

        /// Drop every held non-lock modifier; returns true if anything changed.
        /// Caps Lock is deliberately preserved: it is a TOGGLE, not a held key,
        /// it is the one modifier the Synchronize PDU actually reconciles, and
        /// clearing it here would fight `synchronize()`.
        fn clear_non_lock(&mut self) -> bool {
            let had = self.any_held();
            self.l_shift = false;
            self.r_shift = false;
            self.l_ctrl = false;
            self.r_ctrl = false;
            self.l_alt = false;
            self.r_alt = false;
            self.l_cmd = false;
            self.r_cmd = false;
            had
        }
    }

    pub struct Inner {
        source: CGEventSource,
        // Source for modifier FlagsChanged events. See `Inner::new`.
        source_hid: CGEventSource,
        last_x: f64,
        last_y: f64,
        /// Our recent moves, for [`super::move_origin`]. Not the process-wide
        /// ones in `cursor::moves`: those are kept only with
        /// `--enable-mac-pointer-moves`, and forgotten when a position is sent.
        recent_moves: crate::cursor::moves::ClientMoves,
        left_down: bool,
        right_down: bool,
        middle_down: bool,
        /// The side buttons held (macOS buttons 3 and 4), so a connection
        /// that ends with one down releases it like the other buttons.
        back_down: bool,
        forward_down: bool,
        mods: ModifierState,
        // `None` → use CGDisplay::main() bounds; `Some(id)` → look up
        // that specific display. Re-queried (through a short TTL cache —
        // see `target_bounds`) so a mid-session bounds change (e.g.
        // --detach-primary disabling the built-in mid-flight) doesn't
        // strand events on stale coords.
        target_display_id: Option<u32>,
        /// --multi-monitor: the monitors and their displays, when a
        /// multi-monitor session is being served (see `move_to`).
        pub(super) active_monitors: crate::multi_monitor::ActiveMonitors,
        // TTL cache for `target_bounds`: the CoreGraphics bounds query sits
        // on the busiest input path (mouse-move fires hundreds of times/s
        // during a drag) while display geometry changes only on a rare
        // reconfiguration. The cache sheds ~99% of the queries; worst case a
        // reconfig mis-maps moves for < the TTL before self-correcting.
        cached_bounds: Option<(f64, f64, f64, f64)>,
        bounds_cached_at: Instant,
        // Per-button click history so a quick second press at (roughly) the
        // same spot becomes click_count=2 and Finder recognises a double-
        // click. Without this every press has click_count=1 implicitly and
        // double-click actions never fire.
        click_left: Option<ClickState>,
        click_right: Option<ClickState>,
        click_middle: Option<ClickState>,
        // Running remainder of raw wheel units not yet converted to a whole
        // line, carried across calls. See `scroll()` — without this, a
        // client that slices a gesture into many small per-event deltas
        // (observed: magnitude ~2-40, not one 120-per-notch value) has
        // nearly every event truncated to zero and the scroll never moves.
        scroll_v_accum: i32,
        scroll_h_accum: i32,
        // Fraction of a wheel unit left from ainput wheel values (16.16 fixed
        // point). See `ainput_scroll()`.
        ainput_v_rest: i32,
        ainput_h_rest: i32,
        // Virtual keycodes whose key-down we intercepted as a symbolic
        // hotkey (Cmd+Tab, Cmd+Space, screencapture combos). The matching
        // key-up gets swallowed too so the focused app doesn't see a bare
        // release with no preceding press.
        consumed_keys: HashSet<u16>,
        // Non-modifier keys posted down and not up yet; released by
        // `release_all` when a connection ends or starts.
        held_keys: super::HeldKeys,
        // Keys in the layout's translated block whose last key-down went out
        // as a keycode (Ctrl/Cmd held), so their key-up goes out as a keycode
        // too (see `layout_route`).
        keycode_keys: HashSet<u16>,
        // RDP Unicode key events: surrogate pairs joined into one character.
        unicode: UnicodeKeys,
        // Virtual keycodes currently held that we remapped Ctrl→Cmd on the way
        // down (--map-ctrl-to-cmd). The matching key-up is posted with the same
        // Cmd swap + restores the real (Ctrl) modifier state.
        remapped_keys: HashSet<u16>,
        // The client's Num Lock (macOS has none): with it off the keypad
        // keys post navigation keys, as on Windows.
        num_lock: NumLock,
        // The keycode each held keypad key went down as (see `KeypadKeys`).
        keypad_keys: KeypadKeys,
        // Tells a focus-in Synchronize, which releases the held keys, from a
        // lock-only one (see `FocusIn`).
        focus_in: FocusIn,
        // Whether the Ctrl→Cmd swap was applied to the CURRENTLY-HELD left
        // button, latched at button-down and reused for the drag and the up.
        // The verdict must not be recomputed per event: the down itself fires
        // `update_focus_from_click`, which refreshes the frontmost bundle
        // off-thread, so Ctrl+clicking INTO an excluded app could otherwise
        // post a Cmd-flagged down and a Ctrl-flagged up — a mismatched pair,
        // on the very event that drives the context menu. Latching also keeps
        // `frontmost_is_excluded()` off the per-motion drag path entirely.
        left_click_remapped: bool,
        // The held left button went down on the app-switcher HUD: the down was
        // swallowed (it selected or switched apps instead), so its up is too.
        switcher_click: bool,
        // Monotonic ms of the previous input event, for the idle-gap modifier
        // resync in `resync_modifiers_if_stale`. u64::MAX = no event yet.
        last_event_ms: u64,
        // The shared per-served-connection reset flag (see `modifier_reset_handle`
        // at file scope). Cloned once here so draining it per event is a bare
        // atomic swap, not an `Arc` clone.
        reset_request: std::sync::Arc<std::sync::atomic::AtomicBool>,
        // Optional non-US keyboard layout. When set, ordinary typing keys are
        // translated to characters against this layout and posted as Unicode
        // strings instead of positional keycodes. `None` → keycode path only.
        layout: Option<crate::keyboard_layout::KeyboardLayout>,
        // Auto-detect plumbing: when no explicit --keyboard-layout was given,
        // `auto_layout` is true and we (re)resolve `layout` from the client's
        // announced KLID published in `klid_handle`, re-checking when it changes
        // (e.g. a reconnect from a differently-configured client).
        klid_handle: Option<super::SharedKeyboardLayout>,
        last_klid: u32,
        last_mac_client: bool,
        auto_layout: bool,
    }

    impl Inner {
        pub fn new(
            target_display_id: Option<u32>,
            keyboard_layout: Option<&str>,
            klid_handle: Option<super::SharedKeyboardLayout>,
        ) -> Result<Self> {
            // Two sources because macOS has two independent modifier-state
            // machines and different consumers read from different ones:
            //
            //   CombinedSessionState backs `[NSEvent modifierFlags]` — the
            //   query Cocoa apps use to decide "is Cmd held right now?" for
            //   app-level shortcuts (Cmd+C, Cmd+Q, Cmd+~).
            //
            //   HIDSystemState backs the HID-level modifier view that the
            //   WindowServer's *symbolic hotkey* dispatcher (Dock, Spotlight,
            //   screenshot, Mission Control, Show Desktop) checks before
            //   firing. Cmd+Tab is the canonical case.
            //
            // The session source is used for every key event; modifier
            // flagsChanged go through `source_hid` only, because HID state
            // feeds the combined session state and symbolic hotkeys need it.
            // Without it, Cmd+Tab is a no-op.
            let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
                .map_err(|_| anyhow!("CGEventSource::new(CombinedSessionState) failed"))?;
            let source_hid = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
                .map_err(|_| anyhow!("CGEventSource::new(HIDSystemState) failed"))?;
            // Start the workspace-frontmost poller so the global MRU
            // tracks ALL focus changes (Dock clicks, app launches, etc.),
            // not just our Cmd+Tab commits. Idempotent — only one thread
            // is ever spawned across handler reconstructions.
            start_workspace_mru_poller();
            // Layout selection precedence:
            //   --keyboard-layout <spec>  → force that layout (no auto-detect)
            //   --keyboard-layout none/off → force positional keycodes
            //   (unset) + a KLID handle    → auto-detect from the client
            let explicit = keyboard_layout.map(str::trim);
            let disabled = matches!(explicit, Some("none") | Some("off") | Some(""));
            let (layout, auto_layout) = if disabled {
                (None, false)
            } else if let Some(spec) = explicit {
                (crate::keyboard_layout::KeyboardLayout::resolve(spec), false)
            } else {
                (None, klid_handle.is_some())
            };
            if let Some(l) = &layout {
                tracing::info!(layout = %l.label(), "non-US keyboard layout translation active");
            } else if auto_layout {
                tracing::info!("keyboard layout will auto-detect from the connecting client");
            }
            Ok(Self {
                source,
                source_hid,
                last_x: 0.0,
                last_y: 0.0,
                recent_moves: crate::cursor::moves::ClientMoves::new(),
                left_down: false,
                right_down: false,
                middle_down: false,
                back_down: false,
                forward_down: false,
                mods: ModifierState::default(),
                target_display_id,
                active_monitors: std::sync::Arc::default(),
                cached_bounds: None,
                bounds_cached_at: Instant::now(),
                click_left: None,
                click_right: None,
                click_middle: None,
                scroll_v_accum: 0,
                scroll_h_accum: 0,
                ainput_v_rest: 0,
                ainput_h_rest: 0,
                consumed_keys: HashSet::new(),
                held_keys: super::HeldKeys::default(),
                keycode_keys: HashSet::new(),
                unicode: UnicodeKeys::default(),
                remapped_keys: HashSet::new(),
                num_lock: NumLock::default(),
                keypad_keys: KeypadKeys::default(),
                focus_in: FocusIn::default(),
                left_click_remapped: false,
                switcher_click: false,
                last_event_ms: u64::MAX,
                reset_request: super::modifier_reset_handle(),
                layout,
                klid_handle,
                last_klid: 0,
                last_mac_client: false,
                auto_layout,
            })
        }

        /// How long a `target_bounds` result may be served from cache. Long
        /// enough to shed the per-mouse-move CoreGraphics query (hundreds/s
        /// during a drag), short enough that a display reconfiguration (rare;
        /// e.g. --detach-primary engaging at connect) mis-maps coords for at
        /// most a quarter second before self-correcting.
        const BOUNDS_CACHE_TTL: Duration = Duration::from_millis(250);

        /// Current global-coord bounds of the target display. Re-queried
        /// through a short TTL cache so a layout change since this handler
        /// was built (vd moving to (0,0) when --detach-primary disables the
        /// built-in panel) doesn't leave us posting to a stale rectangle,
        /// without paying a CG display lookup on every mouse move.
        fn target_bounds(&mut self) -> (f64, f64, f64, f64) {
            if let Some(b) = self.cached_bounds {
                if self.bounds_cached_at.elapsed() < Self::BOUNDS_CACHE_TTL {
                    return b;
                }
            }
            let d = match self.target_display_id {
                Some(id) => CGDisplay::new(crate::virtual_display::current_id(id)),
                None => CGDisplay::main(),
            };
            let b = d.bounds();
            let bounds = (b.origin.x, b.origin.y, b.size.width, b.size.height);
            self.cached_bounds = Some(bounds);
            self.bounds_cached_at = Instant::now();
            bounds
        }

        pub fn keyboard(&mut self, event: KeyboardEvent) {
            mark_input_activity();
            self.resync_modifiers_if_stale();
            match event {
                KeyboardEvent::Pressed { code, extended } => self.key(code, extended, true),
                KeyboardEvent::Released { code, extended } => self.key(code, extended, false),
                KeyboardEvent::UnicodePressed(c) => self.unicode(c, true),
                KeyboardEvent::UnicodeReleased(c) => self.unicode(c, false),
                KeyboardEvent::Synchronize(sync) => self.synchronize(sync),
            }
        }

        /// MS-RDPBCGR Synchronize event — the client tells us its current
        /// lock-key state (Caps Lock, Num Lock, etc.). Only Caps Lock has a
        /// CGEventFlag equivalent on macOS, so we reconcile that one: if our
        /// internal toggle disagrees with the client, flip ours and emit a
        /// FlagsChanged so any focused app's AlphaShift query is correct
        /// from the first keystroke. Num Lock is kept here (`num_lock`): it
        /// decides what the keypad keys post. (Scroll/Kana Lock are
        /// kernel-side concepts on Windows that macOS doesn't model.)
        ///
        /// A focus-in Synchronize (`FocusIn`) also releases the held keys and
        /// modifiers: no key-up comes for a key released while the client's
        /// window had no focus. Mouse buttons stay down.
        fn synchronize(&mut self, sync: SynchronizeFlags) {
            if self.focus_in.synchronize(monotonic_ms()) {
                let mods = self.mods.cg_flags().bits();
                let had_mods = self.mods.any_held();
                let (keys, remapped) = self.apply_resync(super::ResyncTrigger::FocusIn);
                if !keys.is_empty() || !remapped.is_empty() || had_mods {
                    tracing::info!(
                        why = "focus-in Synchronize",
                        keycodes = ?keys,
                        remapped = ?remapped,
                        modifier_flags = format!("0x{mods:08X}"),
                        "released held input"
                    );
                }
            }
            let want_num = sync.contains(SynchronizeFlags::NUM_LOCK);
            if want_num != self.num_lock.is_on() {
                debug!(want = want_num, "syncing Num Lock to client state");
                self.num_lock.synchronize(want_num);
            }
            let want_caps = sync.contains(SynchronizeFlags::CAPS_LOCK);
            if want_caps != self.mods.caps_lock {
                debug!(
                    have = self.mods.caps_lock,
                    want = want_caps,
                    "syncing CapsLock to client state"
                );
                self.mods.caps_lock = want_caps;
                self.post_flags_changed(VK_CAPS_LOCK);
            }
        }

        /// Drop stale per-connection input state before processing an event.
        ///
        /// Both triggers exist because a modifier key-up that never arrived
        /// leaves `mods` asserting a key the user is not holding, and once
        /// clicks carry the modifier flags a stuck Ctrl turns every left click
        /// into a secondary click. A focus-in Synchronize from the client also
        /// releases the keys and modifiers (`synchronize`; not the buttons),
        /// but only when the client sends one. The two triggers here clear
        /// DIFFERENT amounts, deliberately:
        ///
        ///  * **A new served connection** (`reset_request`, raised by the
        ///    vendored server once at the top of `run_connection` /
        ///    `serve_negotiated` — never on a reactivation, never for a
        ///    preemption candidate) — clears EVERYTHING, unconditionally
        ///    (`release_all`, which also runs when a connection ends):
        ///    modifiers, non-modifier keys still down (a key-up is posted),
        ///    the click latch, outstanding remapped key-downs, and
        ///    any button still down — which is RELEASED (a synthetic Up through
        ///    `button()`), not merely forgotten, since macOS itself still
        ///    believes it held. Nothing from the previous connection is live,
        ///    so none of it is worth preserving — and the button release in
        ///    particular fixes a pre-existing hazard: a drop between a left-down
        ///    and its up left `left_down` stuck, so every move on the next
        ///    connection posted as `LeftMouseDragged` (a phantom drag) until the
        ///    user next clicked. This is also why the clears are NOT gated on
        ///    "a modifier was held": a connection can end with the modifier
        ///    already released but a remapped key-up or the left-up still
        ///    outstanding, and that state must not leak into the next one.
        ///
        ///  * **An idle gap** of `mods_resync_idle_ms()` — covers the common
        ///    case with no disconnect at all (the client loses focus mid-session,
        ///    the modifier is released where we cannot see it) — clears
        ///    modifiers ONLY. A click or drag in progress inside a live
        ///    connection is legitimate state: a drag held still sends no events,
        ///    so clearing button state here would drop it; and clearing the
        ///    latch here would undo the down/up consistency fix (Ctrl+down,
        ///    release Ctrl, hold still past the threshold, release → the up must
        ///    still post with the Cmd the down carried).
        ///
        /// The idle gap is deliberately generous, and the cost asymmetry is the
        /// point: a false clear costs one keystroke (re-press the modifier), a
        /// missed one costs every click until the server restarts. Any event — a
        /// mouse move included — refreshes the timer, so the only false-positive
        /// shape is a genuine multi-second hold with zero input in between.
        fn resync_modifiers_if_stale(&mut self) {
            let now = monotonic_ms();
            let idle_ms = mods_resync_idle_ms();
            let idled = self.last_event_ms != u64::MAX
                && idle_ms > 0
                && now.saturating_sub(self.last_event_ms) >= idle_ms;
            self.last_event_ms = now;
            let reconnected = self
                .reset_request
                .swap(false, std::sync::atomic::Ordering::Relaxed);
            if reconnected {
                self.release_all("new connection");
                return;
            }
            if !idled {
                return;
            }
            self.apply_resync(super::ResyncTrigger::IdleGap);
        }

        /// Release everything a connection may have left pressed on the Mac:
        /// mouse buttons, non-modifier keys, remapped Ctrl->Cmd keys and held
        /// modifiers (Caps Lock, a toggle, stays). Runs when a connection ends
        /// (`conn_hooks::InputReleaseHook`, from `on_disconnected`) and again
        /// on the first input of the next connection (`reset_request`), which
        /// then finds nothing left. Nothing from the previous connection is
        /// live, so none of it is worth keeping.
        pub fn release_all(&mut self, why: &'static str) {
            let buttons = [
                self.left_down,
                self.right_down,
                self.middle_down,
                self.back_down,
                self.forward_down,
            ];
            let mods = self.mods.cg_flags().bits();
            let had_mods = self.mods.any_held();
            let (keys, remapped) = self.apply_resync(super::ResyncTrigger::ConnectionEdge);
            // A Tab up of the old connection must not make the first
            // Synchronize of the next one a focus-in.
            self.focus_in = FocusIn::default();
            if buttons.contains(&true) || !keys.is_empty() || !remapped.is_empty() || had_mods {
                tracing::info!(
                    why,
                    keycodes = ?keys,
                    remapped = ?remapped,
                    modifier_flags = format!("0x{mods:08X}"),
                    buttons = buttons.iter().filter(|b| **b).count(),
                    "released held input"
                );
            }
        }

        /// The effects of `resync_plan`. On a connection edge and a focus-in
        /// it also posts a key-up for every held key and remapped key, before
        /// the modifiers go up, as a real keyboard would, and returns them
        /// (held keys, remapped keys).
        fn apply_resync(&mut self, trigger: super::ResyncTrigger) -> (Vec<u16>, Vec<u16>) {
            let plan = super::resync_plan(
                trigger,
                [self.left_down, self.right_down, self.middle_down],
                self.mods.any_held(),
            );

            // Connection edge: release any button macOS still believes is
            // held — we posted the Down, the connection died before the Up.
            // Go through `button()` so the Up carries the same (latched)
            // flags the Down did and the click bookkeeping stays paired,
            // and do it BEFORE clearing modifiers so the pair can't
            // disagree. This also zeroes `left_down`/`right_down`/
            // `middle_down`, so the next move posts as MouseMoved, not a
            // phantom `LeftMouseDragged`.
            let [rel_left, rel_right, rel_middle] = plan.release_buttons;
            if rel_left {
                self.button(CGMouseButton::Left, false);
            }
            if rel_right {
                self.button(CGMouseButton::Right, false);
            }
            if rel_middle {
                self.button(CGMouseButton::Center, false);
            }
            // The side buttons, by the same rule: only on a connection edge.
            if trigger == super::ResyncTrigger::ConnectionEdge {
                if self.back_down {
                    self.side_button(3, false);
                }
                if self.forward_down {
                    self.side_button(4, false);
                }
            }

            // Keys whose key-up never came, posted with the modifier flags
            // still set. A remapped Ctrl->Cmd key went down as Cmd+key, so
            // its up does too (`post_ctrl_as_cmd` restores the real flags).
            let mut released = (Vec::new(), Vec::new());
            if plan.release_keys {
                released.0 = self.held_keys.take_all();
                let flags = self.mods.cg_flags();
                for &vk in &released.0 {
                    let Ok(ev) = CGEvent::new_keyboard_event(self.source.clone(), vk, false) else {
                        warn!(vk, "CGEvent::new_keyboard_event failed (release)");
                        continue;
                    };
                    let f = flags | hardware_key_flags(vk);
                    ev.set_flags(f);
                    ev.post(input_tap());
                }
                released.1 = self.remapped_keys.drain().collect();
                released.1.sort_unstable();
                for &vk in &released.1 {
                    self.post_ctrl_as_cmd(vk, false);
                }
                // The Num Lock key's press is forgotten; the state stays.
                self.num_lock.forget_key();
                self.keypad_keys.clear();
                // Swallowed hotkey downs: nothing was posted for them, so
                // nothing to release.
                self.consumed_keys.clear();
                self.keycode_keys.clear();
            }

            // Snapshot first so the log shows WHAT was stuck.
            let stuck = self.mods.cg_flags().bits();
            self.mods.clear_non_lock();

            if plan.clear_click_latch {
                // Regardless of whether a modifier was held (see the doc): a
                // latch left by a Down whose Up never came.
                self.left_click_remapped = false;
                self.switcher_click = false;
            }

            // Only bother macOS when a modifier was actually released: our
            // earlier FlagsChanged left the session state asserting it, and
            // macOS derives press-vs-release from the flags diff, so one event
            // carrying the now-empty set releases all of them.
            if plan.post_flags_changed {
                debug!(
                    reason = ?trigger,
                    stuck_flags = format!("0x{stuck:08X}"),
                    "clearing stale held modifiers"
                );
                self.post_flags_changed(VK_LCMD);
                // The modifier that held an open Cmd+Tab or Option+Tab switcher is gone, so close it.
                CMD_RELEASE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                commit_cycle_session();
            }
            released
        }

        /// When auto-detecting (no explicit `--keyboard-layout`), (re)resolve
        /// the translation layout from the client's announced KLID. Cheap when
        /// unchanged (one atomic load); only re-resolves on a new KLID, so a
        /// reconnect from a differently-configured client is picked up. US
        /// English (0x0409) and unknown (0) keep the positional keycode path.
        fn refresh_auto_layout(&mut self) {
            if !self.auto_layout {
                return;
            }
            let Some(handle) = &self.klid_handle else {
                return;
            };
            let klid = handle.klid.load(std::sync::atomic::Ordering::Relaxed);
            let mac_client = handle.mac_client.load(std::sync::atomic::Ordering::Relaxed);
            if klid == self.last_klid && mac_client == self.last_mac_client {
                return;
            }
            self.last_klid = klid;
            self.last_mac_client = mac_client;
            self.layout = if klid != 0 && (klid & 0xFFFF) != 0x0409 {
                let spec = crate::keyboard_layout::client_layout_spec(klid, mac_client);
                let resolved = crate::keyboard_layout::KeyboardLayout::resolve(&spec);
                match &resolved {
                    Some(l) => tracing::info!(
                        klid = format!("0x{klid:04X}"),
                        mac_client,
                        layout = %l.label(),
                        "auto-selected the client's keyboard layout"
                    ),
                    None => tracing::warn!(
                        klid = format!("0x{klid:04X}"),
                        "client announced a keyboard layout with no installed macOS match; using positional keycodes"
                    ),
                }
                resolved
            } else {
                None
            };
        }

        fn key(&mut self, scancode: u8, extended: bool, down: bool) {
            self.focus_in
                .note_key(scancode, extended, down, monotonic_ms());
            self.num_lock.note_scancode(scancode, extended, down);
            // On Windows the Num Lock key only toggles Num Lock, so it posts
            // nothing to the Mac; Pause (Left Ctrl + 0x45) does not toggle it.
            if scancode == SCANCODE_NUM_LOCK && !extended {
                let num_lock_key = self.num_lock.key(down);
                trace!(
                    down,
                    num_lock_key,
                    on = self.num_lock.is_on(),
                    "scancode 0x45: Num Lock state only, nothing posted"
                );
                return;
            }
            // With Num Lock off the keypad keys move the cursor, as on
            // Windows (the client sends the same scancode either way).
            let keypad_nav = if !extended && !self.num_lock.is_on() {
                keypad_navigation_vk(scancode)
            } else {
                None
            };
            let Some(mut vk) = keypad_nav.or_else(|| scancode_to_cgkeycode(scancode, extended))
            else {
                tracing::debug!(scancode, extended, down, "unmapped scancode");
                return;
            };
            if !extended && keypad_navigation_vk(scancode).is_some() {
                vk = self.keypad_keys.route(scancode, down, vk);
            }
            self.refresh_auto_layout();
            // Every Apple layout except the US-style ones is drawn for ISO key order.
            if let (Some(iso_vk), Some(layout)) = (to_iso_key_order(vk), self.layout.as_mut()) {
                if !layout.grave_types_backtick() {
                    vk = iso_vk;
                }
            }

            // Modifier path: update per-side state and emit FlagsChanged.
            // We do this BEFORE any of the
            // symbolic-hotkey logic so the held-modifier check in
            // try_symbolic_hotkey sees the just-pressed modifier.
            if ModifierState::is_modifier_vk(vk) {
                let changed = self.mods.apply(vk, down);
                tracing::debug!(
                    scancode = format!("0x{scancode:02X}"),
                    extended,
                    down,
                    vk = format!("0x{vk:02X}"),
                    is_modifier = true,
                    flags = format!("0x{:08X}", self.mods.cg_flags().bits()),
                    changed,
                    "key post (modifier)"
                );
                if changed {
                    self.post_flags_changed(vk);
                }
                // Commit any active Cmd+Tab session the moment both
                // Cmd halves are released. Matches native macOS: the
                // app the cursor landed on becomes MRU front only on
                // release, not on each intermediate Tab press.
                //
                // Also bump CMD_RELEASE_GENERATION so the next Cmd+Tab
                // can detect this release happened — a session whose
                // stored generation differs from the current value
                // started in a *previous* Cmd hold and shouldn't be
                // resumed. This replaces the old time-based grace,
                // which falsely split sessions whenever the user
                // paused mid-hold longer than 2 s.
                let cmd_released = matches!(vk, VK_LCMD | VK_RCMD)
                    && !down
                    && !self.mods.l_cmd
                    && !self.mods.r_cmd;
                // With --alt-tab-switch, an Opt+Tab session commits on Option
                // release, mirroring the Cmd path (same release-generation
                // counter — you can't hold both switchers at once).
                let opt_released = super::ALT_TAB_SWITCH.load(std::sync::atomic::Ordering::Relaxed)
                    && matches!(vk, VK_LALT | VK_RALT)
                    && !down
                    && !self.mods.l_alt
                    && !self.mods.r_alt;
                if cmd_released || opt_released {
                    CMD_RELEASE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    commit_cycle_session();
                }
                return;
            }

            tracing::debug!(
                scancode = format!("0x{scancode:02X}"),
                extended,
                down,
                vk = format!("0x{vk:02X}"),
                is_modifier = false,
                flags = format!("0x{:08X}", self.mods.cg_flags().bits()),
                "key post"
            );

            // Symbolic-hotkey interception: WindowServer's internal hotkey
            // dispatcher (which fires Cmd+Tab, Cmd+Space, Cmd+Shift+3/4/5,
            // Mission Control, etc.) only triggers on kernel-injected HID
            // events — user-space CGEventPost cannot wake it, regardless of
            // source state or tap location. For the common combos we
            // re-implement the action in user space and swallow the
            // keystroke. Triggers on key-down; the matching key-up is
            // tracked in `consumed_keys` so the bare key-up doesn't reach
            // the focused app either.
            if down && self.try_symbolic_hotkey(vk) {
                self.consumed_keys.insert(vk);
                return;
            }
            if !down && self.consumed_keys.remove(&vk) {
                return;
            }

            // Ctrl→Cmd remap (--map-ctrl-to-cmd): rewrite a curated set of editing
            // shortcuts so Windows muscle memory (Ctrl+C/V/X/…) drives macOS
            // copy/paste. The key-down swaps Ctrl→Cmd (with matching session
            // FlagsChanged) so the app sees a clean Cmd+key; the matching key-up
            // is posted the same way and restores the held-Ctrl state. Suppressed
            // when a terminal / excluded app is frontmost so Ctrl+C stays SIGINT.
            // Checked before the layout branch so a remapped key-up isn't swallowed
            // there.
            if !down && self.remapped_keys.remove(&vk) {
                self.post_ctrl_as_cmd(vk, false);
                return;
            }
            if down
                && super::MAP_CTRL_TO_CMD.load(std::sync::atomic::Ordering::Relaxed)
                && self.mods.has_ctrl()
                && !self.mods.has_cmd()
                && !self.mods.has_alt()
                && is_remappable_shortcut(vk)
                && !frontmost_is_excluded()
            {
                self.post_ctrl_as_cmd(vk, true);
                self.remapped_keys.insert(vk);
                return;
            }

            // Non-US layout translation: for ordinary typing keys with no
            // Cmd/Ctrl held, produce the character this key yields in the
            // configured layout and post it as a Unicode string, leaving the
            // Mac's own input source untouched. Cmd/Ctrl combos fall through to
            // the keycode path below so shortcuts still work. A translated key
            // posts its string as a key-down and key-up of keycode 0 at the
            // client's key-down, and the client's key-up is swallowed; the key-up of a
            // key whose down went out as a keycode goes out as a keycode, even
            // when the Cmd/Ctrl was released first (`layout_route`).
            let route = (self.layout.is_some()
                && crate::keyboard_layout::is_translatable_keycode(vk))
            .then(|| {
                let plain = !self.mods.has_cmd() && !self.mods.has_ctrl();
                super::layout_route(down, plain, self.keycode_keys.contains(&vk))
            });
            match route {
                None => {}
                Some(super::LayoutRoute::Swallow) => return,
                Some(super::LayoutRoute::Keycode) => {
                    if down {
                        self.keycode_keys.insert(vk);
                    } else {
                        self.keycode_keys.remove(&vk);
                    }
                }
                Some(super::LayoutRoute::Translate { release_keycode }) => {
                    if release_keycode {
                        self.keycode_keys.remove(&vk);
                        self.post_key(vk, false);
                    }
                    let shift = self.mods.has_shift();
                    let option = self.mods.has_alt();
                    let caps = self.mods.caps_lock;
                    if let Some(text) = self
                        .layout
                        .as_mut()
                        .and_then(|l| l.translate(vk, shift, option, caps))
                    {
                        // Empty string = a pending dead key; swallow it and let
                        // the composed character arrive on the next keystroke.
                        // Post the key-up at once: the client's key-up of this
                        // key is swallowed, and without an up keycode 0 (the A
                        // key) stays down on the Mac.
                        if !text.is_empty() {
                            let utf16: Vec<u16> = text.encode_utf16().collect();
                            for down in [true, false] {
                                if let Ok(ev) =
                                    CGEvent::new_keyboard_event(self.source.clone(), 0, down)
                                {
                                    ev.set_string_from_utf16_unchecked(&utf16);
                                    ev.post(input_tap());
                                }
                            }
                        }
                    }
                    return;
                }
            }

            self.post_key(vk, down);
        }

        /// Post a key-down or key-up of `vk` with the held modifier flags.
        fn post_key(&mut self, vk: u16, down: bool) {
            let Ok(ev) = CGEvent::new_keyboard_event(self.source.clone(), vk, down) else {
                warn!(vk, down, "CGEvent::new_keyboard_event failed");
                return;
            };
            let flags = self.mods.cg_flags() | hardware_key_flags(vk);
            ev.set_flags(flags);
            ev.post(input_tap());
            self.held_keys.note(vk, down);
        }

        /// Emit one FlagsChanged event for `vk` from the HID source. The
        /// HIDSystemState feeds the CombinedSessionState, so a single post
        /// updates both the symbolic-hotkey view and `[NSEvent modifierFlags]`.
        /// Posting it from both sources delivered every modifier change to
        /// apps twice, and double-tap shortcuts (VS Code's `shift shift`)
        /// fired on a single press.
        fn post_flags_changed(&self, vk: u16) {
            // `down` parameter is ignored for FlagsChanged: macOS derives
            // press-vs-release purely from the diff between the prior flags
            // state and the new flags carried on the event.
            let Ok(ev) = CGEvent::new_keyboard_event(self.source_hid.clone(), vk, true) else {
                warn!(vk, "CGEvent::new_keyboard_event failed (modifier)");
                return;
            };
            ev.set_flags(self.mods.cg_flags());
            ev.set_type(CGEventType::FlagsChanged);
            ev.post(input_tap());
        }

        /// Swap Control→Command in both the public CGEventFlag bits and the
        /// device-dependent NX bits, leaving every other modifier intact.
        /// Shared by the keyboard remap (`post_ctrl_as_cmd`) and the mouse
        /// remap (`mouse_flags`, when the latched click verdict is set).
        fn ctrl_to_cmd_flags(&self) -> CGEventFlags {
            let mut bits = self.mods.cg_flags().bits();
            bits &= !CGEventFlags::CGEventFlagControl.bits();
            bits &= !(NX_DEVICE_L_CTRL | NX_DEVICE_R_CTRL);
            bits |= CGEventFlags::CGEventFlagCommand.bits();
            bits |= NX_DEVICE_L_CMD;
            CGEventFlags::from_bits_retain(bits)
        }

        /// Whether the Ctrl→Cmd swap applies to a left click being pressed
        /// right now — the mouse analogue of the keyboard remap, so a
        /// Windows-style Ctrl+click behaves like a macOS Cmd+click (open a link
        /// in a new tab) instead of a secondary/context click. The decision
        /// table itself is the pure `should_remap_click`; this gathers its
        /// inputs. Evaluated at button-down ONLY and latched (see
        /// `left_click_remapped`), never on the drag or the up.
        ///
        /// Two-step on purpose: the cheap flag checks go through the table
        /// first, and only if they agree do we pay for `frontmost_is_excluded()`
        /// (two mutexes, a per-candidate `format!`, and — before the first click
        /// of a session, while `LAST_FOCUS_BUNDLE` is still `None` — a
        /// synchronous AX round-trip on the input thread).
        fn click_remap_active(&self) -> bool {
            let cheap_gate_open = super::should_remap_click(
                super::MAP_CTRL_TO_CMD.load(std::sync::atomic::Ordering::Relaxed),
                self.mods.has_ctrl(),
                self.mods.has_cmd(),
                self.mods.has_alt(),
                false, // assume not excluded; the real check is the step below
            );
            cheap_gate_open && !frontmost_is_excluded()
        }

        /// Flags to stamp on a mouse event: the live held-modifier state, with
        /// Control swapped for Command when `remapped` (the latched verdict).
        fn mouse_flags(&self, remapped: bool) -> CGEventFlags {
            if remapped {
                self.ctrl_to_cmd_flags()
            } else {
                self.mods.cg_flags()
            }
        }

        /// Post a curated `Ctrl+<vk>` shortcut as `Cmd+<vk>` (--map-ctrl-to-cmd).
        /// On **down**: present Cmd-held (not Ctrl) to both modifier views via a
        /// FlagsChanged carrying the swapped flags, then post the key-down with
        /// those flags — so the focused app sees a clean Cmd+key. On **up**: post
        /// the key-up with the swapped flags, then restore the real (Ctrl) state
        /// via `post_flags_changed` (the user is still physically holding Ctrl, so
        /// `self.mods` already reflects it). Shift/Caps in `self.mods` carry
        /// through unchanged, so `Ctrl+Shift+Z` → `Cmd+Shift+Z` (redo) works.
        fn post_ctrl_as_cmd(&self, vk: u16, down: bool) {
            let swapped = self.ctrl_to_cmd_flags();

            if down {
                if let Ok(ev) = CGEvent::new_keyboard_event(self.source_hid.clone(), VK_LCMD, true)
                {
                    ev.set_flags(swapped);
                    ev.set_type(CGEventType::FlagsChanged);
                    ev.post(input_tap());
                } else {
                    warn!("CGEvent::new_keyboard_event failed (ctrl→cmd flags)");
                }
            }
            if let Ok(ev) = CGEvent::new_keyboard_event(self.source.clone(), vk, down) {
                ev.set_flags(swapped);
                ev.post(input_tap());
            } else {
                warn!(vk, "CGEvent::new_keyboard_event failed (ctrl→cmd key)");
            }
            if !down {
                // Restore the real modifier state (Ctrl still held).
                self.post_flags_changed(VK_LCMD);
            }
        }

        /// Post a full `Cmd+<vk>` tap in place of the held `Option+<vk>`
        /// (--alt-q-quit). Same shape as `post_ctrl_as_cmd`, but the down and
        /// up go out together: present Cmd-held (Option cleared) with one
        /// FlagsChanged from the HID source, tap the key with those flags, then
        /// restore the real state (Option still physically held) via
        /// `post_flags_changed`.
        fn post_alt_as_cmd_tap(&self, vk: u16) {
            let mut bits = self.mods.cg_flags().bits();
            bits &= !CGEventFlags::CGEventFlagAlternate.bits();
            bits &= !(NX_DEVICE_L_ALT | NX_DEVICE_R_ALT);
            bits |= CGEventFlags::CGEventFlagCommand.bits();
            bits |= NX_DEVICE_L_CMD;
            let swapped = CGEventFlags::from_bits_retain(bits);

            if let Ok(ev) = CGEvent::new_keyboard_event(self.source_hid.clone(), VK_LCMD, true) {
                ev.set_flags(swapped);
                ev.set_type(CGEventType::FlagsChanged);
                ev.post(input_tap());
            } else {
                warn!("CGEvent::new_keyboard_event failed (alt→cmd flags)");
            }
            for down in [true, false] {
                if let Ok(ev) = CGEvent::new_keyboard_event(self.source.clone(), vk, down) {
                    ev.set_flags(swapped);
                    ev.post(input_tap());
                } else {
                    warn!(vk, down, "CGEvent::new_keyboard_event failed (alt→cmd key)");
                }
            }
            self.post_flags_changed(VK_LCMD);
        }

        /// Match the current modifier state + non-modifier vk against the
        /// set of symbolic hotkeys we re-implement. Returns true if we
        /// handled it (and the caller should suppress the keystroke).
        fn try_symbolic_hotkey(&self, vk: u16) -> bool {
            let f = self.mods.cg_flags();
            let cmd = f.contains(CGEventFlags::CGEventFlagCommand);
            let shift = f.contains(CGEventFlags::CGEventFlagShift);
            let ctrl = f.contains(CGEventFlags::CGEventFlagControl);
            let opt = f.contains(CGEventFlags::CGEventFlagAlternate);

            // Ctrl+Option+G: on-demand "gather windows" — sweep any window stranded
            // off the session display (e.g. an app opened on the now-blanked
            // physical panel under --capture-primary) back onto the display the RDP
            // client sees. From a Windows client this is Ctrl+Alt+G — deliberately
            // Win-key-free so mstsc forwards it, and it's not a system shortcut on
            // either OS. Only acts when there's a virtual display to gather onto;
            // runs off-thread so input never stalls.
            if ctrl && opt && !cmd && vk == VK_G {
                if let Some(id) = self.target_display_id {
                    let id = crate::virtual_display::current_id(id);
                    std::thread::spawn(move || {
                        let moved = gather_windows_onto_display(id);
                        tracing::info!(
                            moved,
                            display_id = id,
                            "on-demand gather-windows hotkey (Ctrl+Option+G)"
                        );
                    });
                    return true;
                }
                // No virtual display — nothing to gather onto; let the key through.
                return false;
            }

            // Ctrl+Option+Shift+R: on-demand A/V resync. Recovers a session gone
            // stale after a long idle — a blanked mstsc surface and/or drifted
            // audio (Windows' audiodg buffers playback downstream where the
            // server can't see it, so this is a manual lever, not auto-detected).
            // Sets two crate-global flags: the video path (`capture.rs`) forces a
            // clean IDR keyframe to repaint a stale/idle-blanked mstsc
            // presentation (live-verified to un-blank with no reconnect flicker —
            // the heavier core reactivation cascades into a session re-cycle on
            // the headless virtual-display path, so it's kept only as an
            // escalation), and the audio path (`audio.rs`) rebuilds its SCK stream
            // (a brief gap lets the client's audio backlog drain, the same
            // principle as a minimize→unminimize resync). From a Windows client
            // this is Ctrl+Alt+Shift+R — Win-key-free so mstsc forwards it, and
            // not a system shortcut on either OS. Cheap atomic stores, so no
            // off-thread hop needed; the consumers act on their next poll.
            if ctrl && opt && shift && !cmd && vk == VK_R {
                crate::RESYNC_VIDEO.store(true, std::sync::atomic::Ordering::Relaxed);
                crate::RESYNC_AUDIO.store(true, std::sync::atomic::Ordering::Relaxed);
                tracing::info!(
                    "on-demand A/V resync hotkey (Ctrl+Option+Shift+R) — refreshing video (IDR) + rebuilding audio"
                );
                return true;
            }

            // Opt+Tab / Opt+Shift+Tab as an alternative app-cycle trigger
            // (opt-in via --alt-tab-switch). Only plain Option (no Cmd/Ctrl) so
            // it doesn't shadow Option-as-AltGr typing or Cmd shortcuts; the
            // session commits on Option release (see the modifier-release block).
            if super::ALT_TAB_SWITCH.load(std::sync::atomic::Ordering::Relaxed)
                && opt
                && !cmd
                && !ctrl
                && vk == VK_TAB
            {
                cycle_apps(shift);
                return true;
            }

            // Opt+` / Opt+Shift+` as an alternative within-app window-cycle
            // trigger (opt-in via --alt-backtick-switch), mirroring Cmd+`/Cmd+Shift+`.
            // No release-session bookkeeping needed here (unlike Opt+Tab above) —
            // each press is one window step, run on the AX-action thread.
            if super::ALT_BACKTICK_SWITCH.load(std::sync::atomic::Ordering::Relaxed)
                && opt
                && !cmd
                && !ctrl
                && vk == VK_GRAVE
            {
                queue_ax_action(AxAction::CycleWindows { reverse: shift });
                return true;
            }

            if super::ALT_SPACE_SPOTLIGHT.load(std::sync::atomic::Ordering::Relaxed)
                && opt
                && !cmd
                && !ctrl
                && !shift
                && vk == VK_SPACE
            {
                queue_ax_action(AxAction::Spotlight);
                return true;
            }

            // Q while the switcher is up (Cmd+Tab, or Option+Tab with
            // --alt-tab-switch, still held): quit the HIGHLIGHTED app, as the
            // native switcher does. Checked before the Option+Q → Cmd+Q rule
            // below, which would hit the frontmost app instead. Needs no flag:
            // a session only exists while the switcher's modifier is held.
            if (cmd || opt) && !ctrl && vk == VK_Q && quit_cycle_selection() {
                return true;
            }

            // Opt+Q → Cmd+Q (opt-in via --alt-q-quit): quit the focused app
            // from a Windows client without the Windows key. The whole tap is
            // posted here on key-down; the caller swallows the matching key-up
            // via `consumed_keys`.
            if vk == VK_Q
                && super::should_alt_q_quit(
                    super::ALT_Q_QUIT.load(std::sync::atomic::Ordering::Relaxed),
                    opt,
                    cmd,
                    ctrl,
                    shift,
                )
            {
                self.post_alt_as_cmd_tap(VK_Q);
                tracing::debug!("Option+Q → Cmd+Q (--alt-q-quit)");
                return true;
            }

            // Left/Right arrows step an ACTIVE app-switcher cycle, matching
            // native Cmd+Tab (hold the switcher, arrow to move the selection).
            // Gated on a live cycle session so bare arrows reach the focused app
            // the rest of the time; that session only exists while the switcher
            // modifier is held (Cmd, or Option with --alt-tab-switch), and the
            // extra cmd||opt guard keeps a stray arrow from a lingering
            // grace-window session from being swallowed. Right = forward (next in
            // the row), Left = backward (previous). Reuses cycle_apps, so it
            // continues the frozen snapshot and drives the HUD's ADVANCE exactly
            // like a Tab tap. Placed before the `!cmd` gate below because an
            // Option+Tab session holds Option, not Cmd.
            if (cmd || opt) && !ctrl && (vk == VK_LEFT || vk == VK_RIGHT) && cycle_session_active()
            {
                cycle_apps(vk == VK_LEFT);
                return true;
            }

            if !cmd {
                return false;
            }
            // Only Cmd / Cmd+Shift are interesting here — any other extra
            // modifier means the combo isn't one of the symbolic hotkeys
            // WindowServer would have caught.
            if ctrl || opt {
                return false;
            }

            match (shift, vk) {
                (false, VK_TAB) => {
                    cycle_apps(false);
                    true
                }
                (true, VK_TAB) => {
                    cycle_apps(true);
                    true
                }
                (false, VK_SPACE) => {
                    queue_ax_action(AxAction::Spotlight);
                    true
                }
                (true, VK_3) => {
                    screencapture(&["-x"]);
                    true
                }
                (true, VK_4) => {
                    screencapture(&["-i"]);
                    true
                }
                (true, VK_5) => {
                    open_screenshot_app();
                    true
                }
                // Cmd+` / Cmd+Shift+` — cycle windows of the currently
                // frontmost app, native macOS semantics. Lets the user
                // explicitly step through windows within (e.g.) VSCode
                // without affecting the inter-app cycle. Whether the
                // RDP client forwards the backtick scancode at all
                // depends on its key-passthrough setting; mstsc treats
                // Win+` as a local "switch input source" combo by
                // default in some Windows versions, so it may need to
                // be re-bound on the client side to reach us.
                (false, VK_GRAVE) => {
                    queue_ax_action(AxAction::CycleWindows { reverse: false });
                    true
                }
                (true, VK_GRAVE) => {
                    queue_ax_action(AxAction::CycleWindows { reverse: true });
                    true
                }
                _ => false,
            }
        }

        /// An RDP Unicode key event (one UTF-16 unit): a key down or up with
        /// the "null" keycode, carrying the character. A surrogate pair (emoji)
        /// is joined into one character (see `unicode_keys`). The key up is
        /// posted too, as for a real key, so keycode 0 does not stay down.
        fn unicode(&mut self, c: u16, down: bool) {
            self.focus_in.note_unicode(down);
            let (down, text) = match self.unicode.feed(c, down) {
                UnicodeAction::Down(text) => (true, text),
                UnicodeAction::Up(text) => (false, text),
                UnicodeAction::None => return,
            };
            let Ok(ev) = CGEvent::new_keyboard_event(self.source.clone(), 0, down) else {
                warn!("unicode CGEvent create failed");
                return;
            };
            ev.set_string_from_utf16_unchecked(&text);
            ev.post(input_tap());
        }

        pub fn mouse(
            &mut self,
            event: MouseEvent,
            desktop_w: u16,
            desktop_h: u16,
            letterbox: bool,
        ) {
            mark_input_activity();
            self.resync_modifiers_if_stale();
            match event {
                MouseEvent::Move { x, y } => self.move_to(x, y, desktop_w, desktop_h, letterbox),
                // A button event carries the pointer position: apply it first, or a
                // client that sends a tap as a lone button PDU (the iOS Windows App
                // in touch mode) clicks wherever the cursor last was.
                MouseEvent::Button {
                    x,
                    y,
                    button,
                    pressed,
                } => {
                    self.move_to(x, y, desktop_w, desktop_h, letterbox);
                    self.mouse_button(button, pressed);
                }
                MouseEvent::ButtonRel {
                    x,
                    y,
                    button,
                    pressed,
                } => {
                    self.move_rel(x, y);
                    self.mouse_button(button, pressed);
                }
                MouseEvent::VerticalScroll { value } => self.scroll(i32::from(value), 0),
                // RDP's horizontal wheel is positive to the right; macOS's
                // horizontal scroll delta is positive to the left.
                MouseEvent::HorizontalScroll { value } => self.scroll(0, -i32::from(value)),
                MouseEvent::Scroll { x, y } => self.ainput_scroll(x, y),
                MouseEvent::RelMove { x, y } => self.move_rel(x, y),
                _ => trace!(?event, "mouse event not implemented"),
            }
        }

        fn mouse_button(&mut self, button: MouseButton, pressed: bool) {
            match button {
                MouseButton::Left => self.button(CGMouseButton::Left, pressed),
                MouseButton::Right => self.button(CGMouseButton::Right, pressed),
                MouseButton::Middle => self.button(CGMouseButton::Center, pressed),
                other => match super::side_button_number(other) {
                    Some(number) => self.side_button(number, pressed),
                    None => trace!(?button, pressed, "mouse button not implemented"),
                },
            }
        }

        /// --multi-monitor: the global point for desktop `(x, y)` on the
        /// monitor it lands on (the nearest one in a gap), or `None` outside
        /// a multi-monitor session.
        fn multi_monitor_point(&self, x: u16, y: u16) -> Option<(f64, f64)> {
            let guard = self
                .active_monitors
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (layout, ids) = guard.as_ref()?;
            let i = layout.monitor_at(x, y);
            let m = layout.monitors().get(i)?;
            let id = crate::virtual_display::current_id(*ids.get(i)?);
            let b = CGDisplay::new(id).bounds();
            Some(super::map_onto_monitor(
                (x, y),
                (m.x, m.y, m.width, m.height),
                (b.origin.x, b.origin.y, b.size.width, b.size.height),
            ))
        }

        fn move_to(&mut self, x: u16, y: u16, desktop_w: u16, desktop_h: u16, letterbox: bool) {
            if let Some((gx, gy)) = self.multi_monitor_point(x, y) {
                self.post_move(gx, gy);
                return;
            }
            // Scale desktop coords → screen points, then translate into the
            // target display's slot in the global coord space. The origin
            // offset is what makes CGEventPost route events to a non-primary
            // display (virtual or external) — the WindowServer dispatches by
            // which display contains the global coord.
            let (ox, oy, sw, sh) = self.target_bounds();
            let (mx, my) =
                super::map_client_to_display(x, y, desktop_w, desktop_h, sw, sh, letterbox);
            self.post_move(ox + mx, oy + my);
        }

        /// Relative mouse motion (MS-RDPBCGR `TS_POINTERREL_EVENT` / the
        /// MS-RDPEI "Advanced Input" channel's REL flag), sent by clients that
        /// emulate a trackpad rather than mapping touches 1:1 (e.g. Windows
        /// App's "Mouse pointer" input mode on iOS). Unlike `Move`, there is
        /// no absolute client coordinate to map — the delta is applied
        /// directly to the server-side cursor position, clamped to the
        /// target display's bounds so a client that keeps pushing past an
        /// edge (exactly the gesture macOS's Dock/menu-bar auto-reveal
        /// watches for) leaves the cursor pinned at the true edge pixel
        /// instead of silently doing nothing. Previously this variant was
        /// dropped entirely (`trace!` no-op), which — on a client that relies
        /// on it for some or all pointer motion — left the cursor unable to
        /// reach the screen edge at all.
        fn move_rel(&mut self, dx: i32, dy: i32) {
            let (ox, oy, sw, sh) = self.target_bounds();
            let sx = (self.last_x + f64::from(dx)).clamp(ox, ox + sw - 1.0);
            let sy = (self.last_y + f64::from(dy)).clamp(oy, oy + sh - 1.0);
            self.post_move(sx, sy);
        }

        fn post_move(&mut self, sx: f64, sy: f64) {
            let now = std::time::Instant::now();
            let cursor = CGEvent::new(self.source.clone())
                .ok()
                .map(|ev| ev.location())
                .map(|p| (p.x, p.y));
            let from =
                super::move_origin((self.last_x, self.last_y), cursor, &self.recent_moves, now);
            let (dx, dy) = super::move_delta(from, (sx, sy));
            self.recent_moves.note_at((sx, sy), now);
            self.last_x = sx;
            self.last_y = sy;
            // A client move of the Mac cursor: never sent back as a Pointer
            // Position Update (see `cursor::moves`).
            crate::cursor::moves::note_client_move((sx, sy));

            let etype = if self.left_down {
                CGEventType::LeftMouseDragged
            } else if self.right_down {
                CGEventType::RightMouseDragged
            } else if self.middle_down {
                CGEventType::OtherMouseDragged
            } else {
                CGEventType::MouseMoved
            };
            let button = if self.middle_down {
                CGMouseButton::Center
            } else if self.right_down {
                CGMouseButton::Right
            } else {
                CGMouseButton::Left
            };
            let Ok(ev) =
                CGEvent::new_mouse_event(self.source.clone(), etype, CGPoint::new(sx, sy), button)
            else {
                return;
            };
            // macOS doesn't work these out for a posted event: without them it
            // is delivered with a delta of 0, and an app that drags by
            // `NSEvent.deltaX`/`deltaY` rather than by position (the
            // Cmd+Shift+5 screenshot selection) never sees the drag move.
            ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx);
            ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy);
            // Carry the held-modifier state onto the move/drag, just as the
            // keyboard path does — so a Cmd/Shift/Alt+drag reads correctly
            // (e.g. Shift-drag to extend a selection). Without this the event
            // is delivered with empty modifierFlags regardless of what's held.
            // During a left drag reuse the Ctrl→Cmd verdict LATCHED at
            // button-down, so the whole gesture posts one consistent modifier
            // set — and so this path, which fires hundreds of times a second,
            // never evaluates the frontmost-app check itself.
            ev.set_flags(self.mouse_flags(self.left_down && self.left_click_remapped));
            ev.post(input_tap());

            // Hovering an icon on the app-switcher HUD selects it, as in the
            // native switcher. `hit_test` is one atomic load while no switcher
            // is showing.
            if !self.left_down {
                if let Some(crate::switcher_hud::Hit::App(pid)) =
                    crate::switcher_hud::hit_test(sx, sy)
                {
                    select_cycle_pid(pid, false);
                }
            }
        }

        /// A side button (back = 3, forward = 4) as an other-mouse event with
        /// that button number. Kept apart from `button()`: no click counting,
        /// Ctrl->Cmd remap or focus tracking, which only matter for the main
        /// buttons.
        fn side_button(&mut self, number: i64, down: bool) {
            match number {
                3 => self.back_down = down,
                4 => self.forward_down = down,
                _ => return,
            }
            let etype = if down {
                CGEventType::OtherMouseDown
            } else {
                CGEventType::OtherMouseUp
            };
            let Ok(ev) = CGEvent::new_mouse_event(
                self.source.clone(),
                etype,
                CGPoint::new(self.last_x, self.last_y),
                CGMouseButton::Center,
            ) else {
                warn!("CGEvent side mouse button create failed");
                return;
            };
            ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, number);
            ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, 1);
            ev.set_flags(self.mouse_flags(false));
            ev.post(input_tap());
        }

        fn button(&mut self, button: CGMouseButton, down: bool) {
            // A left click on the app-switcher HUD switches to the app it's on
            // (anywhere else on the panel does nothing), as in the native
            // switcher. The click is swallowed, down and up, so it never
            // reaches the window under the panel.
            if matches!(button, CGMouseButton::Left) {
                let hit = if down {
                    crate::switcher_hud::hit_test(self.last_x, self.last_y)
                        .filter(|_| cycle_session_active())
                } else {
                    None
                };
                let (swallow, latch) =
                    super::switcher_click_step(self.switcher_click, down, hit.is_some());
                self.switcher_click = latch;
                if let Some(crate::switcher_hud::Hit::App(pid)) = hit {
                    select_cycle_pid(pid, true);
                }
                if swallow {
                    return;
                }
            }
            let etype = match (button, down) {
                (CGMouseButton::Left, true) => CGEventType::LeftMouseDown,
                (CGMouseButton::Left, false) => CGEventType::LeftMouseUp,
                (CGMouseButton::Right, true) => CGEventType::RightMouseDown,
                (CGMouseButton::Right, false) => CGEventType::RightMouseUp,
                (CGMouseButton::Center, true) => CGEventType::OtherMouseDown,
                (CGMouseButton::Center, false) => CGEventType::OtherMouseUp,
            };
            match button {
                CGMouseButton::Left => self.left_down = down,
                CGMouseButton::Right => self.right_down = down,
                CGMouseButton::Center => self.middle_down = down,
            }

            // Compute the click count: increment on a down event close in
            // time + space to the previous click; reset to 1 otherwise. The
            // matching up event reuses the count from the most recent down
            // so Finder sees a paired {down, up} with identical click_state.
            let state_slot = match button {
                CGMouseButton::Left => &mut self.click_left,
                CGMouseButton::Right => &mut self.click_right,
                CGMouseButton::Center => &mut self.click_middle,
            };
            let click_count = if down {
                let now = Instant::now();
                let count = match *state_slot {
                    Some(prev)
                        if now.duration_since(prev.time) <= DOUBLE_CLICK_INTERVAL
                            && (self.last_x - prev.x).abs() <= DOUBLE_CLICK_SLOP_PX
                            && (self.last_y - prev.y).abs() <= DOUBLE_CLICK_SLOP_PX =>
                    {
                        prev.count + 1
                    }
                    _ => 1,
                };
                *state_slot = Some(ClickState {
                    time: now,
                    x: self.last_x,
                    y: self.last_y,
                    count,
                });
                count
            } else {
                state_slot.map(|s| s.count).unwrap_or(1)
            };

            // Ctrl→Cmd verdict for this click. Decided ONCE, at left-button-down,
            // and latched for the matching up (and any drag in between) so the
            // pair can never disagree — see `left_click_remapped`. LEFT BUTTON
            // ONLY: the promise is that a Windows-style Ctrl+click opens a link
            // in a new tab; turning a Ctrl+right-click into a Cmd+right-click was
            // never intended, so right/middle carry the real held modifiers.
            let remapped = match (button, down) {
                (CGMouseButton::Left, true) => {
                    let verdict = self.click_remap_active();
                    self.left_click_remapped = verdict;
                    verdict
                }
                (CGMouseButton::Left, false) => std::mem::take(&mut self.left_click_remapped),
                _ => false,
            };

            let Ok(ev) = CGEvent::new_mouse_event(
                self.source.clone(),
                etype,
                CGPoint::new(self.last_x, self.last_y),
                button,
            ) else {
                warn!("CGEvent mouse button create failed");
                return;
            };
            ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, click_count);
            // Attach the currently-held modifier state to the click. macOS does
            // NOT fold the session's modifier flags into a synthesized mouse
            // event on its own, so without this a click while Cmd/Shift/Ctrl/Alt
            // is held arrives with empty modifierFlags — Cmd+click doesn't open a
            // link in a new tab, Shift+click doesn't range-select, and Ctrl+click
            // isn't a secondary click. Mirrors the keyboard path (`key()`), which
            // set_flags for exactly this reason. With --map-ctrl-to-cmd on and
            // `remapped` latched above, a plain Ctrl is delivered as Cmd so a
            // Windows-style Ctrl+click opens a link in a new tab (Cmd+click)
            // rather than firing a secondary/context click.
            ev.set_flags(self.mouse_flags(remapped));
            ev.post(input_tap());

            // On a button-down, record which app's window is under the cursor so
            // the Ctrl→Cmd suppression knows the real focus target — the only way
            // to catch an Electron app (VSCode) clicked into in a headless session,
            // which takes key focus without activating. Also feeds the app
            // switcher's MRU (so Alt+Tab after a click-switch returns to the
            // previous app) — but only for a click that ACTIVATES the app it
            // lands on: a plain left click. Right/middle clicks, Cmd+click on a
            // background window and Ctrl+click (a secondary click, or a
            // remapped Cmd+click) leave the current app in front. The hit-test
            // runs off-thread, best-effort; only on button-down.
            let activating_click = super::is_activating_click(
                matches!(button, CGMouseButton::Left),
                self.mods.has_cmd(),
                self.mods.has_ctrl(),
            );
            let remap_on = super::MAP_CTRL_TO_CMD.load(std::sync::atomic::Ordering::Relaxed);
            if down && (activating_click || remap_on) {
                update_focus_from_click(self.last_x, self.last_y, activating_click);
            }
        }

        /// A wheel event from the ainput channel (FreeRDP). Its values are
        /// wheel units in 16.16 fixed point, so convert them to whole units
        /// first; else one notch hits the 5-line cap. `x` is positive to the
        /// right, as on the normal input path, so it is negated the same way.
        fn ainput_scroll(&mut self, x: i32, y: i32) {
            let (v, v_rest) = super::ainput_wheel_units(self.ainput_v_rest, y);
            let (h, h_rest) = super::ainput_wheel_units(self.ainput_h_rest, x);
            self.ainput_v_rest = v_rest;
            self.ainput_h_rest = h_rest;
            // |h| <= 2^16 (see `ainput_wheel_units`), so the negation cannot overflow.
            self.scroll(v, -h);
        }

        fn scroll(&mut self, vertical: i32, horizontal: i32) {
            // RDP wheel rotation units are 120 per "tick", but this client
            // slices a single gesture into many small legacy MOUSE PDU
            // events (observed raw magnitude ~2-40 per event, not one
            // 120-per-notch value). A flat per-event division
            // truncates almost every one of those to zero — scroll never
            // moves at all. Accumulate the raw delta across calls instead,
            // and only emit whole lines once the running total crosses
            // SCROLL_UNITS_PER_LINE (see `scroll_lines`).
            //
            // `--reverse-scroll` flips the direction first, so the
            // accumulator only ever sees the direction actually posted.
            let reverse = super::REVERSE_SCROLL.load(std::sync::atomic::Ordering::Relaxed);
            let vertical = super::wheel_delta(vertical, reverse);
            let horizontal = super::wheel_delta(horizontal, reverse);
            let (v, v_accum) = super::scroll_lines(self.scroll_v_accum, vertical);
            let (h, h_accum) = super::scroll_lines(self.scroll_h_accum, horizontal);
            self.scroll_v_accum = v_accum;
            self.scroll_h_accum = h_accum;
            if v == 0 && h == 0 {
                return;
            }
            let Ok(ev) =
                CGEvent::new_scroll_event(self.source.clone(), ScrollEventUnit::LINE, 2, v, h, 0)
            else {
                return;
            };
            // Carry the held modifiers so Shift+scroll (horizontal in most apps)
            // and Cmd+scroll (zoom) work, same as clicks and drags. Deliberately
            // NO Ctrl→Cmd swap here: the remap's promise is scoped to the
            // primary button, and Ctrl+scroll is macOS's own screen-zoom
            // accessibility gesture — silently rewriting it to Cmd+scroll would
            // hijack a system binding.
            ev.set_flags(self.mods.cg_flags());
            ev.post(input_tap());
        }
    }

    /// Per-bundle "most recently in front" PID. Used during dedup to
    /// pick the right instance when multiple processes share a bundle
    /// ID (two VSCode windows opened as separate projects, two Firefox
    /// profiles, etc.) — without this we'd keep the first-launched
    /// instance and the cycle would route the user to the "wrong"
    /// VSCode. Distinct from the *bundle-level* MRU in `mru_bundles`
    /// (which orders the cycle list): this one only resolves
    /// bundle → which-pid.
    fn mru_map() -> &'static std::sync::Mutex<std::collections::HashMap<String, libc::pid_t>> {
        use std::collections::HashMap;
        use std::sync::OnceLock;
        static MRU: OnceLock<std::sync::Mutex<HashMap<String, libc::pid_t>>> = OnceLock::new();
        MRU.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
    }

    /// Global most-recently-used ordering of bundle identifiers, front
    /// of the vec = most recent. Drives the cycle order so Cmd+Tab
    /// behaves like native macOS: one press goes to the previous app,
    /// two presses to the one before, etc. — independent of process
    /// launch order. Updated only when (a) a new bundle is first seen,
    /// (b) a fresh cycle session starts (current frontmost bumped to
    /// the front), or (c) a cycle session commits on Cmd release
    /// (cursor target bumped to the front). Critically NOT updated by
    /// each intra-session Cmd+Tab press — that would reshuffle the
    /// list and ping-pong the cursor between two apps.
    fn mru_bundles() -> &'static std::sync::Mutex<Vec<String>> {
        use std::sync::OnceLock;
        static MRU: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();
        MRU.get_or_init(|| std::sync::Mutex::new(Vec::new()))
    }

    fn promote_bundle_to_front(bundle: &str) {
        if bundle == "<no-bundle-id>" {
            return;
        }
        let mru = mru_bundles();
        let mut guard = mru.lock().expect("MRU bundles mutex poisoned");
        guard.retain(|b| b != bundle);
        guard.insert(0, bundle.to_string());
    }

    /// The app the user is in right now, as far as the app switcher knows —
    /// last-wins across EVERY focus signal: our own switcher commits, the AX
    /// focus poller, the NSWorkspace activation observer, and the click
    /// hit-test. A fresh Cmd/Alt+Tab session starts from this app (when it's a
    /// live regular app), so the first Tab lands on the app used before it —
    /// even when the user got here by clicking, the Dock, or anything other
    /// than the switcher. Without it the session fell back to
    /// `effective_front_pid`, which under the headless modes keeps returning
    /// the last app WE activated (NSWorkspace stops tracking), so switching by
    /// click and then Alt+Tab "switched" to the app you were already in.
    static SWITCHER_FRONT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    /// Live pid of the `SWITCHER_FRONT` app, for callers that need "the app
    /// the user is in" outside a switcher session (Cmd+`). Prefers the
    /// instance AX reports as focused, then the MRU-pinned instance, then the
    /// first running one. None if unknown or no longer running.
    fn switcher_front_pid() -> Option<libc::pid_t> {
        let bundle = SWITCHER_FRONT.lock().ok().and_then(|g| g.clone())?;
        let alive = |p: libc::pid_t| unsafe { libc::kill(p, 0) == 0 };
        let is_bundle =
            |p: libc::pid_t| alive(p) && bundle_identifier_for_pid(p).as_deref() == Some(&bundle);
        if let Some(p) = ax_focused_application_pid().filter(|p| is_bundle(*p)) {
            return Some(p);
        }
        let pinned = mru_map().lock().ok().and_then(|g| g.get(&bundle).copied());
        if let Some(p) = pinned.filter(|p| is_bundle(*p)) {
            return Some(p);
        }
        pid_for_bundle(&bundle)
    }

    /// The AX focused-app pid the focus poller last observed (0 = none yet).
    /// The poller has already OFFERED every change it saw to `SWITCHER_FRONT`
    /// (it may have been declined: mid-cycle, inside the post-commit settle
    /// window, or a non-regular app), so a live AX read that DIFFERS from this
    /// is a change nothing has considered yet — the case Cmd+` trusts AX for.
    static AX_POLLER_LAST_SEEN: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

    /// Which source names the app Cmd+` should act on. The live AX focus is
    /// trusted when it has changed since the poller last saw it (an unseen,
    /// newer change); otherwise `SWITCHER_FRONT` wins, because it already
    /// includes that AX observation plus clicks/commits AX can miss — in the
    /// headless modes AX was observed still naming the last app the switcher
    /// activated after a click into another app. Pure (unit-tested).
    fn pick_front_for_window_cycle(
        live_ax: Option<libc::pid_t>,
        ax_is_regular_app: bool,
        poller_last_seen: libc::pid_t,
        switcher_front: Option<libc::pid_t>,
    ) -> Option<libc::pid_t> {
        match live_ax {
            Some(ax) if ax_is_regular_app && ax != poller_last_seen => Some(ax),
            _ => switcher_front.or(live_ax),
        }
    }

    /// Bundle + time of the last switcher commit. Activation notifications for
    /// apps merely cycled THROUGH are delivered asynchronously and can land
    /// just after Cmd/Alt release; within this window only the landed app is
    /// accepted from the non-user-driven feeders.
    static LAST_COMMIT: std::sync::Mutex<Option<(Instant, String)>> = std::sync::Mutex::new(None);
    const POST_COMMIT_SETTLE: Duration = Duration::from_millis(750);

    /// Should a focus report for `bundle` be accepted as the user's current
    /// app? Pure decision table for `note_focus_change` (unit-tested).
    fn accept_focus_report(
        cycle_active: bool,
        user_driven: bool,
        bundle: &str,
        last_commit: Option<(Duration, &str)>,
    ) -> bool {
        if cycle_active || bundle.is_empty() || bundle == "<no-bundle-id>" {
            return false;
        }
        match last_commit {
            Some((since, committed)) if !user_driven && since < POST_COMMIT_SETTLE => {
                bundle == committed
            }
            _ => true,
        }
    }

    /// Record an observed focus change (not one we caused mid-cycle) into the
    /// switcher's MRU and `SWITCHER_FRONT`. `user_driven` = a click hit-test,
    /// which is direct evidence and bypasses the post-commit settle window.
    fn note_focus_change(bundle: &str, user_driven: bool) {
        let cycle_active = CYCLE_SESSION.lock().is_ok_and(|g| g.is_some());
        let commit = LAST_COMMIT.lock().ok().and_then(|g| g.clone());
        let accepted = accept_focus_report(
            cycle_active,
            user_driven,
            bundle,
            commit.as_ref().map(|(t, b)| (t.elapsed(), b.as_str())),
        );
        if !accepted {
            return;
        }
        promote_bundle_to_front(bundle);
        if let Ok(mut g) = SWITCHER_FRONT.lock() {
            *g = Some(bundle.to_string());
        }
    }

    /// Bundle id for a focus report about `pid`, or None when the pid is a
    /// real NON-regular app (Dock, SystemUIServer, Control Center…) — those
    /// take clicks but aren't switcher targets, and recording them would mask
    /// the real front app. Helper processes (no bundle id of their own, e.g.
    /// Electron renderers) resolve to their owning app.
    fn switcher_bundle_for_pid(pid: libc::pid_t) -> Option<String> {
        let own = unsafe { NSRunningApplication::runningApplicationWithProcessIdentifier(pid) };
        if let Some(app) = own {
            let has_bundle = unsafe { app.bundleIdentifier() }.is_some_and(|b| !b.is_empty());
            let regular =
                unsafe { app.activationPolicy() } == NSApplicationActivationPolicy::Regular;
            if has_bundle && !regular {
                return None;
            }
        }
        bundle_identifier_for_pid(pid).filter(|b| !b.is_empty())
    }

    /// Active Cmd+Tab session. `snapshot` is the MRU-ordered candidate
    /// list frozen at session start; `cursor_pid` advances through it
    /// as the user holds Cmd and taps Tab. The snapshot does NOT
    /// reshuffle mid-session even though we activate each step —
    /// without that freeze, the activation would move the target to
    /// MRU front, and the next press would cycle right back to where
    /// we started.
    ///
    /// `cmd_release_gen` captures `CMD_RELEASE_GENERATION` at session
    /// start. Every observed Cmd release bumps the global counter;
    /// if the session's stored value still matches on the next press
    /// we know Cmd has been held continuously since this session
    /// began (no matter how long the user paused between Tab taps)
    /// and the session continues. When it differs, the user released
    /// Cmd between presses — commit the cursor to MRU and start fresh.
    /// This replaced an earlier 2 s time-based grace that incorrectly
    /// split sessions whenever a user paused mid-hold.
    ///
    /// `last_press_at` only serves as a hard upper bound on session
    /// lifetime (`CYCLE_RESUME_GRACE`) — a safety net for the rare
    /// case where a Cmd-release event is eaten before reaching us
    /// (RDP client focus loss taking the keyup with it).
    struct CycleSession {
        snapshot: Vec<(String, String, libc::pid_t)>,
        cursor_pid: libc::pid_t,
        last_press_at: Instant,
        cmd_release_gen: u64,
    }

    static CYCLE_SESSION: std::sync::Mutex<Option<CycleSession>> = std::sync::Mutex::new(None);

    /// True while an app-switcher cycle is in flight — i.e. the switcher is up
    /// and its modifier (Cmd, or Option with `--alt-tab-switch`) is held.
    /// Lets `try_symbolic_hotkey` route Left/Right arrows into the switcher only
    /// while it's showing, leaving bare arrows to reach the focused app
    /// otherwise. A poisoned lock is treated as "no session" (fail open to the
    /// app, never swallow the arrow).
    fn cycle_session_active() -> bool {
        CYCLE_SESSION.lock().is_ok_and(|g| g.is_some())
    }

    /// Q pressed while the switcher is up: quit the HIGHLIGHTED app, like the
    /// native Cmd+Tab switcher, rather than whatever happens to be frontmost.
    /// Without the HUD each Tab step activates the highlighted app (with it,
    /// only the release does), but posting Cmd+Q
    /// would race that activation and leave the quit app in the frozen
    /// snapshot (and the HUD). So: drop it from the snapshot, ask it to quit
    /// (`terminate` is a normal quit — unsaved-changes prompts still appear),
    /// and keep the session going with the selection on the next app, which we
    /// activate the same way a Tab step does. The last app gone ends the
    /// session. Returns false when no session is active (the caller lets the
    /// key through). The quit and the AX/HUD work run after the session lock
    /// is released, like `commit_cycle_session`.
    fn quit_cycle_selection() -> bool {
        let (quit_pid, next) = {
            let Ok(mut guard) = CYCLE_SESSION.lock() else {
                return false;
            };
            let Some(session) = guard.as_mut() else {
                return false;
            };
            let Some(idx) = session
                .snapshot
                .iter()
                .position(|(_, _, p)| *p == session.cursor_pid)
            else {
                return false;
            };
            let quit_pid = session.cursor_pid;
            match super::remove_switcher_selection(&mut session.snapshot, idx) {
                Some(next_idx) => {
                    session.cursor_pid = session.snapshot[next_idx].2;
                    session.last_press_at = Instant::now();
                    let apps: Vec<(i32, String)> = session
                        .snapshot
                        .iter()
                        .map(|(_, name, pid)| (*pid, name.clone()))
                        .collect();
                    (quit_pid, Some((apps, next_idx, session.cursor_pid)))
                }
                None => {
                    *guard = None;
                    (quit_pid, None)
                }
            }
        };

        // SAFETY: NSRunningApplication lookup + terminate are documented
        // thread-safe; a pid that already exited just yields None.
        let sent = unsafe {
            NSRunningApplication::runningApplicationWithProcessIdentifier(quit_pid)
                .is_some_and(|app| app.terminate())
        };
        tracing::info!(pid = quit_pid, sent, "app switcher: quit the selected app");

        let hud = super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed);
        match next {
            Some((apps, next_idx, next_pid)) => {
                if hud {
                    crate::switcher_hud::show(apps, next_idx);
                }
                if !defer_activation_to_commit() {
                    activate_cycle_target(next_pid, false);
                }
            }
            None => {
                if hud {
                    crate::switcher_hud::hide();
                }
            }
        }
        true
    }

    /// The pointer is on `pid`'s icon in the app-switcher HUD: select it
    /// (hover), or select it and switch to it now (`commit`, a click), as
    /// releasing the switcher's modifier would. Hover only moves the
    /// highlight; the app comes forward on commit. Returns false when no
    /// session is active or `pid` isn't in it. A later modifier release finds
    /// no session and does nothing more.
    fn select_cycle_pid(pid: libc::pid_t, commit: bool) -> bool {
        let idx = {
            let Ok(mut guard) = CYCLE_SESSION.lock() else {
                return false;
            };
            let Some(session) = guard.as_mut() else {
                return false;
            };
            let Some(idx) = session.snapshot.iter().position(|(_, _, p)| *p == pid) else {
                return false;
            };
            if session.cursor_pid == pid && !commit {
                return true;
            }
            session.cursor_pid = pid;
            session.last_press_at = Instant::now();
            idx
        };
        if commit {
            tracing::debug!(pid, "app switcher: clicked an app");
            commit_cycle_session();
        } else if super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed) {
            crate::switcher_hud::advance(idx);
        }
        true
    }

    /// Incremented every time both Cmd halves transition to released
    /// (see `commit_cycle_session` callers). A `CycleSession` stamps
    /// its start-time value; on later presses, a match means "Cmd has
    /// not been released since this session started" — so we
    /// continue, regardless of pause length.
    static CMD_RELEASE_GENERATION: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    /// `NSWorkspace.frontmostApplication()` does NOT update for app
    /// activations driven through the Accessibility API — it keeps
    /// returning the app that was front BEFORE our first AX activation,
    /// even after we've activated several others successfully. So we
    /// can't trust workspace alone to know "what app is the user
    /// actually in" on session start, which means every fresh Cmd+Tab
    /// would re-promote the stale workspace value to MRU front and
    /// undo the previous session's commit.
    ///
    /// `LAST_AX_ACTIVATED_PID` is our authoritative "this is what's
    /// really front" — updated after every successful AX activation,
    /// survives across cycle sessions.
    ///
    /// `WORKSPACE_LIE_FRONT` is the value `frontmostApplication()` was
    /// returning at the moment we did our first AX activation. While
    /// workspace keeps returning this value we treat it as stale. When
    /// workspace returns *anything else*, the OS has observed a focus
    /// change through a non-AX path (Dock click, menu, app self-
    /// activation) — we reset both statics and trust workspace again.
    static LAST_AX_ACTIVATED_PID: std::sync::Mutex<Option<libc::pid_t>> =
        std::sync::Mutex::new(None);
    static WORKSPACE_LIE_FRONT: std::sync::Mutex<Option<libc::pid_t>> = std::sync::Mutex::new(None);

    /// Enumerate every running process by PID directly from the kernel.
    ///
    /// We can't use `NSWorkspace.runningApplications()` for this — that
    /// API returns a cache that's only refreshed by Cocoa notifications
    /// delivered through the main thread's runloop, and we don't pump
    /// one (tokio owns the main thread). Apps launched after macrdp
    /// starts never appear there. `proc_listallpids` reads the proc
    /// table directly via the BSD-style libproc API, so it always
    /// reflects current kernel state.
    ///
    /// Note on the libproc API shape: `proc_listallpids` returns the
    /// **count of PIDs** (XNU wraps `proc_listpids` and divides by
    /// `sizeof(int)` before returning), and the buffer size passed in
    /// must be in **bytes**. Earlier versions of this function divided
    /// the return value by 4 again, producing `count=13` and clipping
    /// most processes from view.
    fn list_all_pids() -> Vec<libc::pid_t> {
        extern "C" {
            fn proc_listallpids(buffer: *mut libc::c_int, buffersize: libc::c_int) -> libc::c_int;
        }
        unsafe {
            // Sizing call: NULL buffer / 0 size returns the pid count
            // the kernel would have written. Add headroom for procs
            // that may launch between this call and the populated one.
            let probe = proc_listallpids(std::ptr::null_mut(), 0);
            if probe <= 0 {
                return Vec::new();
            }
            let capacity = probe as usize + 64;
            let mut buffer: Vec<libc::pid_t> = vec![0; capacity];
            let pid_count = proc_listallpids(
                buffer.as_mut_ptr() as *mut libc::c_int,
                (buffer.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int,
            );
            if pid_count <= 0 {
                return Vec::new();
            }
            buffer.truncate(pid_count as usize);
            buffer.retain(|&p| p > 0);
            buffer
        }
    }

    /// Reconcile NSWorkspace's view of "frontmost app" with our own AX
    /// activation history. Returns the pid we believe is actually
    /// front (drives cycle decisions, MRU promotions, snapshot
    /// exclusion). See LAST_AX_ACTIVATED_PID / WORKSPACE_LIE_FRONT
    /// docs above.
    ///
    /// `workspace_pid` is whatever `frontmostApplication()` just
    /// returned. `is_alive` validates our tracked AX pid against the
    /// caller's notion of "this pid still runs" — `cycle_apps` already
    /// has `metas` so passes a `metas`-backed predicate; the Cmd+`
    /// window cycler doesn't and passes `kill(pid, 0)` instead.
    fn effective_front_pid(
        workspace_pid: libc::pid_t,
        is_alive: impl FnOnce(libc::pid_t) -> bool,
    ) -> libc::pid_t {
        let mut lie = WORKSPACE_LIE_FRONT
            .lock()
            .expect("workspace lie front mutex poisoned");
        let mut last_ax = LAST_AX_ACTIVATED_PID
            .lock()
            .expect("last AX activated pid mutex poisoned");
        if let (Some(lie_pid), Some(ax_pid)) = (*lie, *last_ax) {
            if lie_pid == workspace_pid && is_alive(ax_pid) {
                return ax_pid;
            }
        }
        // Workspace moved past whatever it was lying about (or never
        // lied yet, or our AX target died) — reset and trust workspace.
        *lie = None;
        *last_ax = None;
        workspace_pid
    }

    /// Spawn a background thread that polls the Accessibility system-wide
    /// focused application and promotes its bundle to `mru_bundles[0]`
    /// whenever it changes. Idempotent — only one thread is ever spawned.
    ///
    /// We originally polled `NSWorkspace.frontmostApplication()` for this,
    /// but in `--capture-primary` / virtual-display setups it stops tracking
    /// dock-click activations entirely (the property pins to whatever was
    /// front when the capture engaged and never updates, even though apps
    /// really are becoming frontmost when the user clicks the dock on the
    /// virtual display). AX's system-wide `kAXFocusedApplicationAttribute`
    /// reflects WindowServer's actual focus state directly and tracks
    /// these activations correctly.
    ///
    /// Skips promotion when a Cmd+Tab cycle session is active so that the
    /// AX activations *we* drive don't get re-promoted (mid-cycle reshuffles
    /// would corrupt the frozen snapshot's MRU ordering on the next session
    /// start). Our cycle commits already promote the cursor target on Cmd
    /// release; intra-cycle targets shouldn't bake into MRU.
    fn start_workspace_mru_poller() {
        use std::sync::OnceLock;
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("ax-focus-mru-poller".into())
                .spawn(ax_focus_mru_poller_loop);
        });
    }

    /// Millis-since-process-start of the last forwarded RDP input event
    /// (`u64::MAX` = none yet). One relaxed store per event from
    /// `Inner::{keyboard,mouse}`; read by the MRU focus poller so its 5×/s
    /// system-wide AX query parks while the session is input-idle — the MRU /
    /// focus data it maintains only matters while a user is actually driving
    /// input (Cmd+Tab, Ctrl→Cmd remap gating), and without the gate the
    /// poller kept waking the process forever, including after the client
    /// disconnected.
    static LAST_INPUT_MS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(u64::MAX);

    /// Monotonic millis since process start (first call anchors the epoch).
    fn monotonic_ms() -> u64 {
        use std::sync::OnceLock;
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    /// Idle gap (ms) after which held modifiers are presumed stale and cleared
    /// on the next input event — see `Inner::resync_modifiers_if_stale`.
    /// `MACRDP_MODS_RESYNC_IDLE_MS` overrides; `0` disables the idle trigger
    /// (the per-connection reset still applies). Read once.
    fn mods_resync_idle_ms() -> u64 {
        use std::sync::OnceLock;
        static V: OnceLock<u64> = OnceLock::new();
        *V.get_or_init(|| {
            std::env::var("MACRDP_MODS_RESYNC_IDLE_MS")
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(10_000)
        })
    }

    /// Record that an RDP input event was just forwarded.
    fn mark_input_activity() {
        LAST_INPUT_MS.store(monotonic_ms(), std::sync::atomic::Ordering::Relaxed);
    }

    /// True while input was seen within the last minute — the window during
    /// which the MRU poller keeps its full 5 Hz cadence. Generous on purpose:
    /// the poller's fallback focus data may be consulted by the very first
    /// keystroke after a pause, and a poller parked ≤1 s behind (see the loop)
    /// combined with the event-driven feeders (NSWorkspace observer + click
    /// hit-test) covers that first keystroke fine.
    fn input_recently_active() -> bool {
        let last = LAST_INPUT_MS.load(std::sync::atomic::Ordering::Relaxed);
        last != u64::MAX && monotonic_ms().saturating_sub(last) < 60_000
    }

    /// Read the pid of the AX system-wide focused application. Returns
    /// None if AX can't resolve it (permission missing, focus on a non-
    /// AX-bearing element, etc.).
    fn ax_focused_application_pid() -> Option<libc::pid_t> {
        use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
        use core_foundation::string::CFString;
        use std::ffi::c_void;
        use std::ptr;

        unsafe {
            let systemwide = AXUIElementCreateSystemWide();
            if systemwide.is_null() {
                return None;
            }
            let attr = CFString::from_static_string("AXFocusedApplication");
            let mut focused: CFTypeRef = ptr::null();
            let err = AXUIElementCopyAttributeValue(
                systemwide,
                attr.as_concrete_TypeRef().cast(),
                &mut focused,
            );
            CFRelease(systemwide as *const c_void);
            if err != AX_ERROR_SUCCESS || focused.is_null() {
                return None;
            }
            let mut pid: libc::pid_t = 0;
            let pid_err = AXUIElementGetPid(focused as *mut c_void, &mut pid);
            CFRelease(focused);
            if pid_err != AX_ERROR_SUCCESS || pid <= 0 {
                return None;
            }
            Some(pid)
        }
    }

    /// Look up the bundle identifier of a running app by pid. Used by
    /// the AX poller to translate the focused-app pid into the bundle
    /// string our MRU is keyed by. Uses
    /// `NSRunningApplication.runningApplicationWithProcessIdentifier`
    /// directly — that path does a fresh per-call lookup against
    /// LaunchServices and sees newly-launched apps, unlike
    /// `NSWorkspace.runningApplications()` which is cached and stale
    /// in our (non-Cocoa-runloop) process.
    fn bundle_identifier_for_pid(pid: libc::pid_t) -> Option<String> {
        // Fast path: a normal app resolves directly via NSRunningApplication.
        let direct = unsafe {
            NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                .and_then(|a| a.bundleIdentifier())
                .map(|s| s.to_string())
        };
        if let Some(bid) = direct {
            if !bid.is_empty() {
                return Some(bid);
            }
        }
        // Helper path: AXFocusedApplication hands us Electron *helper* process
        // pids (VSCode's "Code Helper (Renderer)", Slack, etc.) that
        // NSRunningApplication returns no bundle id for — so a focused Electron
        // app would otherwise be invisible to both the focus poller and the
        // Ctrl→Cmd exclusion check. Derive the OWNING app's bundle id from the
        // process executable path's OUTERMOST `.app` bundle, so e.g. a focused
        // VSCode resolves to `com.microsoft.VSCode` regardless of which helper
        // holds focus.
        bundle_id_from_pid_path(pid)
    }

    /// Resolve a pid to the bundle id of the outermost `.app` containing its
    /// executable (via `proc_pidpath` + `NSBundle`). Used as the helper-process
    /// fallback in `bundle_identifier_for_pid`. Returns None if the path can't be
    /// read or isn't inside an app bundle.
    fn bundle_id_from_pid_path(pid: libc::pid_t) -> Option<String> {
        extern "C" {
            fn proc_pidpath(
                pid: libc::c_int,
                buffer: *mut libc::c_void,
                buffersize: u32,
            ) -> libc::c_int;
        }
        // PROC_PIDPATHINFO_MAXSIZE = 4 * MAXPATHLEN.
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            proc_pidpath(
                pid as libc::c_int,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len() as u32,
            )
        };
        if n <= 0 {
            return None;
        }
        let path = std::str::from_utf8(&buf[..n as usize]).ok()?;
        // The outermost app bundle is the FIRST ".app" component in the path
        // (e.g. ".../Visual Studio Code.app/Contents/Frameworks/Code Helper.app/
        // .../Code Helper" → ".../Visual Studio Code.app").
        let idx = path.find(".app/")?;
        let app_path = &path[..idx + 4];
        unsafe {
            let ns = objc2_foundation::NSString::from_str(app_path);
            let bundle = objc2_foundation::NSBundle::bundleWithPath(&ns)?;
            bundle
                .bundleIdentifier()
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
        }
    }

    /// Standalone-terminal bundle ids where the Ctrl→Cmd remap is always
    /// suppressed, so `Ctrl+C` keeps reaching the shell as SIGINT. Embedded
    /// terminals (VSCode's integrated TTY etc.) can't be auto-detected — the
    /// frontmost app is the IDE, not a terminal — so they're covered by the
    /// user-extensible --no-remap-apps list instead.
    const BUILTIN_TERMINAL_BUNDLES: &[&str] = &[
        "com.apple.Terminal",
        "com.googlecode.iterm2",
        "io.alacritty",
        "net.kovidgoyal.kitty",
        "com.github.wez.wezterm",
        "com.mitchellh.ghostty",
        "co.zeit.hyper",
        "dev.warp.Warp-Stable",
    ];

    /// The app the user is currently interacting with (bundle id), as the Ctrl→Cmd
    /// suppression's primary "what's focused right now" signal. Updated, last-wins,
    /// by TWO sources because no single macOS API covers every case in this
    /// headless/virtual-display context:
    ///   - the `NSWorkspace` activation observer (`init_focus_observer`) — fires on
    ///     Cmd+Tab and on clicking apps that activate normally; and
    ///   - a **click hit-test** (`update_focus_from_click`) — resolves the app whose
    ///     window is under the cursor at mouse-down, which is the ONLY way to catch
    ///     an Electron app (VSCode) clicked into in this setup: it takes key focus
    ///     (keystrokes land in it) WITHOUT emitting an activation, so neither
    ///     `AXFocusedApplication` nor `NSWorkspace` ever reports it.
    static LAST_FOCUS_BUNDLE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    /// Register an `NSWorkspaceDidActivateApplicationNotification` observer so we
    /// always know the current frontmost app. It fires on **every** activation
    /// (including mouse-click focus and Electron apps), and the activated app is
    /// carried in the notification's `userInfo` as an `NSRunningApplication`, whose
    /// `bundleIdentifier` is the **main app** id (not an Electron helper). Runs on
    /// the dedicated CFRunLoop thread because `NSWorkspace` notifications need a
    /// live, pumped runloop — macrdp's main thread (owned by tokio) has none. The
    /// observer token + block are leaked intentionally (process-lifetime).
    ///
    /// This replaces the unreliable AX-poll / MRU-front guess that the Ctrl→Cmd
    /// suppression used before: AX polling never reported VSCode focused by click,
    /// so the remap wrongly fired in its integrated terminal.
    pub(super) fn init_focus_observer() {
        crate::runloop_thread::submit(|| unsafe {
            use objc2::rc::Retained;
            use objc2::runtime::AnyObject;
            use objc2_app_kit::{
                NSWorkspace, NSWorkspaceApplicationKey,
                NSWorkspaceDidActivateApplicationNotification,
            };
            use objc2_foundation::{NSNotification, NSString};
            use std::ptr::NonNull;

            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            let block = block2::RcBlock::new(move |notif: NonNull<NSNotification>| {
                let notif: &NSNotification = notif.as_ref();
                let Some(info) = notif.userInfo() else { return };
                let key: &AnyObject = NSWorkspaceApplicationKey.as_ref();
                // The value is the activated NSRunningApplication; read its
                // bundleIdentifier directly (the main app id, not a helper).
                let Some(obj) = info.objectForKey(key) else {
                    return;
                };
                let bid: Option<Retained<NSString>> = objc2::msg_send_id![&*obj, bundleIdentifier];
                if let Some(bid) = bid {
                    let s = bid.to_string();
                    if !s.is_empty() {
                        debug!(bundle = %s, "activation focus");
                        note_focus_change(&s, false);
                        if let Ok(mut g) = LAST_FOCUS_BUNDLE.lock() {
                            *g = Some(s);
                        }
                    }
                }
            });
            let token = center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidActivateApplicationNotification),
                None,
                None,
                &block,
            );
            std::mem::forget(token);
            std::mem::forget(block);
            debug!("ctrl→cmd: NSWorkspace activation observer registered");
        });
    }

    /// True when the frontmost app is a built-in terminal or appears in the user's
    /// --no-remap-apps list — in which case the Ctrl→Cmd remap is suppressed (so
    /// Ctrl+C stays SIGINT). Called on a remappable Ctrl-shortcut key-down.
    ///
    /// Frontmost resolution priority: (1) `LAST_FOCUS_BUNDLE` — the last-wins merge
    /// of the `NSWorkspace` activation observer AND the click hit-test, which
    /// together cover Cmd+Tab, normal click-activation, AND Electron click-focus;
    /// (2) a direct `AXFocusedApplication` lookup (returns None on this input
    /// thread, but kept as a belt-and-suspenders); (3) the MRU front
    /// (`mru_bundles()[0]`) the focus poller maintains.
    ///
    /// Electron apps focused via a helper can surface a `.helper[.Renderer]`
    /// suffixed id, so we match an exclusion entry by **equality OR a dotted-prefix**
    /// (`<entry>.`) — listing `com.microsoft.VSCode` also covers its helpers; the
    /// trailing dot keeps it from matching a sibling like `…VSCodeInsiders`.
    fn frontmost_is_excluded() -> bool {
        let bid = LAST_FOCUS_BUNDLE
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| ax_focused_application_pid().and_then(bundle_identifier_for_pid))
            .or_else(|| mru_bundles().lock().ok().and_then(|m| m.first().cloned()));
        let Some(bid) = bid else {
            return false;
        };
        let matches = |entry: &str| bid == entry || bid.starts_with(&format!("{entry}."));
        let excluded = BUILTIN_TERMINAL_BUNDLES.iter().any(|e| matches(e))
            || super::NO_REMAP_APPS
                .get()
                .is_some_and(|list| list.iter().any(|e| matches(e)));
        debug!(bundle = %bid, excluded, "ctrl→cmd frontmost check");
        excluded
    }

    /// Update `LAST_FOCUS_BUNDLE` from a mouse-down at the given GLOBAL screen
    /// point (top-left origin — the same space `input.rs` posts mouse events in).
    /// Hit-tests the window under the cursor via `AXUIElementCopyElementAtPosition`
    /// and resolves its owning app's bundle id. This is the only signal that
    /// catches an Electron app (VSCode) clicked into in a headless/virtual-display
    /// session: it takes key focus without emitting an activation, so the
    /// activation observer and `AXFocusedApplication` never see it. Also feeds
    /// the app switcher (`note_focus_change`) for activating clicks. No-op if AX
    /// can't resolve a window/app at the point (menu bar, empty space).
    ///
    /// Runs on its OWN thread (`click-focus-hittest`), not the shared
    /// `runloop_thread`, and coalesces latest-wins: a hit-test over a hung app
    /// blocks until AX gives up (measured ~1.5 s), and since this now runs on
    /// every plain left click for everyone, queueing those on the shared thread
    /// would stall lazy file paste and the activation observer behind a few
    /// clicks on a beachballing app. Here a hung app costs at most one blocked
    /// hit-test; clicks that arrive meanwhile replace each other and only the
    /// newest runs. (A shorter AX messaging timeout isn't used because setting
    /// one on the system-wide element changes it process-wide, which would also
    /// cut short the switcher's window raises on slow apps.)
    fn update_focus_from_click(x: f64, y: f64, activating_click: bool) {
        use std::sync::{Condvar, Mutex, OnceLock};
        static SLOT: Mutex<Option<(f64, f64, bool)>> = Mutex::new(None);
        static WAKE: Condvar = Condvar::new();
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("click-focus-hittest".into())
                .spawn(|| loop {
                    let job = {
                        let mut g = SLOT.lock().unwrap_or_else(|e| e.into_inner());
                        while g.is_none() {
                            g = WAKE.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                        g.take()
                    };
                    if let Some((x, y, activating)) = job {
                        hit_test_click_focus(x, y, activating);
                    }
                });
        });
        *SLOT.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y, activating_click));
        WAKE.notify_one();
    }

    /// The hit-test itself, for `update_focus_from_click`'s worker thread.
    fn hit_test_click_focus(x: f64, y: f64, activating_click: bool) {
        unsafe {
            use std::ffi::c_void;
            let systemwide = AXUIElementCreateSystemWide();
            if systemwide.is_null() {
                return;
            }
            let mut element: *mut c_void = std::ptr::null_mut();
            let err =
                AXUIElementCopyElementAtPosition(systemwide, x as f32, y as f32, &mut element);
            CFRelease(systemwide as *const c_void);
            if err != AX_ERROR_SUCCESS || element.is_null() {
                return;
            }
            let mut pid: libc::pid_t = 0;
            let pid_err = AXUIElementGetPid(element, &mut pid);
            // A click on a Dock app icon activates THAT app, but the hit-test
            // resolves to the Dock's own pid — and neither the activation
            // observer nor the AX poller reliably reports the switch in the
            // headless modes (observed live). Read the clicked icon's app.
            let dock_target = if activating_click
                && pid_err == AX_ERROR_SUCCESS
                && bundle_identifier_for_pid(pid).as_deref() == Some("com.apple.dock")
            {
                dock_item_app_bundle(element)
            } else {
                None
            };
            // A menu-bar status item (menu extra) belongs to its app, but
            // clicking it opens a menu without activating that app.
            let menu_extra = ax_string_attr(element, "AXSubrole").as_deref() == Some("AXMenuExtra");
            CFRelease(element as *const c_void);
            if pid_err != AX_ERROR_SUCCESS || pid <= 0 {
                return;
            }
            if let Some(bundle) = dock_target {
                debug!(bundle = %bundle, "click focus (Dock icon)");
                note_focus_change(&bundle, true);
                if let Ok(mut g) = LAST_FOCUS_BUNDLE.lock() {
                    *g = Some(bundle);
                }
                return;
            }
            if activating_click && !menu_extra {
                if let Some(bundle) = switcher_bundle_for_pid(pid) {
                    note_focus_change(&bundle, true);
                }
            }
            if let Some(bundle) = bundle_identifier_for_pid(pid) {
                if !bundle.is_empty() {
                    debug!(pid, bundle = %bundle, "click focus");
                    if let Ok(mut g) = LAST_FOCUS_BUNDLE.lock() {
                        *g = Some(bundle);
                    }
                }
            }
        }
    }

    /// Copy an AX attribute (+1 retained), or None if absent/failed.
    unsafe fn ax_copy_attr(
        element: *mut std::ffi::c_void,
        name: &'static str,
    ) -> Option<core_foundation::base::CFTypeRef> {
        use core_foundation::base::TCFType;
        let attr = core_foundation::string::CFString::from_static_string(name);
        let mut v: core_foundation::base::CFTypeRef = std::ptr::null();
        let err = AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef().cast(), &mut v);
        (err == AX_ERROR_SUCCESS && !v.is_null()).then_some(v)
    }

    /// A string-valued AX attribute (e.g. AXRole/AXSubrole) of `element`.
    unsafe fn ax_string_attr(element: *mut std::ffi::c_void, name: &'static str) -> Option<String> {
        use core_foundation::base::TCFType;
        let v = ax_copy_attr(element, name)?;
        let cf = core_foundation::base::CFType::wrap_under_create_rule(v);
        cf.downcast::<core_foundation::string::CFString>()
            .map(|s| s.to_string())
    }

    /// Bundle id of the app a Dock element stands for, if it's an application
    /// Dock item (`AXSubrole == AXApplicationDockItem`; folders, stacks, the
    /// Trash and minimized-window tiles return None). Read from the item's
    /// `AXURL` (the app's bundle path). `element` is borrowed, not released.
    unsafe fn dock_item_app_bundle(element: *mut std::ffi::c_void) -> Option<String> {
        use core_foundation::base::TCFType;
        use core_foundation::url::CFURL;
        if ax_string_attr(element, "AXSubrole").as_deref() != Some("AXApplicationDockItem") {
            return None;
        }
        let url = ax_copy_attr(element, "AXURL")?;
        let path = CFURL::wrap_under_create_rule(url.cast()).to_path()?;
        let ns = objc2_foundation::NSString::from_str(path.to_str()?);
        let bundle = objc2_foundation::NSBundle::bundleWithPath(&ns)?;
        bundle
            .bundleIdentifier()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    }

    /// Find the pid of the first running app matching `bundle`. Walks
    /// the kernel pid list and queries each via
    /// NSRunningApplication; both calls bypass the stale NSWorkspace
    /// cache. Returns None if the bundle isn't running.
    fn pid_for_bundle(bundle: &str) -> Option<libc::pid_t> {
        for pid in list_all_pids() {
            let app = unsafe { NSRunningApplication::runningApplicationWithProcessIdentifier(pid) };
            let Some(app) = app else { continue };
            let bid = unsafe { app.bundleIdentifier() };
            let Some(b) = bid else { continue };
            if b.to_string() == bundle {
                return Some(pid);
            }
        }
        None
    }

    fn ax_focus_mru_poller_loop() {
        let mut last_seen_pid: libc::pid_t = 0;
        // (mirrored into AX_POLLER_LAST_SEEN for Cmd+`'s freshness check)
        loop {
            // Park while input-idle: no RDP input in the last minute (or ever)
            // means nobody is Cmd+Tab-ing or typing, so the system-wide AX
            // focus query 5×/s is pure wasted wakeups — including forever
            // after a disconnect. Check a cheap atomic at 1 Hz instead; the
            // first event after a pause restores full cadence within ~1 s.
            if !input_recently_active() {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            std::thread::sleep(Duration::from_millis(200));
            let Some(pid) = ax_focused_application_pid() else {
                continue;
            };
            if pid == last_seen_pid {
                continue;
            }
            last_seen_pid = pid;
            AX_POLLER_LAST_SEEN.store(pid, std::sync::atomic::Ordering::Relaxed);

            // Skip while a Cmd+Tab cycle is in flight — our own AX
            // activations are causing the focus changes the poller is
            // seeing, and we don't want them double-counted into MRU.
            // (Cmd-release commit already promotes the final target.)
            let cycle_active = CYCLE_SESSION
                .lock()
                .expect("cycle session mutex poisoned")
                .is_some();
            if cycle_active {
                continue;
            }

            let Some(bundle) = switcher_bundle_for_pid(pid) else {
                continue;
            };
            note_focus_change(&bundle, false);
            debug!(
                pid,
                bundle = %bundle,
                "AX focus MRU poller promoted bundle"
            );
        }
    }

    /// Hard upper bound on cycle-session lifetime. Generation matching
    /// is the primary "is the session still alive" signal — this
    /// timeout is only a safety net for the rare case where the
    /// Cmd-release event was eaten before reaching us (RDP client
    /// focus loss taking the keyup with it). 5 min comfortably
    /// accommodates "user paused to read something" cases while still
    /// eventually recovering from a stuck session.
    const CYCLE_RESUME_GRACE: Duration = Duration::from_secs(300);

    /// Commit the active cycle session — promote cursor's bundle to
    /// MRU front and clear the session. Called when Cmd is fully
    /// released, and lazily from cycle_apps when the grace timeout
    /// has elapsed.
    fn commit_cycle_session() {
        // Take the session out under the CYCLE_SESSION lock, then DROP the lock
        // (it's confined to this block) before any HUD / AX / mru /
        // LAST_FOCUS_BUNDLE work below — those acquire OTHER mutexes, and holding
        // CYCLE_SESSION across them would nest locks (the same lock-order hazard
        // removed from h264 `ship_frames`: LAST_FOCUS_BUNDLE is written cross-
        // thread by the focus observer / click hit-test). Nothing below needs the
        // session map locked, only the taken session's data. The session is
        // already `take()`n, so a racing cycle_apps just starts a fresh one — the
        // correct outcome after a commit.
        let session = {
            let mut guard = CYCLE_SESSION.lock().expect("cycle session mutex poisoned");
            match guard.take() {
                Some(s) => s,
                None => return,
            }
        };
        // A session existed → tear down the on-screen HUD (best-effort).
        if super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed) {
            crate::switcher_hud::hide();
        }
        if let Some((bundle, _, _)) = session
            .snapshot
            .iter()
            .find(|(_, _, p)| *p == session.cursor_pid)
        {
            promote_bundle_to_front(bundle);
            if let Ok(mut g) = SWITCHER_FRONT.lock() {
                *g = Some(bundle.clone());
            }
            if let Ok(mut g) = LAST_COMMIT.lock() {
                *g = Some((Instant::now(), bundle.clone()));
            }
            // Record the landed app as the current focus for the Ctrl→Cmd
            // remap. Its `frontmost_is_excluded` reads LAST_FOCUS_BUNDLE
            // first, and our own Cmd+Tab/Option+Tab AX activation doesn't
            // reliably post an NSWorkspace activation — so without this,
            // cycling from an excluded app (terminal/VSCode) to a normal one
            // left the remap suppressed until the user clicked the new app.
            if let Ok(mut g) = LAST_FOCUS_BUNDLE.lock() {
                *g = Some(bundle.clone());
            }
        }
        let cursor_pid = session.cursor_pid;
        // On commit (Cmd release), activate the landed app (with the HUD on this is
        // the ONLY activation of the whole hold; without it, a re-assert of the
        // last step) and, if it has no window (e.g. Notes/Calendar/Mail with their
        // window closed), reopen it so it surfaces — both gated to commit so apps
        // merely cycled *through* aren't un-minimized or popped open.
        activate_cycle_target(cursor_pid, true);
    }

    /// With the on-screen HUD, a Tab press only moves the HUD's highlight and the
    /// app is activated once, on release (`commit_cycle_session`) — the way native
    /// Cmd+Tab works. Activating every app passed through made the Mac switch apps
    /// and redraw on each press, so every step cost a large video frame and an AX
    /// round trip into that app. Without the HUD the per-step activation stays:
    /// it's the only feedback of where the cycle is.
    fn defer_activation_to_commit() -> bool {
        super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Holds the newest value put in it; a put replaces one not yet taken.
    /// The switcher's activation queue: only the app the user is on NOW is
    /// worth activating, so a press that comes in while an earlier activation
    /// is still running replaces any older one still waiting.
    struct LatestSlot<T> {
        value: std::sync::Mutex<Option<T>>,
        ready: std::sync::Condvar,
    }

    impl<T> LatestSlot<T> {
        const fn new() -> Self {
            Self {
                value: std::sync::Mutex::new(None),
                ready: std::sync::Condvar::new(),
            }
        }

        /// Store `v`, returning the value it replaced (if one was waiting).
        fn put(&self, v: T) -> Option<T> {
            let mut g = self.value.lock().unwrap_or_else(|e| e.into_inner());
            let replaced = g.replace(v);
            self.ready.notify_one();
            replaced
        }

        /// Block until a value is there, and take it.
        fn take(&self) -> T {
            let mut g = self.value.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(v) = g.take() {
                    return v;
                }
                g = self.ready.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// A switcher activation waiting for the activation thread.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct ActivationRequest {
        pid: libc::pid_t,
        landing: bool,
    }

    static ACTIVATION_REQUEST: LatestSlot<ActivationRequest> = LatestSlot::new();
    static ACTIVATION_THREAD: std::sync::Once = std::sync::Once::new();
    static ACTIVATION_THREAD_RUNNING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// A hotkey whose work is Accessibility calls into other apps, run on its
    /// own thread rather than here: the input handler runs on the thread that
    /// serves RDP (`main` polls the whole server with `block_on`), so a busy or
    /// hung app held up every session and every new connection for as long as
    /// its AX calls took (up to 1 s each since #401, and Cmd+` makes several).
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum AxAction {
        /// Cmd+` / Cmd+Shift+` (or Option with `--alt-backtick-switch`).
        CycleWindows { reverse: bool },
        /// Cmd+Space (or Option+Space with `--alt-space-spotlight`).
        Spotlight,
    }

    /// Presses waiting for the AX-action thread at most. Unlike the switcher's
    /// activation (only the newest matters), every press counts here: three
    /// quick Cmd+` presses step three windows, so they queue in order. More
    /// than this means the thread is stuck on an app; further presses are
    /// dropped and logged rather than piling up.
    const AX_ACTION_QUEUE: usize = 16;

    /// How long the input path waits for a queued hotkey to finish before it
    /// goes on. The old synchronous path raised the window (or clicked
    /// Spotlight open) before the next key was handled, so keys typed right
    /// after the hotkey went to the new window; waiting this long keeps that
    /// order in the usual case (a few ms), and a slow app costs the server
    /// thread at most this.
    const AX_ACTION_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

    /// A press that waited longer than this behind a slow app is dropped
    /// rather than run: the user has typed on, and opening Spotlight or raising
    /// a window seconds later would take focus from what they're doing.
    const AX_ACTION_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(1);

    /// A press on its way to the AX-action thread.
    #[derive(Debug)]
    struct QueuedAxAction {
        action: AxAction,
        queued: std::time::Instant,
        /// Signalled when the action has run, for the brief wait in
        /// [`queue_ax_action`].
        done: std::sync::mpsc::SyncSender<()>,
    }

    static AX_ACTIONS: std::sync::OnceLock<Option<std::sync::mpsc::SyncSender<QueuedAxAction>>> =
        std::sync::OnceLock::new();

    /// Whether a press that has waited `waited` should be dropped rather than
    /// run. Pure; unit-tested.
    fn ax_action_is_stale(waited: std::time::Duration) -> bool {
        waited > AX_ACTION_MAX_AGE
    }

    fn run_queued_ax_action(item: QueuedAxAction) {
        let waited = item.queued.elapsed();
        if ax_action_is_stale(waited) {
            warn!(
                action = ?item.action,
                waited_ms = waited.as_millis() as u64,
                "hotkey: dropped a press that waited too long behind a slow app"
            );
            return;
        }
        run_ax_action(item.action);
        // The waiter may have gone on already; never block on it.
        let _ = item.done.try_send(());
    }

    fn run_ax_action(action: AxAction) {
        match action {
            AxAction::CycleWindows { reverse } => {
                ax_cycle_windows_of_front(reverse);
            }
            AxAction::Spotlight => invoke_spotlight(),
        }
    }

    /// Run `action` on the AX-action thread, in order with earlier presses,
    /// and wait up to [`AX_ACTION_WAIT`] for it so the keys after it keep their
    /// order. Runs it here instead if that thread couldn't be started.
    fn queue_ax_action(action: AxAction) {
        let tx = AX_ACTIONS.get_or_init(|| {
            spawn_ordered_worker("macrdp-hotkey-ax", AX_ACTION_QUEUE, run_queued_ax_action)
        });
        let Some(tx) = tx else {
            run_ax_action(action);
            return;
        };
        let (done, finished) = std::sync::mpsc::sync_channel(1);
        let item = QueuedAxAction {
            action,
            queued: std::time::Instant::now(),
            done,
        };
        match tx.try_send(item) {
            Ok(()) => {
                if finished.recv_timeout(AX_ACTION_WAIT).is_err() {
                    debug!(
                        ?action,
                        "hotkey: still running after the wait (a slow app?); going on"
                    );
                }
            }
            Err(std::sync::mpsc::TrySendError::Full(item)) => warn!(
                dropped = ?item.action,
                "hotkey: the AX-action thread is still busy with earlier presses (an app not \
                 answering?); dropped this one"
            ),
            Err(std::sync::mpsc::TrySendError::Disconnected(item)) => run_ax_action(item.action),
        }
    }

    /// Start a thread named `name` that runs `run` on each value sent to the
    /// returned sender, one at a time and in order, each inside its own
    /// autorelease pool.
    /// A panic in `run` is logged and the thread goes on. `None` if the thread
    /// couldn't be started.
    fn spawn_ordered_worker<T: Send + std::fmt::Debug + 'static>(
        name: &str,
        capacity: usize,
        run: fn(T),
    ) -> Option<std::sync::mpsc::SyncSender<T>> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<T>(capacity);
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while let Ok(item) = rx.recv() {
                    let label = format!("{item:?}");
                    // The pool outside the unwind catch: a pool is only drained
                    // when its closure returns, so a panic inside it would
                    // leak what it holds.
                    let panicked = objc2::rc::autoreleasepool(|_| {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(item))).is_err()
                    });
                    if panicked {
                        tracing::error!(item = %label, "worker thread: the work panicked; skipped it");
                    }
                }
            });
        match spawned {
            Ok(_) => Some(tx),
            Err(e) => {
                warn!(error = %e, thread = name, "couldn't start a worker thread; running its work inline");
                None
            }
        }
    }

    /// Activate a switcher target on the activation thread, not here. Every AX
    /// call is a round trip into the target app, so an app that is busy (or
    /// hung) used to hold up the input path, and every key and mouse event
    /// behind it, until the call timed out. Requests are handled one at a time
    /// in order, and a newer one replaces any still waiting.
    fn activate_cycle_target(target_pid: libc::pid_t, landing: bool) {
        ACTIVATION_THREAD.call_once(|| {
            let spawned = std::thread::Builder::new()
                .name("macrdp-switcher-activate".into())
                .spawn(|| loop {
                    let req = ACTIVATION_REQUEST.take();
                    // A panic here would end the thread while
                    // ACTIVATION_THREAD_RUNNING stays true, and the switcher
                    // would never activate an app again. Log it and go on.
                    let run =
                        std::panic::AssertUnwindSafe(|| run_cycle_activation(req.pid, req.landing));
                    if std::panic::catch_unwind(run).is_err() {
                        tracing::error!(
                            pid = req.pid,
                            "app switcher: activating the app panicked; skipped it"
                        );
                    }
                });
            match spawned {
                Ok(_) => {
                    ACTIVATION_THREAD_RUNNING.store(true, std::sync::atomic::Ordering::Release)
                }
                Err(e) => warn!(
                    error = %e,
                    "app switcher: couldn't start the activation thread; activating inline"
                ),
            }
        });
        if !ACTIVATION_THREAD_RUNNING.load(std::sync::atomic::Ordering::Acquire) {
            run_cycle_activation(target_pid, landing);
            return;
        }
        if let Some(old) = ACTIVATION_REQUEST.put(ActivationRequest {
            pid: target_pid,
            landing,
        }) {
            debug!(
                skipped_pid = old.pid,
                pid = target_pid,
                "app switcher: a newer selection replaced an activation still waiting"
            );
        }
    }

    /// AX-activate a switcher target and keep the front-app bookkeeping that
    /// `effective_front_pid` relies on. `landing` = this is the app the user
    /// released on (reopen it if windowless, always un-minimize it).
    fn run_cycle_activation(target_pid: libc::pid_t, landing: bool) {
        // Capture workspace's current value the first time we're about to make it
        // go stale. After an AX activation, `frontmostApplication()` keeps
        // returning whatever it returns *right now*, and that's the value
        // `effective_front_pid` needs to recognize as lying. Only set if currently
        // None — within a hold the first activation already captured it.
        // SAFETY: NSWorkspace's frontmost query is documented thread-safe.
        let workspace_front_pid = unsafe {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|a| a.processIdentifier())
                .unwrap_or(0)
        };
        {
            let mut lie = WORKSPACE_LIE_FRONT
                .lock()
                .expect("workspace lie front mutex poisoned");
            if lie.is_none() {
                *lie = Some(workspace_front_pid);
            }
        }
        // Per cycle step: un-minimize only with --unminimize-on-switch, and do
        // NOT reopen windowless apps (commit-only, so apps cycled *through* don't
        // pop windows).
        let ax_err = ax_make_frontmost(
            target_pid,
            super::UNMINIMIZE_ON_SWITCH.load(std::sync::atomic::Ordering::Relaxed),
            landing,
        );
        if ax_err == AX_ERROR_SUCCESS {
            *LAST_AX_ACTIVATED_PID
                .lock()
                .expect("last AX activated pid mutex poisoned") = Some(target_pid);
            // Deliberately NOT promoted to MRU here: like native macOS, only the
            // app you LAND on (Cmd release → commit_cycle_session) becomes
            // most-recent. Promoting every step made a quick Alt+Tab after cycling
            // through A→B→C jump to B instead of the previously focused app.
            debug!(pid = target_pid, landing, "cycle_apps: AX activation ok");
        } else {
            warn!(
                pid = target_pid,
                landing,
                ax_err,
                "cycle_apps: AX activation failed — skipping (no relaunch fallback)"
            );
        }
    }

    /// Next cursor index in a switcher snapshot of `n` entries, given the
    /// cursor's current index (None when the cursor app isn't in the snapshot:
    /// land on the first entry going forward, the last going back).
    fn cycle_next_index(n: usize, cursor_idx: Option<usize>, reverse: bool) -> usize {
        debug_assert!(n > 0);
        match cursor_idx {
            Some(i) if reverse => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None if reverse => n - 1,
            None => 0,
        }
    }

    /// Whether `pid` is still a live process. `kill(pid, 0)` is authoritative:
    /// 0 if alive, ESRCH if gone; EPERM means it exists but isn't ours to signal.
    fn pid_alive(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks for existence; nothing is delivered.
        pid > 0 && unsafe { libc::kill(pid, 0) == 0 || *libc::__error() != libc::ESRCH }
    }

    /// A Tab press while the switcher is already up (its modifier held since the
    /// session started). The snapshot is frozen for the whole hold, so the full
    /// process scan of a fresh session (`proc_listallpids` plus a
    /// NSRunningApplication lookup and liveness check per process, several hundred
    /// on a typical Mac) bought nothing here; only the snapshot's own few pids are
    /// checked for having quit. Returns false when there is no session to continue,
    /// and the caller does the full path.
    fn continue_cycle_session(reverse: bool) -> bool {
        let current_release_gen = CMD_RELEASE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
        let now = Instant::now();
        let step = {
            let Ok(mut guard) = CYCLE_SESSION.lock() else {
                return false;
            };
            let Some(s) = guard.as_mut() else {
                return false;
            };
            if s.cmd_release_gen != current_release_gen
                || now.duration_since(s.last_press_at) >= CYCLE_RESUME_GRACE
            {
                return false;
            }
            let before = s.snapshot.len();
            s.snapshot.retain(|(_, _, p)| pid_alive(*p));
            let shrunk = s.snapshot.len() != before;
            if s.snapshot.is_empty() {
                *guard = None;
                None
            } else {
                let n = s.snapshot.len();
                let cursor_idx = s.snapshot.iter().position(|(_, _, p)| *p == s.cursor_pid);
                let next_idx = cycle_next_index(n, cursor_idx, reverse);
                let (bundle, _, pid) = s.snapshot[next_idx].clone();
                s.cursor_pid = pid;
                s.last_press_at = now;
                // An app that quit mid-hold shifts the HUD's indices, so resend
                // the whole list rather than an ADVANCE.
                let apps: Option<Vec<(i32, String)>> = shrunk.then(|| {
                    s.snapshot
                        .iter()
                        .map(|(_, name, pid)| (*pid, name.clone()))
                        .collect()
                });
                Some((bundle, pid, next_idx, apps))
            }
        };
        let hud = super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed);
        let Some((bundle, pid, next_idx, apps)) = step else {
            if hud {
                crate::switcher_hud::hide();
            }
            debug!("cycle_apps: every app in the switcher has quit");
            return true;
        };
        if hud {
            match apps {
                Some(apps) => crate::switcher_hud::show(apps, next_idx),
                None => crate::switcher_hud::advance(next_idx),
            }
        }
        // Pin the per-bundle MRU pid to the selected instance, so if the user
        // cycles away and back the dedup keeps the same instance.
        if bundle != "<no-bundle-id>" {
            if let Ok(mut g) = mru_map().lock() {
                g.insert(bundle.clone(), pid);
            }
        }
        debug!(reverse, next_idx, target = %bundle, pid, "cycle_apps: continuing the hold");
        if !defer_activation_to_commit() {
            activate_cycle_target(pid, false);
        }
        true
    }

    /// Cycle to the next (or previous) regular-policy running app and
    /// activate it. Replaces Cmd+Tab / Cmd+Shift+Tab, which WindowServer
    /// won't fire for CGEvent-posted keystrokes.
    fn cycle_apps(reverse: bool) {
        if continue_cycle_session(reverse) {
            return;
        }
        // SAFETY: NSWorkspace / NSRunningApplication are documented thread-
        // safe for these read-only queries.
        unsafe {
            let workspace = NSWorkspace::sharedWorkspace();
            // `NSWorkspace.frontmostApplication` is the live-queryable
            // replacement for `isActive` checks on cached snapshots: it
            // walks the active app fresh each call. We compare by PID
            // since NSRunningApplication instances don't share identity
            // across queries.
            let workspace_front_pid = workspace
                .frontmostApplication()
                .map(|a| a.processIdentifier())
                .unwrap_or(0);
            // Pass 1: gather every running app's metadata.
            //
            // We deliberately AVOID `NSWorkspace.runningApplications()`
            // here: its result is a cache refreshed via Cocoa
            // notifications that require a main-thread runloop, and
            // tokio owns our main thread. Apps launched after macrdp
            // starts never appear in that cache. Instead we read the
            // kernel proc table directly via `proc_listallpids` and
            // ask NSRunningApplication for each PID — that path does
            // a fresh per-call lookup and sees newly-launched apps
            // immediately.
            struct AppMeta {
                bundle: String,
                name: String,
                pid: libc::pid_t,
                policy: NSApplicationActivationPolicy,
                terminated: bool,
            }
            let pids = list_all_pids();
            let mut metas: Vec<AppMeta> = Vec::with_capacity(pids.len());
            for pid in pids {
                let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                else {
                    continue;
                };
                // `isTerminated` lags the kernel by a few hundred ms
                // when an app quits — long enough for the first Cmd+Tab
                // after a close to still see the dead instance in the
                // candidate list (and, via MRU, potentially target it).
                // `kill(pid, 0)` is authoritative: returns 0 if the
                // process is alive, -1/ESRCH if it isn't. EPERM means
                // it exists but is not ours to signal — still alive.
                let kernel_dead =
                    pid <= 0 || (libc::kill(pid, 0) == -1 && *libc::__error() == libc::ESRCH);
                metas.push(AppMeta {
                    bundle: app
                        .bundleIdentifier()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "<no-bundle-id>".to_string()),
                    name: app
                        .localizedName()
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    pid,
                    policy: app.activationPolicy(),
                    terminated: app.isTerminated() || kernel_dead,
                });
            }
            let all_count = metas.len();

            // Reconcile workspace's notion of "front" against what we
            // last AX-activated. Workspace lies (returns the pre-AX
            // app) after we've activated something, so trusting it
            // blindly would re-promote the stale value to MRU front on
            // every session start and undo the previous commit. Using
            // the reconciled `front_pid` from here on means MRU
            // tracking actually survives a Cmd+Tab → release → Cmd+Tab
            // cycle.
            let reconciled_front_pid = effective_front_pid(workspace_front_pid, |p| {
                metas.iter().any(|m| m.pid == p && !m.terminated)
            });
            // Prefer the switcher's own last-wins focus cell (commits + poller
            // + activation observer + click hit-test): it tracks a click/Dock
            // switch that the reconciliation above misses in headless setups.
            // Only consulted at a FRESH session start — mid-hold, `front_pid`
            // only feeds MRU-map pinning and the snapshot is frozen anyway.
            let front_pid = SWITCHER_FRONT
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .and_then(|bundle| {
                    let live = |p: libc::pid_t| {
                        metas.iter().any(|m| {
                            m.pid == p
                                && !m.terminated
                                && m.policy == NSApplicationActivationPolicy::Regular
                                && m.bundle == bundle
                        })
                    };
                    if live(reconciled_front_pid) {
                        return Some(reconciled_front_pid);
                    }
                    let pinned = mru_map().lock().ok().and_then(|g| g.get(&bundle).copied());
                    if let Some(p) = pinned.filter(|p| live(*p)) {
                        return Some(p);
                    }
                    metas.iter().find(|m| live(m.pid)).map(|m| m.pid)
                })
                .unwrap_or(reconciled_front_pid);

            // Refresh MRU. Whichever bundle is currently frontmost is the
            // one the user just left (or was working in if this is their
            // first Cmd+Tab) — that's the instance Cmd+Tab back should
            // land on later.
            {
                let mru = mru_map();
                let mut guard = mru.lock().expect("MRU mutex poisoned");
                if let Some(m) = metas.iter().find(|m| m.pid == front_pid) {
                    if m.bundle != "<no-bundle-id>" {
                        guard.insert(m.bundle.clone(), m.pid);
                    }
                }
                // Drop stale entries pointing at quit / terminated PIDs.
                guard.retain(|_, pid| metas.iter().any(|m| m.pid == *pid && !m.terminated));
            }
            let mru_snapshot: std::collections::HashMap<String, libc::pid_t> = {
                let mru = mru_map();
                mru.lock().expect("MRU mutex poisoned").clone()
            };

            // Pass 2: dedup by bundle, preferring the MRU instance. Apps
            // without a bundle ID pass through individually (rare for
            // regular-policy apps).
            let mut regular: Vec<(String, String, libc::pid_t)> = Vec::new();
            let mut by_bundle: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut dup_pids: HashSet<libc::pid_t> = HashSet::new();
            for m in &metas {
                if m.policy != NSApplicationActivationPolicy::Regular || m.terminated {
                    continue;
                }
                if m.bundle == "<no-bundle-id>" {
                    regular.push((m.bundle.clone(), m.name.clone(), m.pid));
                    continue;
                }
                match by_bundle.get(&m.bundle).copied() {
                    None => {
                        by_bundle.insert(m.bundle.clone(), regular.len());
                        regular.push((m.bundle.clone(), m.name.clone(), m.pid));
                    }
                    Some(existing_idx) => {
                        // Two instances of the same bundle. Replace the
                        // kept entry only if the new candidate is the
                        // bundle's MRU pid; otherwise keep what we have.
                        if mru_snapshot.get(&m.bundle) == Some(&m.pid) {
                            dup_pids.insert(regular[existing_idx].2);
                            regular[existing_idx] = (m.bundle.clone(), m.name.clone(), m.pid);
                        } else {
                            dup_pids.insert(m.pid);
                        }
                    }
                }
            }

            // Build the human-readable dump after dedup so DUP tags reflect
            // actual decisions.
            let all_summary: Vec<String> = metas
                .iter()
                .map(|m| {
                    let mut tags = String::new();
                    if m.pid == front_pid {
                        tags.push_str(", FRONT");
                    }
                    if m.terminated {
                        tags.push_str(", TERMINATED");
                    }
                    if dup_pids.contains(&m.pid) {
                        tags.push_str(", DUP");
                    }
                    if mru_snapshot.get(&m.bundle) == Some(&m.pid) {
                        tags.push_str(", MRU");
                    }
                    format!(
                        "{bundle} (name={name:?}, policy={policy:?}, pid={pid}{tags})",
                        bundle = m.bundle,
                        name = m.name,
                        policy = m.policy.0,
                        pid = m.pid,
                    )
                })
                .collect();
            debug!(
                count = all_count,
                regular_count = regular.len(),
                front_pid,
                workspace_front_pid,
                "cycle_apps: full app list:\n  {}",
                all_summary.join("\n  ")
            );
            if regular.is_empty() {
                warn!("cycle_apps: no regular apps running");
                return;
            }

            // Decide: continue an existing held-Cmd session, or start
            // a fresh one. A fresh session rebuilds the snapshot in
            // MRU order (most recently used first) so press #1 lands
            // on the previous-MRU app, press #2 on the one before
            // that, etc. — matching native macOS Cmd+Tab. A continued
            // session reuses the frozen snapshot so successive
            // presses walk further back without the list reshuffling
            // under us (each AX activation would otherwise promote
            // the new target and ping-pong the cursor).
            let now = Instant::now();
            let current_release_gen =
                CMD_RELEASE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
            let mut session_guard = CYCLE_SESSION.lock().expect("cycle session mutex poisoned");
            // Continue if the session's stored release-generation
            // matches *and* the session is younger than the safety
            // bound. Generation matching is the real authority —
            // it's true iff Cmd has been held continuously since
            // session start. The grace check only kicks in to
            // recover from a missed Cmd-release event (RDP focus
            // loss eating the keyup).
            let continuing = session_guard.as_ref().is_some_and(|s| {
                s.cmd_release_gen == current_release_gen
                    && now.duration_since(s.last_press_at) < CYCLE_RESUME_GRACE
            });
            if !continuing && session_guard.is_some() {
                // Either Cmd was released between presses (generation
                // bumped) or the safety bound elapsed. Treat
                // any pending cursor as the user's last actual
                // selection and commit it to MRU before starting over.
                if let Some(stale) = session_guard.take() {
                    if let Some((bundle, _, _)) = stale
                        .snapshot
                        .iter()
                        .find(|(_, _, p)| *p == stale.cursor_pid)
                    {
                        promote_bundle_to_front(bundle);
                    }
                }
            }

            // Build (or reuse) the snapshot. The session origin (the
            // front-at-start app) IS included so the cycle has the
            // full set of regular apps. Native macOS Cmd+Tab cycles
            // through all apps including back to the starting one —
            // mirroring that gives users a familiar "I can reach all
            // N of my apps in one Cmd hold" experience. Each press
            // visibly switches to a different app (since we re-issue
            // AX activation every step), so even the wrap-back-to-
            // origin shows on screen.
            let (snapshot, cursor_pid_in): (Vec<(String, String, libc::pid_t)>, libc::pid_t) =
                if continuing {
                    let s = session_guard.as_mut().unwrap();
                    // Drop snapshot entries whose pid is no longer a
                    // running regular-policy app (quit mid-cycle).
                    let live: HashSet<libc::pid_t> = regular.iter().map(|(_, _, p)| *p).collect();
                    s.snapshot.retain(|(_, _, p)| live.contains(p));
                    let cursor = s.cursor_pid;
                    (s.snapshot.clone(), cursor)
                } else {
                    // Fresh session. Ingest any new bundles into
                    // mru_bundles (append at the end — least-recently
                    // used by default), then bump the live frontmost
                    // bundle to the front so it becomes the cycle
                    // origin even if NSWorkspace's frontmost tracker
                    // is stale relative to our last AX activation.
                    {
                        let mru = mru_bundles();
                        let mut guard = mru.lock().expect("MRU bundles mutex poisoned");
                        for (bundle, _, _) in &regular {
                            if bundle != "<no-bundle-id>" && !guard.iter().any(|b| b == bundle) {
                                guard.push(bundle.clone());
                            }
                        }
                    }
                    if let Some(m) = metas.iter().find(|m| m.pid == front_pid) {
                        promote_bundle_to_front(&m.bundle);
                    }
                    // Sort regular[] by MRU position. `<no-bundle-id>`
                    // entries (rare for regular-policy apps) sort to
                    // the end. Front_pid is at MRU[0] post-promote, so
                    // it lands at index 0 of the snapshot — the cursor
                    // starts there and the first Tab press advances
                    // to index 1 = previous-MRU app.
                    let mru_order: Vec<String> = mru_bundles()
                        .lock()
                        .expect("MRU bundles mutex poisoned")
                        .clone();
                    let mut ordered = regular.clone();
                    ordered.sort_by_key(|(bundle, _, _)| {
                        mru_order
                            .iter()
                            .position(|b| b == bundle)
                            .unwrap_or(usize::MAX)
                    });
                    (ordered, front_pid)
                };

            if snapshot.is_empty() {
                *session_guard = None;
                if super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed) {
                    crate::switcher_hud::hide();
                }
                debug!("cycle_apps: nothing to cycle to (no regular apps)");
                return;
            }

            let n = snapshot.len();
            // Locate cursor in the snapshot and advance ±1 with wrap.
            // If the cursor pid isn't in the snapshot (e.g., front_pid
            // was a non-regular app like Spotlight that doesn't appear
            // in `regular`), land on the most-recent MRU entry as the
            // best-effort starting point.
            let next_idx = cycle_next_index(
                n,
                snapshot.iter().position(|(_, _, p)| *p == cursor_pid_in),
                reverse,
            );
            let (target_bundle, target_name, target_pid) = snapshot[next_idx].clone();

            // Save updated session so the next intra-hold press
            // advances from where we are now. Snapshot stays frozen —
            // do NOT promote target to MRU front here; that happens
            // at session commit (Cmd release / grace expiry).
            *session_guard = Some(CycleSession {
                snapshot: snapshot.clone(),
                cursor_pid: target_pid,
                last_press_at: now,
                cmd_release_gen: current_release_gen,
            });
            drop(session_guard);

            // Drive the optional on-screen HUD (best-effort; --app-switcher-hud).
            // SHOW on a fresh session (full app list), ADVANCE within a hold.
            if super::APP_SWITCHER_HUD.load(std::sync::atomic::Ordering::Relaxed) {
                if continuing {
                    crate::switcher_hud::advance(next_idx);
                } else {
                    let apps: Vec<(i32, String)> = snapshot
                        .iter()
                        .map(|(_, name, pid)| (*pid, name.clone()))
                        .collect();
                    crate::switcher_hud::show(apps, next_idx);
                }
            }

            // Pin the per-bundle MRU pid to the instance we're
            // activating, so if the user cycles away and back the
            // dedup keeps the same instance.
            if target_bundle != "<no-bundle-id>" {
                mru_map()
                    .lock()
                    .expect("MRU mutex poisoned")
                    .insert(target_bundle.clone(), target_pid);
            }
            // Dump the snapshot order (the actual cycle order, with
            // session-origin excluded) and the underlying global MRU
            // list, so a confusing cycle decision is debuggable from
            // the log alone without re-deriving state.
            let snapshot_order: Vec<String> = snapshot
                .iter()
                .map(|(b, _, p)| format!("{b}#{p}"))
                .collect();
            let mru_order: Vec<String> = mru_bundles()
                .lock()
                .expect("MRU bundles mutex poisoned")
                .clone();
            debug!(
                reverse,
                continuing,
                cursor_pid_in,
                next_idx,
                snapshot_len = n,
                effective_front_pid = front_pid,
                workspace_front_pid,
                target = %target_bundle,
                name = %target_name,
                pid = target_pid,
                snapshot_order = ?snapshot_order,
                mru_bundles = ?mru_order,
                "cycle_apps activating"
            );
            // Three activation paths exist on modern macOS:
            //   - NSRunningApplication.activateWithOptions: silently no-ops
            //     when the caller isn't already the front app (macOS 14+
            //     front-app-only enforcement).
            //   - osascript `tell application "X" to activate`: Apple
            //     Event, gated by TCC Automation. Unsigned macrdp running
            //     headless never gets the first-run grant prompt and the
            //     command silently fails.
            //   - `/usr/bin/open -b <bundle-id>`: LaunchServices route.
            //     The target's self-activate hits the same front-app-only
            //     gate, so it doesn't activate — BUT it does *launch* the
            //     bundle if no process is running, which gets in our way:
            //     when the user has just quit an app, falling through here
            //     re-launches it instead of skipping. Removed.
            //
            // Accessibility API is the one that works. macrdp already
            // holds the Accessibility TCC grant (required for CGEventPost
            // to take effect at all); AX permission lets us set
            // kAXFrontmostAttribute on a target app's AXUIElement, which
            // is the same gesture the Dock uses internally. No
            // front-app-only block, and — critically — doesn't relaunch
            // dead processes.
            // With the HUD on, this press only moved the highlight; the landed
            // app is activated once, on release (`commit_cycle_session`).
            if !defer_activation_to_commit() {
                activate_cycle_target(target_pid, false);
            }
        }
    }

    const AX_ERROR_SUCCESS: i32 = 0;
    /// kAXErrorCannotComplete: among other things, the target app didn't
    /// answer within the messaging timeout.
    const AX_ERROR_CANNOT_COMPLETE: i32 = -25204;
    /// How long one AX call made by the app switcher waits for the target app
    /// (macOS's default is 6 s). An app that takes longer is busy or hung, and
    /// waiting longer only delays the next switch.
    const SWITCHER_AX_TIMEOUT_SECS: f32 = 0.25;
    const AX_ERROR_ILLEGAL_ARGUMENT: i32 = -25201; // close enough — only used for null guard

    // Shared AX FFI surface used by the activation/window-cycling
    // helpers below. macrdp already holds the Accessibility TCC grant
    // (CGEventPost wouldn't work without it), so these calls don't
    // trip a permission gate. All return `AXError`:
    //   0       = kAXErrorSuccess
    //   -25201  = kAXErrorAPIDisabled (AX permission missing)
    //   -25204  = kAXErrorAttributeUnsupported (target has no AX
    //             attribute — e.g., a freshly-launched app whose main
    //             run loop hasn't installed AX yet)
    //   -25205  = kAXErrorNotImplemented
    //   -25211  = kAXErrorIllegalArgument (bad PID / null pointer)
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXUIElementCreateApplication(pid: libc::pid_t) -> *mut std::ffi::c_void;
        fn AXUIElementCreateSystemWide() -> *mut std::ffi::c_void;
        fn AXUIElementSetMessagingTimeout(
            element: *mut std::ffi::c_void,
            timeout_in_seconds: f32,
        ) -> i32;
        fn AXUIElementGetPid(element: *mut std::ffi::c_void, pid: *mut libc::pid_t) -> i32;
        fn AXUIElementCopyElementAtPosition(
            application: *mut std::ffi::c_void,
            x: f32,
            y: f32,
            element: *mut *mut std::ffi::c_void,
        ) -> i32;
        fn AXUIElementSetAttributeValue(
            element: *mut std::ffi::c_void,
            attribute: core_foundation::base::CFTypeRef,
            value: core_foundation::base::CFTypeRef,
        ) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: *mut std::ffi::c_void,
            attribute: core_foundation::base::CFTypeRef,
            value: *mut core_foundation::base::CFTypeRef,
        ) -> i32;
        fn AXUIElementPerformAction(
            element: *mut std::ffi::c_void,
            action: core_foundation::base::CFTypeRef,
        ) -> i32;
        fn AXValueGetValue(
            value: core_foundation::base::CFTypeRef,
            the_type: u32,
            value_ptr: *mut std::ffi::c_void,
        ) -> u8;
        fn AXValueCreate(
            the_type: u32,
            value_ptr: *const std::ffi::c_void,
        ) -> core_foundation::base::CFTypeRef;
        fn CFRelease(cf: *const std::ffi::c_void);
        fn CFRetain(cf: *const std::ffi::c_void) -> *const std::ffi::c_void;
        fn CFEqual(a: *const std::ffi::c_void, b: *const std::ffi::c_void) -> u8;
        fn CFBooleanGetValue(boolean: core_foundation::base::CFTypeRef) -> u8;
        fn CFArrayGetCount(arr: *const std::ffi::c_void) -> isize;
        fn CFArrayGetValueAtIndex(
            arr: *const std::ffi::c_void,
            idx: isize,
        ) -> *const std::ffi::c_void;
    }

    /// How long any other Accessibility call in macrdp waits for its target
    /// app (macOS's default is 6 s). Many of them (Cmd+`, Cmd+Space, the
    /// Ctrl→Cmd remap's front-app check, the switcher's front-app lookup) run
    /// on the thread that serves RDP, so a hung app held up every session and
    /// every new connection for 6 s per call. The switcher's activation sets
    /// its own shorter limit on its elements, which wins over this one.
    const AX_GLOBAL_TIMEOUT_SECS: f32 = 1.0;

    /// Applies [`AX_GLOBAL_TIMEOUT_SECS`] to every Accessibility call this
    /// process makes. Call once at startup.
    pub(super) fn bound_ax_calls() {
        // SAFETY: AXUIElementCreateSystemWide returns a new reference (or
        // null), and setting the timeout on the system-wide element is the
        // documented way to set it for all elements. The element is kept for
        // the process's lifetime rather than released, so nothing can tie the
        // setting to its lifetime.
        let err = unsafe {
            let system = AXUIElementCreateSystemWide();
            if system.is_null() {
                warn!("couldn't bound Accessibility calls: no system-wide element");
                return;
            }
            AXUIElementSetMessagingTimeout(system, AX_GLOBAL_TIMEOUT_SECS)
        };
        if err != AX_ERROR_SUCCESS {
            warn!(err, "couldn't bound Accessibility calls");
        }
    }

    /// Gather "stranded" windows — ones sitting mostly off the display the RDP
    /// client sees — back onto that display. Under `--capture-primary` (and the
    /// other headless modes) a window opened on the physical panel keeps its old
    /// global coordinates, which fall outside the virtual display's region, so
    /// it's invisible/unclickable over RDP. Triggered on demand by Ctrl+Option+G,
    /// this moves every such window's top-left just inside the target display.
    /// A window is left untouched only if at least **half its area** is already on
    /// the target, so a window the user positioned on the virtual display is never
    /// disturbed, while one straddling the vd/physical boundary (mostly on the
    /// blanked panel, poking a sliver onto the vd) is still swept rather than left
    /// half-cut. Only *regular* (Dock) GUI apps are considered, so menu-extras /
    /// system panels are never yanked around. Best-effort AX — macrdp already holds
    /// the Accessibility grant (for `CGEventPost`), so no extra permission/prompt.
    /// Returns how many windows were moved. Triggered on demand by the
    /// Ctrl+Option+G hotkey (see `try_symbolic_hotkey`).
    pub(crate) fn gather_windows_onto_display(display_id: u32) -> usize {
        // CFRelease + CGPoint are already in scope (the mod-level extern block /
        // `use` above); importing them here would shadow.
        use core_foundation::base::{CFTypeRef, TCFType};
        use core_foundation::string::CFString;
        use std::ffi::c_void;
        use std::ptr;

        // AXValue type tags (AXValue.h): CGPoint = 1, CGSize = 2.
        const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
        const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

        // Target rect in global top-left-origin coords (the display's live bounds).
        let b = CGDisplay::new(display_id).bounds();
        let (tx, ty, tw, th) = (b.origin.x, b.origin.y, b.size.width, b.size.height);
        if tw <= 0.0 || th <= 0.0 {
            return 0;
        }
        // Land stranded windows a little inside the top-left so the title bar is
        // grabbable.
        let (nx, ny) = (tx + 40.0, ty + 40.0);

        // Read an AXValue-typed attribute (AXPosition/AXSize) as a coordinate pair.
        let read_pair = |win: *const c_void, attr: &CFString, tag: u32| -> Option<(f64, f64)> {
            unsafe {
                let mut v: CFTypeRef = ptr::null();
                if AXUIElementCopyAttributeValue(
                    win as *mut c_void,
                    attr.as_concrete_TypeRef().cast(),
                    &mut v,
                ) != AX_ERROR_SUCCESS
                    || v.is_null()
                {
                    return None;
                }
                let mut pair = [0f64; 2];
                let ok = AXValueGetValue(v, tag, pair.as_mut_ptr().cast());
                CFRelease(v.cast());
                (ok != 0).then_some((pair[0], pair[1]))
            }
        };

        let pos_attr = CFString::from_static_string("AXPosition");
        let size_attr = CFString::from_static_string("AXSize");
        let windows_attr = CFString::from_static_string("AXWindows");

        let mut moved = 0usize;
        for pid in list_all_pids() {
            // Only regular (Dock) GUI apps — skip agents/daemons/accessory apps.
            let is_regular = unsafe {
                NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                    .map(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
                    .unwrap_or(false)
            };
            if !is_regular {
                continue;
            }
            unsafe {
                let app = AXUIElementCreateApplication(pid);
                if app.is_null() {
                    continue;
                }
                let mut arr: CFTypeRef = ptr::null();
                if AXUIElementCopyAttributeValue(
                    app,
                    windows_attr.as_concrete_TypeRef().cast(),
                    &mut arr,
                ) == AX_ERROR_SUCCESS
                    && !arr.is_null()
                {
                    let n = CFArrayGetCount(arr.cast());
                    for i in 0..n {
                        // Array elements are borrowed (not retained).
                        let win = CFArrayGetValueAtIndex(arr.cast(), i);
                        if win.is_null() {
                            continue;
                        }
                        let Some((px, py)) = read_pair(win, &pos_attr, K_AX_VALUE_CGPOINT_TYPE)
                        else {
                            continue;
                        };
                        // Default a missing size to a point, so a window still
                        // counts as stranded by its origin alone.
                        let (sw, sh) = read_pair(win, &size_attr, K_AX_VALUE_CGSIZE_TYPE)
                            .unwrap_or((1.0, 1.0));
                        // How much of the window lies on the target display?
                        // Skip a window only if at least HALF its area is already
                        // there — so a window straddling the vd/physical boundary
                        // (mostly on the blanked panel, poking a sliver onto the vd)
                        // is still swept, instead of being left half-cut. A window
                        // fully off the target overlaps by 0 and is always moved; a
                        // window fully on it overlaps 100% and is always left.
                        let ix = (px + sw).min(tx + tw) - px.max(tx);
                        let iy = (py + sh).min(ty + th) - py.max(ty);
                        let on_target = ix.max(0.0) * iy.max(0.0);
                        let win_area = (sw * sh).max(1.0);
                        if on_target >= win_area * 0.5 {
                            // Mostly (or fully) visible on the target — leave it be.
                            continue;
                        }
                        // Stranded (or mostly off) — move its top-left onto the target.
                        let np = CGPoint::new(nx, ny);
                        let val =
                            AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&np as *const CGPoint).cast());
                        if !val.is_null() {
                            if AXUIElementSetAttributeValue(
                                win as *mut c_void,
                                pos_attr.as_concrete_TypeRef().cast(),
                                val,
                            ) == AX_ERROR_SUCCESS
                            {
                                moved += 1;
                            }
                            CFRelease(val.cast());
                        }
                    }
                    CFRelease(arr.cast());
                }
                CFRelease(app.cast());
            }
        }
        moved
    }

    /// Activate the target app via AX (kAXFrontmost) AND explicitly
    /// raise its focused window. The two-step gesture matters for apps
    /// with multiple windows in one process (the canonical case is two
    /// VSCode projects opened via File→New Window — same pid, two
    /// windows): setting kAXFrontmost activates the *process*, but
    /// macOS picks which window pops up, and it doesn't always pick
    /// the one the user was last working in. Following up with an
    /// AXRaise on `AXFocusedWindow` pins the result to the window AX
    /// tracks as focused — i.e. the one the user actually touched
    /// last. Without this the user perceives the cycle as "switching
    /// between two VSCodes" because the cycle keeps activating the
    /// same app but a different window pops up each time.
    /// Re-assert a just-un-minimized app to the front after its genie animation
    /// finishes (~0.4 s). Setting AXMain/AXRaise synchronously right after
    /// AXMinimized=false races the animation and can leave the window behind
    /// others; a delayed second raise lands reliably. Runs on a detached thread so
    /// it never blocks the input path; by then the window is no longer minimized,
    /// so the re-call takes the normal raise+AXMain path. Only scheduled when we
    /// actually un-minimized something, so it won't yank focus otherwise.
    fn schedule_refront(pid: libc::pid_t) {
        std::thread::Builder::new()
            .name("macrdp-refront".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(420));
                ax_make_frontmost(pid, false, false);
            })
            .ok();
    }

    fn ax_make_frontmost(pid: libc::pid_t, unminimize: bool, reopen_if_windowless: bool) -> i32 {
        use core_foundation::base::{CFTypeRef, TCFType};
        use core_foundation::boolean::CFBoolean;
        use core_foundation::string::CFString;
        use std::ffi::c_void;
        use std::ptr;

        let app_ref = unsafe { AXUIElementCreateApplication(pid) };
        if app_ref.is_null() {
            return AX_ERROR_ILLEGAL_ARGUMENT;
        }
        // A timeout set on an element covers only calls made on that element,
        // so each window element below gets its own.
        unsafe { AXUIElementSetMessagingTimeout(app_ref, SWITCHER_AX_TIMEOUT_SECS) };

        // Native Cmd+Tab unhides a hidden (Cmd+H) app when you switch to it.
        // AXFrontmost activates the process/menu bar but does NOT surface a
        // window of a hidden app, so it'd appear to "not come forward." Unhide
        // first; no-op when not hidden. Also grab the bundle id for the
        // windowless-reopen fallback below.
        let mut bundle_id: Option<String> = None;
        unsafe {
            if let Some(running) =
                NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            {
                if running.isHidden() {
                    running.unhide();
                }
                bundle_id = running.bundleIdentifier().map(|s| s.to_string());
            }
        }

        let frontmost_attr = CFString::from_static_string("AXFrontmost");
        let true_val = CFBoolean::true_value();
        let frontmost_started = Instant::now();
        let frontmost_err = unsafe {
            AXUIElementSetAttributeValue(
                app_ref,
                frontmost_attr.as_concrete_TypeRef().cast(),
                true_val.as_CFTypeRef() as CFTypeRef,
            )
        };
        // Only a failure that took (nearly) the whole timeout is the app not
        // answering; kAXErrorCannotComplete can also come back at once for other
        // reasons, which shouldn't skip the window handling below.
        let timed_out = frontmost_err == AX_ERROR_CANNOT_COMPLETE
            && frontmost_started.elapsed().as_secs_f32() >= SWITCHER_AX_TIMEOUT_SECS * 0.8;
        if timed_out {
            // The app didn't answer in time: it's busy or hung. The request was
            // delivered, so it may still come forward once it catches up, but
            // every window call below would wait out the timeout too, and a
            // reopen would only queue more work for it, so stop here.
            warn!(
                pid,
                timeout_ms = (SWITCHER_AX_TIMEOUT_SECS * 1000.0) as u32,
                "app switcher: the app didn't answer in time; skipped raising its window"
            );
            unsafe { CFRelease(app_ref as *const c_void) };
            return frontmost_err;
        }

        // Raise + main a window of the app. `kAXFrontmost` activates the
        // *process* (menu bar), but a window only surfaces if we raise one —
        // and `AXFocusedWindow` is **null for an app the user hasn't interacted
        // with on this Space** (the common case right after `--detach-primary`
        // evacuates everyone onto the virtual display). When that happens,
        // `kAXFrontmost` succeeds but nothing visibly comes forward, so the
        // cycle appears to "only switch between the 2 recently-touched apps"
        // until a real mouse click populates each app's focused window.
        //
        // Fix: fall back AXFocusedWindow -> AXMainWindow -> AXWindows[0], then
        // both AXRaise it AND set AXMain=true. AXMain is what actually moves
        // window stacking for apps where AXRaise alone is a no-op (Electron —
        // VSCode/Slack/etc.). All best-effort: the caller only cares that the
        // process was activated.
        // Restore a minimized window before raising — AXRaise does NOT
        // de-miniaturize, so without this, landing on an all-minimized app shows
        // nothing. We un-minimize the landed window when EITHER --unminimize-on-
        // switch is set (which also un-minimizes per cycle step) OR this is the
        // commit/landing call (`reopen_if_windowless`): the app you release on
        // should always surface — consistent with reopening a windowless app on
        // landing. Per intermediate cycle steps we still leave minimized windows
        // alone (no flag), so apps cycled *through* don't flicker open.
        // AXMinimized=false is idempotent on a non-minimized window.
        let effective_unminimize = unminimize || reopen_if_windowless;
        // Set when we actually de-miniaturize a window: un-minimize is an async
        // (genie) animation, so the AXRaise/AXMain we do immediately afterward
        // races it and the window can land BEHIND others. We re-assert front once
        // the animation has settled (see schedule_refront below).
        let did_unminimize = std::cell::Cell::new(false);
        let min_attr = CFString::from_static_string("AXMinimized");
        let raise_and_main = |win: *mut c_void| unsafe {
            AXUIElementSetMessagingTimeout(win, SWITCHER_AX_TIMEOUT_SECS);
            // Is this window minimized?
            let mut mv: CFTypeRef = ptr::null();
            let is_min =
                AXUIElementCopyAttributeValue(win, min_attr.as_concrete_TypeRef().cast(), &mut mv)
                    == AX_ERROR_SUCCESS
                    && !mv.is_null()
                    && CFBooleanGetValue(mv) != 0;
            if !mv.is_null() {
                CFRelease(mv.cast());
            }
            if is_min {
                // On intermediate cycle steps, leave a minimized window alone
                // (no flicker for apps merely cycled through).
                if !effective_unminimize {
                    return;
                }
                // De-miniaturize, then fall through to the same raise + AXMain as a
                // normal window. Un-minimizing alone (or AXRaise alone) leaves the
                // window BEHIND others on some apps (e.g. Calendar) — AXMain=true is
                // what actually moves it to the front of the stack.
                let false_val = CFBoolean::false_value();
                AXUIElementSetAttributeValue(
                    win,
                    min_attr.as_concrete_TypeRef().cast(),
                    false_val.as_CFTypeRef() as CFTypeRef,
                );
                did_unminimize.set(true);
            }
            let raise = CFString::from_static_string("AXRaise");
            AXUIElementPerformAction(win, raise.as_concrete_TypeRef().cast());
            let main_attr = CFString::from_static_string("AXMain");
            AXUIElementSetAttributeValue(
                win,
                main_attr.as_concrete_TypeRef().cast(),
                true_val.as_CFTypeRef() as CFTypeRef,
            );
        };

        // Only a real window counts. Finder reports its DESKTOP (an
        // AXScrollArea) as AXFocusedWindow and lists it in AXWindows, so with
        // no Finder window open we "raised" the desktop and never reopened
        // Finder: switching to it showed nothing and it didn't take focus.
        // Every window element gets the switcher's timeout before its first
        // read; a timeout set on the app element doesn't cover its windows.
        let is_real_window = |win: *mut c_void| unsafe {
            AXUIElementSetMessagingTimeout(win, SWITCHER_AX_TIMEOUT_SECS);
            ax_string_attr(win, "AXRole").as_deref() == Some("AXWindow")
        };
        let mut raised_via: &str = "none";
        // Single-window attributes first (own a +1 retain → release after use).
        for attr in ["AXFocusedWindow", "AXMainWindow"] {
            let a = CFString::new(attr);
            let mut win: CFTypeRef = ptr::null();
            let err = unsafe {
                AXUIElementCopyAttributeValue(app_ref, a.as_concrete_TypeRef().cast(), &mut win)
            };
            if err == AX_ERROR_SUCCESS && !win.is_null() {
                let real = is_real_window(win as *mut c_void);
                if real {
                    raise_and_main(win as *mut c_void);
                }
                unsafe { CFRelease(win.cast()) };
                if real {
                    raised_via = attr;
                    break;
                }
            }
        }
        // Fall back to the first real window in AXWindows. Array elements are
        // borrowed (not retained), so raise while the array is still alive.
        if raised_via == "none" {
            let a = CFString::new("AXWindows");
            let mut arr: CFTypeRef = ptr::null();
            let err = unsafe {
                AXUIElementCopyAttributeValue(app_ref, a.as_concrete_TypeRef().cast(), &mut arr)
            };
            if err == AX_ERROR_SUCCESS && !arr.is_null() {
                let n = unsafe { CFArrayGetCount(arr.cast()) };
                for i in 0..n {
                    let w = unsafe { CFArrayGetValueAtIndex(arr.cast(), i) };
                    if !w.is_null() && is_real_window(w as *mut c_void) {
                        raise_and_main(w as *mut c_void);
                        raised_via = "AXWindows";
                        break;
                    }
                }
                unsafe { CFRelease(arr.cast()) };
            }
        }
        debug!(pid, raised_via, "ax_make_frontmost: window raise");

        // If we de-miniaturized the landed window, re-assert front after the
        // un-minimize animation settles — the immediate raise above races the
        // genie animation and can leave the window behind others (Calendar).
        if did_unminimize.get() && reopen_if_windowless {
            schedule_refront(pid);
        }

        // Running app with NO window (Notes/Calendar/Mail et al. with their
        // window closed): AXFrontmost activated the menu bar but there was
        // nothing to raise, so the app appears "not to come forward." Trigger the
        // app's reopen via LaunchServices (like clicking its Dock icon / what
        // native Cmd+Tab does), which creates a window. Gated to the landing app
        // (`reopen_if_windowless`, set only on commit) so apps merely *cycled
        // through* don't pop windows; only fires when no window was found, so
        // apps that already surfaced one are untouched. `open` re-launches a
        // since-died bundle, but the user is switching *to* it, so that's fine.
        // Finder is the exception: its desktop is what native Cmd+Tab shows
        // when no Finder window is open, so it's activated in place instead —
        // a reopen would open a new window. AXFrontmost above silently fails
        // on a windowless Finder, hence the SkyLight call.
        let windowless_finder = raised_via == "none"
            && reopen_if_windowless
            && bundle_id.as_deref() == Some("com.apple.finder")
            && crate::virtual_display::activate_without_windows(pid);
        if windowless_finder {
            debug!(
                pid,
                "ax_make_frontmost: activated windowless Finder without a window"
            );
        } else if raised_via == "none" && reopen_if_windowless {
            if let Some(b) = &bundle_id {
                let _ = std::process::Command::new("/usr/bin/open")
                    .args(["-b", b])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                debug!(pid, bundle = %b, "ax_make_frontmost: reopen windowless app via open -b");
            }
        }

        unsafe { CFRelease(app_ref as *const c_void) };
        frontmost_err
    }

    /// A retained AX/CF reference (released on drop) so window elements can
    /// be kept across Cmd+` presses.
    struct AxRef(*const std::ffi::c_void);
    // SAFETY: AXUIElementRef is a CF object; CF retain/release and the AX
    // calls made on it are thread-safe, and the store is mutex-guarded.
    unsafe impl Send for AxRef {}
    impl AxRef {
        fn retain(p: *const std::ffi::c_void) -> Self {
            Self(unsafe { CFRetain(p) })
        }
    }
    impl Drop for AxRef {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) };
        }
    }

    /// The stable window order Cmd+` steps through, for the app it last
    /// cycled (pid). Reset when the app changes.
    static WINDOW_CYCLE_ORDER: std::sync::Mutex<Option<(libc::pid_t, Vec<AxRef>)>> =
        std::sync::Mutex::new(None);

    /// Merge the stored cycle order with the app's current windows: keep the
    /// stored windows that still exist, in their stored order, then append new
    /// ones in their current (z-)order. A fresh app starts from z-order.
    fn reconcile_window_order<T>(
        stored: Vec<T>,
        current: Vec<T>,
        eq: impl Fn(&T, &T) -> bool,
    ) -> Vec<T> {
        let mut order: Vec<T> = stored
            .into_iter()
            .filter(|w| current.iter().any(|c| eq(w, c)))
            .collect();
        for c in current {
            if !order.iter().any(|w| eq(w, &c)) {
                order.push(c);
            }
        }
        order
    }

    /// Cycle through windows of the currently-frontmost app, the way
    /// native Cmd+` does. Pulls the app's window list via
    /// `kAXWindowsAttribute`, locates `kAXFocusedWindow` in that list,
    /// and AXRaises the next (or previous) one. Returns `false` if the
    /// app has fewer than two windows so the caller can fall back to a
    /// no-op rather than re-raising the same window.
    fn ax_cycle_windows_of_front(reverse: bool) -> bool {
        use core_foundation::base::{CFTypeRef, TCFType};
        use core_foundation::boolean::CFBoolean;
        use core_foundation::string::CFString;
        use std::ffi::c_void;
        use std::ptr;

        // Source-of-truth for "what app is the user actually in": see
        // `pick_front_for_window_cycle` — a live AX focus the poller hasn't
        // seen yet, else the switcher's last-wins cell (`switcher_front_pid`,
        // fed by commits, click/Dock-icon hit-tests, the activation observer
        // and the poller). Observed live: after a click into Chrome, AX
        // still reported the last app the switcher activated (Finder), so
        // trusting AX alone cycled the wrong app. Historically: the
        // AX system-wide focused-application pid (`ax_focused_application_pid`,
        // the same primitive the MRU poller uses) over
        // `NSWorkspace.frontmostApplication`. NSWorkspace stops tracking
        // plain click-driven focus changes (Dock/window clicks) under
        // `--virtual-display`/`--capture-primary` — it pins to whatever was
        // front when headless engaged — while AX's system-wide focus follows
        // real WindowServer focus (and our own AX activations) directly. Fall
        // back to workspace + the LAST_AX_ACTIVATED_PID/WORKSPACE_LIE_FRONT
        // reconciliation (`effective_front_pid`) only if AX can't resolve a
        // focused app at all (e.g. a transient AX hiccup).
        let pid = unsafe {
            let live_ax = ax_focused_application_pid();
            let ax_is_regular_app = live_ax.and_then(switcher_bundle_for_pid).is_some();
            match pick_front_for_window_cycle(
                live_ax,
                ax_is_regular_app,
                AX_POLLER_LAST_SEEN.load(std::sync::atomic::Ordering::Relaxed),
                switcher_front_pid(),
            ) {
                Some(ax_pid) => ax_pid,
                None => {
                    let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
                    let workspace_pid = match ws.frontmostApplication() {
                        Some(app) => app.processIdentifier(),
                        None => return false,
                    };
                    effective_front_pid(workspace_pid, |p| libc::kill(p, 0) == 0)
                }
            }
        };
        let app_ref = unsafe { AXUIElementCreateApplication(pid) };
        if app_ref.is_null() {
            debug!(pid, "ax_cycle_windows_of_front: null app_ref (bad pid)");
            return false;
        }

        let windows_attr = CFString::from_static_string("AXWindows");
        let mut windows: CFTypeRef = ptr::null();
        let copy_err = unsafe {
            AXUIElementCopyAttributeValue(
                app_ref,
                windows_attr.as_concrete_TypeRef().cast(),
                &mut windows,
            )
        };
        if copy_err != AX_ERROR_SUCCESS || windows.is_null() {
            debug!(
                pid,
                copy_err,
                windows_null = windows.is_null(),
                "ax_cycle_windows_of_front: AXWindows copy failed"
            );
            unsafe { CFRelease(app_ref as *const c_void) };
            return false;
        }
        // Real windows only: Finder lists its desktop (an AXScrollArea) in
        // AXWindows, which would be a dead step in the cycle.
        let raw_count = unsafe { CFArrayGetCount(windows.cast()) };
        let current: Vec<AxRef> = (0..raw_count)
            .map(|i| unsafe { CFArrayGetValueAtIndex(windows.cast(), i) })
            .filter(|w| {
                !w.is_null()
                    && unsafe { ax_string_attr(*w as *mut c_void, "AXRole") }.as_deref()
                        == Some("AXWindow")
            })
            .map(AxRef::retain)
            .collect();
        unsafe { CFRelease(windows.cast()) };
        if current.len() < 2 {
            debug!(
                pid,
                count = current.len(),
                "ax_cycle_windows_of_front: app has <2 windows — nothing to cycle"
            );
            unsafe { CFRelease(app_ref as *const c_void) };
            return false;
        }

        // Find the focused window's index in the array. If we can't
        // resolve it, fall back to position 0 — pressing Cmd+` ought to
        // do *something* visible.
        let focused_attr = CFString::from_static_string("AXFocusedWindow");
        let mut focused: CFTypeRef = ptr::null();
        let _ = unsafe {
            AXUIElementCopyAttributeValue(
                app_ref,
                focused_attr.as_concrete_TypeRef().cast(),
                &mut focused,
            )
        };
        // Step through a STABLE per-app window order, not AXWindows' z-order:
        // raising the next z-order window puts it in front, so the following
        // press stepped straight back — Cmd+` ping-ponged between the top two
        // windows. Native macOS keeps a fixed order and visits every window.
        let ax_eq = |a: &AxRef, b: &AxRef| unsafe { CFEqual(a.0, b.0) } != 0;
        let mut order_guard = WINDOW_CYCLE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
        let stored = match order_guard.take() {
            Some((p, order)) if p == pid => order,
            _ => Vec::new(),
        };
        let order = reconcile_window_order(stored, current, ax_eq);
        let focused_ref = (!focused.is_null()).then(|| AxRef::retain(focused));
        if !focused.is_null() {
            unsafe { CFRelease(focused.cast()) };
        }
        let focused_idx = focused_ref
            .as_ref()
            .and_then(|f| order.iter().position(|w| ax_eq(w, f)))
            .unwrap_or(0);
        let count = order.len() as isize;
        let focused_idx = focused_idx as isize;
        let next_idx = if reverse {
            (focused_idx + count - 1) % count
        } else {
            (focused_idx + 1) % count
        };
        let next_window = order[next_idx as usize].0;
        // Keep the order alive (and the retained refs) for the next press.
        *order_guard = Some((pid, order));
        drop(order_guard);
        // Multi-strategy window raise. Native Cocoa apps (Terminal,
        // Finder) honor AXRaise on a window — that alone is enough.
        // Electron apps (VSCode, Slack, Discord) expose AXRaise but
        // the implementation is a no-op on most versions; for those
        // we need to:
        //   - Set AXMain=true on the target window (Electron's window
        //     controller activates the window when this transitions).
        //   - Set the app's AXMainWindow attribute to point at the
        //     target window (canonical "make this the main window"
        //     gesture that some AX bridges only honor at the app level).
        // We apply all three and log which succeeded so it's obvious
        // from the trace which path actually moved the window.
        let raise_action = CFString::from_static_string("AXRaise");
        let main_attr = CFString::from_static_string("AXMain");
        let main_window_attr = CFString::from_static_string("AXMainWindow");
        let true_val = CFBoolean::true_value();
        let raise_err = unsafe {
            AXUIElementPerformAction(
                next_window as *mut c_void,
                raise_action.as_concrete_TypeRef().cast(),
            )
        };
        let set_main_err = unsafe {
            AXUIElementSetAttributeValue(
                next_window as *mut c_void,
                main_attr.as_concrete_TypeRef().cast(),
                true_val.as_CFTypeRef() as CFTypeRef,
            )
        };
        let set_main_window_err = unsafe {
            AXUIElementSetAttributeValue(
                app_ref,
                main_window_attr.as_concrete_TypeRef().cast(),
                next_window.cast(),
            )
        };
        debug!(
            pid,
            count,
            focused_idx,
            next_idx,
            raise_err,
            set_main_err,
            set_main_window_err,
            reverse,
            "ax_cycle_windows_of_front"
        );

        unsafe { CFRelease(app_ref as *const c_void) };
        raise_err == AX_ERROR_SUCCESS
    }

    /// Cmd+Space → invoke Spotlight. WindowServer's symbolic-hotkey
    /// dispatcher doesn't fire for our CGEvent-posted Cmd+Space, and
    /// AppleScript's `key code … using command down` route goes through
    /// the same dispatcher so it doesn't help on macOS versions where
    /// the dispatcher rejects synthesized events (confirmed empirically:
    /// osascript exits cleanly with status 0 but the search UI never
    /// opens).
    ///
    /// Working path: AX-press the Spotlight menu-bar icon directly.
    /// We already hold the Accessibility TCC grant (required for
    /// CGEventPost), so no extra permission needed. Falls back to the
    /// osascript route if the menu-bar press fails — and if even that
    /// silently no-ops, the user's last resort is to rebind Spotlight
    /// in System Settings → Keyboard → Shortcuts (a custom binding
    /// goes through the normal app-shortcut path our CGEventPost
    /// handles fine).
    fn invoke_spotlight() {
        debug!("invoke_spotlight: trying AX menu-bar press");
        if ax_press_spotlight_menu_extra() {
            debug!("invoke_spotlight: AX menu-bar press ok");
            return;
        }
        debug!("invoke_spotlight: AX menu-bar press failed, falling back to osascript");
        invoke_spotlight_via_osascript();
    }

    /// Open Spotlight by synthesizing a real mouse click on its
    /// menu-bar magnifier icon. We tried AXPress on the icon first —
    /// it returned `kAXErrorSuccess` but didn't actually open the
    /// search UI on the macOS versions we tested, so the "press"
    /// action seems to be a no-op for menu extras on those releases.
    ///
    /// Mouse-click route: read the icon's screen-space AXPosition +
    /// AXSize, compute its center, and CGEventPost a left
    /// mouseDown/mouseUp pair there. Mouse events don't go through
    /// the symbolic-hotkey dispatcher that rejects our synthesized
    /// Cmd+Space, so this drives normal click-handling and actually
    /// opens Spotlight.
    fn ax_press_spotlight_menu_extra() -> bool {
        use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex};
        use core_foundation::base::{CFRelease, CFTypeRef, TCFType};
        use core_foundation::string::CFString;
        use core_graphics::geometry::{CGPoint, CGSize};
        use std::ffi::c_void;
        use std::ptr;

        // AXValue type tags from <HIServices/AXValue.h>.
        const K_AX_VALUE_CG_POINT_TYPE: u32 = 1;
        const K_AX_VALUE_CG_SIZE_TYPE: u32 = 2;

        let Some(pid) = pid_for_bundle("com.apple.Spotlight") else {
            debug!("ax_press_spotlight: com.apple.Spotlight not running");
            return false;
        };
        unsafe {
            let app_ref = AXUIElementCreateApplication(pid);
            if app_ref.is_null() {
                debug!(pid, "ax_press_spotlight: null app_ref");
                return false;
            }

            // Accessory apps put their menu-bar icon under
            // `AXExtrasMenuBar`. Its children are the AXMenuBarItem
            // entries — for Spotlight there's just one (the magnifier).
            let extras_attr = CFString::from_static_string("AXExtrasMenuBar");
            let mut extras: CFTypeRef = ptr::null();
            let copy_err = AXUIElementCopyAttributeValue(
                app_ref,
                extras_attr.as_concrete_TypeRef().cast(),
                &mut extras,
            );
            if copy_err != AX_ERROR_SUCCESS || extras.is_null() {
                debug!(
                    pid,
                    copy_err, "ax_press_spotlight: AXExtrasMenuBar copy failed"
                );
                CFRelease(app_ref as *const c_void);
                return false;
            }

            let children_attr = CFString::from_static_string("AXChildren");
            let mut children: CFTypeRef = ptr::null();
            let children_err = AXUIElementCopyAttributeValue(
                extras as *mut c_void,
                children_attr.as_concrete_TypeRef().cast(),
                &mut children,
            );
            if children_err != AX_ERROR_SUCCESS || children.is_null() {
                debug!(
                    pid,
                    children_err, "ax_press_spotlight: AXChildren copy failed"
                );
                CFRelease(extras);
                CFRelease(app_ref as *const c_void);
                return false;
            }

            let count = CFArrayGetCount(children.cast());
            debug!(pid, count, "ax_press_spotlight: extras menu-bar children");
            if count < 1 {
                CFRelease(children);
                CFRelease(extras);
                CFRelease(app_ref as *const c_void);
                return false;
            }

            let item = CFArrayGetValueAtIndex(children.cast(), 0) as *mut c_void;

            // Pull AXPosition (top-left of the icon, screen-space).
            let pos_attr = CFString::from_static_string("AXPosition");
            let mut pos_value: CFTypeRef = ptr::null();
            let pos_err = AXUIElementCopyAttributeValue(
                item,
                pos_attr.as_concrete_TypeRef().cast(),
                &mut pos_value,
            );
            if pos_err != AX_ERROR_SUCCESS || pos_value.is_null() {
                debug!(pid, pos_err, "ax_press_spotlight: AXPosition copy failed");
                CFRelease(children);
                CFRelease(extras);
                CFRelease(app_ref as *const c_void);
                return false;
            }
            let mut pos = CGPoint { x: 0.0, y: 0.0 };
            let pos_ok = AXValueGetValue(
                pos_value,
                K_AX_VALUE_CG_POINT_TYPE,
                &mut pos as *mut _ as *mut c_void,
            );
            CFRelease(pos_value);
            if pos_ok == 0 {
                debug!(pid, "ax_press_spotlight: AXValueGetValue(point) failed");
                CFRelease(children);
                CFRelease(extras);
                CFRelease(app_ref as *const c_void);
                return false;
            }

            // Pull AXSize so we can click the icon center.
            let size_attr = CFString::from_static_string("AXSize");
            let mut size_value: CFTypeRef = ptr::null();
            let size_err = AXUIElementCopyAttributeValue(
                item,
                size_attr.as_concrete_TypeRef().cast(),
                &mut size_value,
            );
            let size = if size_err == AX_ERROR_SUCCESS && !size_value.is_null() {
                let mut s = CGSize {
                    width: 0.0,
                    height: 0.0,
                };
                let ok = AXValueGetValue(
                    size_value,
                    K_AX_VALUE_CG_SIZE_TYPE,
                    &mut s as *mut _ as *mut c_void,
                );
                CFRelease(size_value);
                if ok != 0 {
                    s
                } else {
                    // Best-effort fallback — typical menu-bar icon is
                    // ~24x24 points.
                    CGSize {
                        width: 24.0,
                        height: 24.0,
                    }
                }
            } else {
                CGSize {
                    width: 24.0,
                    height: 24.0,
                }
            };

            let center = CGPoint {
                x: pos.x + size.width / 2.0,
                y: pos.y + size.height / 2.0,
            };
            debug!(
                pid,
                center_x = center.x,
                center_y = center.y,
                "ax_press_spotlight: clicking icon center"
            );

            CFRelease(children);
            CFRelease(extras);
            CFRelease(app_ref as *const c_void);

            // Build a CGEvent source — fresh for this click so we
            // don't tangle with the keyboard-input source state.
            let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
                debug!("ax_press_spotlight: CGEventSource::new failed");
                return false;
            };
            // Move the cursor to the icon BEFORE the click. Without
            // this, menu-bar items often reject the synthesized click
            // (they hit-test against actual cursor position, not the
            // event's CG point). The mouseMoved + mouseDown + mouseUp
            // sequence mirrors what a real cursor-driven click sends.
            // Also clear modifier flags on every event — Cmd is still
            // held from the user's Cmd+Space chord, and a Cmd-modified
            // menu-bar click has different semantics than a plain one.
            let moved = CGEvent::new_mouse_event(
                source.clone(),
                CGEventType::MouseMoved,
                center,
                CGMouseButton::Left,
            );
            let down = CGEvent::new_mouse_event(
                source.clone(),
                CGEventType::LeftMouseDown,
                center,
                CGMouseButton::Left,
            );
            let up = CGEvent::new_mouse_event(
                source,
                CGEventType::LeftMouseUp,
                center,
                CGMouseButton::Left,
            );
            match (moved, down, up) {
                (Ok(m), Ok(d), Ok(u)) => {
                    // The client's Cmd+Space moves the cursor here: not a
                    // Mac-side move to send back (`cursor::moves`).
                    crate::cursor::moves::note_client_move((center.x, center.y));
                    m.set_flags(CGEventFlags::empty());
                    d.set_flags(CGEventFlags::empty());
                    u.set_flags(CGEventFlags::empty());
                    m.post(input_tap());
                    d.post(input_tap());
                    u.post(input_tap());
                    debug!("ax_press_spotlight: mouse move+click posted");
                    true
                }
                _ => {
                    debug!("ax_press_spotlight: CGEvent::new_mouse_event failed");
                    false
                }
            }
        }
    }

    fn invoke_spotlight_via_osascript() {
        debug!("invoke_spotlight: spawning osascript");
        let script = r#"tell application "System Events" to key code 49 using {command down}"#;
        let res = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        match res {
            Ok(child) => {
                let child_pid = child.id();
                debug!(child_pid, "invoke_spotlight: osascript spawned");
                // Reap on a background thread and log the exit status +
                // any stderr so we can distinguish TCC denials, missing
                // automation grants, etc. from a real launch.
                std::thread::Builder::new()
                    .name("invoke-spotlight-wait".into())
                    .spawn(move || match child.wait_with_output() {
                        Ok(out) => {
                            let stdout = String::from_utf8_lossy(&out.stdout);
                            let stderr = String::from_utf8_lossy(&out.stderr);
                            debug!(
                                child_pid,
                                status = ?out.status,
                                stdout = %stdout.trim(),
                                stderr = %stderr.trim(),
                                "invoke_spotlight: osascript exited"
                            );
                        }
                        Err(e) => {
                            warn!(
                                child_pid,
                                error = %e,
                                "invoke_spotlight: wait on osascript failed"
                            );
                        }
                    })
                    .ok();
            }
            Err(e) => {
                warn!(error = %e, "invoke_spotlight: osascript spawn failed");
            }
        }
    }

    /// Run /usr/sbin/screencapture with the given args. `-x` = silent
    /// (no shutter sound), `-i` = interactive region. Output path is
    /// the default (~/Desktop) when not provided.
    fn screencapture(args: &[&str]) {
        // Default to the same path Cmd+Shift+3 produces natively.
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let Some(home) = home else {
            warn!("screencapture: $HOME unset");
            return;
        };
        let now = chrono_like_filename();
        let path = home.join("Desktop").join(format!("Screenshot {now}.png"));
        let res = Command::new("/usr/sbin/screencapture")
            .args(args)
            .arg(&path)
            .spawn();
        if let Err(e) = res {
            warn!(error = %e, "screencapture spawn failed");
        }
    }

    fn open_screenshot_app() {
        let res = Command::new("/usr/bin/open")
            .arg("-a")
            .arg("/System/Applications/Utilities/Screenshot.app")
            .spawn();
        if let Err(e) = res {
            warn!(error = %e, "open Screenshot.app failed");
        }
    }

    /// "2026-05-18 at 14.32.05" — matches macOS's native screenshot
    /// filename suffix closely enough that the result feels indigenous
    /// in Finder's sort order.
    fn chrono_like_filename() -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        // Local-time conversion without pulling in chrono: use libc.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let t = secs as libc::time_t;
        unsafe {
            libc::localtime_r(&t, &mut tm);
        }
        format!(
            "{:04}-{:02}-{:02} at {:02}.{:02}.{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }

    #[cfg(test)]
    mod cycle_mru_tests {
        use super::*;

        /// CYCLE_SESSION / MRU_BUNDLES are process-global; tests that touch
        /// them hold this so they don't interleave.
        static SESSION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        /// The AX-action worker runs every queued press, in order, on its own
        /// thread, and goes on after one panics: three quick Cmd+` presses
        /// must step three windows, and one bad press mustn't stop the rest.
        #[test]
        fn ordered_worker_runs_every_item_in_order_and_survives_a_panic() {
            static SEEN: std::sync::Mutex<Vec<(u32, String)>> = std::sync::Mutex::new(Vec::new());
            fn record(n: u32) {
                if n == 3 {
                    panic!("a press that fails");
                }
                let name = std::thread::current().name().unwrap_or("").to_string();
                SEEN.lock().unwrap().push((n, name));
            }
            let tx = spawn_ordered_worker("test-ordered-worker", 16, record).expect("thread");
            for n in 1..=5 {
                tx.try_send(n).unwrap();
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while SEEN.lock().unwrap().len() < 4 && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let seen = SEEN.lock().unwrap().clone();
            assert_eq!(
                seen.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
                vec![1, 2, 4, 5],
                "every press but the panicking one, in order"
            );
            assert!(
                seen.iter().all(|(_, t)| t == "test-ordered-worker"),
                "{seen:?}"
            );
        }

        /// A press that sat behind a slow app for more than a second is dropped:
        /// opening Spotlight or raising a window that late would take focus
        /// from whatever the user has typed into since.
        #[test]
        fn a_press_that_waited_too_long_is_dropped() {
            use std::time::Duration;
            assert!(!ax_action_is_stale(Duration::from_millis(5)));
            assert!(!ax_action_is_stale(AX_ACTION_MAX_AGE));
            assert!(ax_action_is_stale(
                AX_ACTION_MAX_AGE + Duration::from_millis(1)
            ));
            assert!(ax_action_is_stale(Duration::from_secs(4)));
            // The input path's wait stays well below the drop age, so a press
            // it gave up waiting for still runs if it comes soon after.
            assert!(AX_ACTION_WAIT < AX_ACTION_MAX_AGE);
        }

        /// A worker stuck on one item doesn't make senders wait: once its
        /// queue is full, a send is refused at once (the caller logs and drops
        /// it), so the input path never blocks on a hung app.
        #[test]
        fn a_full_ordered_worker_refuses_instead_of_blocking() {
            static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            fn wait_at_gate(_: u32) {
                drop(GATE.lock().unwrap());
            }
            let hold = GATE.lock().unwrap();
            let tx = spawn_ordered_worker("test-full-worker", 2, wait_at_gate).expect("thread");
            // The first item is taken by the worker (stuck at the gate); two
            // more fill the queue; the next is refused without waiting.
            tx.try_send(1).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut refused = None;
            for n in 2..10 {
                match tx.try_send(n) {
                    Ok(()) => {}
                    Err(std::sync::mpsc::TrySendError::Full(v)) => {
                        refused = Some(v);
                        break;
                    }
                    Err(e) => panic!("{e:?}"),
                }
                assert!(std::time::Instant::now() < deadline);
            }
            assert!(matches!(refused, Some(3..=4)), "{refused:?}");
            drop(hold);
        }

        /// The activation queue keeps only the newest request, and a waiting
        /// taker wakes up for a put from another thread.
        #[test]
        fn latest_slot_keeps_only_the_newest() {
            let slot: LatestSlot<u32> = LatestSlot::new();
            assert_eq!(slot.put(1), None);
            assert_eq!(slot.put(2), Some(1), "an unclaimed request is replaced");
            assert_eq!(slot.take(), 2);
            assert_eq!(slot.put(3), None, "a taken request isn't replaced");

            let slot = std::sync::Arc::new(LatestSlot::<u32>::new());
            let taker = {
                let slot = slot.clone();
                std::thread::spawn(move || slot.take())
            };
            std::thread::sleep(Duration::from_millis(20));
            slot.put(7);
            assert_eq!(taker.join().unwrap(), 7);
        }

        #[test]
        fn cycle_next_index_wraps_both_ways() {
            assert_eq!(cycle_next_index(3, Some(0), false), 1);
            assert_eq!(cycle_next_index(3, Some(2), false), 0);
            assert_eq!(cycle_next_index(3, Some(0), true), 2);
            assert_eq!(cycle_next_index(3, Some(1), true), 0);
            assert_eq!(cycle_next_index(3, None, false), 0);
            assert_eq!(cycle_next_index(3, None, true), 2);
            assert_eq!(cycle_next_index(1, Some(0), false), 0);
        }

        /// A press mid-hold walks the frozen snapshot without the full process
        /// scan, drops apps that quit, and declines (falls back to the full
        /// path) when the modifier was released since the session started.
        #[test]
        fn continuing_a_hold_skips_the_scan() {
            let _g = SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            // pid 1 (launchd) and our parent are alive; 999_002 is above macOS's
            // pid limit, so never alive. Neither live pid is a GUI app, so the
            // per-step AX activation (HUD off in tests) just errors.
            let live_a: libc::pid_t = 1;
            let live_c: libc::pid_t = unsafe { libc::getppid() };
            let gen = CMD_RELEASE_GENERATION.load(std::sync::atomic::Ordering::SeqCst);
            let session = |cursor, cmd_release_gen| CycleSession {
                snapshot: vec![
                    ("test.cont.a".into(), "A".into(), live_a),
                    ("test.cont.b".into(), "B".into(), 999_002),
                    ("test.cont.c".into(), "C".into(), live_c),
                ],
                cursor_pid: cursor,
                last_press_at: Instant::now(),
                cmd_release_gen,
            };

            *CYCLE_SESSION.lock().unwrap() = None;
            assert!(!continue_cycle_session(false), "no session: full path");

            *CYCLE_SESSION.lock().unwrap() = Some(session(live_a, gen.wrapping_add(1)));
            assert!(
                !continue_cycle_session(false),
                "modifier released: full path"
            );
            assert_eq!(
                CYCLE_SESSION.lock().unwrap().as_ref().unwrap().cursor_pid,
                live_a
            );

            *CYCLE_SESSION.lock().unwrap() = Some(session(live_a, gen));
            assert!(continue_cycle_session(false));
            {
                let g = CYCLE_SESSION.lock().unwrap();
                let s = g.as_ref().unwrap();
                assert_eq!(s.snapshot.len(), 2, "the quit app is dropped");
                assert_eq!(s.cursor_pid, live_c, "A → C, skipping the quit B");
            }
            assert!(continue_cycle_session(false));
            assert_eq!(
                CYCLE_SESSION.lock().unwrap().as_ref().unwrap().cursor_pid,
                live_a
            );
            assert!(continue_cycle_session(true));
            assert_eq!(
                CYCLE_SESSION.lock().unwrap().as_ref().unwrap().cursor_pid,
                live_c
            );

            // Every app gone: the session ends.
            *CYCLE_SESSION.lock().unwrap() = Some(CycleSession {
                snapshot: vec![("test.cont.b".into(), "B".into(), 999_002)],
                cursor_pid: 999_002,
                last_press_at: Instant::now(),
                cmd_release_gen: gen,
            });
            assert!(continue_cycle_session(false));
            assert!(CYCLE_SESSION.lock().unwrap().is_none());
        }

        /// Only the app you LAND on (commit) becomes most-recent — apps passed
        /// through mid-cycle must not, so a quick Alt+Tab afterwards goes back
        /// to the app you were in before, like native macOS. One test because
        /// MRU_BUNDLES / CYCLE_SESSION are process-global.
        #[test]
        fn commit_promotes_only_the_landed_app() {
            let _g = SESSION_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            const A: &str = "test.cycle.a";
            const B: &str = "test.cycle.b";
            const C: &str = "test.cycle.c";
            // Bogus pids: ax_make_frontmost on a nonexistent pid just errors.
            let snapshot = vec![
                (A.to_string(), "A".to_string(), 999_001),
                (B.to_string(), "B".to_string(), 999_002),
                (C.to_string(), "C".to_string(), 999_003),
            ];
            // A is frontmost (session origin); user cycles A→B→C, releasing on C.
            *mru_bundles().lock().unwrap() = vec![A.into(), B.into(), C.into()];
            *CYCLE_SESSION.lock().unwrap() = Some(CycleSession {
                snapshot,
                cursor_pid: 999_003,
                last_press_at: Instant::now(),
                cmd_release_gen: 0,
            });
            commit_cycle_session();

            let mru = mru_bundles().lock().unwrap().clone();
            assert_eq!(mru, vec![C, A, B], "landed app first, then the origin");
            // Next session: front = C, first Tab target = index 1 = A, not B.
            assert_eq!(mru[1], A);
            assert_eq!(SWITCHER_FRONT.lock().unwrap().as_deref(), Some(C));

            // Then the user clicks into B (not via the switcher): B becomes the
            // front and C — the app they came from — is next.
            note_focus_change(B, true);
            assert_eq!(mru_bundles().lock().unwrap().clone(), vec![B, C, A]);
            assert_eq!(SWITCHER_FRONT.lock().unwrap().as_deref(), Some(B));
        }

        #[test]
        fn window_cycle_order_is_stable() {
            let eq = |a: &i32, b: &i32| a == b;
            // Fresh app: z-order.
            let o = reconcile_window_order(vec![], vec![1, 2, 3], eq);
            assert_eq!(o, vec![1, 2, 3]);
            // After raising 2, z-order is [2,1,3] — the order must NOT follow,
            // or the next step from 2 goes back to 1 (the ping-pong bug).
            let o = reconcile_window_order(o, vec![2, 1, 3], eq);
            assert_eq!(o, vec![1, 2, 3]);
            // Closed window dropped, new window appended.
            let o = reconcile_window_order(o, vec![4, 3, 1], eq);
            assert_eq!(o, vec![1, 3, 4]);
        }

        #[test]
        fn window_cycle_front_selection() {
            // AX changed since the poller looked → newer than SWITCHER_FRONT.
            assert_eq!(
                pick_front_for_window_cycle(Some(7), true, 3, Some(5)),
                Some(7)
            );
            // AX unchanged (possibly stale) → SWITCHER_FRONT, which already
            // folds in that observation plus clicks AX missed.
            assert_eq!(
                pick_front_for_window_cycle(Some(3), true, 3, Some(5)),
                Some(5)
            );
            // AX names a non-regular app (Dock etc.) → not trusted.
            assert_eq!(
                pick_front_for_window_cycle(Some(7), false, 3, Some(5)),
                Some(5)
            );
            // Nothing recorded yet → whatever AX says.
            assert_eq!(pick_front_for_window_cycle(Some(3), true, 3, None), Some(3));
            assert_eq!(pick_front_for_window_cycle(None, false, 3, None), None);
        }

        #[test]
        fn only_plain_left_clicks_switch_apps() {
            assert!(super::super::is_activating_click(true, false, false));
            assert!(
                !super::super::is_activating_click(false, false, false),
                "right/middle"
            );
            assert!(
                !super::super::is_activating_click(true, true, false),
                "Cmd+click"
            );
            assert!(
                !super::super::is_activating_click(true, false, true),
                "Ctrl+click"
            );
        }

        #[test]
        fn focus_reports_are_filtered() {
            let just = Some((Duration::from_millis(100), "landed"));
            let later = Some((Duration::from_secs(5), "landed"));
            // Mid-cycle activations are ours, never the user's.
            assert!(!accept_focus_report(true, true, "x", None));
            // Late activation notice for an app cycled THROUGH: rejected…
            assert!(!accept_focus_report(false, false, "passed", just));
            // …but the landed app itself, a click, or anything later is fine.
            assert!(accept_focus_report(false, false, "landed", just));
            assert!(accept_focus_report(false, true, "clicked", just));
            assert!(accept_focus_report(false, false, "other", later));
            assert!(accept_focus_report(false, false, "other", None));
            assert!(!accept_focus_report(false, false, "", None));
            assert!(!accept_focus_report(false, false, "<no-bundle-id>", None));
        }
    }

    #[cfg(test)]
    mod modifier_state_tests {
        use super::*;

        /// The stale-modifier resync must drop every HELD modifier but leave
        /// Caps Lock alone — it's a toggle reconciled by `synchronize()`, and
        /// clearing it here would fight that path.
        #[test]
        fn clear_non_lock_drops_held_keys_but_preserves_caps_lock() {
            let mut m = ModifierState::default();
            assert!(!m.clear_non_lock(), "nothing held → nothing changed");

            m.apply(VK_LCTRL, true);
            m.apply(VK_RSHIFT, true);
            m.apply(VK_CAPS_LOCK, true); // toggles ON
            assert!(m.has_ctrl() && m.has_shift() && m.caps_lock);

            assert!(m.clear_non_lock(), "held keys were cleared");
            assert!(!m.any_held());
            assert!(m.caps_lock, "Caps Lock toggle must survive a resync");
            assert_eq!(
                m.cg_flags().bits() & CGEventFlags::CGEventFlagControl.bits(),
                0,
                "no Control bit left on the wire flags"
            );
        }
    }
}

/// Only explicit requests should present the system Accessibility dialog.
/// A passive check uses the no-options API and never asks for permission.
#[cfg(target_os = "macos")]
pub fn accessibility_access(prompt: bool) -> bool {
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;
    use std::os::raw::c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }

    if !prompt {
        return unsafe { AXIsProcessTrusted() };
    }

    // kAXTrustedCheckOptionPrompt — passing true makes macOS surface the
    // "Allow X to control this computer" prompt the first time we ask.
    let key = CFString::from_static_string("AXTrustedCheckOptionPrompt");
    let value = CFBoolean::true_value();
    let opts = CFDictionary::from_CFType_pairs(&[(key, value)]);
    unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef().cast()) }
}
