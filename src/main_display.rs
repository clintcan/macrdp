//! `--main-display-while-connected`: while a client is connected, the
//! session's primary display is the Mac's main display (the one at (0,0)), so
//! the Dock, the menu bar and new windows appear on the remote primary. On the
//! last disconnect the Mac's own main display goes back to (0,0).
//!
//! Plain `--virtual-display` mode keeps the Mac's own screen main, so the Dock
//! and menu bar stay there and the client never sees them (window-follow moves
//! windows, not those). The headless modes move the virtual display to (0,0)
//! too, but also hide the physical screen; this leaves it on, as a secondary
//! display.
//!
//! The moves run in the display-arrange helper process
//! (`virtual_display::arrange_displays`): configuring displays in macrdp's own
//! process froze its view of them (multi-monitor, 2026-11-25). A crash is
//! safe: the virtual displays go with macrdp, and macOS makes the remaining
//! physical display main again.

/// A display's rectangle in the global display space (points).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Where everything goes while connected: the session's displays at their
/// positions relative to the session's primary (which is at (0,0) in
/// `session`), and the Mac's own displays, keeping their arrangement, to the
/// right of them, top-aligned with the session.
pub fn while_connected(session: &[Placed], physical: &[Placed]) -> Vec<(u32, i32, i32)> {
    let mut out: Vec<_> = session.iter().map(|d| (d.id, d.x, d.y)).collect();
    let right = session.iter().map(|d| d.x + d.w).max().unwrap_or(0);
    let top = session.iter().map(|d| d.y).min().unwrap_or(0);
    out.extend(shifted_to(physical, right, top));
    out
}

/// Where everything goes after the session: the Mac's main display
/// (`physical_main`, or the first physical display if it's gone) back at
/// (0,0) with the others around it as they were, and the session's displays,
/// keeping their arrangement, to the right of them. Without a physical display
/// nothing moves.
pub fn after_session(
    session: &[Placed],
    physical: &[Placed],
    physical_main: u32,
) -> Vec<(u32, i32, i32)> {
    let Some(main) = physical
        .iter()
        .find(|d| d.id == physical_main)
        .or_else(|| physical.first())
    else {
        return Vec::new();
    };
    let (dx, dy) = (-main.x, -main.y);
    let mut out: Vec<_> = physical
        .iter()
        .map(|d| (d.id, d.x + dx, d.y + dy))
        .collect();
    let right = physical.iter().map(|d| d.x + dx + d.w).max().unwrap_or(0);
    let top = physical.iter().map(|d| d.y + dy).min().unwrap_or(0);
    out.extend(shifted_to(session, right, top));
    out
}

/// `displays` moved together so their bounding box's top-left is `(left, top)`.
fn shifted_to(displays: &[Placed], left: i32, top: i32) -> Vec<(u32, i32, i32)> {
    let (Some(min_x), Some(min_y)) = (
        displays.iter().map(|d| d.x).min(),
        displays.iter().map(|d| d.y).min(),
    ) else {
        return Vec::new();
    };
    displays
        .iter()
        .map(|d| (d.id, d.x - min_x + left, d.y - min_y + top))
        .collect()
}

/// Only the moves that change something (`current` holds the displays as they
/// are now).
pub fn changes(placements: &[(u32, i32, i32)], current: &[Placed]) -> Vec<(u32, i32, i32)> {
    placements
        .iter()
        .copied()
        .filter(|&(id, x, y)| {
            current
                .iter()
                .find(|d| d.id == id)
                .is_none_or(|d| (d.x, d.y) != (x, y))
        })
        .collect()
}

/// Remember only physical positions in memory. Reconnects can happen after
/// the user has moved or unplugged a monitor, so snapshot on each attach.
#[derive(Default)]
pub struct OriginalLayout {
    pub main: u32,
    #[cfg(target_os = "macos")]
    screens: Vec<Placed>,
}

