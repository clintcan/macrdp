//! Headless virtual display backed by a private `CGVirtualDisplay`
//! handle. The Mac treats it like an attached external monitor — same
//! displayID, same SCK enumeration, same bounds in the global coord
//! space — without changing the user's primary display.
//!
//! Public API is intentionally tiny and stable: `VirtualDisplay::new`
//! gives you a handle, and `display_id`/`origin_pts`/`size_pts` are the
//! three things capture / input / cursor need to address it. Everything
//! private API-related is in `private_api.rs`; nothing outside this
//! module should touch that file.

#[cfg(target_os = "macos")]
mod private_api;

#[cfg(target_os = "macos")]
pub use macos::{
    activate_without_windows, arrange_displays, arrange_displays_for_session,
    gather_after_monitor_change, is_hidpi_virtual_display, layout, mirror_stranded_panel,
    online_display, online_display_ids, restore_unmirrored, right_edge_excluding,
    run_arrange_helper, run_mirror_helper, run_select_mode_helper, screen_is_locked,
    session_on_console, shield_keeps_physical_main, take_detach_reenable_failed, unmirrored_ago,
    wait_until_unmirrored, CapturedPrimary, DetachedPrimary, PrimaryOverride, ShieldedPrimary,
    VirtualDisplay, ARRANGE_ARG, FOR_SESSION_ARG, MIRROR_ARG, SELECT_MODE_ARG,
};

#[cfg(not(target_os = "macos"))]
pub use stub::{
    arrange_displays, arrange_displays_for_session, gather_after_monitor_change,
    is_hidpi_virtual_display, layout, mirror_stranded_panel, online_display_ids,
    restore_unmirrored, right_edge_excluding, screen_is_locked, session_on_console,
    shield_keeps_physical_main, take_detach_reenable_failed, unmirrored_ago, wait_until_unmirrored,
    CapturedPrimary, DetachedPrimary, PrimaryOverride, ShieldedPrimary, VirtualDisplay,
};

/// What [`VirtualDisplay::unmirror`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmirror {
    /// The virtual display mirrors nothing.
    NotMirrored,
    /// It mirrored another display, and no longer does.
    Done,
    /// It mirrors another display, and macOS hasn't stopped it when asked.
    StillMirrored,
}

/// What became of an un-mirror: `asked` is the display the virtual display was
/// asked to stop mirroring (`None`: no request outstanding), `mirrors` what it
/// mirrors now (0: nothing).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn unmirror_outcome(asked: Option<u32>, mirrors: u32) -> Unmirror {
    match (asked, mirrors) {
        (Some(_), 0) => Unmirror::Done,
        (None, 0) => Unmirror::NotMirrored,
        _ => Unmirror::StillMirrored,
    }
}

/// An online display other than the virtual one.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct OtherDisplay {
    id: u32,
    builtin: bool,
    /// The display it mirrors (0: none).
    mirrors: u32,
}

/// The built-in panel that should mirror the virtual display while no client
/// is connected: it is the only other display, a screen of its own, and the
/// virtual display is the main one. With another monitor there, the
/// arrangement is the user's.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn stranded_panel(vd_is_main: bool, others: &[OtherDisplay]) -> Option<u32> {
    match others {
        [panel] if vd_is_main && panel.builtin && panel.mirrors == 0 => Some(panel.id),
        _ => None,
    }
}

/// The screens showing the virtual display `vd` as a mirror of it, which a
/// shield window can't cover: they share its picture.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn panels_mirroring(vd: u32, others: &[OtherDisplay]) -> Vec<u32> {
    others
        .iter()
        .filter(|d| d.id != vd && d.mirrors == vd)
        .map(|d| d.id)
        .collect()
}

/// Screens `--shield-primary` separated from the virtual display after it
/// engaged. The lock is held while separating them, so the teardown waits for
/// it and then undoes it.
#[derive(Default)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct LatePanels {
    /// The shield is being taken down: separate nothing more.
    ended: bool,
    panels: Vec<u32>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl LatePanels {
    /// Runs `separate` for the screens `find` returns and remembers them,
    /// unless the shield is being taken down. Returns the new screens.
    fn add<E>(
        &mut self,
        find: impl FnOnce() -> Vec<u32>,
        separate: impl FnOnce(&[u32]) -> std::result::Result<(), E>,
    ) -> std::result::Result<Vec<u32>, E> {
        if self.ended {
            return Ok(Vec::new());
        }
        let found = find();
        if !found.is_empty() {
            separate(&found)?;
            for id in &found {
                if !self.panels.contains(id) {
                    self.panels.push(*id);
                }
            }
        }
        Ok(found)
    }

    /// Ends it and hands over the screens to put back.
    fn end(&mut self) -> Vec<u32> {
        self.ended = true;
        std::mem::take(&mut self.panels)
    }
}

/// Whether the virtual display `vd` should be made a mirror of `master` again,
/// the display it mirrored before a connection un-mirrored it. `master_mirrors`
/// is what `master` mirrors now (0: nothing). `Err` says why not.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn can_remirror(
    vd: u32,
    master: u32,
    master_mirrors: u32,
    online: &[u32],
) -> std::result::Result<(), &'static str> {
    if !online.contains(&master) || !online.contains(&vd) {
        return Err("a display is offline");
    }
    if master_mirrors == vd {
        return Err("that display mirrors the virtual display now");
    }
    Ok(())
}

/// Whether a display at `now` points would look wrong on a screen meant for
/// `configured`: less than half its area (a phone's session, everything huge)
/// or more than twice (tiny).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn far_from_size(now: (f64, f64), configured: (f64, f64)) -> bool {
    let ratio = (now.0 * now.1) / (configured.0 * configured.1);
    !(0.5..=2.0).contains(&ratio)
}

/// When the virtual display runs HiDPI (`--virtual-display-hidpi`).
#[derive(Clone, Debug)]
pub enum HidpiPolicy {
    /// Always 1:1 (the default).
    Off,
    /// Always HiDPI.
    On,
    /// Per connection, from the client's announced desktop scale factor
    /// (percent; the cell is filled by the server when a client connects).
    Auto(std::sync::Arc<std::sync::atomic::AtomicU32>),
}

impl HidpiPolicy {
    /// May the display ever run HiDPI? Decides its panel size and product id
    /// at creation, which can't change later.
    pub fn capable(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Session pixels per UI point for the current (or next) connection:
    /// 2 lays the UI out at half the session size (a Retina client), 1 at
    /// the session size.
    pub fn ui_scale(&self) -> u32 {
        match self {
            Self::Off => 1,
            Self::On => 2,
            Self::Auto(scale) => {
                if scale_wants_hidpi(scale.load(std::sync::atomic::Ordering::Relaxed)) {
                    2
                } else {
                    1
                }
            }
        }
    }

    /// Record a scale factor the client announced mid-session, in a monitor
    /// layout (MS-RDPEDISP), and say whether it changes the UI scale. Windows
    /// App sends one when its window moves to a display with a different
    /// scale, e.g. from a Retina panel to a 1x external monitor. Only `Auto`
    /// follows it; `None` (the field absent or out of range) changes nothing.
    pub fn observe_client_scale(&self, desktop_scale_factor: Option<u32>) -> bool {
        let (Self::Auto(cell), Some(factor)) = (self, desktop_scale_factor) else {
            return false;
        };
        let before = self.ui_scale();
        cell.store(factor, std::sync::atomic::Ordering::Relaxed);
        self.ui_scale() != before
    }
}

/// Whether a client's desktop scale factor (percent) asks for a 2× display.
/// Windows App sends 200 with "Optimize for Retina displays" on and 100 with
/// it off; macOS only offers 2× scaling, so anything short of 200 stays 1:1.
pub fn scale_wants_hidpi(desktop_scale_factor: u32) -> bool {
    desktop_scale_factor >= 200
}

/// Physical panel size, in millimetres, that a virtual display reports for a
/// `width_px × height_px` framebuffer.
///
/// Without HiDPI this is purely cosmetic (a 27-inch 16:9 label in
/// Displays.app). With HiDPI it decides whether the display is actually
/// scaled: macOS offers both the 2× mode and a 1:1 duplicate at twice the
/// point size, and picks between them by pixel density, which it derives from
/// this size. It only picks the scaled mode inside a band — roughly 160 to
/// 450 PPI measured on macOS 26.6, with too dense falling back to 1:1 just
/// like too sparse. The size is fixed when the display is created while a
/// live resize changes the pixel count, so the width is a constant chosen to
/// keep common Retina session widths inside the band, not derived from the
/// initial size.
/// The pixel size a HiDPI panel's millimetre geometry is derived from, when
/// it shouldn't follow the creation size: macrdp sets it to the configured
/// `VD_WIDTH`x`VD_HEIGHT` because the display is created at the last client's
/// size (src/last_size.rs), and a portrait or unusual-aspect client would
/// otherwise fix a panel shape that keeps later Retina clients out of the 2x
/// pixel-density band for the whole process.
static PANEL_SIZE_PX: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

/// See [`PANEL_SIZE_PX`]. Only the first call counts.
pub fn set_panel_size_px(width: u32, height: u32) {
    let _ = PANEL_SIZE_PX.set((width, height));
}

/// The size [`panel_size_mm`] uses for a display created at `width`x`height`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn panel_basis(width: u32, height: u32) -> (u32, u32) {
    PANEL_SIZE_PX.get().copied().unwrap_or((width, height))
}

pub fn panel_size_mm(width_px: u32, height_px: u32, hidpi: bool) -> (f64, f64) {
    if !hidpi {
        return (600.0, 338.0);
    }
    let aspect = f64::from(height_px.max(1)) / f64::from(width_px.max(1));
    (HIDPI_PANEL_WIDTH_MM, HIDPI_PANEL_WIDTH_MM * aspect)
}

/// HiDPI panel width. On macOS 26.6 a panel this wide selected the scaled
/// mode for framebuffers from 1440 to 4096 px wide (about 160 to 450 PPI);
/// 1280 px fell back to 1:1. Outside that range the display runs 1:1 and
/// `VirtualDisplay` reports it.
const HIDPI_PANEL_WIDTH_MM: f64 = 233.0;

/// Vendor id on every macrdp display descriptor ("macr"). The product id
/// varies (regular, HiDPI, test), so a display is recognised by vendor and
/// serial only.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const VENDOR_ID: u32 = 0x6D616372;

/// Vendor and serial a display reports; ours carry the descriptor's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayIdentity {
    pub vendor: u32,
    pub serial: u32,
}

impl DisplayIdentity {
    /// The identity this process gives its virtual display (see [`display_serial`]).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn ours() -> Self {
        Self {
            vendor: VENDOR_ID,
            serial: display_serial(),
        }
    }
}

/// The serial of this process's main virtual display, once it exists (0 before).
static DISPLAY_SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The serial a user's macrdp gives its main virtual display: the same on every
/// start, so macOS recognises the display it already knows. It used to be the pid,
/// and macOS keeps what it learns about each display for good (a ColorSync profile
/// in `/Library/ColorSync/Profiles/Displays`, its stored mode and arrangement), so
/// every start added a display macOS had never seen: a Mac mini had 164 macrdp
/// profiles. The user id keeps two accounts' servers (fast user switching) apart.
/// Bit 20 keeps it above every macOS pid (at most 99 999), the per-process fallback,
/// and below 2^24, so [`crate::multi_monitor::extra_serial`] can put an index in the
/// top byte.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn stable_serial(uid: u32) -> u32 {
    0x0010_0000 | (uid & 0x000F_FFFF)
}

/// The main virtual display's serial: the one it was created with, else (before it
/// exists) the stable one this process will try first.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn display_serial() -> u32 {
    match DISPLAY_SERIAL.load(std::sync::atomic::Ordering::Relaxed) {
        0 => stable_serial(unsafe { libc::getuid() }),
        serial => serial,
    }
}

/// The serials to create the main virtual display with, in order: the stable one,
/// then the pid, for when another macrdp of this user already holds the stable
/// identity (macOS rejects a second display with the same vendor, product and
/// serial).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn serial_candidates(uid: u32, pid: u32) -> [u32; 2] {
    [stable_serial(uid), pid]
}

/// One online display, as the virtual display lookup sees it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnlineDisplay {
    pub id: u32,
    pub identity: DisplayIdentity,
    pub builtin: bool,
    pub size_px: (u32, u32),
}

/// The virtual display's id among `online`: the cached id while it is still ours, else the
/// live handle's (0 when unknown), else the only display with our vendor and serial, else the
/// only external display of `size_px`. `None` while it is gone. Used both when a capture starts
/// and when one reopens after SCK stopped it, so the two always agree.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn pick_display_id(
    cached: u32,
    live: u32,
    online: &[OnlineDisplay],
    ours: DisplayIdentity,
    size_px: (u32, u32),
) -> Option<u32> {
    // A virtual display's reported identity can differ from the one we created, so a display
    // is only disowned when it is clearly another macrdp process's.
    let another_macrdp =
        |d: &OnlineDisplay| d.identity.vendor == ours.vendor && d.identity.serial != ours.serial;
    let online_ours = |id: u32| id != 0 && online.iter().any(|d| d.id == id && !another_macrdp(d));
    if online_ours(cached) {
        return Some(cached);
    }
    if online_ours(live) {
        return Some(live);
    }
    let unique = |f: &dyn Fn(&OnlineDisplay) -> bool| {
        let mut it = online.iter().filter(|d| f(d));
        match (it.next(), it.next()) {
            (Some(d), None) => Some(d.id),
            _ => None,
        }
    };
    unique(&|d| d.identity.vendor == ours.vendor && d.identity.serial == ours.serial)
        .or_else(|| unique(&|d| !d.builtin && d.size_px == size_px && !another_macrdp(d)))
}

/// The mirror helper's argument: `id:master,...` (see `mirror_displays`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mirror_spec(mirrors: &[(u32, u32)]) -> String {
    mirrors
        .iter()
        .map(|(id, master)| format!("{id}:{master}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Reads [`mirror_spec`] back; `None` when any part of it is malformed.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_mirror_spec(spec: &str) -> Option<Vec<(u32, u32)>> {
    spec.split(',')
        .map(|item| {
            let (id, master) = item.split_once(':')?;
            Some((id.parse().ok()?, master.parse().ok()?))
        })
        .collect()
}

/// Where to put the physical panels while the virtual display sits at (0,0)
/// as main: stacked ABOVE it. `vd_width` is the virtual display's width and
/// `panels` is `(id, width, height)`, both in points; the result is
/// `(id, x, y)` origins.
///
/// The Dock sits on the left, bottom or right edge of whichever display has
/// that edge free, so a panel beside the virtual display takes that edge.
/// With the panels to the right (the old layout), a right-side Dock went onto
/// the hidden panel and never showed at the remote screen's right edge. Above
/// leaves all three Dock edges free.
///
/// A hot corner also stops working at any corner a panel touches (measured:
/// the right-hand layout killed top-right, a diagonal one top-left). So the
/// first panel is centered over the top edge when it is narrower than the
/// virtual display, which leaves all four corners free. A panel too wide for
/// that goes diagonally above-left instead, touching only the top-left corner
/// (centering it would cover both top corners); macOS keeps a corner-only
/// layout as set. Further panels stack above the previous one, centered on
/// it, so they never touch the virtual display. Measured live on macOS 26,
/// 2026-11-27: the Dock on the virtual display for left, bottom and right in
/// both layouts, and every corner live with the centered one.
pub fn aside_origins(vd_width: i32, panels: &[(u32, i32, i32)]) -> Vec<(u32, i32, i32)> {
    let mut prev: Option<(i32, i32, i32)> = None; // (x, y, width)
    panels
        .iter()
        .map(|&(id, w, h)| {
            let (w, h) = (w.max(1), h.max(1));
            let (x, y) = match prev {
                // At least one point of the top edge stays free on each side.
                None if w <= vd_width - 2 => ((vd_width - w) / 2, -h),
                None => (-w, -h),
                Some((px, py, pw)) => (px + (pw - w) / 2, py - h),
            };
            prev = Some((x, y, w));
            (id, x, y)
        })
        .collect()
}

/// Where the virtual display goes when the panels `moved` are put aside: (0, 0),
/// as main, unless another screen is main (`main`), which stays so. That is a
/// monitor the user has as the main screen; `at` is where the display is now.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn aside_anchor(vd: u32, main: u32, moved: &[u32], at: (i32, i32)) -> (i32, i32) {
    if main == vd || moved.contains(&main) {
        (0, 0)
    } else {
        at
    }
}

/// The online displays, in order, and where the virtual display is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub displays: Vec<u32>,
    pub vd_origin: (i32, i32),
}

impl Layout {
    /// Whether a monitor plugged in or unplugged since `before` made macOS move
    /// the virtual display. Windows can keep their coordinates, and are then on
    /// another screen. Its being moved alone isn't enough: macrdp does that too.
    pub fn left_windows_behind(&self, before: &Layout) -> bool {
        self.displays != before.displays && self.vd_origin != before.vd_origin
    }
}

/// Old virtual display ids and the ids WindowServer re-registered them under.
static ID_REMAP: std::sync::Mutex<Vec<(u32, u32)>> = std::sync::Mutex::new(Vec::new());

/// Follows `remap` from `id` to the newest id; stops on a cycle.
pub fn follow_remap(remap: &[(u32, u32)], id: u32) -> u32 {
    let mut current = id;
    for _ in 0..=remap.len() {
        match remap.iter().rev().find(|&&(old, _)| old == current) {
            Some(&(_, new)) if new != current => current = new,
            _ => break,
        }
    }
    current
}

/// Maps a possibly stale virtual display id to its current one.
pub fn current_id(id: u32) -> u32 {
    follow_remap(&ID_REMAP.lock().unwrap_or_else(|e| e.into_inner()), id)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn record_id_change(old: u32, new: u32) {
    if old == new {
        return;
    }
    let mut remap = ID_REMAP.lock().unwrap_or_else(|e| e.into_inner());
    remap.retain(|&(o, _)| o != old && o != new);
    remap.push((old, new));
    tracing::warn!(old, new, "virtual display re-registered under a new id");
}

/// Wakes a sleeping display the way a local keypress does, without unlocking.
#[cfg(target_os = "macos")]
pub fn wake_display() {
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};
    use std::sync::atomic::{AtomicU32, Ordering};

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionDeclareUserActivity(
            name: CFStringRef,
            user_type: u32,
            assertion_id: *mut u32,
        ) -> i32;
    }
    // Reusing the id refreshes one assertion instead of piling up new ones.
    static ASSERTION: AtomicU32 = AtomicU32::new(0);
    let name = CFString::new("macrdp client connected");
    let mut id = ASSERTION.load(Ordering::Relaxed);
    // 0 is kIOPMUserActiveLocal.
    let r = unsafe { IOPMAssertionDeclareUserActivity(name.as_concrete_TypeRef(), 0, &mut id) };
    if r == 0 {
        ASSERTION.store(id, Ordering::Relaxed);
    } else {
        tracing::warn!(ioreturn = r, "IOPMAssertionDeclareUserActivity failed");
    }
}

#[cfg(not(target_os = "macos"))]
pub fn wake_display() {}

