//! App-switcher HUD IPC client.
//!
//! Pushes SHOW/ADVANCE/HIDE commands to the `macrdphud` helper process (which
//! draws a non-activating overlay panel the SCK capture picks up, so the remote
//! client sees a visual Cmd+Tab/Option+Tab switcher). macrdp spawns the helper
//! with one end of a connected Unix socket pair as its stdin and keeps the other
//! end ([`set_stream`]); nothing listens on a port, so no other process can
//! reach the helper.
//!
//! Strictly best-effort and non-blocking from the caller's side: the input/RDP
//! path calls [`show`]/[`advance`]/[`hide`], which only `try_send` onto a bounded
//! channel and return immediately. A dedicated worker thread owns the stream and
//! does the blocking writes off the input path. If the helper is gone (a failed
//! write drops the stream for good) or the channel is full, commands are
//! dropped — the switch itself always proceeds (the HUD is purely cosmetic).
//!
//! Wire framing mirrors the smart-card bridge (opcode `u8` + big-endian lengths):
//!   SHOW(1):    [display_id:u32][cursor:u16][count:u16] then count×([pid:i32][name_len:u16][name])
//!   ADVANCE(2): [cursor:u16]
//!   HIDE(3):    (no payload)
//!
//! The helper answers each SHOW with one LAYOUT on the same socket, giving
//! where it drew the panel and each icon, so the input path can hit-test the
//! pointer ([`hit_test`]): hovering an icon selects it, clicking one switches.
//!   LAYOUT(0x81): [panel x,y,w,h: f32×4][count:u16] then count×([pid:i32][x,y,w,h: f32×4])
//! Rects are global CoreGraphics points (top-left origin). A LAYOUT is used only
//! if it answers the newest SHOW written, and it's discarded the moment the
//! switcher hides, so a stale one can't steer a later click.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const WRITE_TIMEOUT: Duration = Duration::from_millis(200);

/// macrdp's end of the socket pair whose other end is the helper's stdin,
/// until the worker thread takes it.
static STREAM: Mutex<Option<UnixStream>> = Mutex::new(None);

/// Hand over macrdp's end of the helper's socket pair. Called once, right after
/// the helper is spawned, before any switch can send.
pub fn set_stream(stream: UnixStream) {
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    match stream.try_clone() {
        Ok(reader) => spawn_layout_reader(reader),
        Err(e) => {
            tracing::warn!(error = %e, "app-switcher HUD: no reader for icon layouts; clicks on it won't switch")
        }
    }
    *STREAM.lock().unwrap_or_else(|e| e.into_inner()) = Some(stream);
}

/// Where the helper drew the switcher, in global CoreGraphics points.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    panel: Rect,
    cells: Vec<(i32, Rect)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// What the pointer is over while the switcher is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The icon of the app with this pid.
    App(i32),
    /// The panel, but not an icon (a gap, the margin, the name strip).
    Panel,
}

impl Layout {
    fn hit(&self, x: f64, y: f64) -> Option<Hit> {
        if !self.panel.contains(x, y) {
            return None;
        }
        Some(
            self.cells
                .iter()
                .find(|(_, r)| r.contains(x, y))
                .map_or(Hit::Panel, |(pid, _)| Hit::App(*pid)),
        )
    }
}

/// The layout of the switcher on screen, if it is showing and the helper has
/// reported where it drew it.
static LAYOUT: Mutex<Option<Layout>> = Mutex::new(None);
/// Cheap "is there a layout" check for the mouse-move hot path.
static LAYOUT_LIVE: AtomicBool = AtomicBool::new(false);
/// SHOWs queued for the helper / LAYOUTs read back. The helper answers every
/// SHOW in order, so a LAYOUT is current only when the counts match. Counted
/// when queued, not when written, so the answer to an older SHOW can't match
/// while a newer one is still waiting to be written.
static SHOWS_SENT: AtomicU64 = AtomicU64::new(0);

fn set_layout(layout: Option<Layout>) {
    let mut g = LAYOUT.lock().unwrap_or_else(|e| e.into_inner());
    LAYOUT_LIVE.store(layout.is_some(), Ordering::Release);
    *g = layout;
}

/// What the global point `(x, y)` is over, or None when the switcher isn't
/// showing (or the helper hasn't reported its layout) or the point is outside it.
pub fn hit_test(x: f64, y: f64) -> Option<Hit> {
    if !LAYOUT_LIVE.load(Ordering::Acquire) {
        return None;
    }
    LAYOUT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|l| l.hit(x, y))
}