#[cfg(any(target_os = "macos", test))]
fn restore_origins(before: &[Placed], now: &[Placed]) -> Vec<(u32, i32, i32)> {
    // Never apply a stale arrangement to a changed set of panels or modes.
    if before.len() != now.len()
        || !before
            .iter()
            .all(|b| b.w > 0 && b.h > 0 && now.iter().any(|n| (n.id, n.w, n.h) == (b.id, b.w, b.h)))
    {
        return Vec::new();
    }
    let original: Vec<_> = before.iter().map(|b| (b.id, b.x, b.y)).collect();
    changes(&original, now)
}

/// A restored virtual configuration can displace the Mac's screens on
/// attach or resize. Correct it only when those screens are still the same
/// and their origins moved. Keep the client monitors together to the right.
#[cfg(any(target_os = "macos", test))]
fn extended_origins(
    before: &[Placed],
    now: &[Placed],
    session_ids: &[u32],
) -> Vec<(u32, i32, i32)> {
    let (session, physical): (Vec<_>, Vec<_>) = now
        .iter()
        .copied()
        .partition(|d| session_ids.contains(&d.id));
    if session.is_empty() || session.len() != session_ids.len() {
        return Vec::new();
    }
    let mut moves = restore_origins(before, &physical);
    if !moves.is_empty() {
        if let Some(edge) = before.iter().max_by_key(|d| d.x + d.w) {
            let target = shifted_to(&session, edge.x + edge.w, edge.y);
            moves.extend(changes(&target, &session));
        }
    }
    moves
}

impl OriginalLayout {
    #[cfg(target_os = "macos")]
    fn active() -> Vec<Placed> {
        core_graphics::display::CGDisplay::active_displays()
            .unwrap_or_default()
            .into_iter()
            .map(imp::rect)
            .collect()
    }

    #[cfg(target_os = "macos")]
    pub fn preserve_extended(&self, session_ids: &[u32]) {
        let moves = extended_origins(&self.screens, &Self::active(), session_ids);
        if moves.is_empty() {
            return;
        }
        if let Err(error) = crate::virtual_display::arrange_displays_for_session(&moves) {
            tracing::warn!(%error, "keeping the Mac's display positions during a virtual session failed");
        }
    }

    #[cfg(target_os = "macos")]
    pub fn forget(&mut self) {
        // A local layout change while parked must survive the next connection.
        self.screens.clear();
    }

    #[cfg(target_os = "macos")]
    pub fn snapshot_without(virtual_id: u32) -> Self {
        let mut layout = Self::snapshot();
        layout.screens.retain(|screen| screen.id != virtual_id);
        if layout.main == virtual_id {
            layout.main = layout.screens.first().map_or(0, |screen| screen.id);
        }
        layout
    }