/// Whether any online display is asleep. Online, not active: while the
/// displays sleep none of them is active (measured on the mini, macOS 26.5:
/// the active list was empty, both displays online and asleep).
#[cfg(target_os = "macos")]
pub fn any_display_asleep() -> bool {
    extern "C" {
        fn CGDisplayIsAsleep(display: u32) -> u32;
    }
    macos::online_displays()
        .map(|ids| {
            ids.into_iter()
                .any(|id| unsafe { CGDisplayIsAsleep(id) } != 0)
        })
        .unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
pub fn any_display_asleep() -> bool {
    false
}

/// Wakes the displays and waits up to `timeout` for them to come up.
/// Does nothing while every display is awake, so the Mac's idle timers aren't reset.
pub fn wake_displays_and_wait(timeout: std::time::Duration) {
    if !any_display_asleep() {
        return;
    }
    wake_display();
    let deadline = std::time::Instant::now() + timeout;
    while any_display_asleep() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    tracing::info!(
        still_asleep = any_display_asleep(),
        "woke the displays for a client"
    );
}

#[cfg(target_os = "macos")]
mod macos {
    use super::Unmirror;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::{anyhow, Context, Result};
    use core_graphics::display::{
        CGConfigureOption, CGDirectDisplayID, CGDisplay, CGDisplayCapture, CGDisplayRelease,
        CGError,
    };

    use super::private_api;

    // Brief pause between CGConfigure transactions so SkyLight has a moment
    // to propagate the previous commit before we open the next one. The
    // complete call returns as soon as the transaction is queued, not when
    // it's fully applied — back-to-back configures on the same display can
    // race and reject the second with CGError 1001.
    const TX_SETTLE: Duration = Duration::from_millis(200);

    /// Adds the moves that put `physicals` above the virtual display `vd`,
    /// which the same transaction puts at (0,0) (see `super::aside_origins`).
    fn configure_physicals_aside(
        config: &core_graphics::display::CGDisplayConfigRef,
        vd: u32,
        physicals: impl IntoIterator<Item = u32>,
    ) -> Result<()> {
        let sizes: Vec<(u32, i32, i32)> = physicals
            .into_iter()
            .map(|id| {
                let s = CGDisplay::new(id).bounds().size;
                (id, s.width.round() as i32, s.height.round() as i32)
            })
            .collect();
        for (id, x, y) in super::aside_origins(
            CGDisplay::new(vd).bounds().size.width.round() as i32,
            &sizes,
        ) {
            CGDisplay::new(id)
                .configure_display_origin(config, x, y)
                .map_err(|e| {
                    anyhow!("CGConfigureDisplayOrigin(physical {id}, {x}, {y}): CGError {e}")
                })?;
        }
        Ok(())
    }

    /// Moves `physicals` back to where `aside_origins` puts them for the
    /// virtual display's CURRENT width, with the virtual display at (0,0), or
    /// where it is when a monitor of the user's is main (`aside_anchor`). One
    /// that mirrors another screen has no place of its own and is left alone.
    /// For a live re-mode: install placed the panels for the width at connect,
    /// and a client that shrinks the virtual display below a centred panel's
    /// width would leave that panel covering both top corners (or beside the
    /// virtual display, taking a Dock edge). Returns whether anything moved;
    /// with every display already in place it opens no transaction, since a
    /// reconfiguration resets the capture-primary gamma blanking.
    pub(super) fn reposition_physicals_aside(vd: u32, physicals: &[u32]) -> Result<bool> {
        let physicals: Vec<u32> = physicals
            .iter()
            .copied()
            .filter(|&id| CGDisplay::new(id).mirrors_display() == 0)
            .collect();
        if physicals.is_empty() {
            return Ok(false);
        }
        let vd_display = CGDisplay::new(vd);
        let vd_bounds = vd_display.bounds();
        let sizes: Vec<(u32, i32, i32)> = physicals
            .iter()
            .map(|&id| {
                let s = CGDisplay::new(id).bounds().size;
                (id, s.width.round() as i32, s.height.round() as i32)
            })
            .collect();
        let vd_at = (
            vd_bounds.origin.x.round() as i32,
            vd_bounds.origin.y.round() as i32,
        );
        let anchor = super::aside_anchor(vd, CGDisplay::main().id, &physicals, vd_at);
        let want: Vec<(u32, i32, i32)> =
            super::aside_origins(vd_bounds.size.width.round() as i32, &sizes)
                .into_iter()
                .map(|(id, x, y)| (id, anchor.0 + x, anchor.1 + y))
                .collect();
        let vd_in_place = vd_at == anchor;
        let panels_in_place = want.iter().all(|&(id, x, y)| {
            let o = CGDisplay::new(id).bounds().origin;
            (o.x.round() as i32, o.y.round() as i32) == (x, y)
        });
        if vd_in_place && panels_in_place {
            return Ok(false);
        }
        // In a helper process, like every arrangement made after a re-mode: a
        // configuration made in macrdp's own process freezes its view of the
        // display. Doing this in-process (live 2026-11-28) left macrdp reading
        // the virtual display at the size it had then, so the next resize that
        // worked (system_profiler showed the new mode) looked failed to it.
        // For the session, like the install transactions it re-runs: an
        // app-scoped one would end with the helper.
        let mut origins = vec![(vd, anchor.0, anchor.1)];
        origins.extend(want);
        arrange_displays_for_session(&origins)
            .context("re-placing the hidden panels for the new width")?;
        Ok(true)
    }

    /// Set true by `DetachedPrimary::drop` when its re-enable transaction is
    /// exhausted (the panel is left disabled). On macOS 26.x the CGS app-scoped
    /// display *disable* is not reversible in-process — only the process exiting
    /// (which closes our CGS connection) reverts it — so a disconnect that hits
    /// this leaves the built-in panel dark until macrdp restarts (#168). The
    /// overlay watcher reads-and-clears this after `drop`, and under launchd
    /// deliberately exits so KeepAlive restarts a fresh process (panel back in
    /// ~2-3 s) instead of leaving it dark indefinitely. Process-global because
    /// detach is single-instance and `Drop` can't return a value to the
    /// (guard-type-generic) watcher.
    static DETACH_REENABLE_FAILED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Display id of the HiDPI virtual display (0 = none). The capture path
    /// needs the display's backing pixel size, and `CGDisplayCopyDisplayMode`
    /// returns nothing for a virtual display, so the scale is recorded here
    /// when the display is created. Process-global because there is at most
    /// one macrdp virtual display per process.
    static HIDPI_DISPLAY_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// Whether `display_id` is macrdp's virtual display running HiDPI (2×
    /// pixels per point) via `--virtual-display-hidpi`.
    pub fn is_hidpi_virtual_display(display_id: u32) -> bool {
        display_id != 0 && HIDPI_DISPLAY_ID.load(std::sync::atomic::Ordering::Relaxed) == display_id
    }

    /// Drops `display_id` from the HiDPI registry (it was replaced).
    fn forget_scale(display_id: u32) {
        let _ = HIDPI_DISPLAY_ID.compare_exchange(
            display_id,
            0,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// First argument that turns the binary into a one-shot helper: select
    /// the display mode given by the next argument (`id,width,height,pixel
    /// width`, sizes in points) and exit. See `select_mode_out_of_process`.
    pub const SELECT_MODE_ARG: &str = "--select-display-mode";

    /// Carries the same spec to a test binary acting as the helper.
    #[cfg(test)]
    pub(super) const TEST_SELECT_MODE_ENV: &str = "MACRDP_TEST_SELECT_MODE";

    const HELPER_SELECTED: i32 = 0;
    const HELPER_NOT_LISTED: i32 = 3;

    /// Body of the helper process. Returns its exit code.
    pub fn run_select_mode_helper(spec: &str) -> i32 {
        let v: Vec<u32> = spec.split(',').filter_map(|x| x.parse().ok()).collect();
        let &[display, w, h, px_w] = v.as_slice() else {
            eprintln!("{SELECT_MODE_ARG}: expected id,width,height,pixel-width, got {spec:?}");
            return 2;
        };
        match private_api::select_mode(display, w, h, px_w) {
            Ok(true) => HELPER_SELECTED,
            Ok(false) => HELPER_NOT_LISTED,
            Err(e) => {
                eprintln!("{SELECT_MODE_ARG}: {e:#}");
                1
            }
        }
    }

    /// The display helpers (mode selection, arrangement) are waited for on the
    /// thread that serves RDP, so one stuck in a display reconfiguration must
    /// not hold it forever. They normally finish within a second.
    const DISPLAY_HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    /// Select a mode from the display's own list, in a short-lived helper
    /// process. `Ok(false)` when the display doesn't list it.
    ///
    /// It has to be another process: once a process has configured a display
    /// this way, its own `CGDisplayBounds` / `CGDisplayCopyDisplayMode` stay
    /// on that mode for good while the display goes on changing (observed on
    /// macOS 26.6.2), and capture and input read those.
    fn select_mode_out_of_process(display: u32, w: u32, h: u32, px_w: u32) -> Result<bool> {
        let spec = format!("{display},{w},{h},{px_w}");
        let exe = std::env::current_exe().context("locating the macrdp binary")?;
        let mut cmd = std::process::Command::new(exe);
        #[cfg(not(test))]
        cmd.arg(SELECT_MODE_ARG).arg(&spec);
        #[cfg(test)]
        cmd.args([
            "--exact",
            "virtual_display::tests::select_mode_helper",
            "--ignored",
        ])
        .env(TEST_SELECT_MODE_ENV, &spec);
        let out = crate::command::run_with_timeout(cmd, DISPLAY_HELPER_TIMEOUT)
            .map_err(|e| anyhow!("display-mode helper: {e}"))?;
        match out.status.code() {
            Some(HELPER_SELECTED) => Ok(true),
            Some(HELPER_NOT_LISTED) => Ok(false),
            _ => Err(anyhow!(
                "display-mode helper failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    /// Stops `display_id` (the virtual display) mirroring another display.
    /// Opening a MacBook's lid can make the virtual display a hardware mirror
    /// of the built-in panel, and ScreenCaptureKit lists only a mirror set's
    /// master, so a mirrored virtual display can't be captured.
    /// [`restore_unmirrored`] puts it back when the last client leaves. Called through [`VirtualDisplay::unmirror`]
    /// and `begin_unmirror`, which keep the display's recorded state in step.
    /// Returns the display it was mirroring, `None` when it mirrored nothing.
    /// This process may see the change a moment later: see
    /// [`wait_until_unmirrored`].
    fn request_unmirror(display_id: u32) -> Result<Option<u32>> {
        let vd = CGDisplay::new(display_id);
        let master = vd.mirrors_display();
        if master == 0 {
            return Ok(None);
        }
        mirror_displays(&[(display_id, 0)]).context("un-mirroring the virtual display")?;
        Ok(Some(master))
    }

    /// Waits up to a second for a requested un-mirror to show.
    pub fn wait_until_unmirrored(display_id: u32) {
        for _ in 0..20 {
            if CGDisplay::new(display_id).mirrors_display() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The display the virtual display was mirroring when an un-mirror
    /// broke the mirror, and when. [`restore_unmirrored`] puts the mirror back
    /// when the last client leaves.
    static UNMIRRORED: std::sync::Mutex<Option<(u32, std::time::Instant)>> =
        std::sync::Mutex::new(None);

    fn unmirrored() -> std::sync::MutexGuard<'static, Option<(u32, std::time::Instant)>> {
        UNMIRRORED.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How long ago the mirror [`restore_unmirrored`] would put back was
    /// broken; `None` when there is none.
    pub fn unmirrored_ago() -> Option<Duration> {
        (*unmirrored()).map(|(_, at)| at.elapsed())
    }

    /// Puts back a mirror [`VirtualDisplay::unmirror`] broke, so the display
    /// the virtual display was mirroring (the built-in panel) is main again.
    /// macOS draws the lock screen on the main display, and while the virtual
    /// display was main after an un-mirror, a lock after disconnect put the
    /// password prompt where nobody could see it (seen live 2026-12-17). Run
    /// on the last client's disconnect, before any lock. Skipped (and
    /// forgotten) when that display has gone offline, e.g. the lid closed
    /// (macOS mirrors again by itself when it comes back), and when it mirrors
    /// the virtual display now: one direction only, and that one is the
    /// shield's (see `remirror_onto_vd`). Returns whether a mirror was restored.
    pub fn restore_unmirrored(vd_id: u32) -> bool {
        let Some((master, _)) = unmirrored().take() else {
            return false;
        };
        let vd_id = super::current_id(vd_id);
        if let Err(why) = super::can_remirror(
            vd_id,
            master,
            CGDisplay::new(master).mirrors_display(),
            &online_display_ids(),
        ) {
            tracing::info!(
                master,
                display_id = vd_id,
                "not re-mirroring the virtual display: {why}"
            );
            return false;
        }
        match mirror_displays(&[(vd_id, master)]) {
            Ok(()) => {
                tracing::info!(
                    master,
                    display_id = vd_id,
                    "re-mirrored the virtual display onto the display it was mirroring, \
                     so that display is main again (and shows the lock screen)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = ?e, "re-mirroring the virtual display failed");
                false
            }
        }
    }

    /// Read-and-clear the "detach left the physical panel stuck-disabled" flag
    /// (see [`DETACH_REENABLE_FAILED`]). Returns true at most once per failure.
    pub fn take_detach_reenable_failed() -> bool {
        DETACH_REENABLE_FAILED.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the local macOS session is currently screen-locked —
    /// `None` when the underlying private-API lookup itself failed (this
    /// is NOT the same as "not locked"; see the call sites in main.rs for
    /// why the distinction matters). Thin re-export of the quarantined
    /// private-API touch — see `private_api::screen_is_locked` for the
    /// mechanism and its maintenance/fallback notes.
    pub fn screen_is_locked() -> Option<bool> {
        private_api::screen_is_locked()
    }

    /// Whether macrdp's login session is the one on the Mac's screen; `None`
    /// when that can't be read. See `private_api::session_on_console`.
    pub fn session_on_console() -> Option<bool> {
        private_api::session_on_console()
    }

    /// Bring `pid` to the front without making it open a window (a
    /// windowless Finder). See `private_api::activate_without_windows`.
    pub fn activate_without_windows(pid: libc::pid_t) -> bool {
        private_api::activate_without_windows(pid)
    }

    /// How the virtual display lookup sees display `id`.
    pub fn online_display(id: CGDirectDisplayID) -> super::OnlineDisplay {
        extern "C" {
            fn CGDisplayVendorNumber(display: CGDirectDisplayID) -> u32;
            fn CGDisplaySerialNumber(display: CGDirectDisplayID) -> u32;
        }
        let d = CGDisplay::new(id);
        let size_px = d.display_mode().map_or((0, 0), |m| {
            (m.pixel_width() as u32, m.pixel_height() as u32)
        });
        super::OnlineDisplay {
            id,
            identity: unsafe {
                super::DisplayIdentity {
                    vendor: CGDisplayVendorNumber(id),
                    serial: CGDisplaySerialNumber(id),
                }
            },
            builtin: d.is_builtin(),
            size_px,
        }
    }

    /// Every online display's id (an empty list if the query fails).
    pub fn online_display_ids() -> Vec<u32> {
        online_displays().unwrap_or_default()
    }

    /// Whether some other online display is a hardware mirror of `id`.
    pub fn is_mirrored_onto(id: u32) -> bool {
        online_display_ids()
            .into_iter()
            .any(|d| d != id && CGDisplay::new(d).mirrors_display() == id)
    }

    /// The right edge (global points) of the online displays not in
    /// `exclude`; 0 if there are none.
    pub fn right_edge_excluding(exclude: &[u32]) -> f64 {
        online_displays()
            .unwrap_or_default()
            .into_iter()
            .filter(|id| !exclude.contains(id))
            .map(|id| {
                let b = CGDisplay::new(id).bounds();
                b.origin.x + b.size.width
            })
            .fold(0.0, f64::max)
    }

    /// First argument that turns the binary into a one-shot helper: move
    /// the displays given by the next argument (`id:x:y,id:x:y,...`, global
    /// points) and exit. See `arrange_displays`.
    pub const ARRANGE_ARG: &str = "--arrange-displays";

    /// Optional third argument of the arrange helper: complete the
    /// configuration for the login session instead of the helper's own
    /// lifetime (see `arrange_displays_for_session`).
    pub const FOR_SESSION_ARG: &str = "--for-session";

    /// Carry the same arguments to a test binary acting as the helper.
    #[cfg(test)]
    pub(super) const TEST_ARRANGE_ENV: &str = "MACRDP_TEST_ARRANGE";
    #[cfg(test)]
    pub(super) const TEST_ARRANGE_FOR_SESSION_ENV: &str = "MACRDP_TEST_ARRANGE_FOR_SESSION";

    /// Body of the arrange helper process. Returns its exit code.
    pub fn run_arrange_helper(spec: &str, for_session: bool) -> i32 {
        let parsed: Option<Vec<(u32, i32, i32)>> = spec
            .split(',')
            .map(|item| {
                let mut f = item.split(':');
                Some((
                    f.next()?.parse().ok()?,
                    f.next()?.parse().ok()?,
                    f.next()?.parse().ok()?,
                ))
            })
            .collect();
        let Some(origins) = parsed else {
            eprintln!("{ARRANGE_ARG}: expected id:x:y,..., got {spec:?}");
            return 2;
        };
        match arrange_in_process(&origins, for_session) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{ARRANGE_ARG}: {e:#}");
                1
            }
        }
    }

    /// Moves each `(display id, x, y)` to its origin in the global display
    /// space (points), in one transaction, in a short-lived helper process.
    ///
    /// Another process, like `select_mode_out_of_process`: after macrdp
    /// configured displays itself, its own view of the main display stayed
    /// frozen, so a later re-mode that had worked (system_profiler showed the
    /// new size) looked failed to macrdp, and input mapped with the old
    /// bounds (seen live 2026-11-25). App-scoped in the helper, so it outlives
    /// the helper only as a process-less arrangement macOS keeps until the
    /// next reconfiguration; every multi-monitor setup re-arranges after a
    /// re-mode.
    pub fn arrange_displays(origins: &[(u32, i32, i32)]) -> Result<()> {
        arrange_out_of_process(origins, false)
    }

    /// Like [`arrange_displays`], but the arrangement lasts for the login
    /// session. An app-scoped one ends with the helper process, which undid
    /// moving a virtual display to (0,0) as the main display at once (live
    /// 2026-11-26, `--main-display-while-connected`), as it did for the
    /// headless modes (#161). The virtual displays still go with macrdp, so
    /// after a crash macOS makes the remaining physical display main again; an
    /// odd arrangement of several physical displays lasts until logout at worst.
    pub fn arrange_displays_for_session(origins: &[(u32, i32, i32)]) -> Result<()> {
        arrange_out_of_process(origins, true)
    }

    fn arrange_out_of_process(origins: &[(u32, i32, i32)], for_session: bool) -> Result<()> {
        if origins.is_empty() {
            return Ok(());
        }
        let spec = origins
            .iter()
            .map(|(id, x, y)| format!("{id}:{x}:{y}"))
            .collect::<Vec<_>>()
            .join(",");
        let exe = std::env::current_exe().context("locating the macrdp binary")?;
        let mut cmd = std::process::Command::new(exe);
        #[cfg(not(test))]
        {
            cmd.arg(ARRANGE_ARG).arg(&spec);
            if for_session {
                cmd.arg(FOR_SESSION_ARG);
            }
        }
        #[cfg(test)]
        cmd.args([
            "--exact",
            "virtual_display::tests::arrange_helper",
            "--ignored",
        ])
        .env(TEST_ARRANGE_ENV, &spec)
        .env(TEST_ARRANGE_FOR_SESSION_ENV, for_session.to_string());
        let out = crate::command::run_with_timeout(cmd, DISPLAY_HELPER_TIMEOUT)
            .map_err(|e| anyhow!("display-arrange helper: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(anyhow!(
                "display-arrange helper failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    /// First argument that turns the binary into a one-shot helper: set what
    /// the displays in the next argument (`id:master,...`, master 0 = mirror
    /// nothing) mirror, and exit. See `mirror_displays`.
    pub const MIRROR_ARG: &str = "--mirror-displays";

    /// Carries the same spec to a test binary acting as the helper.
    #[cfg(test)]
    pub(super) const TEST_MIRROR_ENV: &str = "MACRDP_TEST_MIRROR";

    /// Body of the mirror helper process. Returns its exit code.
    pub fn run_mirror_helper(spec: &str) -> i32 {
        let Some(mirrors) = super::parse_mirror_spec(spec) else {
            eprintln!("{MIRROR_ARG}: expected id:master,..., got {spec:?}");
            return 2;
        };
        match mirror_in_process(&mirrors) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{MIRROR_ARG}: {e:#}");
                1
            }
        }
    }

    /// Makes each `(display id, master)` mirror its master (0 = nothing), in
    /// one transaction, in a short-lived helper process.
    ///
    /// Another process, like `arrange_displays`: a mirror change made in
    /// macrdp's own process freezes its view of the displays. It then read the
    /// virtual display at its old size after every re-mode, so clicks landed
    /// in the wrong place, and it couldn't break the mirror for the shield
    /// (seen live 2026-12-29; `mirror_changes_keep_the_view_live`). For the
    /// login session, since an app-scoped change would end with the helper.
    /// After a crash the virtual display is gone and its mirrors with it.
    pub(super) fn mirror_displays(mirrors: &[(u32, u32)]) -> Result<()> {
        if mirrors.is_empty() {
            return Ok(());
        }
        let spec = super::mirror_spec(mirrors);
        let exe = std::env::current_exe().context("locating the macrdp binary")?;
        let mut cmd = std::process::Command::new(exe);
        #[cfg(not(test))]
        cmd.arg(MIRROR_ARG).arg(&spec);
        #[cfg(test)]
        cmd.args([
            "--exact",
            "virtual_display::tests::mirror_helper",
            "--ignored",
        ])
        .env(TEST_MIRROR_ENV, &spec);
        let out = crate::command::run_with_timeout(cmd, DISPLAY_HELPER_TIMEOUT)
            .map_err(|e| anyhow!("display-mirror helper: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(anyhow!(
                "display-mirror helper failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    fn mirror_in_process(mirrors: &[(u32, u32)]) -> Result<()> {
        let Some(&(first, _)) = mirrors.first() else {
            return Ok(());
        };
        let any = CGDisplay::new(first);
        let config = any
            .begin_configuration()
            .map_err(|e| anyhow!("CGBeginDisplayConfiguration (mirror): CGError {e}"))?;
        for &(id, master) in mirrors {
            // CGDisplay 0 is kCGNullDirectDisplay: mirror nothing.
            if let Err(e) = CGDisplay::new(id)
                .configure_display_mirror_of_display(&config, &CGDisplay::new(master))
            {
                let _ = any.cancel_configuration(&config);
                return Err(anyhow!(
                    "CGConfigureDisplayMirrorOfDisplay({id} of {master}): CGError {e}"
                ));
            }
        }
        any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (mirror): CGError {e}"))
    }

    fn arrange_in_process(origins: &[(u32, i32, i32)], for_session: bool) -> Result<()> {
        let Some(&(first, _, _)) = origins.first() else {
            return Ok(());
        };
        let any = CGDisplay::new(first);
        let config = any
            .begin_configuration()
            .map_err(|e| anyhow!("CGBeginDisplayConfiguration (arrange): CGError {e}"))?;
        for &(id, x, y) in origins {
            if let Err(e) = CGDisplay::new(id).configure_display_origin(&config, x, y) {
                let _ = any.cancel_configuration(&config);
                return Err(anyhow!(
                    "CGConfigureDisplayOrigin(display={id}, {x}, {y}) (arrange): CGError {e}"
                ));
            }
        }
        let scope = if for_session {
            CGConfigureOption::ConfigureForSession
        } else {
            CGConfigureOption::ConfigureForAppOnly
        };
        any.complete_configuration(&config, scope)
            .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (arrange): CGError {e}"))
    }

    // CGGetOnlineDisplayList is a public CoreGraphics symbol but isn't in the
    // core-graphics crate. "Online" includes both active displays and any
    // online-but-currently-disabled displays — which is exactly the set we
    // need to look at when recovering from a prior install/drop that left a
    // physical display stuck disabled.
    pub(super) fn online_displays() -> Result<Vec<CGDirectDisplayID>, CGError> {
        extern "C" {
            fn CGGetOnlineDisplayList(
                max_displays: u32,
                online_displays: *mut CGDirectDisplayID,
                display_count: *mut u32,
            ) -> CGError;
        }
        unsafe {
            let mut count: u32 = 0;
            let r = CGGetOnlineDisplayList(0, std::ptr::null_mut(), &mut count);
            if r != 0 {
                return Err(r);
            }
            let mut buf: Vec<CGDirectDisplayID> = vec![0; count as usize];
            let mut got: u32 = 0;
            let r = CGGetOnlineDisplayList(count, buf.as_mut_ptr(), &mut got);
            if r != 0 {
                return Err(r);
            }
            buf.truncate(got as usize);
            Ok(buf)
        }
    }

    pub struct VirtualDisplay {
        // RAII: dropped last so the CG handle is released after we've
        // logged anything we want to log about it.
        handle: Option<private_api::Handle>,
        display_id: u32,
        refresh_hz: u32,
        /// The descriptor serial: the stable per-user one (or the pid) for the
        /// main display, unique per display in a multi-monitor session. Identifies the display after
        /// WindowServer re-registers it (`refresh_id`).
        serial: u32,
        /// The descriptor product id, when not the default for the mode
        /// (a multi-monitor session's extra displays).
        product: Option<u32>,
        origin_pts: (f64, f64),
        size_pts: (f64, f64),
        /// Created HiDPI (`--virtual-display-hidpi`): every mode is applied
        /// with `hiDPI=1` and only the point size changes. Whether macOS
        /// actually chose the scaled mode is recorded in `HIDPI_DISPLAY_ID`,
        /// which the capture path reads.
        hidpi: bool,
        /// Session pixels per UI point: 2 for a Retina client (the UI is laid
        /// out at half the session size), 1 for a 1x client (UI at the
        /// session size, captured down from the 2x backing). Always 1
        /// without `hidpi`.
        ui_scale: u32,
        /// Framebuffer size in pixels the display was last asked for. Kept
        /// separately from `size_pts × ui_scale` because an odd pixel count
        /// can't be halved exactly.
        mode_px: (u32, u32),
        /// The display it was asked to stop mirroring, until that shows.
        unmirroring: Option<u32>,
        /// The still-mirrored warning was logged since the last success.
        still_mirrored_warned: bool,
        /// Un-mirrored, and capture hasn't picked that up yet.
        unmirrored: bool,
    }

    /// How long a reading that matches the pre-resize bounds is treated as
    /// "not applied yet" rather than as the outcome of the new mode.
    const SETTLE: Duration = Duration::from_millis(1000);

    /// Point size of the mode for a `px`-pixel session at `ui_scale`.
    fn mode_points(px: u32, ui_scale: u32) -> u32 {
        (px / ui_scale.max(1)).max(1)
    }

    /// What a mode request actually produced.
    #[derive(Debug)]
    pub(super) enum Landed {
        /// The requested point size.
        Exact,
        /// HiDPI requested, but macOS chose the 1:1 duplicate at twice the
        /// point size (pixel density outside the band it accepts).
        OneToOne,
        /// HiDPI requested, but macOS chose the half-size HiDPI variant
        /// (W/2 points at W pixels) — see `resize`.
        HalfVariant,
        /// HiDPI requested, and the point size is right, but the display
        /// is 1:1 (W points at W pixels). `CGDisplayBounds` can't tell this
        /// from `Exact`; only the mode's pixel width can.
        Unscaled,
    }

    /// Classify one reading after a mode request for `mode` points.
    /// `pixel_w` is the current mode's pixel width when CoreGraphics
    /// reports one. `moved` = the bounds differ from before the request;
    /// `waited` = `SETTLE` has passed. A reading that matches the old mode
    /// may just be the old mode still showing, so outcomes that can't be
    /// told apart from it only count once the bounds moved or after a
    /// settle.
    pub(super) fn classify_landing(
        hidpi: bool,
        mode: (u32, u32),
        bounds: (u32, u32),
        pixel_w: Option<u32>,
        moved: bool,
        waited: bool,
    ) -> Option<Landed> {
        let settled = moved || waited;
        let (mode_w, mode_h) = mode;
        if !hidpi {
            return (bounds == mode).then_some(Landed::Exact);
        }
        if bounds == mode {
            return match pixel_w {
                Some(px) if px == 2 * mode_w => Some(Landed::Exact),
                // The point size is right but the pixels aren't 2x yet;
                // give it the full settle before calling it 1:1.
                Some(px) if px == mode_w && waited => Some(Landed::Unscaled),
                Some(_) => None,
                // No pixel reading: the 1:1 and 2x modes of this point size
                // look the same, so don't accept the old mode as the new.
                None => settled.then_some(Landed::Exact),
            };
        }
        // With a pixel reading, each outcome also has to have its own pixel
        // count, so a mode that simply didn't change isn't mistaken for one
        // (1920 points at 3840 pixels, left in place, reads as twice a
        // 960-point request).
        if settled && bounds == (mode_w * 2, mode_h * 2) && pixel_w.is_none_or(|px| px == bounds.0)
        {
            return Some(Landed::OneToOne);
        }
        if settled
            && bounds == (mode_w / 2, mode_h / 2)
            && pixel_w.is_none_or(|px| px == 2 * bounds.0)
        {
            return Some(Landed::HalfVariant);
        }
        None
    }

    /// After a HiDPI request for `mode` points landed on the 1:1 duplicate
    /// (`bounds` = twice the points, at one pixel per point), the HiDPI
    /// request whose 1:1 duplicate is the session size itself: half the
    /// points, rounded up.
    ///
    /// A small client (an iPhone asks for 952x509 at 1x) lands there because
    /// macOS won't scale such a small framebuffer. The duplicate it picks has
    /// twice the session's points, shrunk by half for the client, which blurs
    /// text; the 2x mode of those doubled points (tried first) still shrank
    /// 4x and drew the desktop at half size. Half the points lands on a 1:1
    /// mode at the session size, captured with no scaling: one desktop pixel
    /// per client pixel, at the 1x size the client asked for.
    pub(super) fn session_size_one_to_one_mode(
        hidpi: bool,
        mode: (u32, u32),
        bounds: (u32, u32),
    ) -> Option<(u32, u32)> {
        let doubled = (mode.0.checked_mul(2)?, mode.1.checked_mul(2)?);
        let half = (mode.0.div_ceil(2), mode.1.div_ceil(2));
        (hidpi && bounds == doubled && half.0 > 0 && half.1 > 0).then_some(half)
    }

    impl VirtualDisplay {
        /// Allocate a headless display for a `width × height`-pixel session
        /// at `refresh_hz` Hz. Refresh rate is mostly cosmetic — the RDP
        /// server's frame cadence is independent — but a real value
        /// keeps `Displays.app` from looking weird.
        ///
        /// Returns an Err with a clear "private API unavailable" message
        /// if any of the underlying CG symbols / Obj-C classes can't be
        /// resolved on this macOS version. Caller should treat that as
        /// "this feature isn't usable here," not a fatal bug.
        ///
        /// With `hidpi` the display is a Retina-style 2× display for its
        /// whole life, and `ui_scale` picks its point size (`width /
        /// ui_scale`). It is never switched to 1:1: on the dense panel HiDPI
        /// needs, a display created 1:1 comes up at a mode macOS picks itself,
        /// and switching a live one HiDPI → 1:1 left the desktop composited
        /// into a corner of the framebuffer.
        pub fn new(
            width: u32,
            height: u32,
            refresh_hz: u32,
            hidpi: bool,
            ui_scale: u32,
        ) -> Result<Self> {
            let [stable, pid] =
                super::serial_candidates(unsafe { libc::getuid() }, std::process::id());
            let vd = match Self::new_with_identity(
                width, height, refresh_hz, hidpi, ui_scale, stable, None,
            ) {
                Ok(vd) => vd,
                Err(error) => {
                    tracing::info!(
                        %error,
                        serial = stable,
                        "virtual display: the stable identity was refused (another macrdp of this \
                         user may hold it); using a per-process one"
                    );
                    Self::new_with_identity(width, height, refresh_hz, hidpi, ui_scale, pid, None)?
                }
            };
            super::DISPLAY_SERIAL.store(vd.serial, std::sync::atomic::Ordering::Relaxed);
            Ok(vd)
        }

        /// [`new`](Self::new) with the descriptor serial and, optionally,
        /// product id given: a multi-monitor session's extra displays each
        /// need their own of both (macOS remembers modes per vendor/product).
        #[allow(clippy::too_many_arguments)]
        pub fn new_with_identity(
            width: u32,
            height: u32,
            refresh_hz: u32,
            hidpi: bool,
            ui_scale: u32,
            serial: u32,
            product: Option<u32>,
        ) -> Result<Self> {
            let ui_scale = if hidpi { ui_scale.max(1) } else { 1 };
            let (mode_w, mode_h) = (mode_points(width, ui_scale), mode_points(height, ui_scale));
            let handle = private_api::create(
                mode_w,
                mode_h,
                refresh_hz,
                "macrdp",
                hidpi,
                hidpi,
                {
                    let (pw, ph) = super::panel_basis(width, height);
                    super::panel_size_mm(pw, ph, hidpi)
                },
                serial,
                product,
            )
            .context("creating virtual display")?;

            // CGDisplayBounds gives both the origin (in global point space)
            // and the point-space size. macOS auto-arranges new displays
            // off the right edge of the main panel by default; the origin
            // is what we add to mouse coords so CGEventPost lands events
            // on the vdisplay, not on the user's main screen.
            let id = handle.display_id();
            let bounds = CGDisplay::new(id).bounds();
            if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
                return Err(anyhow!(
                    "virtual display registered (id={id}) but CGDisplayBounds \
                     returned a zero-size rect — the system hasn't finished \
                     activating it yet"
                ));
            }

            let mut vd = Self {
                handle: Some(handle),
                display_id: id,
                refresh_hz,
                serial,
                product,
                origin_pts: (bounds.origin.x, bounds.origin.y),
                size_pts: (bounds.size.width, bounds.size.height),
                hidpi,
                ui_scale,
                mode_px: (width, height),
                unmirroring: None,
                still_mirrored_warned: false,
                unmirrored: false,
            };
            let (mode_w, quiet) = vd.fit_small_one_to_one(mode_w, mode_h);
            vd.record_scale(mode_w, quiet);
            Ok(vd)
        }

        /// If macOS just put a HiDPI request for `mode_w x mode_h` points on
        /// the 1:1 duplicate, ask for half the points so the duplicate macOS
        /// picks is the session size (see [`session_size_one_to_one_mode`]).
        /// Returns the point width to hand `record_scale`, and whether the
        /// display is now deliberately 1:1. When that doesn't land, the
        /// original request is re-applied, which lands on the doubled 1:1
        /// duplicate as before.
        fn fit_small_one_to_one(&mut self, mode_w: u32, mode_h: u32) -> (u32, bool) {
            let bounds = (self.size_pts.0 as u32, self.size_pts.1 as u32);
            let Some((half_w, half_h)) =
                session_size_one_to_one_mode(self.hidpi, (mode_w, mode_h), bounds)
            else {
                return (mode_w, false);
            };
            match self.apply_and_wait(half_w, half_h) {
                Ok(Landed::OneToOne) => {
                    tracing::info!(
                        requested_points = ?(mode_w, mode_h),
                        points = ?self.size_pts,
                        "--virtual-display-hidpi: macOS wouldn't scale this small size; running \
                         the display 1:1 at the session size instead, so it's captured without \
                         scaling"
                    );
                    return (self.size_pts.0 as u32, true);
                }
                Ok(landed) => tracing::info!(
                    points = ?(half_w, half_h),
                    ?landed,
                    "virtual display: the session-size 1:1 mode didn't take"
                ),
                Err(e) => tracing::info!(
                    points = ?(half_w, half_h),
                    error = %format!("{e:#}"),
                    "virtual display: the session-size 1:1 mode didn't take"
                ),
            }
            if let Err(e) = self.apply_and_wait(mode_w, mode_h) {
                tracing::warn!(
                    points = ?(mode_w, mode_h),
                    error = %format!("{e:#}"),
                    "virtual display: re-applying the mode after the 1:1 attempt failed"
                );
            }
            (mode_w, false)
        }

        /// Pixel width of the display's current mode, from
        /// `CGDisplayCopyDisplayMode`. `CGDisplayBounds` only gives points,
        /// which read the same for the 1:1 and 2x modes of one point size.
        fn pixel_width(&self) -> Option<u32> {
            CGDisplay::new(self.display_id)
                .display_mode()
                .map(|m| m.pixel_width() as u32)
                .filter(|&px| px > 0)
        }

        /// Work out which scale macOS actually gave the display after a mode
        /// was applied, from its point width. With HiDPI requested, macOS can
        /// still choose the 1:1 duplicate (twice the point size) when the
        /// panel density is out of range; the capture path has to know, so
        /// the shared registry follows what was chosen, not what was asked.
        /// `one_to_one_by_choice`: the display was put on 1:1 deliberately
        /// (`fit_small_one_to_one`), so the fallback warning doesn't apply.
        fn record_scale(&mut self, mode_w: u32, one_to_one_by_choice: bool) {
            let points_w = self.size_pts.0 as u32;
            let scaled = self.hidpi
                && points_w == mode_w
                && self.pixel_width().is_none_or(|px| px == 2 * points_w);
            if scaled {
                HIDPI_DISPLAY_ID.store(self.display_id, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            let _ = HIDPI_DISPLAY_ID.compare_exchange(
                self.display_id,
                0,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            );
            if self.hidpi && !one_to_one_by_choice {
                tracing::warn!(
                    requested_points = ?(mode_w, self.size_pts.1),
                    bounds = ?self.size_pts,
                    session_px = ?self.mode_px,
                    "--virtual-display-hidpi: macOS did not select the scaled mode for this \
                     size (pixel density out of range); the display is running 1:1"
                );
            }
        }

        /// Framebuffer size in pixels the display was last set to.
        /// The descriptor serial the display was created with.
        #[cfg(test)]
        pub fn serial(&self) -> u32 {
            self.serial
        }

        pub fn mode_px(&self) -> (u32, u32) {
            self.mode_px
        }

        /// Session pixels per UI point the display was last set to.
        pub fn ui_scale(&self) -> u32 {
            self.ui_scale
        }

        pub fn display_id(&self) -> u32 {
            self.display_id
        }

        /// Re-resolves the id WindowServer may have changed (seen across lock and display sleep).
        pub fn refresh_id(&mut self) -> Option<u32> {
            let live = self.handle.as_ref().map_or(0, |h| h.live_display_id());
            // A failed query says nothing about the display: keep the id we have.
            let online: Vec<_> = match online_displays() {
                Ok(ids) => ids.into_iter().map(online_display).collect(),
                Err(e) => {
                    tracing::warn!(
                        error = e,
                        "CGGetOnlineDisplayList failed; keeping the cached display id"
                    );
                    return Some(self.display_id);
                }
            };
            let size_px = self.backing_px();
            let id = super::pick_display_id(
                self.display_id,
                live,
                &online,
                super::DisplayIdentity {
                    vendor: super::VENDOR_ID,
                    serial: self.serial,
                },
                size_px,
            )?;
            if id != self.display_id {
                super::record_id_change(self.display_id, id);
                forget_scale(self.display_id);
                self.display_id = id;
                let b = CGDisplay::new(id).bounds();
                if b.size.width > 0.0 && b.size.height > 0.0 {
                    self.origin_pts = (b.origin.x, b.origin.y);
                    self.size_pts = (b.size.width, b.size.height);
                }
                // Record which scale the display has now under its new id, and
                // let the next sync re-apply the session's mode.
                self.record_scale(self.size_pts.0 as u32, false);
                self.mode_px = (0, 0);
            }
            Some(id)
        }

        /// Puts the display back at `width`x`height` pixels and `ui_scale`
        /// (its configured size) when another display mirrors it and the last
        /// client left it at a very different size, so the Mac's own screen
        /// isn't unreadable while no one is connected. On a MacBook with no external display the built-in panel
        /// mirrors the virtual display between sessions, at whatever size the
        /// last session left it (seen live 2026-12-18: 952x510 points after an
        /// iPhone client, lock screen included). Returns whether it re-moded.
        /// The next connection re-modes for its client as usual. That costs a
        /// returning client 2-3 s before its first frame (0.2-0.3 s without a
        /// re-mode, measured over 86 connections), so a size near the
        /// configured one is kept.
        pub fn restore_idle_size(
            &mut self,
            width: u32,
            height: u32,
            ui_scale: u32,
        ) -> Result<bool> {
            if !is_mirrored_onto(self.display_id) {
                return Ok(false);
            }
            let ui_scale = if self.hidpi { ui_scale.max(1) } else { 1 };
            let configured_pts = (
                f64::from(width) / f64::from(ui_scale),
                f64::from(height) / f64::from(ui_scale),
            );
            if !super::far_from_size(self.size_pts, configured_pts) {
                return Ok(false);
            }
            self.resize(width, height, ui_scale)?;
            Ok(true)
        }

        /// The framebuffer size in pixels: the session size last applied, else
        /// the point size at the scale macOS gave the display.
        fn backing_px(&self) -> (u32, u32) {
            if self.mode_px != (0, 0) {
                return self.mode_px;
            }
            let scale = if is_hidpi_virtual_display(self.display_id) {
                2
            } else {
                1
            };
            (
                self.size_pts.0 as u32 * scale,
                self.size_pts.1 as u32 * scale,
            )
        }

        /// Re-resolves the id, recreating the display if gone; returns whether the id moved.
        pub fn ensure_live(&mut self) -> Result<bool> {
            let before = self.display_id;
            // A display can be missing from the list for a moment (around a wake),
            // so look a few times before replacing it.
            let mut found = self.refresh_id().is_some();
            for _ in 0..3 {
                if found {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
                found = self.refresh_id().is_some();
            }
            if !found {
                tracing::warn!(
                    display_id = before,
                    "virtual display is gone; recreating it"
                );
                self.recreate()?;
            }
            Ok(self.display_id != before)
        }

        /// Breaks a mirror in which macOS made this display a copy of another
        /// one; returns whether it did. Opening a MacBook's lid while the
        /// virtual display is the only screen brings the built-in panel back
        /// as the mirror master with the virtual display mirroring it (seen
        /// live 2026-12-16), and ScreenCaptureKit then lists only the master,
        /// so every connection failed at display setup until a restart.
        /// A no-op when the display mirrors nothing, or is itself the master (SCK lists the master).
        ///
        /// Waits up to a second. The mid-session check (`mirror_watch.rs`)
        /// uses the two halves, so it doesn't hold the display's lock through
        /// the wait; capture learns of its un-mirrors from
        /// [`take_unmirrored`](Self::take_unmirrored).
        pub fn unmirror(&mut self) -> Result<Unmirror> {
            if self.begin_unmirror()? {
                wait_until_unmirrored(self.display_id);
            }
            Ok(self.finish_unmirror())
        }

        /// Asks macOS to stop the mirror, if there is one; returns whether it
        /// asked.
        pub fn begin_unmirror(&mut self) -> Result<bool> {
            let master = request_unmirror(self.display_id)?;
            if master.is_some() {
                self.unmirroring = master;
            }
            Ok(master.is_some())
        }

        /// Looks at what became of the last request.
        pub fn finish_unmirror(&mut self) -> Unmirror {
            let master = CGDisplay::new(self.display_id).mirrors_display();
            let outcome = super::unmirror_outcome(self.unmirroring, master);
            match outcome {
                Unmirror::NotMirrored => {}
                Unmirror::StillMirrored => {
                    // Once until it works: the mid-session check would repeat it.
                    if !std::mem::replace(&mut self.still_mirrored_warned, true) {
                        tracing::warn!(
                            display_id = self.display_id,
                            master,
                            "the virtual display is mirroring another display (the lid was \
                             probably opened), and it was still mirroring a second after \
                             asking macOS to stop; it can't be captured until it stops"
                        );
                    }
                }
                Unmirror::Done => {
                    let master = self.unmirroring.take().unwrap_or_default();
                    self.still_mirrored_warned = false;
                    *unmirrored() = Some((master, std::time::Instant::now()));
                    // As refresh_id does on an id change: while mirrored the
                    // display may have run at its master's mode, so read it
                    // again and let the next sync re-apply the session's mode.
                    self.refresh_bounds();
                    self.record_scale(self.size_pts.0 as u32, false);
                    self.mode_px = (0, 0);
                    self.unmirrored = true;
                    tracing::warn!(
                        display_id = self.display_id,
                        master,
                        origin_pts = ?self.origin_pts,
                        size_pts = ?self.size_pts,
                        "the virtual display was mirroring another display (the lid was \
                         probably opened); un-mirrored it so it can be captured"
                    );
                }
            }
            outcome
        }

        /// Whether the display was un-mirrored since the last call, so the
        /// capture side re-reads its size and placement.
        pub fn take_unmirrored(&mut self) -> bool {
            std::mem::take(&mut self.unmirrored)
        }

        /// Replaces the display with a fresh one of the same pixel size, HiDPI
        /// setting and UI scale. The recorded mode is cleared, so the next
        /// sync re-applies the session's mode.
        pub fn recreate(&mut self) -> Result<()> {
            let (width, height) = self.backing_px();
            let before = self.display_id;
            forget_scale(before);
            // WindowServer rejects our serial while the old display is alive.
            self.handle = None;
            *self = Self::new_with_identity(
                width,
                height,
                self.refresh_hz,
                self.hidpi,
                self.ui_scale,
                self.serial,
                self.product,
            )?;
            self.mode_px = (0, 0);
            super::record_id_change(before, self.display_id);
            Ok(())
        }

        /// Re-reads the display's position and size after something else
        /// moved it (a multi-monitor arrangement).
        pub fn refresh_bounds(&mut self) {
            let b = CGDisplay::new(self.display_id).bounds();
            if b.size.width > 0.0 && b.size.height > 0.0 {
                self.origin_pts = (b.origin.x, b.origin.y);
                self.size_pts = (b.size.width, b.size.height);
            }
        }

        pub fn origin_pts(&self) -> (f64, f64) {
            self.origin_pts
        }

        pub fn size_pts(&self) -> (f64, f64) {
            self.size_pts
        }

        /// Live-resize the display for a `width × height`-pixel session
        /// (client-driven session resize, or a new client). Re-applies
        /// settings with a single mode — the WindowServer treats it like a
        /// physical monitor changing resolution (windows re-layout, bounds
        /// update) — then polls `CGDisplayBounds` until the new size is
        /// visible. The display id is stable; the global-space origin can
        /// shift, so both cached values are refreshed. On a HiDPI display the
        /// mode is `width / ui_scale` points and stays HiDPI.
        pub fn resize(&mut self, width: u32, height: u32, ui_scale: u32) -> Result<()> {
            let ui_scale = if self.hidpi { ui_scale.max(1) } else { 1 };
            let (mode_w, mode_h) = (mode_points(width, ui_scale), mode_points(height, ui_scale));
            // Until this succeeds the display is in no known mode (a failure
            // can leave it on a variant, or half-way through the steps
            // below), so forget the last size. Otherwise a later request for
            // that same size would look already applied and skip the re-mode.
            self.mode_px = (0, 0);
            // After `applySettings:` macOS can keep the display on another
            // mode instead of the one applied: it stores a preferred mode per
            // display and restores it whenever the new mode list still has
            // it. That list holds more than the mode asked for (for 1920x1080
            // points it also has 960x540 points at 1920x1080 pixels), so a
            // display created at 960x540 points stayed there for a 1x
            // 1920x1080 client. Selecting the mode explicitly replaces the
            // stored one.
            // Plain 1:1 displays too: a multi-monitor extra display created at
            // 1280x720 stayed there when re-moded to 1366x768 (live
            // 2026-11-25), the larger mode's list still holding 1280x720.
            let mut taken = self.take_mode(mode_w, mode_h);
            if !taken {
                taken = self.select_mode(mode_w, mode_h);
            }
            if !taken {
                // The caller keeps serving from the display's current mode,
                // so report where it really is.
                let b = CGDisplay::new(self.display_id).bounds();
                self.origin_pts = (b.origin.x, b.origin.y);
                self.size_pts = (b.size.width, b.size.height);
                return Err(anyhow!(
                    "virtual display didn't take the mode for {mode_w}x{mode_h} points"
                ));
            }
            let (mode_w, quiet) = self.fit_small_one_to_one(mode_w, mode_h);
            self.mode_px = (width, height);
            self.ui_scale = ui_scale;
            self.record_scale(mode_w, quiet);
            Ok(())
        }

        /// Try to put the display on `mode_w × mode_h` points (2x-backed on a
        /// HiDPI display). Also true when macOS chose the 1:1 duplicate for
        /// pixel density, which `record_scale` reports, as before. Never
        /// fails outright: a request that errors or times out just didn't
        /// take. Refreshes the cached bounds.
        fn take_mode(&mut self, mode_w: u32, mode_h: u32) -> bool {
            match self.apply_and_wait(mode_w, mode_h) {
                Ok(landed) => matches!(landed, Landed::Exact | Landed::OneToOne),
                Err(e) => {
                    tracing::info!(
                        points = ?(mode_w, mode_h),
                        error = %format!("{e:#}"),
                        "virtual display: mode didn't take"
                    );
                    false
                }
            }
        }

        /// After `mode_w × mode_h` points was applied but macOS kept another
        /// mode, select it from the display's mode list: the 2x-backed one on
        /// a HiDPI display, the 1:1 one otherwise. False when it isn't listed
        /// or didn't land.
        fn select_mode(&mut self, mode_w: u32, mode_h: u32) -> bool {
            let before = CGDisplay::new(self.display_id).bounds().size;
            let before = (before.width as u32, before.height as u32);
            let pixel_w = if self.hidpi { 2 * mode_w } else { mode_w };
            let landed = select_mode_out_of_process(self.display_id, mode_w, mode_h, pixel_w)
                .and_then(|listed| {
                    if !listed {
                        return Err(anyhow!("the display doesn't list that mode"));
                    }
                    self.wait_landed(before, mode_w, mode_h)
                });
            match landed {
                Ok(landed) => {
                    tracing::info!(
                        points = ?(mode_w, mode_h),
                        pixel_w,
                        ?landed,
                        "virtual display kept its previous mode — selected the mode from its list"
                    );
                    matches!(landed, Landed::Exact)
                }
                Err(e) => {
                    tracing::info!(
                        points = ?(mode_w, mode_h),
                        error = %format!("{e:#}"),
                        "virtual display: selecting the mode from its list didn't work"
                    );
                    false
                }
            }
        }

        /// Apply one mode and wait (up to 3 s) for the WindowServer to show
        /// it, reporting what it landed on. Refreshes the cached bounds.
        fn apply_and_wait(&mut self, mode_w: u32, mode_h: u32) -> Result<Landed> {
            let before = CGDisplay::new(self.display_id).bounds().size;
            let before = (before.width as u32, before.height as u32);
            self.handle
                .as_ref()
                .context("virtual display handle released")?
                .apply_mode(mode_w, mode_h, 60, self.hidpi)
                .context("re-applying virtual display mode")?;
            self.wait_landed(before, mode_w, mode_h)
        }

        /// Wait (up to 3 s) for the WindowServer to show a just-applied
        /// `mode_w × mode_h`-point mode, reporting what it landed on.
        /// Refreshes the cached bounds.
        fn wait_landed(&mut self, before: (u32, u32), mode_w: u32, mode_h: u32) -> Result<Landed> {
            let start = std::time::Instant::now();
            let deadline = start + Duration::from_secs(3);
            loop {
                let bounds = CGDisplay::new(self.display_id).bounds();
                let (bw, bh) = (bounds.size.width as u32, bounds.size.height as u32);
                let landed = classify_landing(
                    self.hidpi,
                    (mode_w, mode_h),
                    (bw, bh),
                    self.pixel_width(),
                    (bw, bh) != before,
                    start.elapsed() >= SETTLE,
                );
                if let Some(landed) = landed {
                    self.origin_pts = (bounds.origin.x, bounds.origin.y);
                    self.size_pts = (bounds.size.width, bounds.size.height);
                    return Ok(landed);
                }
                if std::time::Instant::now() >= deadline {
                    return Err(anyhow!(
                        "virtual display mode applied but CGDisplayBounds still reports \
                         {}x{} (expected {mode_w}x{mode_h}) after 3s — WindowServer hasn't \
                         picked up the new mode",
                        bounds.size.width,
                        bounds.size.height,
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// Re-assert the virtual display at the global origin `(0, 0)` so it
        /// stays the system MAIN display (the one holding the menu bar + Dock)
        /// after a live re-mode. A mode change (`applySettings`) can reset the
        /// display arrangement, knocking the vd off `(0, 0)` — and on the
        /// headless capture/detach path (where `CapturedPrimary`/`DetachedPrimary`
        /// placed the vd at `(0, 0)` precisely to make it main) that moves the
        /// menu bar + Dock back onto the now-blanked physical panel, so they
        /// vanish from the client's view. Headless-only helper: `capture.rs`
        /// calls it right after `resize` when a session tracker is active. No-op
        /// if the vd is already main at `(0, 0)`. Returns whether it had to move.
        pub fn reanchor_as_main(&mut self) -> Result<bool> {
            let vd = CGDisplay::new(self.display_id);
            let b = vd.bounds();
            let origin = (b.origin.x.round() as i32, b.origin.y.round() as i32);
            let main_id = CGDisplay::main().id;
            if origin == (0, 0) && main_id == self.display_id {
                tracing::debug!(
                    display_id = self.display_id,
                    "virtual display still main at (0,0) after re-mode — no re-anchor needed"
                );
                return Ok(false);
            }
            tracing::info!(
                display_id = self.display_id,
                ?origin,
                main_id,
                "virtual display drifted off (0,0)/main after re-mode — re-anchoring so the \
                 menu bar + Dock stay on it"
            );
            let config = vd
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (re-anchor): CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0).map_err(|e| {
                anyhow!("CGConfigureDisplayOrigin(vd, 0, 0) (re-anchor): CGError {e}")
            })?;
            vd.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (re-anchor): CGError {e}"))?;
            self.origin_pts = (0.0, 0.0);
            Ok(true)
        }
    }

    /// Promotes a virtual (or any other secondary) display to be the
    /// system's primary — the one at global-coord origin `(0, 0)` that
    /// holds the menu bar and is where new app windows open.
    ///
    /// Implemented as a session-scoped `CGConfigureDisplayOrigin` swap:
    /// the target display is moved to `(0, 0)` and the old primary is
    /// shifted aside. Drop restores the original arrangement; if Drop
    /// doesn't run (signal-driven `std::process::exit`, crash), the
    /// session scope still reverts the layout when the user logs out.
    pub struct PrimaryOverride {
        primary_id: u32,
        primary_old_origin: (i32, i32),
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
    }

    impl PrimaryOverride {
        /// Returns `Ok(Some(_))` after performing the swap, `Ok(None)`
        /// if the virtual display was already the system primary (the
        /// caller wanted that end state, so there's nothing to do and
        /// nothing to restore on shutdown), or `Err` on a real failure.
        pub fn install(virtual_display_id: u32) -> Result<Option<Self>> {
            let main = CGDisplay::main();
            let primary_id = main.id;
            if primary_id == virtual_display_id {
                // macOS auto-placed the vdisplay at (0,0) and made it the
                // menu-bar display — fairly common on first-time vdisplay
                // attach, since macOS persists external-monitor arrangement.
                return Ok(None);
            }

            let main_bounds = main.bounds();
            let primary_old_origin = (
                main_bounds.origin.x.round() as i32,
                main_bounds.origin.y.round() as i32,
            );

            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );
            // Width we'll shift the old primary by so it sits flush to the
            // right of the (now-primary) virtual display.
            let vd_width = vd_bounds.size.width.round() as i32;

            let config = main
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration failed: CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0)
                .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
            main.configure_display_origin(&config, vd_width, 0)
                .map_err(|e| {
                    anyhow!("CGConfigureDisplayOrigin(primary, {vd_width}, 0): CGError {e}")
                })?;
            // ConfigureForSession means the swap reverts on user logout —
            // a free safety net if our explicit restore in Drop doesn't run.
            main.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration: CGError {e}"))?;

            Ok(Some(Self {
                primary_id,
                primary_old_origin,
                virtual_id: virtual_display_id,
                virtual_old_origin,
            }))
        }
    }

    impl Drop for PrimaryOverride {
        fn drop(&mut self) {
            // Best-effort restore. Any error here is a "user's layout is now
            // wrong until logout"-level annoyance, not a panic. Don't fail.
            let main = CGDisplay::new(self.primary_id);
            let config = match main.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "could not begin display reconfig during restore (CGError {e}); \
                         layout will revert on logout"
                    );
                    return;
                }
            };
            let _ = main.configure_display_origin(
                &config,
                self.primary_old_origin.0,
                self.primary_old_origin.1,
            );
            let vd = CGDisplay::new(super::current_id(self.virtual_id));
            let _ = vd.configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            if let Err(e) =
                main.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            {
                tracing::warn!(
                    "could not complete display reconfig during restore (CGError {e}); \
                     layout will revert on logout"
                );
            } else {
                tracing::info!("restored original display arrangement");
            }
        }
    }

    /// Makes the Mac headless except via the virtual display: every
    /// active physical display (built-in panel, any attached external
    /// monitors) is disabled at the WindowServer level — backlight
    /// off, no menu bar, no windows can be placed there, cursor can't
    /// cross onto them.
    ///
    /// Drop re-enables every detached display and restores its
    /// original origin. All CGConfigure transactions here use
    /// `ConfigureForAppOnly`: macOS automatically reverts every
    /// change when this process exits, so even a hard crash (signal,
    /// SIGKILL, panic past unwinding) leaves the panel re-enabled —
    /// no logout dance required. ForAppOnly also avoids the
    /// session-state accumulation that previously made the re-enable
    /// transaction synchronously reject with CGError 1001 on the
    /// second connect/disconnect cycle (and on first cycle of any
    /// run that inherited dirty session state from a prior failed
    /// run).
    pub struct DetachedPrimary {
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
        /// Each physical display we disabled, with its origin at
        /// install time (so Drop can put it back where it was).
        detached: Vec<(u32, (i32, i32))>,
        enabler: private_api::DisplayEnabler,
    }

    impl DetachedPrimary {
        pub fn install(virtual_display_id: u32) -> Result<Self> {
            let enabler = private_api::DisplayEnabler::load()
                .context("loading CGSConfigureDisplayEnabled private symbol")?;

            // Capture vd's pre-install bounds.
            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );
            let vd_width = vd_bounds.size.width.round() as i32;

            // Discover the displays that need detaching. The normal case is
            // "everything active that isn't the virtual display." Recovery
            // case: a previous DetachedPrimary::drop on this session may have
            // failed to re-enable a physical display, leaving it online but
            // inactive — those won't show up in active_displays. Fall back to
            // online_displays so the reconnect path can pick up that stale
            // disabled set and retry, rather than wedging until logout.
            let actives = CGDisplay::active_displays()
                .map_err(|e| anyhow!("CGGetActiveDisplayList: CGError {e}"))?;
            let mut detached: Vec<(u32, (i32, i32))> = actives
                .iter()
                .copied()
                .filter(|id| *id != virtual_display_id)
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (id, (b.origin.x.round() as i32, b.origin.y.round() as i32))
                })
                .collect();
            if detached.is_empty() {
                let online = online_displays()
                    .map_err(|e| anyhow!("CGGetOnlineDisplayList: CGError {e}"))?;
                let stuck: Vec<u32> = online
                    .into_iter()
                    .filter(|id| *id != virtual_display_id && !actives.contains(id))
                    .collect();
                if !stuck.is_empty() {
                    tracing::warn!(
                        stuck_count = stuck.len(),
                        "found online-but-inactive physical displays — a previous \
                         restore left them disabled; treating as already-detached"
                    );
                    // No reliable way to recover their original origin (the
                    // disabled state hides their pre-detach bounds). (0, 0)
                    // is the conventional "back to primary" target so Drop
                    // at least won't park them somewhere weirder.
                    detached = stuck.into_iter().map(|id| (id, (0, 0))).collect();
                }
            }
            if detached.is_empty() {
                return Err(anyhow!(
                    "no physical display to detach — the virtual display is the \
                     only active one already"
                ));
            }

            // Any CGDisplay handle works for begin/complete; the config is global.
            let any = CGDisplay::new(virtual_display_id);

            // Tx 1: only origin moves. Mixing the disable into this tx tripped
            // SkyLight badly — the move never reached the disabled display,
            // which then refused to re-enable on Drop (CGError 1001 at
            // complete-time). Keep each transaction single-purpose so the
            // display's state machine stays consistent.
            let config = any
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (move-tx): CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0)
                .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
            let mut x_off = vd_width;
            for (id, _) in &detached {
                let d = CGDisplay::new(*id);
                if d.is_active() {
                    d.configure_display_origin(&config, x_off, 0).map_err(|e| {
                        anyhow!("CGConfigureDisplayOrigin(physical {id}, {x_off}, 0): CGError {e}")
                    })?;
                    x_off += d.bounds().size.width.round() as i32;
                }
            }
            any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (move-tx): CGError {e}"))?;

            std::thread::sleep(TX_SETTLE);

            // Tx 2: only disables. By now the move has propagated, so disable
            // applies cleanly and the display's last-known position is the
            // shifted one — important because that's what SkyLight will
            // validate against on the eventual re-enable.
            let config = any
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (disable-tx): CGError {e}"))?;
            for (id, _) in &detached {
                if CGDisplay::new(*id).is_active() {
                    enabler.set(config, *id, false)?;
                }
            }
            any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (disable-tx): CGError {e}"))?;

            tracing::info!(
                detached_count = detached.len(),
                "physical displays detached"
            );

            Ok(Self {
                virtual_id: virtual_display_id,
                virtual_old_origin,
                detached,
                enabler,
            })
        }
    }

    impl Drop for DetachedPrimary {
        fn drop(&mut self) {
            tracing::info!(
                detached_count = self.detached.len(),
                "DetachedPrimary::drop running — re-enabling physical displays"
            );
            // A reconfiguration while the displays sleep fails with CGError
            // 1014. Start waking them without waiting: this runs on the
            // session watcher, and the re-enable below retries with a backoff.
            if super::any_display_asleep() {
                super::wake_display();
            }
            let any = CGDisplay::new(super::current_id(self.virtual_id));

            // Two transactions: re-enable in tx 1, reposition in tx 2.
            // Mixing both in a single transaction trips CGError 1001
            // (kCGErrorIllegalArgument) at complete-time — configure_display_origin
            // on a display that's transitioning disabled→enabled inside the
            // same transaction is rejected, which rolls back the enable too,
            // leaving the displays dark until process exit (ForAppOnly).
            //
            // Enable-tx is retried on failure as a defensive measure; with
            // ForAppOnly scope the per-cycle state stacking that historically
            // forced retries should no longer occur, but CG occasionally
            // returns transient 1001s during display state transitions so the
            // retry stays in as cheap insurance. If retries do exhaust, the
            // ForAppOnly scope guarantees the displays come back the moment
            // this process exits — no logout required.
            const MAX_ENABLE_ATTEMPTS: u32 = 3;
            const ENABLE_RETRY_BACKOFF: Duration = Duration::from_secs(2);
            let mut enable_ok = false;
            for attempt in 1..=MAX_ENABLE_ATTEMPTS {
                let config = match any.begin_configuration() {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(
                            attempt,
                            "could not begin enable-tx during detach restore (CGError {e})"
                        );
                        if attempt < MAX_ENABLE_ATTEMPTS {
                            std::thread::sleep(ENABLE_RETRY_BACKOFF);
                        }
                        continue;
                    }
                };
                for (id, _) in &self.detached {
                    if let Err(e) = self.enabler.set(config, *id, true) {
                        tracing::warn!(attempt, "could not queue enable for display {id} ({e})");
                    }
                }
                match any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly) {
                    Ok(()) => {
                        if attempt > 1 {
                            tracing::info!(attempt, "enable-tx succeeded on retry");
                        }
                        enable_ok = true;
                        break;
                    }
                    Err(e) => {
                        tracing::warn!(attempt, "enable-tx complete failed (CGError {e})");
                        if attempt < MAX_ENABLE_ATTEMPTS {
                            super::wake_display();
                            std::thread::sleep(ENABLE_RETRY_BACKOFF);
                        }
                    }
                }
            }
            if !enable_ok {
                // The panel is left disabled. On macOS 26.x this is not
                // recoverable in-process (the CGS app-scoped disable only
                // reverts when our CGS connection closes, i.e. on process
                // exit) — so flag it for the overlay watcher, which under
                // launchd will exit to trigger a clean restart (#168).
                DETACH_REENABLE_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
                tracing::warn!(
                    "exhausted enable-tx retries; the built-in display is left \
                     disabled — it re-enables only when this process exits \
                     (ForAppOnly scope). Under launchd macrdp will restart to \
                     restore it (#168)."
                );
                return;
            }

            std::thread::sleep(TX_SETTLE);

            // Now the displays are live again; queue origin restores in a
            // second transaction. Best-effort — a wrong origin is far less
            // bad than a dark display.
            let config = match any.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "displays re-enabled but could not begin reposition-tx \
                         (CGError {e}); layout will be wrong until logout"
                    );
                    return;
                }
            };
            for (id, origin) in &self.detached {
                let _ = CGDisplay::new(*id).configure_display_origin(&config, origin.0, origin.1);
            }
            let _ = CGDisplay::new(super::current_id(self.virtual_id)).configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            if let Err(e) =
                any.complete_configuration(&config, CGConfigureOption::ConfigureForAppOnly)
            {
                tracing::warn!(
                    "displays re-enabled but reposition-tx failed (CGError {e}); \
                     layout will revert to original on process exit"
                );
            } else {
                tracing::info!(
                    detached_count = self.detached.len(),
                    "re-enabled detached displays and restored layout"
                );
            }
        }
    }

    // CGSetDisplayTransferByFormula / CGDisplayRestoreColorSyncSettings —
    // public CoreGraphics gamma-LUT API, not surfaced by the core_graphics
    // crate. Used to force each captured display to render pure black at
    // the output stage regardless of what's still being composited to it
    // (`CGDisplayCapture` alone hasn't actually blanked the panel since
    // ~macOS 10.10 — it only marks the display as exclusively owned).
    //
    // The transfer formula is `output = (max-min) * I^gamma + min`. With
    // min=max=0 the output is zero for every input, so the panel goes
    // black with the backlight still on. Gamma=1 keeps the math well-
    // defined; nothing about the gamma exponent matters when max=min.
    //
    // Per Apple's docs, gamma changes are scoped to the calling process —
    // the WindowServer reverts the LUT when our connection drops, so a
    // hard exit (SIGKILL, panic) auto-restores without a logout dance.
    extern "C" {
        fn CGSetDisplayTransferByFormula(
            display: CGDirectDisplayID,
            red_min: f32,
            red_max: f32,
            red_gamma: f32,
            green_min: f32,
            green_max: f32,
            green_gamma: f32,
            blue_min: f32,
            blue_max: f32,
            blue_gamma: f32,
        ) -> CGError;
        fn CGDisplayRestoreColorSyncSettings();
    }

    // NOTE: a CGDisplayRegisterReconfigurationCallback-based re-blank was tried
    // and REMOVED (2026-07-19). The vd live re-mode is a private CGVirtualDisplay
    // `applySettings`, which resets the physical panels' gamma but does NOT emit a
    // public CGDisplay reconfiguration notification — verified live: the callback
    // registered fine but never fired across many resizes. So the gamma re-assert
    // is driven from the capture path instead (an immediate one after the re-mode
    // + one after each post-resize window-gather sweep, which is the relayout that
    // actually re-resets the gamma ~700 ms in). See capture.rs `sync_virtual_display`.

    /// Alternative "headless while connected" mechanism that takes
    /// **exclusive capture** of every physical display via the public
    /// `CGDisplayCapture` API and forces each captured panel's gamma
    /// LUT to map every input intensity to black via
    /// `CGSetDisplayTransferByFormula(_, 0,0,1, 0,0,1, 0,0,1)`.
    ///
    /// Capture alone doesn't visually blank modern macOS displays —
    /// the "fill with black on capture" behaviour was a 10.x-era
    /// behaviour and is unreliable on contemporary releases. The
    /// gamma trick is the public-API way to force a panel to render
    /// pure black without dragging in AppKit / a run loop. Backlight
    /// stays on (the panel is still powered) but every pixel is
    /// black, and the capture token sinks any local input on the
    /// physical displays.
    ///
    /// Why not `DetachedPrimary`'s approach:
    /// - No `CGSConfigureDisplayEnabled` private symbol involved.
    /// - No `CGError 1001` window because there is no second
    ///   reconfigure transaction interleaved with the state change.
    /// - If the process dies hard (signal, panic, SIGKILL), macOS
    ///   automatically releases every display we captured AND
    ///   reverts the gamma LUT — both are process-scoped, no
    ///   logout required.
    pub struct CapturedPrimary {
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
        /// Physical displays we hold a capture token for, with the
        /// pre-install origin so Drop can put them back.
        captured: Vec<(u32, (i32, i32))>,
    }

    impl CapturedPrimary {
        pub fn install(virtual_display_id: u32) -> Result<Self> {
            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );

            let actives = CGDisplay::active_displays()
                .map_err(|e| anyhow!("CGGetActiveDisplayList: CGError {e}"))?;
            let targets: Vec<(u32, (i32, i32))> = actives
                .iter()
                .copied()
                .filter(|id| *id != virtual_display_id)
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (id, (b.origin.x.round() as i32, b.origin.y.round() as i32))
                })
                .collect();
            if targets.is_empty() {
                return Err(anyhow!(
                    "no physical display to capture — the virtual display is \
                     the only active one already"
                ));
            }

            // Origin tx: vd → (0, 0), physicals shifted aside. Done
            // *before* capture so cursor coords resolved against the
            // vd's bounds line up with the RDP frame's (0, 0). After
            // capture the layout is frozen from our perspective; only
            // the vd is being composited to.
            //
            // ConfigureForSession (NOT ForAppOnly) is load-bearing for live
            // resize: ForAppOnly is process-scoped and never enters the
            // WindowServer's persisted arrangement, which therefore still says
            // "vd at its creation origin, physical is main" — so EVERY live
            // re-mode (`applySettings` on a client resize) re-derived the
            // arrangement from that store and snapped the vd off (0,0)/main
            // (confirmed in the log: `drifted off (0,0)/main after re-mode` on
            // each resize), yanking the menu bar + Dock back to the blanked
            // physical panel and re-stranding windows mid-gather. ForSession
            // persists vd@(0,0) into the session store, so a re-mode has
            // nothing to snap back to. Crash-safety is unchanged: the capture
            // tokens + gamma below are process-scoped regardless (SIGKILL
            // un-blanks the panels), and when the vd vanishes with a dead
            // process the remaining physical automatically becomes main at
            // (0,0) again (a lone display always anchors the arrangement);
            // logout clears the session store as a backstop.
            let any = CGDisplay::new(virtual_display_id);
            let config = any
                .begin_configuration()
                .map_err(|e| anyhow!("CGBeginDisplayConfiguration (move-tx): CGError {e}"))?;
            vd.configure_display_origin(&config, 0, 0)
                .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
            configure_physicals_aside(
                &config,
                virtual_display_id,
                targets
                    .iter()
                    .map(|(id, _)| *id)
                    .filter(|id| CGDisplay::new(*id).is_active()),
            )?;
            any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                .map_err(|e| anyhow!("CGCompleteDisplayConfiguration (move-tx): CGError {e}"))?;

            std::thread::sleep(TX_SETTLE);

            // Capture each physical display. Track successes so a
            // partial failure rolls back cleanly instead of leaving
            // some panels captured and others live.
            let mut held: Vec<(u32, (i32, i32))> = Vec::with_capacity(targets.len());
            for (id, origin) in &targets {
                let err = unsafe { CGDisplayCapture(*id) };
                if err == 0 {
                    held.push((*id, *origin));
                } else {
                    for (rid, _) in &held {
                        let _ = unsafe { CGDisplayRelease(*rid) };
                    }
                    return Err(anyhow!(
                        "CGDisplayCapture(display={id}) returned CGError {err} \
                         — another process may already hold this display"
                    ));
                }
            }

            // Force each captured panel's gamma LUT to all-black so the
            // desktop the WindowServer is still compositing to it doesn't
            // visibly show. Best-effort per-display — a gamma-set
            // rejection means that one panel keeps showing the desktop,
            // but the capture is still in effect.
            for (id, _) in &held {
                let err = unsafe {
                    CGSetDisplayTransferByFormula(*id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0)
                };
                if err != 0 {
                    tracing::warn!(
                        "CGSetDisplayTransferByFormula(display={id}) returned \
                         CGError {err} — that panel will keep showing the \
                         desktop, but capture is in effect"
                    );
                }
            }

            tracing::info!(
                captured_count = held.len(),
                "physical displays captured + gamma-blanked"
            );

            // SECURITY: the blanked panel is NOT a lock, and while the capture
            // is engaged the Mac CANNOT be locked at all. Apple menu → Lock
            // Screen (and ⌃⌘Q) appear to work — no error, no feedback — but
            // `loginwindow` cannot draw onto a display this process holds via
            // CGDisplayCapture, so the lock never engages and the session stays
            // live behind the black panel. Experimentally isolated 2026-07-20
            // across ~340 samples / 3 independent signals; `caffeinate` was the
            // obvious suspect and is exonerated (killing it changes nothing).
            // A plain --virtual-display session is unaffected and locks fine.
            //
            // The failure is silent to the user standing at the machine, so we
            // say it loudly here at least once per engage.
            tracing::warn!(
                "SECURITY: while --capture-primary is engaged this Mac CANNOT be \
                 locked — Lock Screen silently does nothing, and the black panel \
                 is gamma trickery (a crash or kill restores a live, unlocked \
                 desktop). Treat the machine as physically unsecured until the \
                 last client disconnects. See docs/known-quirks.md."
            );

            Ok(Self {
                virtual_id: virtual_display_id,
                virtual_old_origin,
                captured: held,
            })
        }

        /// Re-apply the all-black gamma LUT to every captured panel. Needed
        /// after a live re-mode (`applySettings` when the client maximizes /
        /// moves to a different-resolution monitor): a display reconfiguration
        /// **resets the gamma tables**, so the blanking installed at `install`
        /// time is lost and the physical panel shows the desktop again. The
        /// capture tokens survive the re-mode (they're process-held), so only
        /// the gamma needs re-asserting. Called SYNCHRONOUSLY from the capture
        /// path right after the re-mode (same timing rule as `reanchor_as_main`
        /// — a few hundred ms late and the desktop has already flashed).
        /// Returns the number of panels that could not be re-blanked (0 = all ok).
        pub fn reassert_blanking(&self) -> usize {
            let mut failed = 0usize;
            for (id, _) in &self.captured {
                let err = unsafe {
                    CGSetDisplayTransferByFormula(*id, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0)
                };
                if err != 0 {
                    failed += 1;
                    tracing::warn!(
                        "reassert_blanking: CGSetDisplayTransferByFormula(display={id}) \
                         returned CGError {err}"
                    );
                }
            }
            failed
        }

        /// Re-places the captured panels for the virtual display's current
        /// width after a live re-mode (see `reposition_physicals_aside`).
        /// Call before `reassert_blanking`: a move is a reconfiguration, which
        /// resets the gamma.
        pub fn reposition_aside(&self) -> Result<bool> {
            let ids: Vec<u32> = self.captured.iter().map(|(id, _)| *id).collect();
            reposition_physicals_aside(super::current_id(self.virtual_id), &ids)
        }
    }

    impl Drop for CapturedPrimary {
        fn drop(&mut self) {
            tracing::info!(
                captured_count = self.captured.len(),
                "CapturedPrimary::drop running — restoring gamma + releasing displays"
            );

            // Restore the gamma LUTs first so the panels become visible
            // again before we hand control back. CGDisplayRestoreColorSyncSettings
            // reverts every display whose LUT THIS process altered to
            // the user's ColorSync profile — it does not clobber gamma
            // changes made by other apps.
            unsafe { CGDisplayRestoreColorSyncSettings() };

            // Release the capture tokens. CGDisplayRelease is best-effort
            // from our perspective — any non-zero return just means we
            // never held it (process-scoped capture may have already
            // been auto-released).
            for (id, _) in &self.captured {
                let err = unsafe { CGDisplayRelease(*id) };
                if err != 0 {
                    tracing::warn!(
                        "CGDisplayRelease(display={id}) returned CGError {err} \
                         — display may already be released"
                    );
                }
            }

            std::thread::sleep(TX_SETTLE);

            // Best-effort restore of the pre-install origins.
            let any = CGDisplay::new(super::current_id(self.virtual_id));
            let config = match any.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "displays released but could not begin reposition-tx \
                         (CGError {e}); layout will revert on process exit"
                    );
                    return;
                }
            };
            for (id, origin) in &self.captured {
                let _ = CGDisplay::new(*id).configure_display_origin(&config, origin.0, origin.1);
            }
            let _ = CGDisplay::new(super::current_id(self.virtual_id)).configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            // ConfigureForSession (NOT ForAppOnly) — MUST match `install`'s
            // ConfigureForSession. `install` persists "vd@(0,0) is main" into the
            // WindowServer's session store; if this restore reverts the origins
            // only process-scoped (ForAppOnly), that store STILL says the vd is
            // main while the live arrangement puts the physical back at (0,0) —
            // and the Dock/menu bar (which follow the main display) then
            // *sometimes* follow the persisted vd off-screen on disconnect
            // ("the Dock disappears"). Persisting the restore updates the store to
            // "physical@(0,0) is main again", so it agrees with reality and the
            // Dock stays put. Crash-safety is unchanged: on SIGKILL/panic drop
            // never runs, the vd vanishes with the process, and the lone physical
            // auto-becomes main at (0,0); logout clears the session store.
            if let Err(e) =
                any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            {
                tracing::warn!(
                    "displays released but reposition-tx failed (CGError {e}); \
                     layout will revert on process exit"
                );
            } else {
                tracing::info!(
                    captured_count = self.captured.len(),
                    "released captured displays and restored layout"
                );
            }
        }
    }

    /// Headless blanking via an opaque black **shield window** over each
    /// physical panel, drawn by the `macrdpshield` helper process.
    ///
    /// Third headless mode alongside [`DetachedPrimary`] and
    /// [`CapturedPrimary`]. The arrangement half is identical to
    /// `CapturedPrimary` — vd to `(0, 0)` as system main, physicals shifted
    /// aside, completed `ConfigureForSession` (see that type for why ForSession
    /// is load-bearing across live re-modes and on disconnect). What differs is
    /// how the panel is hidden:
    ///
    /// | | `CapturedPrimary` | `ShieldedPrimary` |
    /// |---|---|---|
    /// | hides the desktop with | all-black gamma LUT | an opaque black window |
    /// | survives a live re-mode | **no** — macOS resets gamma on every display reconfiguration, so it must be re-asserted, and a write *during* the reconfiguration does not stick (irreducible ~250 ms desktop flash) | **yes** — a window is not gamma; nothing to re-assert, no flash |
    /// | Mac can be locked | **no** — `loginwindow` cannot draw onto a display held by `CGDisplayCapture` | **yes** — no capture is taken |
    /// | local cursor | confined off the panel by the capture | **not confined** — see below |
    /// | crash safety | process-scoped; SIGKILL auto-reverts | helper self-exits when its parent dies |
    ///
    /// **Security trade-off, stated plainly.** Dropping `CGDisplayCapture` is
    /// what makes the machine lockable again, but capture was also what kept the
    /// local pointer off the panel. Under a shield, someone physically at the Mac
    /// can move the pointer — which is shared global state, so it yanks the
    /// remote user's cursor out of the virtual display. Their *clicks* are
    /// swallowed (the shield window takes mouse events), and their keystrokes go
    /// wherever focus already was, exactly as under capture (capture never
    /// blocked the keyboard). Net: this mode trades "a local person can disturb
    /// the pointer" for "the Mac can actually be locked", which is the better
    /// posture for an unattended machine — but it is a real trade, not a
    /// free win.
    ///
    /// **Fail-open by design.** If the helper cannot be reached, `install`
    /// fails and the mode refuses to engage rather than reporting success over a
    /// visible desktop. If the helper dies mid-session the panel becomes
    /// visible — the same end state as a SIGKILLed `CapturedPrimary`, whose
    /// gamma is likewise process-scoped.
    pub struct ShieldedPrimary {
        virtual_id: u32,
        virtual_old_origin: (i32, i32),
        /// Physical displays we shielded, with the pre-install origin so Drop
        /// can put them back.
        shielded: Vec<(u32, (i32, i32))>,
        /// Whether `install` moved the vd to `(0,0)` as main. `false` in the
        /// default keep-physical-main mode, in which case `Drop` has no
        /// arrangement to restore (it only lowers the shields).
        moved_arrangement: bool,
        /// Physical displays whose vd-mirror `install` broke (single-panel
        /// auto-mirror hardware). `Drop` re-mirrors them so the built-in panel
        /// shows the desktop again between sessions. Empty on hardware where
        /// the vd extends rather than mirrors.
        broke_mirror: Vec<u32>,
        /// Physical displays `install` moved aside of the vd (the
        /// mirror-break displace, or the vd-as-main arrangement), which a live
        /// re-mode re-places for the new width. Empty when nothing was moved.
        aside: Vec<u32>,
        /// Screens that appeared after `install` (a lid opened mid-session).
        late: Arc<Mutex<super::LatePanels>>,
    }

    /// Covers screens that appear while a [`ShieldedPrimary`] is up. Separate
    /// from it so its slot isn't locked meanwhile: the RDP server's thread
    /// takes that lock after a resize.
    pub struct LateCover {
        virtual_id: u32,
        late: Arc<Mutex<super::LatePanels>>,
    }

    impl LateCover {
        /// Separates and covers any screen that mirrors the virtual display.
        /// `install` does this for the screens there at connect; opening a
        /// MacBook's lid during a session adds one, showing the session
        /// unlocked (seen live 2026-12-30). A screen that appears on its own,
        /// not as a mirror, is covered by the helper itself. Returns whether
        /// there was one. Blocks for a second or more when there is.
        pub fn cover(&self) -> Result<bool> {
            let vd = super::current_id(self.virtual_id);
            if mirroring(vd).is_empty() {
                return Ok(false);
            }
            let mut late = self.late.lock().unwrap_or_else(|e| e.into_inner());
            let found = late.add(
                || mirroring(vd),
                |panels| {
                    let unmirror: Vec<(u32, u32)> = panels.iter().map(|&id| (id, 0)).collect();
                    mirror_displays(&unmirror)
                },
            )?;
            if found.is_empty() {
                return Ok(false);
            }
            for &id in &found {
                wait_until_unmirrored(id);
            }
            tracing::info!(
                panels = ?found,
                "a screen appeared during the session as a mirror of the virtual display \
                 (the lid was probably opened); separated it and covering it"
            );
            // The helper covers it on the screen change; from here on it is
            // about where the panel and the windows sit, as in `install`.
            match reposition_physicals_aside(vd, &found) {
                Ok(_) => gather_after_displace(vd),
                Err(e) => tracing::warn!(
                    error = format!("{e:#}"),
                    "could not move the covered screen aside; the client may see an empty \
                     desktop until Ctrl+Alt+G gathers windows"
                ),
            }
            std::thread::sleep(Duration::from_millis(600));
            let mut covered = 0;
            for _ in 0..4 {
                covered = usize::from(crate::shield::show(&[vd])?);
                if covered >= found.len() {
                    tracing::info!(covered, "the new screen is covered");
                    return Ok(true);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            tracing::warn!(
                covered,
                expected = found.len(),
                "the shield helper hasn't covered the new screen; the Mac's own screen may \
                 be showing its desktop"
            );
            Ok(true)
        }
    }

    /// The online screens that mirror the virtual display.
    fn mirroring(vd: u32) -> Vec<u32> {
        super::panels_mirroring(vd, &other_displays(vd))
    }

    /// The online displays other than the virtual one.
    fn other_displays(vd: u32) -> Vec<super::OtherDisplay> {
        online_display_ids()
            .into_iter()
            .filter(|id| *id != vd)
            .map(|id| {
                let d = CGDisplay::new(id);
                super::OtherDisplay {
                    id,
                    builtin: d.is_builtin(),
                    mirrors: d.mirrors_display(),
                }
            })
            .collect()
    }

    /// The current [`Layout`](super::Layout), for the virtual display `vd`.
    pub fn layout(vd: u32) -> super::Layout {
        let mut displays = online_display_ids();
        displays.sort_unstable();
        let o = CGDisplay::new(vd).bounds().origin;
        super::Layout {
            displays,
            vd_origin: (o.x.round() as i32, o.y.round() as i32),
        }
    }

    /// Brings windows back onto the virtual display after a monitor plugged in
    /// or unplugged during a session made macOS move it.
    pub fn gather_after_monitor_change(vd: u32) {
        tracing::info!(
            display_id = vd,
            "a monitor was plugged in or unplugged and macOS moved the virtual display; \
             bringing the windows back to it"
        );
        gather_after_displace(vd);
    }

    /// Pulls windows that went aside with a displaced panel back onto the
    /// virtual display, off-thread. Two sweeps: the WindowServer's relayout
    /// after the displace can trail the first.
    fn gather_after_displace(vd: u32) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            let first = crate::input::gather_windows_onto_display(vd);
            std::thread::sleep(Duration::from_millis(1000));
            let second = crate::input::gather_windows_onto_display(vd);
            if first > 0 || second > 0 {
                tracing::info!(
                    first,
                    second,
                    display_id = vd,
                    "gathered windows onto the vd after the displays moved"
                );
            }
        });
    }

    /// Whether `--shield-primary` should keep the PHYSICAL panel as the system
    /// main display instead of moving the vd to `(0, 0)` as main.
    ///
    /// This exists because making the vd main (as `CapturedPrimary` does, and as
    /// shield originally copied) puts the lock screen where nobody can see it:
    /// `loginwindow` draws on the main display, so on a shielded session ⌃⌘Q
    /// locked the Mac but rendered the password field on the *headless* vd, with
    /// the physical panel showing the live desktop (live-observed 2026-07-20).
    /// Keeping the physical panel main puts the lock screen back on the physical
    /// panel where it is visible (corroborated by the capture-off positive
    /// control, which also drew the lock on the physical main display).
    ///
    /// The trade-off: with the vd not main, the menu bar + Dock stay on the
    /// (shielded/black) physical panel rather than on the display the client
    /// sees — so the remote desktop loses them. You cannot have the lock visible
    /// AND the Dock on the vd; they are the same `(0,0)`/main bit. Default on
    /// (lock visibility wins); `MACRDP_SHIELD_KEEP_PHYSICAL_MAIN=0` restores the
    /// old vd-as-main behaviour for A/B comparison.
    pub fn shield_keeps_physical_main() -> bool {
        match std::env::var("MACRDP_SHIELD_KEEP_PHYSICAL_MAIN") {
            Ok(v) => v != "0" && !v.eq_ignore_ascii_case("false") && !v.is_empty(),
            Err(_) => true,
        }
    }

    /// Re-mirror `panels` onto the vd — the undo of the `install` mirror-break
    /// on single-panel auto-mirror hardware. One function because it MUST run
    /// from three places with identical semantics: `Drop` (clean disconnect),
    /// and both of `install`'s post-mirror-break failure paths (SHOW-exhaust
    /// and a failed arrangement tx). The failure paths matter as much as Drop:
    /// they `return Err` before `Self` exists, so Drop never runs — without an
    /// explicit re-mirror there, the break would persist (macrdp keeps serving
    /// after a failed install),
    /// leaving the local user an un-mirrored, displaced, empty desktop panel.
    /// Re-mirroring also subsumes the displace-tx's origin change — a mirrored
    /// panel has no independent origin — so no separate restore is needed.
    /// Best-effort by contract (callers are teardown paths): failures are
    /// logged.
    pub(super) fn remirror_onto_vd(vd_id: u32, panels: &[u32]) {
        if panels.is_empty() {
            return;
        }
        let mirrors: Vec<(u32, u32)> = panels.iter().map(|&id| (id, vd_id)).collect();
        if let Err(e) = mirror_displays(&mirrors) {
            tracing::warn!(
                error = format!("{e:#}"),
                "re-mirroring failed; the built-in panel stays a separate display until \
                 the next connect"
            );
            return;
        }
        // The mirror now goes panel -> vd, so a lid opened during the session
        // must not also make the vd mirror the panel (`restore_unmirrored`).
        // Forgotten here rather than read back there: this process may not see
        // the change yet.
        let mut unmirrored = unmirrored();
        if unmirrored.is_some_and(|(master, _)| panels.contains(&master)) {
            *unmirrored = None;
        }
        drop(unmirrored);
        tracing::info!(
            remirrored_count = panels.len(),
            "restored the vd→physical mirror"
        );
    }

    /// Makes the built-in panel mirror the virtual display when it is a
    /// separate screen beside a main virtual display. Opening a MacBook's lid
    /// can leave it so instead of mirroring (seen live 2026-12-29); the lock
    /// screen's password prompt is on the main display, so nobody at the Mac
    /// could see it. For `--shield-primary` with no client connected; the next
    /// connection breaks the mirror again. Returns whether it tried.
    pub fn mirror_stranded_panel(vd_id: u32) -> bool {
        let vd_id = super::current_id(vd_id);
        if !online_display_ids().contains(&vd_id) {
            return false;
        }
        let others = other_displays(vd_id);
        let Some(panel) = super::stranded_panel(CGDisplay::new(vd_id).is_main(), &others) else {
            return false;
        };
        tracing::info!(
            panel,
            display_id = vd_id,
            "the built-in panel is a separate screen beside the main virtual display; \
             mirroring it, so the lock screen's password prompt can be seen"
        );
        remirror_onto_vd(vd_id, &[panel]);
        true
    }

    impl ShieldedPrimary {
        pub fn install(virtual_display_id: u32) -> Result<Self> {
            let vd = CGDisplay::new(virtual_display_id);
            let vd_bounds = vd.bounds();
            let virtual_old_origin = (
                vd_bounds.origin.x.round() as i32,
                vd_bounds.origin.y.round() as i32,
            );

            let actives = CGDisplay::active_displays()
                .map_err(|e| anyhow!("CGGetActiveDisplayList: CGError {e}"))?;
            let mut targets: Vec<(u32, (i32, i32))> = actives
                .iter()
                .copied()
                .filter(|id| *id != virtual_display_id)
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (id, (b.origin.x.round() as i32, b.origin.y.round() as i32))
                })
                .collect();
            if targets.is_empty() {
                // No *active* physical display — but on single-panel hardware
                // creating the vd makes macOS mirror the built-in INTO the vd,
                // which drops the physical out of the active list (it reads
                // online-but-inactive) even though it is very much still lit and
                // showing the desktop. Without this fallback `install` fails with
                // "no physical display to shield" and the overlay watcher's error
                // arm only warns — so the session proceeds with the desktop fully
                // VISIBLE, silently defeating the whole point of the mode. Fall
                // back to CGGetOnlineDisplayList (which includes mirrored /
                // disabled panels) and shield those, exactly as
                // DetachedPrimary/CapturedPrimary already do. The origin is
                // unknowable while mirrored/disabled, so use (0, 0) — Drop only
                // repositions when it actually moved the arrangement, and the
                // default keep-physical-main path moves nothing.
                let online = online_displays()
                    .map_err(|e| anyhow!("CGGetOnlineDisplayList: CGError {e}"))?;
                let mirrored: Vec<u32> = online
                    .into_iter()
                    .filter(|id| *id != virtual_display_id && !actives.contains(id))
                    .collect();
                if !mirrored.is_empty() {
                    tracing::warn!(
                        mirrored_count = mirrored.len(),
                        "no ACTIVE physical display to shield, but found \
                         online-but-inactive panel(s) (mirrored into the virtual \
                         display, or left disabled by a prior session) — shielding \
                         those so the desktop is covered"
                    );
                    targets = mirrored.into_iter().map(|id| (id, (0, 0))).collect();
                }
            }
            // With a monitor active, the built-in panel can still mirror the vd
            // and so show the session. Until 2026-12-30 only the late cover
            // got to it, about 3 s after connecting. The origin is unknowable,
            // as above.
            for id in mirroring(virtual_display_id) {
                if !targets.iter().any(|(known, _)| *known == id) {
                    targets.push((id, (0, 0)));
                }
            }
            // If STILL empty after the online-display fallback above, there is
            // no physical panel in ANY state (active, mirrored, or disabled) —
            // not merely inactive. This is the lid-closed case: a closed lid
            // removes the built-in panel from the display subsystem entirely
            // (unlike sleep/idle, which leaves it "online but inactive" and
            // caught by the fallback above). With no panel present at all,
            // there is nothing rendering a desktop for anyone to see, so
            // there's genuinely nothing to shield — proceed with `targets`
            // empty rather than failing. `install` naturally degrades to a
            // no-op shield (SHOW's `need` is 0, trivially satisfied; the
            // mirror-break/displace/arrangement blocks below are all gated on
            // a non-empty `targets`/`broke_mirror` so they no-op too), which
            // matters because failing here means the whole watcher's
            // `Ok(ovr) =>` branch — restore-windows and the connect-time
            // window gather — never runs, silently.
            if targets.is_empty() {
                tracing::info!(
                    "no physical display found in any state (not even online-but- \
                     inactive) — likely the lid is closed. Nothing is showing the \
                     desktop, so there's nothing to shield; proceeding with an \
                     empty shield."
                );
            }

            // Break any mirror a physical shares with the vd BEFORE shielding.
            // On single-panel hardware macOS mirrors the vd onto the built-in
            // panel, which is fatal to a window-based blank two ways: (1) the
            // mirror set collapses to ONE screen in `NSScreen.screens` (the vd),
            // so the helper — which shields everything in NSScreen minus the vd —
            // has nothing separate to cover; (2) even if it did, a mirrored
            // panel is the SAME framebuffer as the vd, so a black window can't
            // hide one without hiding what the client sees. Un-mirroring makes
            // the physical its own independent display the helper can cover while
            // the vd stays visible to the client. `Drop` restores the mirror on a
            // clean disconnect; after a crash the vd is gone and the panel is
            // the only screen again. A no-op on hardware where the vd extends rather than
            // mirrors (no target reports `mirrors_display() == vd`).
            let broke_mirror: Vec<u32> = targets
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| CGDisplay::new(*id).mirrors_display() == virtual_display_id)
                .collect();
            // Set when the displace-tx below succeeds; the window-gather that
            // depends on it is deferred until install is KNOWN to succeed, so a
            // failed install can't first sweep the user's windows onto a vd
            // they cannot see locally.
            let mut displaced = false;
            if !broke_mirror.is_empty() {
                // In a helper process, like every mirror change (see
                // `mirror_displays`).
                let unmirror: Vec<(u32, u32)> = broke_mirror.iter().map(|&id| (id, 0)).collect();
                mirror_displays(&unmirror).context(
                    "could not break the vd↔physical mirror — refusing to engage \
                     --shield-primary rather than shield a display that shares the \
                     client's framebuffer",
                )?;
                tracing::info!(
                    unmirrored_count = broke_mirror.len(),
                    "broke the vd→physical mirror so the built-in panel is a \
                     separate, shieldable display (reverts on disconnect)"
                );
                for &id in &broke_mirror {
                    wait_until_unmirrored(id);
                }

                // Displace the newly-separate physical(s) OFF the vd's origin —
                // load-bearing on single-panel auto-mirror hardware, and the fix
                // for "reconnect shows my windows, then a few seconds later the
                // desktop goes blank" (2026-07-22). Breaking the mirror leaves
                // the built-in panel a SEPARATE framebuffer that still sits at
                // the SAME bounds as the vd (both at (0,0), 1728×1084 here). The
                // user's app windows stay on the built-in; the client watches the
                // vd; so once the mirror breaks the client sees an empty vd
                // (wallpaper + its own menu bar) — the "reset to blank desktop".
                // The window-gather (capture.rs, on the connect re-mode) is meant
                // to sweep those windows onto the vd, but with both displays at
                // IDENTICAL bounds "move to the vd's top-left" is also inside the
                // physical, so macOS keeps the window there and the sweep is a
                // no-op. Moving the physical aside (above it, `aside_origins`) gives the vd
                // sole ownership of (0,0): the windows travel with the physical,
                // land off the vd, and the gather then relocates them onto the vd
                // unambiguously — exactly how the keep_physical_main=false
                // `arrange()` path already works. Drop's re-mirror resets
                // the origin, so no extra restore is needed.
                // Only fires when a mirror was actually broken, so multi-panel
                // hardware (physicals already at their own origins) is untouched.
                //
                // CAVEAT (known, accepted): pinning the vd at (0,0) makes the vd
                // the system MAIN display, which is in tension with the
                // keep_physical_main default (whose point is that loginwindow
                // draws the lock screen on the physical main). On auto-mirror
                // hardware this changes nothing in practice — the vd is already
                // main even while idle (it is the mirror MASTER), so the
                // physical was never main here and the lock-screen-visibility
                // property never held on this hardware class to begin with.
                // Lock-while-shielded on the single-panel path is UNVERIFIED;
                // if it matters for a deployment, test ⌃⌘Q on a live shielded
                // session before relying on it (see the shield notes in
                // docs/known-quirks.md).
                // For the login session, not app-scoped — the #161/#162 lesson
                // replayed on this path, from a live re-strand (2026-07-22):
                // app-scoped, the WindowServer's session store never learns the
                // displaced arrangement, and a TRAILING relayout re-derives
                // window placement from the stale store: a window the
                // connect-time gather had already parked on the vd was
                // re-stranded onto the physical's region minutes later. If
                // macrdp dies, the vd vanishes and the lone physical
                // auto-anchors at (0,0); on a clean disconnect Drop's re-mirror
                // makes the stored origin moot (a mirrored panel has none).
                // Non-fatal: if the displace fails the shield still covers the
                // panel (privacy intact); the only loss is the client seeing an
                // empty vd until a manual Ctrl+Alt+G. Don't strand the session.
                if let Err(e) = reposition_physicals_aside(virtual_display_id, &broke_mirror) {
                    tracing::warn!(
                        error = %e,
                        "could not displace the shielded physical off the vd origin — the \
                         remote may see an empty desktop until Ctrl+Alt+G gathers windows"
                    );
                } else {
                    tracing::info!(
                        displaced_count = broke_mirror.len(),
                        "moved the shielded physical panel(s) off the vd origin so app \
                         windows gather onto the display the client sees"
                    );
                    displaced = true;
                }

                // Let the un-mirror + displace settle so the newly-separate
                // physical appears in NSScreen.screens AND the helper finishes
                // the shield relayout its own screen-parameters observer kicks
                // off, before we send the explicit SHOW below — otherwise SHOW
                // races that relayout and the helper is too busy to answer within
                // the read timeout (observed: the 1 s timeout firing while the
                // helper's window was already up).
                std::thread::sleep(Duration::from_millis(600));
            }

            // Raise the shields BEFORE the arrangement change. The origin tx
            // moves the vd to (0,0) and pushes the physicals aside, which is
            // itself a visible relayout on the physical panel; shielding first
            // means the user never sees it. (CapturedPrimary has the opposite
            // order because its gamma write would be reset by the tx anyway.)
            // Exclude the vd; the helper shields everything else it can see.
            // Phrased as an exclude list so a monitor attached mid-session is
            // covered too (the helper re-derives on screen-layout changes) —
            // an include list is a snapshot and would silently miss it.
            //
            // Retry until the helper confirms it covered every target: right
            // after a mirror-break the helper is relaying out its own shields
            // from the screen-change notification and can be transiently slow to
            // answer (read timeout) or answer before NSScreen has updated to
            // include the newly-separate panel (a short count). Neither is a real
            // failure; a retry a beat later succeeds. The ack (`count >= targets`)
            // is what proves the desktop is actually covered — a display absent
            // from NSScreen.screens (asleep/mid-wake) is skipped silently on the
            // helper side, so without it we could report a shielded-but-visible
            // desktop.
            // Backoff, not a flat retry: the helper can stay busy well past a
            // second. Observed live 2026-07-22 — a flat 4×300 ms (~5 s worst
            // case) EXHAUSTED and the mode refused to engage, leaving the panel
            // visible for the whole session. The helper was not wedged (a
            // manual SHOW moments later answered instantly); it was busy
            // relaying out across the mirror-break screen change *while*
            // macrdp's own post-resize gather sweep was moving 10 windows
            // through the WindowServer. So the tail is much longer than the
            // typical case, which is what backoff is for: the common path still
            // settles in ~300 ms, and a slow one gets ~13 s before we give up.
            //
            // Bounded deliberately rather than "retry until it works": this runs
            // on a `tokio::spawn`ed watcher task, so the whole loop blocks a
            // runtime worker (see the `crate::shield` module docs). ~13 s is the
            // most that seems defensible against that; if it is ever exhausted
            // again the fix is to move `install` onto a blocking thread rather
            // than to keep widening this.
            const SHOW_BACKOFF_MS: [u64; 6] = [300, 500, 800, 1200, 1600, 2000];
            let need = targets.len();
            let mut shielded_count = 0u16;
            let mut last_err: Option<anyhow::Error> = None;
            for (attempt, backoff) in SHOW_BACKOFF_MS
                .iter()
                .map(Some)
                .chain(std::iter::once(None)) // final attempt: no trailing sleep
                .enumerate()
            {
                match crate::shield::show(&[virtual_display_id]) {
                    Ok(n) => {
                        shielded_count = n;
                        if usize::from(n) >= need {
                            last_err = None;
                            break;
                        }
                        last_err = Some(anyhow!(
                            "shield helper covered only {n} of {need} display(s)"
                        ));
                    }
                    Err(e) => last_err = Some(e),
                }
                // Visible in the log, so a future engage failure shows how many
                // attempts it burned rather than only the final error.
                if let Some(e) = last_err.as_ref() {
                    tracing::debug!(
                        attempt = attempt + 1,
                        error = %e,
                        "shield SHOW not acknowledged yet — retrying"
                    );
                }
                match backoff {
                    Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                    None => break,
                }
            }
            if usize::from(shielded_count) < need {
                let _ = crate::shield::hide();
                // Undo the mirror-break (which also undoes the displace) — we
                // return before `Self` exists, so Drop will never do it, and
                // the break would otherwise outlive this failed engage: an
                // un-mirrored, displaced, empty panel in front of the local
                // user.
                remirror_onto_vd(virtual_display_id, &broke_mirror);
                return Err(last_err
                    .unwrap_or_else(|| anyhow!("shield show failed"))
                    .context(
                        "could not raise the shield windows over every physical display \
                     — refusing to engage --shield-primary rather than leave one visible",
                    ));
            }

            // Arrangement: whether to move the vd to (0,0) as system main.
            //
            // keep_physical_main = true (default): SKIP the move entirely. The
            // physical panel stays main, so the lock screen (which loginwindow
            // draws on main) renders on the physical panel where it is visible.
            // The cost is that the vd is not main, so the remote desktop's menu
            // bar + Dock stay on the physical (shielded) panel. See
            // `shield_keeps_physical_main`.
            //
            // keep_physical_main = false: the old behaviour — move vd → (0,0),
            // physicals aside. Remote gets the menu bar + Dock, but the lock
            // screen renders on the invisible headless vd (refuted 2026-07-20).
            let keep_physical_main = shield_keeps_physical_main();
            if keep_physical_main {
                tracing::info!(
                    "--shield-primary: keeping the PHYSICAL panel as system main so a \
                     lock screen stays visible locally (the vd is NOT moved to (0,0)). \
                     Trade-off: the remote desktop's menu bar + Dock stay on the \
                     shielded physical panel. Set MACRDP_SHIELD_KEEP_PHYSICAL_MAIN=0 \
                     for the old vd-as-main behaviour."
                );
            } else {
                // Origin tx: vd → (0, 0), physicals shifted aside. See
                // `CapturedPrimary::install` for the full ConfigureForSession
                // rationale — it is identical here and equally load-bearing.
                //
                // CRITICAL: from here on the shields are UP, but no `Self` exists
                // yet — so `Drop` cannot run and there is nothing to lower them.
                // A bare `?` on any step below would return `Err` and strand a
                // black screen over the user's desktop for the life of the process
                // (macrdp keeps running; the watcher just logs the failed install).
                // So the fallible remainder runs in a closure whose `Err` we
                // intercept to lower the shields before propagating.
                let arrange = || -> Result<()> {
                    let any = CGDisplay::new(virtual_display_id);
                    let config = any.begin_configuration().map_err(|e| {
                        anyhow!("CGBeginDisplayConfiguration (move-tx): CGError {e}")
                    })?;
                    vd.configure_display_origin(&config, 0, 0)
                        .map_err(|e| anyhow!("CGConfigureDisplayOrigin(vd, 0, 0): CGError {e}"))?;
                    configure_physicals_aside(
                        &config,
                        virtual_display_id,
                        targets
                            .iter()
                            .map(|(id, _)| *id)
                            .filter(|id| CGDisplay::new(*id).is_active()),
                    )?;
                    any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
                        .map_err(|e| {
                            anyhow!("CGCompleteDisplayConfiguration (move-tx): CGError {e}")
                        })?;
                    Ok(())
                };
                if let Err(e) = arrange() {
                    tracing::warn!(
                        "arrangement transaction failed after the shields were raised — \
                         lowering them so the desktop is not left blacked out"
                    );
                    if let Err(he) = crate::shield::hide() {
                        // Both failed. Say so loudly: the screen is black and we
                        // could not clear it. It will clear when macrdp exits (the
                        // helper self-exits with its parent).
                        tracing::error!(
                            "could not lower the shields after a failed install: {he:#} — \
                             the physical display will stay black until macrdp exits"
                        );
                    }
                    // Same rationale as the SHOW-exhaust path above: no `Self`
                    // yet ⇒ no Drop ⇒ the mirror-break would outlive this
                    // failed engage. Undo it before propagating.
                    remirror_onto_vd(virtual_display_id, &broke_mirror);
                    return Err(e);
                }

                std::thread::sleep(TX_SETTLE);

                // The tx moved the panels, so re-fit the shields to their new
                // frames. The helper also re-fits itself on the screen-parameters
                // notification; this is the belt to that suspenders, and is cheap
                // because SHOW reconciles rather than stacking.
                if let Err(e) = crate::shield::show(&[virtual_display_id]) {
                    tracing::warn!("could not re-fit shields after the arrangement tx: {e:#}");
                }
            }

            tracing::info!(
                shielded_count = targets.len(),
                "physical displays shielded with black windows"
            );
            tracing::info!(
                "NOTE: --shield-primary does NOT capture the displays, so this Mac \
                 CAN still be locked normally (unlike --capture-primary). The \
                 trade-off is that a person at the machine can move the pointer, \
                 which disturbs the remote cursor; their clicks are swallowed."
            );

            if displaced {
                // The displace pushed the user's windows OFF the vd (they
                // travelled with the physical). Now pull them back onto the vd —
                // this is the step that actually makes the client see them.
                // Deliberately HERE, after every fallible step: install has
                // succeeded, so the windows can't be swept onto a vd the user
                // ends up unable to see (a failed install re-mirrors instead).
                // Off-thread, so it runs after the displace has registered
                // and doesn't block this install.
                gather_after_displace(virtual_display_id);
            }

            // What install moved aside: every active shielded panel when the vd
            // was made main, else only the panels the displace moved.
            let aside: Vec<u32> = if !keep_physical_main {
                targets
                    .iter()
                    .map(|(id, _)| *id)
                    .filter(|id| CGDisplay::new(*id).is_active())
                    .collect()
            } else if displaced {
                broke_mirror.clone()
            } else {
                Vec::new()
            };
            Ok(Self {
                virtual_id: virtual_display_id,
                virtual_old_origin,
                shielded: targets,
                moved_arrangement: !keep_physical_main,
                broke_mirror,
                aside,
                late: Arc::default(),
            })
        }

        /// Re-fit the shields, **fire-and-forget on a detached thread**.
        ///
        /// Unlike [`CapturedPrimary::reassert_blanking`] — a pair of
        /// synchronous CG calls costing microseconds — this is a loopback round
        /// trip to another process. The call sites in `capture.rs` run on the
        /// latency-sensitive resize path (one of them while holding the
        /// `VirtualDisplay` mutex, and three more from the post-gather sweep),
        /// so doing it inline would put a multi-second worst case — a dead or
        /// wedged helper — onto a hot path and hold that mutex across it.
        ///
        /// Detaching is safe precisely because this call is **not required for
        /// correctness**: a shield window survives a display reconfiguration
        /// (that is the entire premise of the mode), and the helper re-derives
        /// its shields on every screen-layout change anyway. This is belt to
        /// that suspenders, sent because the private `CGVirtualDisplay
        /// applySettings` is known not to emit a public reconfiguration event.
        ///
        /// Always returns 0 (nothing to report synchronously); failures are
        /// logged from the thread.
        pub fn reassert_blanking(&self) -> usize {
            let vd = super::current_id(self.virtual_id);
            std::thread::spawn(move || {
                if let Err(e) = crate::shield::show(&[vd]) {
                    tracing::warn!("could not re-fit shields after a display change: {e:#}");
                }
            });
            0
        }

        /// Re-places the panels `install` moved aside for the virtual
        /// display's current width after a live re-mode (see
        /// `reposition_physicals_aside`). A no-op in the default
        /// keep-physical-main mode on hardware where nothing was displaced.
        pub fn reposition_aside(&self) -> Result<bool> {
            let mut aside = self.aside.clone();
            // Being separated right now: it is placed there, and this runs on
            // the RDP server's thread, so don't wait.
            if let Ok(late) = self.late.try_lock() {
                aside.extend(late.panels.iter().filter(|id| !self.aside.contains(id)));
            }
            reposition_physicals_aside(super::current_id(self.virtual_id), &aside)
        }

        /// What covers screens that appear from now on.
        pub fn late_cover(&self) -> LateCover {
            LateCover {
                virtual_id: self.virtual_id,
                late: Arc::clone(&self.late),
            }
        }
    }

    impl Drop for ShieldedPrimary {
        fn drop(&mut self) {
            tracing::info!(
                shielded_count = self.shielded.len(),
                "ShieldedPrimary::drop running — lowering shields + restoring layout"
            );

            // Waits for a screen being covered right now, then stops more.
            let late = self.late.lock().unwrap_or_else(|e| e.into_inner()).end();
            let mut broke_mirror = self.broke_mirror.clone();
            broke_mirror.extend(late.iter().filter(|id| !self.broke_mirror.contains(id)));

            // Lower the shields first so the panels are usable again even if
            // the arrangement restore below fails.
            if let Err(e) = crate::shield::hide() {
                tracing::warn!(
                    "could not lower the shield windows: {e:#} — they will vanish \
                     when the helper exits with this process"
                );
            }

            // Restore any vd→physical mirror `install` broke, so the built-in
            // panel shows the desktop again between sessions. Without it the built-in
            // is left a separate, empty extended desktop.
            remirror_onto_vd(super::current_id(self.virtual_id), &broke_mirror);

            // In keep-physical-main mode `install` never moved the arrangement,
            // so there is nothing to restore — lowering the shields (and any
            // re-mirror above) is the whole teardown.
            if !self.moved_arrangement {
                tracing::info!("lowered shields (no arrangement was moved)");
                return;
            }

            let any = CGDisplay::new(super::current_id(self.virtual_id));
            let config = match any.begin_configuration() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        "shields lowered but could not begin reposition-tx \
                         (CGError {e}); layout will revert on logout"
                    );
                    return;
                }
            };
            for (id, origin) in &self.shielded {
                let _ = CGDisplay::new(*id).configure_display_origin(&config, origin.0, origin.1);
            }
            let _ = CGDisplay::new(super::current_id(self.virtual_id)).configure_display_origin(
                &config,
                self.virtual_old_origin.0,
                self.virtual_old_origin.1,
            );
            // ConfigureForSession — MUST match `install`, for exactly the reason
            // spelled out in `CapturedPrimary`'s Drop (a ForAppOnly restore
            // leaves the persisted store saying "vd is main" and the Dock
            // sometimes follows it off-screen on disconnect).
            if let Err(e) =
                any.complete_configuration(&config, CGConfigureOption::ConfigureForSession)
            {
                tracing::warn!(
                    "shields lowered but reposition-tx failed (CGError {e}); \
                     layout will revert on logout"
                );
            } else {
                tracing::info!(
                    shielded_count = self.shielded.len(),
                    "lowered shields and restored layout"
                );
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use anyhow::{anyhow, Result};

    /// No detach path off macOS, so nothing ever leaves a panel stuck.
    pub fn take_detach_reenable_failed() -> bool {
        false
    }

    pub fn restore_unmirrored(_vd_id: u32) -> bool {
        false
    }

    pub fn unmirrored_ago() -> Option<std::time::Duration> {
        None
    }

    pub fn wait_until_unmirrored(_display_id: u32) {}

    pub fn mirror_stranded_panel(_vd_id: u32) -> bool {
        false
    }

    pub fn layout(_vd: u32) -> super::Layout {
        super::Layout {
            displays: Vec::new(),
            vd_origin: (0, 0),
        }
    }

    pub fn gather_after_monitor_change(_vd: u32) {}

    pub fn shield_keeps_physical_main() -> bool {
        true
    }

    pub fn arrange_displays_for_session(_origins: &[(u32, i32, i32)]) -> Result<()> {
        Ok(())
    }

    pub fn arrange_displays(_origins: &[(u32, i32, i32)]) -> Result<()> {
        Err(anyhow!("virtual display is macOS-only"))
    }

    pub fn online_display_ids() -> Vec<u32> {
        Vec::new()
    }

    pub fn right_edge_excluding(_exclude: &[u32]) -> f64 {
        0.0
    }

    /// No screen-lock concept off macOS — definitively not locked, not
    /// "unknown" (there's nothing to fail to look up).
    pub fn screen_is_locked() -> Option<bool> {
        Some(false)
    }

    /// No fast user switching off macOS: the one session is the console's.
    pub fn session_on_console() -> Option<bool> {
        Some(true)
    }

    /// No virtual display off macOS.
    pub fn is_hidpi_virtual_display(_display_id: u32) -> bool {
        false
    }

    pub struct VirtualDisplay;

    impl VirtualDisplay {
        pub fn new(
            _width: u32,
            _height: u32,
            _refresh_hz: u32,
            _hidpi: bool,
            _ui_scale: u32,
        ) -> Result<Self> {
            Err(anyhow!(
                "virtual display is macOS-only — this binary was built for a \
                 different target"
            ))
        }
        #[allow(clippy::too_many_arguments)]
        pub fn new_with_identity(
            _width: u32,
            _height: u32,
            _refresh_hz: u32,
            _hidpi: bool,
            _ui_scale: u32,
            _serial: u32,
            _product: Option<u32>,
        ) -> Result<Self> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn display_id(&self) -> u32 {
            0
        }
        pub fn refresh_id(&mut self) -> Option<u32> {
            None
        }
        pub fn ensure_live(&mut self) -> Result<bool> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn unmirror(&mut self) -> Result<super::Unmirror> {
            Ok(super::Unmirror::NotMirrored)
        }
        pub fn begin_unmirror(&mut self) -> Result<bool> {
            Ok(false)
        }
        pub fn finish_unmirror(&mut self) -> super::Unmirror {
            super::Unmirror::NotMirrored
        }
        pub fn take_unmirrored(&mut self) -> bool {
            false
        }
        pub fn recreate(&mut self) -> Result<()> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn refresh_bounds(&mut self) {}
        pub fn origin_pts(&self) -> (f64, f64) {
            (0.0, 0.0)
        }
        pub fn size_pts(&self) -> (f64, f64) {
            (0.0, 0.0)
        }
        pub fn mode_px(&self) -> (u32, u32) {
            (0, 0)
        }
        pub fn ui_scale(&self) -> u32 {
            1
        }
        pub fn resize(&mut self, _width: u32, _height: u32, _ui_scale: u32) -> Result<()> {
            Err(anyhow!("virtual display is macOS-only"))
        }
        pub fn restore_idle_size(&mut self, _w: u32, _h: u32, _ui_scale: u32) -> Result<bool> {
            Ok(false)
        }
        pub fn reanchor_as_main(&mut self) -> Result<bool> {
            Err(anyhow!("virtual display is macOS-only"))
        }
    }

    pub struct PrimaryOverride;

    impl PrimaryOverride {
        pub fn install(_virtual_display_id: u32) -> Result<Option<Self>> {
            Err(anyhow!("primary-display override is macOS-only"))
        }
    }

    pub struct DetachedPrimary;

    impl DetachedPrimary {
        pub fn install(_virtual_display_id: u32) -> Result<Self> {
            Err(anyhow!("primary-display detach is macOS-only"))
        }
    }

    pub struct CapturedPrimary;

    impl CapturedPrimary {
        pub fn install(_virtual_display_id: u32) -> Result<Self> {
            Err(anyhow!("primary-display capture is macOS-only"))
        }
        pub fn reassert_blanking(&self) -> usize {
            0
        }
        pub fn reposition_aside(&self) -> Result<bool> {
            Ok(false)
        }
    }

    pub struct LateCover;

    impl LateCover {
        pub fn cover(&self) -> Result<bool> {
            Ok(false)
        }
    }

    pub struct ShieldedPrimary;

    impl ShieldedPrimary {
        pub fn late_cover(&self) -> LateCover {
            LateCover
        }
        pub fn install(_virtual_display_id: u32) -> Result<Self> {
            Err(anyhow!("primary-display shielding is macOS-only"))
        }
        pub fn reassert_blanking(&self) -> usize {
            0
        }
        pub fn reposition_aside(&self) -> Result<bool> {
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_monitor_the_user_made_main_stays_main() {
        // The virtual display (54) to the right of a main monitor (2), the
        // built-in panel (1) moved aside.
        assert_eq!(aside_anchor(54, 2, &[1], (1600, 0)), (1600, 0));
        // The virtual display main, or the panel being moved: as before.
        assert_eq!(aside_anchor(54, 54, &[1], (0, 0)), (0, 0));
        assert_eq!(aside_anchor(54, 1, &[1], (1440, 0)), (0, 0));
    }

    #[test]
    fn windows_are_brought_back_when_a_monitor_moves_the_virtual_display() {
        let layout = |displays: &[u32], vd_origin| Layout {
            displays: displays.to_vec(),
            vd_origin,
        };
        let before = layout(&[1, 54], (0, 0));
        // Plugged in, and macOS had it saved as the main screen (2026-12-30).
        assert!(layout(&[1, 2, 54], (1600, 0)).left_windows_behind(&before));
        // Plugged in beside the virtual display, which stayed where it was.
        assert!(!layout(&[1, 2, 54], (0, 0)).left_windows_behind(&before));
        // macrdp's own move.
        assert!(!layout(&[1, 54], (144, 0)).left_windows_behind(&before));
        assert!(!before.left_windows_behind(&before));
    }

    #[test]
    fn only_screens_mirroring_the_virtual_display_need_separating() {
        let d = |id, mirrors| OtherDisplay {
            id,
            builtin: id == 1,
            mirrors,
        };
        // The lid opened during a session: the panel comes back as a mirror.
        assert_eq!(panels_mirroring(23, &[d(1, 23)]), vec![1]);
        // A screen of its own, or a mirror of another monitor.
        assert_eq!(panels_mirroring(23, &[d(1, 0), d(5, 1)]), Vec::<u32>::new());
        assert_eq!(panels_mirroring(23, &[]), Vec::<u32>::new());
    }

    #[test]
    fn a_screen_separated_late_is_put_back_and_none_after_the_end() {
        let mut late = LatePanels::default();
        // macOS refused: nothing to put back, and the next look tries again.
        assert_eq!(late.add(|| vec![1], |_| Err("refused")), Err("refused"));
        assert!(late.panels.is_empty());
        // The lid opened twice in one session.
        for _ in 0..2 {
            assert_eq!(late.add(|| vec![1], |_| Ok::<_, ()>(())), Ok(vec![1]));
        }
        assert_eq!(late.end(), vec![1]);
        let after = late.add(|| vec![1], |_| -> Result<(), ()> { panic!("separated") });
        assert_eq!(after, Ok(vec![]));
        assert!(late.end().is_empty());
    }

    #[test]
    fn aside_origins_keep_dock_edges_and_corners_of_the_virtual_display_free() {
        // Nothing may sit beside or below the virtual display (0,0)-(vd_w,1084):
        // that would take a Dock edge. Only the first panel may touch it, and
        // only along the top edge; a narrower one must leave both top corners
        // free (a touched corner kills its hot corner).
        let vd_w = 1728;
        let below_top = |y: i32, h: i32| y + h <= 0;

        // Narrower panel (the lid-open MacBook Air): centered, corners free.
        let one = aside_origins(vd_w, &[(1, 1440, 900)]);
        assert_eq!(one, vec![(1, 144, -900)]);

        // A stack: only the first touches the virtual display, each later one
        // sits on top of the previous one, overlapping it so they connect.
        let panels = [(1, 1440, 900), (7, 3840, 2160), (9, 0, 0)];
        let placed = aside_origins(vd_w, &panels);
        let (_, x0, y0) = placed[0];
        assert!(
            x0 > 0 && x0 + 1440 < vd_w,
            "first panel covers a top corner"
        );
        for i in 0..placed.len() {
            let (_, x, y) = placed[i];
            let (w, h) = (panels[i].1.max(1), panels[i].2.max(1));
            assert!(below_top(y, h), "panel {i} reaches below the top edge");
            if i > 0 {
                let (_, px, py) = placed[i - 1];
                let pw = panels[i - 1].1.max(1);
                assert_eq!(y + h, py, "panel {i} doesn't sit on the one below");
                assert!(
                    x < px + pw && px < x + w,
                    "panel {i} doesn't overlap the one below"
                );
            }
        }
        assert_eq!(y0, -900);

        // Too wide to center without covering both top corners: diagonal,
        // touching only the top-left corner.
        assert_eq!(
            aside_origins(vd_w, &[(1, 2560, 1440)]),
            vec![(1, -2560, -1440)]
        );
        assert_eq!(
            aside_origins(vd_w, &[(1, vd_w, 900)]),
            vec![(1, -vd_w, -900)]
        );
    }

    #[test]
    fn only_a_2x_client_gets_hidpi() {
        assert!(!scale_wants_hidpi(0)); // not announced
        assert!(!scale_wants_hidpi(100)); // Windows App, Retina off
        assert!(!scale_wants_hidpi(175)); // macOS has no fractional scaling
        assert!(scale_wants_hidpi(200)); // Windows App, Retina on
        assert!(scale_wants_hidpi(300));
    }

    #[test]
    fn auto_policy_follows_the_announced_scale() {
        use std::sync::{atomic::AtomicU32, Arc};
        let scale = Arc::new(AtomicU32::new(100));
        let policy = HidpiPolicy::Auto(scale.clone());
        assert!(policy.capable());
        assert_eq!(policy.ui_scale(), 1);
        scale.store(200, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(policy.ui_scale(), 2);
        assert!(!HidpiPolicy::Off.capable());
        assert_eq!(HidpiPolicy::Off.ui_scale(), 1);
        assert!(HidpiPolicy::On.capable());
        assert_eq!(HidpiPolicy::On.ui_scale(), 2);
    }

    #[test]
    fn a_mid_session_scale_change_switches_the_ui_scale() {
        use std::sync::{atomic::AtomicU32, Arc};
        let policy = HidpiPolicy::Auto(Arc::new(AtomicU32::new(200)));
        // Window moved from the Retina panel to a 1x monitor.
        assert!(policy.observe_client_scale(Some(100)));
        assert_eq!(policy.ui_scale(), 1);
        // Same scale again, or no scale in the layout: nothing to re-mode.
        assert!(!policy.observe_client_scale(Some(100)));
        assert!(!policy.observe_client_scale(None));
        assert_eq!(policy.ui_scale(), 1);
        // And back to the Retina panel.
        assert!(policy.observe_client_scale(Some(200)));
        assert_eq!(policy.ui_scale(), 2);
        // A fixed policy ignores the client.
        assert!(!HidpiPolicy::On.observe_client_scale(Some(100)));
        assert_eq!(HidpiPolicy::On.ui_scale(), 2);
    }

    /// Live check of the HiDPI re-mode rules against the real WindowServer.
    /// Creates (and destroys) a virtual display under a test-only identity,
    /// so it can't disturb a running macrdp:
    ///   cargo test --release hidpi_switching_live -- --ignored --nocapture
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "creates a real virtual display"]
    fn hidpi_switching_live() {
        let mut vd = VirtualDisplay::new(3456, 2170, 60, true, 2).unwrap();
        let id = vd.display_id();
        let state = |vd: &VirtualDisplay| (vd.size_pts(), is_hidpi_virtual_display(id));
        assert_eq!(state(&vd), ((1728.0, 1085.0), true), "created HiDPI");
        // Retina client at 3456x2168: 1728x1084 points.
        vd.resize(3456, 2168, 2).unwrap();
        assert_eq!(state(&vd), ((1728.0, 1084.0), true), "2x client");
        // 1x client at 1728x1084: the same 1728x1084-point HiDPI mode,
        // captured at the session size. No scale switch.
        vd.resize(1728, 1084, 1).unwrap();
        assert_eq!(state(&vd), ((1728.0, 1084.0), true), "1x client");
        assert_eq!(vd.ui_scale(), 1);
        // A live resize down and back up while staying HiDPI: the second
        // step is where the half-size variant can appear.
        vd.resize(1728, 1084, 2).unwrap();
        assert_eq!(state(&vd), ((864.0, 542.0), true), "small HiDPI");
        vd.resize(3456, 2168, 2).unwrap();
        assert_eq!(state(&vd), ((1728.0, 1084.0), true), "large HiDPI again");
        // A 1x client at another size.
        vd.resize(1440, 900, 1).unwrap();
        assert_eq!(state(&vd), ((1440.0, 900.0), true), "1x client at 1440x900");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_small_size_left_at_one_to_one_asks_for_half_the_points() {
        use macos::session_size_one_to_one_mode as fit;
        // The iPhone: 952x510 at 1x landed on 1904x1020 points at 1:1; half
        // the points lands on the 1:1 duplicate at 952x510.
        assert_eq!(fit(true, (952, 510), (1904, 1020)), Some((476, 255)));
        // An odd size rounds up, so the display covers the session.
        assert_eq!(fit(true, (952, 509), (1904, 1018)), Some((476, 255)));
        // Landed where asked (scaled, or the half-size variant): nothing to do.
        assert_eq!(fit(true, (952, 509), (952, 509)), None);
        assert_eq!(fit(true, (952, 510), (476, 255)), None);
        // Not a HiDPI display: 1:1 is what it was asked for.
        assert_eq!(fit(false, (952, 509), (1904, 1018)), None);
    }

    /// The iPhone's 1x 952x510 session: macOS won't scale 952 points, so the
    /// display runs 1:1 at 952x510 points instead of the blurry 1:1 duplicate
    /// at twice that. Creates a display, so run it only on a Mac nobody is
    /// connected to:
    /// `cargo test --release small_one_x_client_live -- --ignored --nocapture`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "creates a real virtual display"]
    fn small_one_x_client_live() {
        let mut vd = VirtualDisplay::new(3456, 2168, 60, true, 2).unwrap();
        let id = vd.display_id();
        vd.resize(952, 510, 1).unwrap();
        eprintln!(
            "952x510 at 1x: points={:?} hidpi={}",
            vd.size_pts(),
            is_hidpi_virtual_display(id)
        );
        assert_eq!(vd.size_pts(), (952.0, 510.0), "1:1 at the session size");
        assert!(!is_hidpi_virtual_display(id));
        // Back to the Mac's own Retina session.
        vd.resize(3456, 2168, 2).unwrap();
        assert_eq!(vd.size_pts(), (1728.0, 1084.0));
        assert!(is_hidpi_virtual_display(id));
    }

    /// clintcan's case from the mini: a display created at 960x540 points
    /// (1920x1080 pixels) re-moded for a 1x client at 1920x1080. Checks the
    /// real backing size, which `CGDisplayBounds` can't show. Creates a
    /// display, so run it only on a Mac nobody is connected to:
    /// `cargo test --release one_x_1080p_live -- --ignored --nocapture`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn one_x_1080p_live() {
        use core_graphics::display::CGDisplay;
        let _ = tracing_subscriber::fmt()
            .with_env_filter("info")
            .with_test_writer()
            .try_init();
        let mut vd = VirtualDisplay::new(1920, 1080, 60, true, 2).unwrap();
        let id = vd.display_id();
        let mode = |id| {
            CGDisplay::new(id)
                .display_mode()
                .map(|m| (m.width(), m.height(), m.pixel_width(), m.pixel_height()))
        };
        println!(
            "created: {:?} hidpi={}",
            mode(id),
            is_hidpi_virtual_display(id)
        );
        vd.resize(1920, 1080, 1).unwrap();
        println!(
            "1x 1920x1080: {:?} hidpi={}",
            mode(id),
            is_hidpi_virtual_display(id)
        );
        assert_eq!(vd.size_pts(), (1920.0, 1080.0));
        // Whatever route took, the registry must match the real pixels.
        let px = mode(id).map(|m| m.2);
        assert_eq!(is_hidpi_virtual_display(id), px == Some(3840));
        vd.resize(1920, 1080, 2).unwrap();
        println!(
            "2x 1920x1080: {:?} hidpi={}",
            mode(id),
            is_hidpi_virtual_display(id)
        );
        println!("points {:?}", vd.size_pts());
        assert_eq!(vd.size_pts(), (960.0, 540.0));
        assert_eq!(
            is_hidpi_virtual_display(id),
            mode(id).map(|m| m.2) == Some(1920)
        );
        // Re-modes after that: a Retina client, then 1x at another size.
        for (w, h, scale) in [(3456, 2168, 2), (1440, 900, 1), (1920, 1080, 1)] {
            vd.resize(w, h, scale).unwrap();
            println!(
                "{w}x{h}@{scale}: {:?} points {:?} hidpi={}",
                mode(id),
                vd.size_pts(),
                is_hidpi_virtual_display(id)
            );
            assert_eq!(vd.size_pts().0 as u32, w / scale);
            let px = mode(id).map(|m| m.2);
            assert_eq!(
                is_hidpi_virtual_display(id),
                px == Some(u64::from(2 * (w / scale)))
            );
        }
    }

    #[test]
    fn mirror_spec_round_trips_and_rejects_malformed_input() {
        let mirrors = vec![(1, 9), (3, 0)];
        assert_eq!(mirror_spec(&mirrors), "1:9,3:0");
        assert_eq!(parse_mirror_spec("1:9,3:0"), Some(mirrors));
        for bad in ["", "1", "1:", "1:9,", "1:-1", "1:2:3"] {
            assert_eq!(parse_mirror_spec(bad), None, "{bad:?}");
        }
    }

    /// Not a test: the helper process `mirror_displays` starts when the caller
    /// is a test binary. Does nothing unless asked to.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn mirror_helper() {
        if let Ok(spec) = std::env::var(macos::TEST_MIRROR_ENV) {
            std::process::exit(macos::run_mirror_helper(&spec));
        }
    }

    /// Not a test: the helper process `arrange_displays` starts when the caller
    /// is a test binary. Does nothing unless asked to.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn arrange_helper() {
        if let Ok(spec) = std::env::var(macos::TEST_ARRANGE_ENV) {
            let for_session =
                std::env::var(macos::TEST_ARRANGE_FOR_SESSION_ENV).as_deref() == Ok("true");
            std::process::exit(macos::run_arrange_helper(&spec, for_session));
        }
    }

    /// Every mirror change macrdp makes, each followed by a re-mode: this
    /// process must go on seeing the display's real size. Made in this
    /// process, a mirror change froze it at the old one, and clicks landed in
    /// the wrong place. Needs a built-in panel that is on (lid open), and
    /// rearranges the displays, so run it only on a Mac nobody is connected to:
    /// `cargo test mirror_changes_keep_the_view_live -- --ignored --nocapture`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "creates a real virtual display and re-mirrors the built-in panel"]
    fn mirror_changes_keep_the_view_live() {
        use core_graphics::display::CGDisplay;
        let settle = || std::thread::sleep(std::time::Duration::from_millis(700));
        let panel = online_display_ids()
            .into_iter()
            .find(|&id| CGDisplay::new(id).is_builtin())
            .expect("a built-in panel that is on");
        let mut vd = VirtualDisplay::new(2304, 1426, 60, true, 2).unwrap();
        let id = vd.display_id();
        settle();
        let mut check = |what: &str| {
            for (w, h) in [(3456, 2168), (2304, 1426)] {
                vd.resize(w, h, 2)
                    .unwrap_or_else(|e| panic!("{what}: {w}x{h}: {e:#}"));
                let size = CGDisplay::new(id).bounds().size;
                let want = (f64::from(w / 2), f64::from(h / 2));
                assert_eq!((size.width, size.height), want, "{what}");
            }
        };
        let mirrors = |id: u32| CGDisplay::new(id).mirrors_display();
        for round in 0..2 {
            macos::remirror_onto_vd(id, &[panel]);
            settle();
            assert_eq!(mirrors(panel), id, "round {round}");
            check("the panel mirrors the virtual display");
            // What the shield does when a client connects.
            macos::mirror_displays(&[(panel, 0)]).unwrap();
            macos::wait_until_unmirrored(panel);
            macos::reposition_physicals_aside(id, &[panel]).unwrap();
            settle();
            check("shield up");
            assert_eq!(
                mirrors(panel),
                0,
                "a re-mode must not bring the mirror back"
            );
        }
        // The lid making the virtual display a mirror of the panel.
        macos::mirror_displays(&[(id, panel)]).unwrap();
        settle();
        assert_eq!(mirrors(id), panel);
        macos::mirror_displays(&[(id, 0)]).unwrap();
        macos::wait_until_unmirrored(id);
        settle();
        check("un-mirrored");
    }

    /// Not a test: the helper process `select_mode_out_of_process` starts
    /// when the caller is a test binary. Does nothing unless asked to.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn select_mode_helper() {
        if let Ok(spec) = std::env::var(macos::TEST_SELECT_MODE_ENV) {
            std::process::exit(run_select_mode_helper(&spec));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn landing_uses_the_pixel_width_when_there_is_one() {
        use macos::{classify_landing as c, Landed as L};
        let m = (1920, 1080);
        // Right points at 2x pixels: taken at once.
        assert!(matches!(
            c(true, m, m, Some(3840), false, false),
            Some(L::Exact)
        ));
        // Right points at 1:1: only after the settle, never as Exact.
        assert!(c(true, m, m, Some(1920), true, false).is_none());
        assert!(matches!(
            c(true, m, m, Some(1920), true, true),
            Some(L::Unscaled)
        ));
        // No pixel reading: the old mode can't count as the new one.
        assert!(c(true, m, m, None, false, false).is_none());
        assert!(matches!(c(true, m, m, None, false, true), Some(L::Exact)));
        // The variants, once the bounds moved or after the settle.
        assert!(c(true, m, (960, 540), Some(1920), false, false).is_none());
        assert!(matches!(
            c(true, m, (960, 540), Some(1920), true, false),
            Some(L::HalfVariant)
        ));
        assert!(matches!(
            c(true, m, (3840, 2160), None, false, true),
            Some(L::OneToOne)
        ));
        // A size that is none of these keeps waiting.
        assert!(c(true, (1728, 972), (960, 540), Some(1920), true, true).is_none());
        // Not HiDPI: points are pixels.
        assert!(matches!(
            c(false, m, m, Some(1920), false, false),
            Some(L::Exact)
        ));
    }

    #[test]
    fn the_panel_keeps_the_configured_shape() {
        // Before it's set, a display's panel follows its creation size.
        // (The one global: no other test sets it.)
        assert!(PANEL_SIZE_PX.get().is_none());
        assert_eq!(panel_basis(1170, 2532), (1170, 2532));
        // Once set (to VD_WIDTH x VD_HEIGHT), a portrait creation size from
        // the last session doesn't change the panel's shape.
        set_panel_size_px(1920, 1080);
        assert_eq!(panel_basis(1170, 2532), (1920, 1080));
        set_panel_size_px(800, 600); // only the first call counts
        assert_eq!(panel_basis(3456, 2168), (1920, 1080));
    }

    #[test]
    fn panel_size_is_the_cosmetic_label_without_hidpi() {
        assert_eq!(panel_size_mm(3456, 2168, false), (600.0, 338.0));
    }

    #[test]
    fn hidpi_panel_keeps_common_retina_widths_in_the_scaled_band() {
        let (w_mm, h_mm) = panel_size_mm(3456, 2168, true);
        let ppi = |px: u32| f64::from(px) / (w_mm / 25.4);
        // The band macOS selected the scaled mode in, measured on 26.6.
        for px in [1440, 2560, 2880, 3024, 3456, 3840] {
            assert!(
                (155.0..=460.0).contains(&ppi(px)),
                "{px} px -> {} PPI",
                ppi(px)
            );
        }
        // Fixed width (it can't change after creation), aspect follows.
        assert_eq!(panel_size_mm(1920, 1080, true).0, w_mm);
        assert!((h_mm / w_mm - 2168.0 / 3456.0).abs() < 1e-9);
    }

    const OURS: DisplayIdentity = DisplayIdentity {
        vendor: VENDOR_ID,
        serial: 4242,
    };
    const PANEL: DisplayIdentity = DisplayIdentity {
        vendor: 0x610,
        serial: 0,
    };
    const SESSION: (u32, u32) = (3024, 1898);

    fn online(id: u32, identity: DisplayIdentity) -> OnlineDisplay {
        OnlineDisplay {
            id,
            identity,
            builtin: identity == PANEL,
            size_px: if identity == PANEL {
                (3024, 1964)
            } else {
                SESSION
            },
        }
    }

    fn pick(cached: u32, live: u32, online: &[OnlineDisplay]) -> Option<u32> {
        pick_display_id(cached, live, online, OURS, SESSION)
    }

    /// Live: the stable identity is reused across starts, and a second display
    /// while the first holds it falls back to the pid. Creates real displays.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "creates real virtual displays"]
    fn stable_identity_is_reused_and_falls_back_live() {
        let pid = std::process::id();
        let stable = stable_serial(unsafe { libc::getuid() });
        let first = VirtualDisplay::new(1280, 720, 60, false, 1).expect("first display");
        assert_eq!(
            first.serial(),
            stable,
            "the first display takes the stable identity"
        );
        let second = VirtualDisplay::new(1280, 720, 60, false, 1).expect("second display");
        assert_eq!(
            second.serial(),
            pid,
            "a second display while the first lives falls back to the pid"
        );
        drop(second);
        drop(first);
        std::thread::sleep(std::time::Duration::from_secs(1));
        let again = VirtualDisplay::new(1280, 720, 60, false, 1).expect("display after a restart");
        assert_eq!(again.serial(), stable, "the stable identity is free again");
    }

    #[test]
    fn the_stable_serial_is_per_user_and_never_a_pid() {
        assert_eq!(stable_serial(501), stable_serial(501));
        assert_ne!(stable_serial(501), stable_serial(502));
        // Above every macOS pid (at most 99 999), so the pid fallback never
        // collides with another user's stable identity.
        assert!(stable_serial(0) > 99_999);
        // Below 2^24: extra displays put their index in the top byte.
        assert!(stable_serial(u32::MAX) < 1 << 24);
    }

    #[test]
    fn the_stable_serial_is_tried_before_the_pid() {
        assert_eq!(serial_candidates(501, 4242), [stable_serial(501), 4242]);
    }

    #[test]
    fn keeps_the_cached_id_while_it_is_ours() {
        let online = [online(1, PANEL), online(17, OURS)];
        assert_eq!(pick(17, 17, &online), Some(17));
    }

    #[test]
    fn follows_the_live_id_after_re_registration() {
        let online = [online(1, PANEL), online(21, OURS)];
        assert_eq!(pick(17, 21, &online), Some(21));
    }

    #[test]
    fn finds_the_display_by_identity_when_the_live_id_is_stale() {
        let online = [online(1, PANEL), online(23, OURS)];
        assert_eq!(pick(22, 22, &online), Some(23));
    }

    #[test]
    fn a_reused_id_belonging_to_another_display_is_not_ours() {
        let other = DisplayIdentity { serial: 7, ..OURS };
        let online = [online(17, other), online(21, OURS)];
        assert_eq!(pick(17, 17, &online), Some(21));
    }

    #[test]
    fn keeps_an_online_cached_id_whose_identity_reads_differently() {
        let odd = DisplayIdentity {
            vendor: 0x756e6b6e,
            serial: 99,
        };
        let online = [online(29, odd)];
        assert_eq!(pick(29, 29, &online), Some(29));
    }

    #[test]
    fn reports_a_display_that_is_gone() {
        let online = [online(1, PANEL)];
        assert_eq!(pick(17, 17, &online), None);
        assert_eq!(pick(17, 0, &[]), None);
    }

    /// The reopen after SCK stopped the capture has no live id, only the cached one.
    #[test]
    fn a_reregistered_virtual_display_is_found_by_vendor_then_by_size() {
        const ODD: DisplayIdentity = DisplayIdentity {
            vendor: 1,
            serial: 1,
        };
        let same = [online(22, OURS)];
        assert_eq!(pick(22, 0, &same), Some(22));
        let by_vendor = [online(1, PANEL), online(23, OURS)];
        assert_eq!(pick(22, 0, &by_vendor), Some(23));
        let by_size = [
            OnlineDisplay {
                size_px: SESSION,
                ..online(1, PANEL)
            },
            online(23, ODD),
        ];
        assert_eq!(pick(22, 0, &by_size), Some(23));
        let ambiguous = [online(23, ODD), online(24, ODD)];
        assert_eq!(pick(22, 0, &ambiguous), None);
        let gone = [online(1, PANEL)];
        assert_eq!(pick(22, 0, &gone), None);
    }

    #[test]
    fn another_macrdp_display_of_the_session_size_is_not_taken() {
        let other = DisplayIdentity { serial: 7, ..OURS };
        assert_eq!(pick(22, 0, &[online(23, other)]), None);
    }

    #[test]
    fn remap_follows_chains_and_survives_cycles() {
        assert_eq!(follow_remap(&[], 17), 17);
        assert_eq!(follow_remap(&[(17, 21)], 17), 21);
        assert_eq!(follow_remap(&[(17, 21), (21, 23)], 17), 23);
        assert_eq!(follow_remap(&[(17, 21)], 5), 5);
        assert!([17, 21].contains(&follow_remap(&[(17, 21), (21, 17)], 17)));
    }

    /// The handle's own id wins even when the display reads as someone else's
    /// size and identity: nothing else would find it.
    #[test]
    fn follows_the_live_id_when_nothing_else_identifies_it() {
        let odd = OnlineDisplay {
            id: 21,
            identity: DisplayIdentity {
                vendor: 0x756e6b6e,
                serial: 99,
            },
            builtin: false,
            size_px: (800, 600),
        };
        assert_eq!(pick(17, 21, &[odd]), Some(21));
        assert_eq!(pick(17, 0, &[odd]), None);
    }

    #[test]
    fn a_display_that_moves_back_maps_to_its_newest_id() {
        record_id_change(80_001, 80_002);
        record_id_change(80_002, 80_001);
        assert_eq!(current_id(80_001), 80_001);
        assert_eq!(current_id(80_002), 80_001);
    }

    #[test]
    fn recorded_changes_reach_current_id() {
        record_id_change(90_017, 90_021);
        record_id_change(90_021, 90_023);
        assert_eq!(current_id(90_017), 90_023);
        assert_eq!(current_id(90_021), 90_023);
        assert_eq!(current_id(90_023), 90_023);
    }

    #[test]
    fn only_a_lone_builtin_panel_beside_a_main_vd_is_stranded() {
        let panel = OtherDisplay {
            id: 1,
            builtin: true,
            mirrors: 0,
        };
        assert_eq!(stranded_panel(true, &[panel]), Some(1));
        // The panel is main: the lock screen is on it already.
        assert_eq!(stranded_panel(false, &[panel]), None);
        // Mirroring already; lid closed.
        assert_eq!(
            stranded_panel(
                true,
                &[OtherDisplay {
                    mirrors: 22,
                    ..panel
                }]
            ),
            None
        );
        assert_eq!(stranded_panel(true, &[]), None);
        // Someone's own arrangement with a monitor.
        let monitor = OtherDisplay {
            id: 2,
            builtin: false,
            mirrors: 0,
        };
        assert_eq!(stranded_panel(true, &[monitor]), None);
        assert_eq!(stranded_panel(true, &[panel, monitor]), None);
    }

    /// Only an un-mirror that worked is recorded, so one macOS refused is
    /// never "put back".
    #[test]
    fn an_unmirror_is_done_only_once_the_mirror_is_gone() {
        assert_eq!(unmirror_outcome(None, 0), Unmirror::NotMirrored);
        assert_eq!(unmirror_outcome(Some(1), 1), Unmirror::StillMirrored);
        // It took effect later than the wait: the next look settles it.
        assert_eq!(unmirror_outcome(Some(1), 0), Unmirror::Done);
        // Mirrored again since the last look, and not asked yet.
        assert_eq!(unmirror_outcome(None, 1), Unmirror::StillMirrored);
    }

    #[test]
    fn the_mirror_is_put_back_when_both_displays_are_there() {
        assert_eq!(can_remirror(22, 1, 0, &[1, 22]), Ok(()));
        // The panel mirroring some third display doesn't settle ours.
        assert_eq!(can_remirror(22, 1, 5, &[1, 5, 22]), Ok(()));
    }

    #[test]
    fn the_mirror_is_not_put_back_onto_an_offline_display() {
        assert!(can_remirror(22, 1, 0, &[22]).is_err());
        assert!(can_remirror(22, 1, 0, &[1]).is_err());
        assert!(can_remirror(22, 1, 0, &[]).is_err());
    }

    /// --shield-primary already made the panel mirror the virtual display;
    /// mirroring back the other way would undo it.
    #[test]
    fn the_mirror_is_not_put_back_against_the_shields() {
        assert!(can_remirror(22, 1, 22, &[1, 22]).is_err());
    }

    /// The Mac's own screen goes back to its configured size after a phone,
    /// not after a client near that size, whose reconnect would then be slow.
    #[test]
    fn only_a_very_different_size_is_restored() {
        let configured = (1728.0, 1084.0);
        // Seen live 2026-12-18 after an iPhone client.
        assert!(far_from_size((952.0, 510.0), configured));
        assert!(far_from_size((3440.0, 1440.0), configured));
        assert!(!far_from_size(configured, configured));
        assert!(!far_from_size((1512.0, 949.0), configured));
        assert!(!far_from_size((1920.0, 1080.0), configured));
    }
}