/// Most apps a LAYOUT may list; anything larger means the stream is corrupt.
const MAX_LAYOUT_CELLS: usize = 1024;

fn read_f32(r: &mut impl Read) -> std::io::Result<f64> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(f64::from(f32::from_bits(u32::from_be_bytes(b))))
}

fn read_rect(r: &mut impl Read) -> std::io::Result<Rect> {
    Ok(Rect {
        x: read_f32(r)?,
        y: read_f32(r)?,
        w: read_f32(r)?,
        h: read_f32(r)?,
    })
}

/// Read one message from the helper. `Ok(None)` = an unknown opcode or an
/// implausible length: the stream can't be resynced.
fn read_layout(r: &mut impl Read) -> std::io::Result<Option<Layout>> {
    let mut op = [0u8; 1];
    r.read_exact(&mut op)?;
    if op[0] != 0x81 {
        return Ok(None);
    }
    let panel = read_rect(r)?;
    let mut c = [0u8; 2];
    r.read_exact(&mut c)?;
    let count = usize::from(u16::from_be_bytes(c));
    if count > MAX_LAYOUT_CELLS {
        return Ok(None);
    }
    let mut cells = Vec::with_capacity(count);
    for _ in 0..count {
        let mut p = [0u8; 4];
        r.read_exact(&mut p)?;
        cells.push((i32::from_be_bytes(p), read_rect(r)?));
    }
    Ok(Some(Layout { panel, cells }))
}

fn spawn_layout_reader(mut stream: UnixStream) {
    let spawned = std::thread::Builder::new()
        .name("macrdp-hud-rx".into())
        .spawn(move || {
            let mut answered: u64 = 0;
            loop {
                match read_layout(&mut stream) {
                    Ok(Some(layout)) => {
                        answered += 1;
                        // Only the answer to the newest SHOW describes what is
                        // on screen; an older one (a SHOW overtaken by the next)
                        // or one for a switcher already hidden is dropped.
                        if answered == SHOWS_SENT.load(Ordering::Acquire)
                            && SHOWING.load(Ordering::Acquire)
                        {
                            set_layout(Some(layout));
                        }
                    }
                    Ok(None) => {
                        tracing::warn!(
                            "app-switcher HUD sent an unreadable layout; clicks on it won't switch"
                        );
                        set_layout(None);
                        return;
                    }
                    Err(_) => {
                        set_layout(None);
                        return;
                    }
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "app-switcher HUD: couldn't start the layout reader");
    }
}

/// True from a SHOW until the next HIDE, so a LAYOUT arriving after the
/// switcher closed isn't installed.
static SHOWING: AtomicBool = AtomicBool::new(false);

enum HudMsg {
    Show {
        display_id: u32,
        cursor: u16,
        apps: Vec<(i32, String)>,
    },
    Advance {
        cursor: u16,
    },
    Hide,
}

static SENDER: OnceLock<SyncSender<HudMsg>> = OnceLock::new();

/// The `CGDirectDisplayID` macrdp is capturing — the helper centers the panel on
/// it. Set once from `main` (the virtual display's id, or the main display's id on
/// the mirror-primary path). 0 = let the helper fall back to the main screen.
static DISPLAY_ID: AtomicU32 = AtomicU32::new(0);

/// Set the captured display id the HUD should center on. Called from `main`.
pub fn set_display_id(id: u32) {
    DISPLAY_ID.store(id, Ordering::Relaxed);
}

/// Get-or-start the worker thread, returning its sender. Spawns on first use, so
/// nothing happens unless the feature is enabled and a switch occurs.
fn sender() -> &'static SyncSender<HudMsg> {
    SENDER.get_or_init(|| {
        let (tx, rx) = sync_channel::<HudMsg>(64);
        std::thread::Builder::new()
            .name("macrdp-hud".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    let mut guard = STREAM.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(s) = guard.as_mut() else { continue };
                    if s.write_all(&encode(&msg)).is_err() {
                        // A partial frame may have gone out, so the stream can't
                        // be trusted again; the helper exits on end-of-file.
                        *guard = None;
                        set_layout(None);
                    }
                }
            })
            .expect("spawn macrdp-hud thread");
        tx
    })
}