    #[cfg(target_os = "macos")]
    pub fn snapshot() -> Self {
        Self {
            main: core_graphics::display::CGDisplay::main().id,
            screens: Self::active(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn snapshot() -> Self {
        Self::default()
    }
}

/// Leave a cursor on any usable screen alone, including a secondary or
/// mirrored panel. A parked extended display is still active in CoreGraphics.
#[cfg(any(target_os = "macos", test))]
fn cursor_target(
    active: &[Placed],
    parked: Option<u32>,
    main: u32,
    (x, y): (f64, f64),
) -> Option<Placed> {
    let mut target = None;
    for d in active {
        if Some(d.id) == parked || d.w <= 0 || d.h <= 0 {
            continue;
        }
        if x >= f64::from(d.x)
            && x < f64::from(d.x + d.w)
            && y >= f64::from(d.y)
            && y < f64::from(d.y + d.h)
        {
            return None;
        }
        if target.is_none() || d.id == main {
            target = Some(*d);
        }
    }
    target
}

/// Called on confirmed disconnect or removal, never on a stream resize.
#[cfg(target_os = "macos")]
pub fn recover_cursor(parked: Option<u32>) {
    use core_graphics::display::CGDisplay;
    use core_graphics::event::CGEvent;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;

    let Ok(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return;
    };
    let Ok(event) = CGEvent::new(source) else {
        return;
    };
    let p = event.location();
    let active = OriginalLayout::active();
    let Some(d) = cursor_target(&active, parked, CGDisplay::main().id, (p.x, p.y)) else {
        return;
    };
    let center = CGPoint::new(
        f64::from(d.x) + f64::from(d.w) / 2.0,
        f64::from(d.y) + f64::from(d.h) / 2.0,
    );
    if let Err(e) = CGDisplay::warp_mouse_cursor_position(center) {
        tracing::warn!(
            ?e,
            "failed to move an off-screen cursor to the main display"
        );
    }
}

#[cfg(target_os = "macos")]
impl Drop for OriginalLayout {
    fn drop(&mut self) {
        if self.screens.is_empty() {
            return;
        }
        // Releasing the last CGVirtualDisplay can take a few WindowServer
        // turns. Wait for its removal before checking the physical topology.
        let mut now = Self::active();
        for _ in 0..10 {
            if now.len() == self.screens.len() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            now = Self::active();
        }
        let moves = restore_origins(&self.screens, &now);
        if !moves.is_empty() {
            if let Err(error) = crate::virtual_display::arrange_displays_for_session(&moves) {
                tracing::warn!(%error, "restoring the original physical display positions failed");
            }
        }
        recover_cursor(None);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::sync::Mutex;

    use anyhow::Result;
    use core_graphics::display::CGDisplay;

    use super::{after_session, changes, while_connected, Placed};

    /// The session's displays from the last arrangement (id, position
    /// relative to the primary): for the restore, and for re-applying the
    /// arrangement when a client connects (see `reapply`).
    static SESSION: Mutex<Vec<(u32, i32, i32)>> = Mutex::new(Vec::new());
    /// The Mac's main display just before this session attached its displays.
    static PHYSICAL_MAIN: Mutex<Option<u32>> = Mutex::new(None);

    pub fn set_physical_main(id: u32) {
        SESSION.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *PHYSICAL_MAIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
    }

    pub(super) fn rect(id: u32) -> Placed {
        let b = CGDisplay::new(id).bounds();
        Placed {
            id,
            x: b.origin.x.round() as i32,
            y: b.origin.y.round() as i32,
            w: b.size.width.round() as i32,
            h: b.size.height.round() as i32,
        }
    }

    fn physical(session: &[u32]) -> Vec<Placed> {
        crate::virtual_display::online_display_ids()
            .into_iter()
            .filter(|id| !session.contains(id))
            .map(rect)
            .collect()
    }

    /// Makes the session's primary the main display: `session` lists the
    /// session's displays with their position relative to the primary (the
    /// primary at (0,0)). True if anything moved.
    pub fn arrange_as_main(session: &[(u32, i32, i32)]) -> Result<bool> {
        let ids: Vec<u32> = session.iter().map(|&(id, _, _)| id).collect();
        *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = session.to_vec();
        let placed: Vec<Placed> = session
            .iter()
            .map(|&(id, x, y)| Placed { x, y, ..rect(id) })
            .collect();
        let physical = physical(&ids);
        let mut current: Vec<Placed> = ids.iter().copied().map(rect).collect();
        current.extend(physical.iter().copied());
        let moves = changes(&while_connected(&placed, &physical), &current);
        if moves.is_empty() {
            return Ok(false);
        }
        crate::virtual_display::arrange_displays_for_session(&moves)?;
        tracing::info!(
            ?moves,
            "the session's primary is the main display while connected"
        );
        Ok(true)
    }

    /// Re-applies the last arrangement when a client connects. The arrangement
    /// is made when the session's displays are set up, which can come before
    /// a restore for the previous disconnect (a reconnect whose capture start
    /// outlasts the session watcher's grace); without this the session would
    /// run without the Dock and menu bar. Moves nothing when already in place.
    pub fn reapply() {
        let session = SESSION.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if session.is_empty() {
            return;
        }
        let session: Vec<(u32, i32, i32)> = session
            .into_iter()
            .map(|(id, x, y)| (crate::virtual_display::current_id(id), x, y))
            .collect();
        if let Err(e) = arrange_as_main(&session) {
            tracing::warn!(
                error = format!("{e:#}"),
                "re-applying the main display failed"
            );
        }
    }

    /// Gives the main display back to the Mac after the last client left.
    /// The session's record is kept, so a failed restore is retried by the
    /// next disconnect, and a reconnect can re-apply it.
    pub fn restore() {
        let ids: Vec<u32> = SESSION
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|&(id, _, _)| crate::virtual_display::current_id(id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let Some(physical_main) = *PHYSICAL_MAIN.lock().unwrap_or_else(|e| e.into_inner()) else {
            return;
        };
        let session: Vec<Placed> = ids.iter().copied().map(rect).collect();
        let physical = physical(&ids);
        let mut current = session.clone();
        current.extend(physical.iter().copied());
        let moves = changes(&after_session(&session, &physical, physical_main), &current);
        if moves.is_empty() {
            return;
        }
        match crate::virtual_display::arrange_displays_for_session(&moves) {
            Ok(()) => tracing::info!(?moves, "the Mac's own display is main again"),
            Err(e) => tracing::warn!(
                error = format!("{e:#}"),
                "giving the main display back failed"
            ),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use anyhow::Result;

    pub fn set_physical_main(_id: u32) {}

    pub fn arrange_as_main(_session: &[(u32, i32, i32)]) -> Result<bool> {
        Ok(false)
    }

    pub fn reapply() {}

    pub fn restore() {}
}

pub use imp::{arrange_as_main, reapply, restore, set_physical_main};

/// The session watcher's guard (see `spawn_primary_overlay_watcher`). The
/// arrangement is made when the session's displays are set up; installing the
/// guard on connect re-applies it in case a late restore undid it (see
/// [`reapply`]), and dropping it on the last disconnect gives the main
/// display back.
pub struct Guard;

impl Guard {
    pub fn install(_vd_id: u32) -> anyhow::Result<Self> {
        reapply();
        Ok(Self)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: u32, x: i32, y: i32, w: i32, h: i32) -> Placed {
        Placed { id, x, y, w, h }
    }

    #[test]
    fn disconnect_only_recovers_a_cursor_stranded_off_the_local_panels() {
        let left = d(1, -500, 0, 500, 500);
        let main = d(2, 0, 0, 500, 500);
        let vd = d(3, 500, 0, 500, 500);
        let all = [left, main, vd];
        let remote = (500.0, 10.0);
        assert_eq!(cursor_target(&all, Some(3), 2, remote), Some(main));
        assert_eq!(cursor_target(&all, Some(3), 2, (-1.0, 10.0)), None);
        assert_eq!(cursor_target(&all, None, 2, remote), None);
        assert_eq!(cursor_target(&all[..2], None, 2, remote), Some(main));
        assert_eq!(cursor_target(&[vd], Some(3), 3, remote), None);
        let mirror = Placed { id: 4, ..vd };
        assert_eq!(cursor_target(&[vd, mirror], Some(3), 3, remote), None);
    }

    #[test]
    fn restore_only_matching_panels_after_removing_a_virtual_display() {
        let before = [d(1, 0, 0, 1920, 1080), d(2, -1366, -80, 1366, 768)];
        let moved = [d(2, 1920, 0, 1366, 768), before[0]];
        assert_eq!(restore_origins(&before, &moved), vec![(2, -1366, -80)]);
        assert!(restore_origins(&before, &before).is_empty());
        assert!(restore_origins(&before, &moved[0..1]).is_empty());
        assert!(restore_origins(&before, &[before[0], d(3, 0, 0, 1366, 768)]).is_empty());
        assert!(restore_origins(&before, &[before[0], d(2, 0, 0, 1280, 720)]).is_empty());
    }

    #[test]
    fn a_saved_virtual_layout_must_not_displace_the_macs_screens() {
        let before = [d(1, 0, 0, 1920, 1080), d(2, 1920, -200, 1366, 768)];
        let mut now = vec![
            d(1, 2000, 0, 1920, 1080),
            d(2, 3920, -200, 1366, 768),
            d(9, 0, 0, 1000, 800),
            d(10, 1000, 0, 1000, 800),
        ];
        assert_eq!(
            extended_origins(&before, &now, &[9, 10]),
            vec![
                (1, 0, 0),
                (2, 1920, -200),
                (9, 3286, -200),
                (10, 4286, -200)
            ]
        );
        // Leave a user-arranged extension alone if the Mac hasn't moved.
        now[0] = before[0];
        now[1] = before[1];
        now[2].x = -2000;
        now[3].x = -1000;
        assert!(extended_origins(&before, &now, &[9, 10]).is_empty());
        // No attempted rearrangement when a screen is missing or mirrored.
        assert!(extended_origins(&before, &now[1..], &[9, 10]).is_empty());
    }

    #[test]
    fn one_display_becomes_main_and_the_mac_moves_aside() {
        // The vd at its creation spot right of the Mac's 1920x1080 screen.
        let session = [d(9, 0, 0, 1366, 768)];
        let physical = [d(1, 0, 0, 1920, 1080)];
        assert_eq!(
            while_connected(&session, &physical),
            vec![(9, 0, 0), (1, 1366, 0)]
        );
    }

    #[test]
    fn a_two_monitor_session_keeps_its_layout_with_the_primary_at_origin() {
        // Primary 1920x1080, a 1366x768 monitor to its left.
        let session = [d(9, 0, 0, 1920, 1080), d(10, -1366, 0, 1366, 768)];
        let physical = [d(1, 0, 0, 1920, 1080)];
        assert_eq!(
            while_connected(&session, &physical),
            vec![(9, 0, 0), (10, -1366, 0), (1, 1920, 0)]
        );
    }

    #[test]
    fn the_mac_goes_right_of_a_monitor_right_of_the_primary() {
        // The Windows PC's layout: 1920x1080 primary, 1366x768 to its right.
        let session = [d(9, 0, 0, 1920, 1080), d(10, 1920, 0, 1366, 768)];
        let physical = [d(1, 0, 0, 1920, 1080)];
        assert_eq!(
            while_connected(&session, &physical),
            vec![(9, 0, 0), (10, 1920, 0), (1, 3286, 0)]
        );
    }

    #[test]
    fn the_macs_own_displays_keep_their_arrangement() {
        let session = [d(9, 0, 0, 1920, 1080)];
        let physical = [d(1, 0, 0, 1512, 982), d(2, 1512, -200, 2560, 1440)];
        assert_eq!(
            while_connected(&session, &physical),
            vec![(9, 0, 0), (1, 1920, 200), (2, 3432, 0)]
        );
    }

    #[test]
    fn after_the_session_the_mac_is_main_and_the_session_moves_right() {
        let session = [d(9, 0, 0, 1920, 1080), d(10, -1366, 0, 1366, 768)];
        let physical = [d(1, 1920, 0, 1920, 1080)];
        assert_eq!(
            after_session(&session, &physical, 1),
            vec![(1, 0, 0), (9, 3286, 0), (10, 1920, 0)]
        );
    }

    #[test]
    fn without_the_recorded_main_the_first_physical_display_is_main() {
        let session = [d(9, 0, 0, 1920, 1080)];
        let physical = [d(2, 1920, 0, 1280, 720)];
        assert_eq!(
            after_session(&session, &physical, 1),
            vec![(2, 0, 0), (9, 1280, 0)]
        );
        // No physical display at all (a closed MacBook lid): nothing moves.
        assert!(after_session(&session, &[], 1).is_empty());
    }

    #[test]
    fn only_moves_that_change_something_are_kept() {
        let current = [d(9, 0, 0, 1920, 1080), d(1, 1920, 0, 1920, 1080)];
        assert!(changes(&[(9, 0, 0), (1, 1920, 0)], &current).is_empty());
        assert_eq!(
            changes(&[(9, 0, 0), (1, 2000, 0)], &current),
            vec![(1, 2000, 0)]
        );
    }
}