fn encode(msg: &HudMsg) -> Vec<u8> {
    let mut b = Vec::new();
    match msg {
        HudMsg::Show {
            display_id,
            cursor,
            apps,
        } => {
            b.push(1);
            b.extend_from_slice(&display_id.to_be_bytes());
            b.extend_from_slice(&cursor.to_be_bytes());
            let count = u16::try_from(apps.len()).unwrap_or(u16::MAX);
            b.extend_from_slice(&count.to_be_bytes());
            for (pid, name) in apps.iter().take(count as usize) {
                b.extend_from_slice(&pid.to_be_bytes());
                let nb = name.as_bytes();
                let nlen = u16::try_from(nb.len()).unwrap_or(u16::MAX);
                b.extend_from_slice(&nlen.to_be_bytes());
                b.extend_from_slice(&nb[..nlen as usize]);
            }
        }
        HudMsg::Advance { cursor } => {
            b.push(2);
            b.extend_from_slice(&cursor.to_be_bytes());
        }
        HudMsg::Hide => b.push(3),
    }
    b
}

fn send(msg: HudMsg) {
    let is_show = matches!(msg, HudMsg::Show { .. });
    if is_show {
        SHOWS_SENT.fetch_add(1, Ordering::AcqRel);
    }
    // try_send: never block the caller; drop if the worker is backed up.
    if sender().try_send(msg).is_err() && is_show {
        SHOWS_SENT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Show the switcher with `apps` (pid + display name) selecting `cursor`, centered
/// on the captured display (see [`set_display_id`]).
pub fn show(apps: Vec<(i32, String)>, cursor: usize) {
    // The old layout no longer describes the screen; the helper reports the new one.
    SHOWING.store(true, Ordering::Release);
    set_layout(None);
    send(HudMsg::Show {
        display_id: crate::virtual_display::current_id(DISPLAY_ID.load(Ordering::Relaxed)),
        cursor: u16::try_from(cursor).unwrap_or(0),
        apps,
    });
}

/// Move the selection highlight (snapshot stays frozen for the session).
pub fn advance(cursor: usize) {
    send(HudMsg::Advance {
        cursor: u16::try_from(cursor).unwrap_or(0),
    });
}

/// Hide the overlay (session committed / no candidates).
pub fn hide() {
    SHOWING.store(false, Ordering::Release);
    set_layout(None);
    send(HudMsg::Hide);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn hit_finds_the_icon_the_panel_or_nothing() {
        let l = Layout {
            panel: rect(100.0, 200.0, 300.0, 120.0),
            cells: vec![
                (11, rect(120.0, 220.0, 80.0, 80.0)),
                (22, rect(208.0, 220.0, 80.0, 80.0)),
            ],
        };
        assert_eq!(l.hit(150.0, 250.0), Some(Hit::App(11)));
        assert_eq!(l.hit(208.0, 299.0), Some(Hit::App(22)));
        // The gap between icons, and the name strip below them.
        assert_eq!(l.hit(204.0, 250.0), Some(Hit::Panel));
        assert_eq!(l.hit(150.0, 310.0), Some(Hit::Panel));
        // Outside the panel (its right and bottom edges are exclusive).
        assert_eq!(l.hit(99.0, 250.0), None);
        assert_eq!(l.hit(400.0, 250.0), None);
        assert_eq!(l.hit(150.0, 320.0), None);
    }

    fn put_rect(b: &mut Vec<u8>, r: [f32; 4]) {
        for v in r {
            b.extend_from_slice(&v.to_bits().to_be_bytes());
        }
    }

    #[test]
    fn read_layout_decodes_the_helpers_message() {
        let mut b = vec![0x81];
        put_rect(&mut b, [10.0, 20.0, 300.0, 120.5]);
        b.extend_from_slice(&2u16.to_be_bytes());
        b.extend_from_slice(&(-7i32).to_be_bytes());
        put_rect(&mut b, [30.0, 40.0, 80.0, 80.0]);
        b.extend_from_slice(&1234i32.to_be_bytes());
        put_rect(&mut b, [118.0, 40.0, 80.0, 80.0]);
        let l = read_layout(&mut b.as_slice()).unwrap().unwrap();
        assert_eq!(l.panel, rect(10.0, 20.0, 300.0, 120.5));
        assert_eq!(
            l.cells,
            vec![
                (-7, rect(30.0, 40.0, 80.0, 80.0)),
                (1234, rect(118.0, 40.0, 80.0, 80.0))
            ]
        );
    }

    #[test]
    fn read_layout_rejects_a_corrupt_stream() {
        assert!(read_layout(&mut [0x02u8, 0, 0].as_slice())
            .unwrap()
            .is_none());
        let mut b = vec![0x81];
        put_rect(&mut b, [0.0; 4]);
        b.extend_from_slice(&u16::MAX.to_be_bytes());
        assert!(read_layout(&mut b.as_slice()).unwrap().is_none());
        // Truncated mid-message.
        assert!(read_layout(&mut [0x81u8, 0, 0].as_slice()).is_err());
    }
}
