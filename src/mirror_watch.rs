//! Keeps the virtual display out of a mirror set while a client is connected,
//! and puts a mirror macrdp broke back once nobody is.
//!
//! Opening a MacBook's lid can make the virtual display a hardware mirror of
//! the built-in panel, which ScreenCaptureKit can't capture: mid-session the
//! remote picture turns black (seen live 2026-12-17). Capture start un-mirrors
//! for a new connection (`VirtualDisplay::unmirror`); this covers a lid opened
//! during one. Runs in every `--virtual-display` mode.
//!
//! The restore (`virtual_display::restore_unmirrored`) normally runs on the
//! overlay watcher's disconnect edge, in order with the overlay's own teardown
//! and before lock-on-disconnect. The one here is for what that edge doesn't
//! cover: modes with no overlay watcher (plain `--virtual-display`,
//! `--make-primary`), and a connection that ended before it was counted or
//! before its overlay was installed.
//!
//! The lid can also bring the panel back as a separate screen with the virtual
//! display still main, which hides the lock screen's password prompt. With
//! `--shield-primary` both restores then make the panel mirror the virtual
//! display, its usual state between sessions.
//!
//! [`spawn_cover_watch`] is the other half, for `--shield-primary` and
//! `--capture-primary`: a panel that comes back as a mirror of the virtual
//! display shows the session, unlocked, until it is separated and hidden.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use tracing::warn;

use crate::capture::SessionTracker;
use crate::virtual_display::{self, Unmirror, VirtualDisplay};

const TICK: Duration = Duration::from_secs(1);

/// The longest wait between attempts while macOS won't stop the mirror. Each
/// attempt reconfigures the displays, which resets `--capture-primary`'s gamma.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// No client for this long before a mirror is put back: past the gap a resize
/// or a reactivation leaves between two display streams, and past a retry of a
/// connection that un-mirrored and then failed.
const IDLE_BEFORE_RESTORE: Duration = Duration::from_secs(5);

/// The wait after an attempt that left the display mirrored: 2 s, then
/// doubling up to [`MAX_BACKOFF`].
fn next_backoff(previous: Duration) -> Duration {
    (previous * 2).clamp(TICK * 2, MAX_BACKOFF)
}

/// Whether the mirror broken `unmirrored_ago` can go back, with no client
/// connected or connecting for `idle`.
fn restore_due(idle: Duration, unmirrored_ago: Duration) -> bool {
    idle.min(unmirrored_ago) >= IDLE_BEFORE_RESTORE
}

fn lock(vd: &Mutex<VirtualDisplay>) -> MutexGuard<'_, VirtualDisplay> {
    vd.lock().unwrap_or_else(|e| e.into_inner())
}

/// Un-mirrors the display now, unless the server is using it (it un-mirrors
/// for itself at capture start; the next tick looks again). Returns whether
/// the display is free of a mirror.
fn check(vd: &Mutex<VirtualDisplay>) -> bool {
    // Locked so this can't interleave with a resize.
    let mut display = match vd.try_lock() {
        Ok(display) => display,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return true,
    };
    match display.begin_unmirror() {
        Ok(false) => {}
        Ok(true) => {
            // Not under the lock: capture start would wait for it on the
            // server's thread.
            let id = display.display_id();
            drop(display);
            virtual_display::wait_until_unmirrored(id);
            display = lock(vd);
        }
        Err(e) => {
            warn!(error = ?e, "un-mirroring the virtual display failed");
            return false;
        }
    }
    display.finish_unmirror() != Unmirror::StillMirrored
}

/// Whether the built-in panel should mirror the virtual display while no
/// client is connected (`--shield-primary` keeping the panel visible).
static MIRROR_PANEL: AtomicBool = AtomicBool::new(false);

/// [`restore_if_idle`], unless overlay work is under way. Returns whether it
/// changed, or tried to change, the panel's mirroring.
fn restore(vd: &Mutex<VirtualDisplay>, tracker: &SessionTracker, unmirrored: bool) -> bool {
    // Overlay work (a connect, a teardown, a pending lock) holds a lease; its
    // own disconnect edge restores the mirror in the right order.
    let Ok(_idle) = tracker.overlay_work.try_write() else {
        return false;
    };
    restore_now(vd, tracker, unmirrored)
}

/// Puts a broken mirror back, and mirrors a panel that came back as a separate
/// screen, unless a client is connected or connecting. Holds the display's lock
/// throughout, so a connection's capture start comes either before (and is
/// seen) or after (and un-mirrors again).
pub fn restore_if_idle(vd: &Mutex<VirtualDisplay>, tracker: &SessionTracker) {
    restore_now(vd, tracker, true);
}

fn restore_now(vd: &Mutex<VirtualDisplay>, tracker: &SessionTracker, unmirrored: bool) -> bool {
    let vd = lock(vd);
    if tracker.in_use() || (unmirrored && virtual_display::restore_unmirrored(vd.display_id())) {
        return false;
    }
    MIRROR_PANEL.load(Ordering::SeqCst) && virtual_display::mirror_stranded_panel(vd.display_id())
}

/// Starts the watch. Call once, from inside the tokio runtime.
pub fn spawn(vd: Arc<Mutex<VirtualDisplay>>, tracker: SessionTracker, mirror_panel: bool) {
    MIRROR_PANEL.store(mirror_panel, Ordering::SeqCst);
    tokio::spawn(async move {
        let mut last_used = Instant::now();
        let mut backoff = Duration::ZERO;
        let mut next_check = Instant::now();
        let mut was_used = false;
        loop {
            tokio::time::sleep(TICK).await;
            let vd = Arc::clone(&vd);
            if tracker.in_use() {
                if !was_used {
                    (was_used, backoff, next_check) = (true, Duration::ZERO, Instant::now());
                }
                last_used = Instant::now();
                // Still connecting: capture start un-mirrors for itself.
                if tracker.count.load(Ordering::SeqCst) == 0 || last_used < next_check {
                    continue;
                }
                // Display calls block; keep them off the runtime's workers.
                let free = tokio::task::spawn_blocking(move || check(&vd)).await;
                if let Err(e) = &free {
                    warn!(error = ?e, "the un-mirror check panicked");
                }
                backoff = match free {
                    Ok(true) => Duration::ZERO,
                    _ => next_backoff(backoff),
                };
                next_check = Instant::now() + backoff;
            } else {
                if was_used {
                    (was_used, backoff, next_check) = (false, Duration::ZERO, Instant::now());
                }
                let idle = last_used.elapsed();
                let unmirrored =
                    virtual_display::unmirrored_ago().is_some_and(|ago| restore_due(idle, ago));
                let panel = MIRROR_PANEL.load(Ordering::SeqCst)
                    && idle >= IDLE_BEFORE_RESTORE
                    && Instant::now() >= next_check;
                if !unmirrored && !panel {
                    continue;
                }
                let tracker = tracker.clone();
                let tried =
                    tokio::task::spawn_blocking(move || restore(&vd, &tracker, unmirrored)).await;
                if let Err(e) = &tried {
                    warn!(error = ?e, "putting the mirror back panicked");
                }
                // Back off after a try; one that worked needs no second.
                backoff = match tried {
                    Ok(false) => Duration::ZERO,
                    _ => next_backoff(backoff),
                };
                next_check = Instant::now() + backoff;
            }
        }
    });
}

/// How often to look for a screen that isn't hidden yet. Short: until
/// it is covered, it shows the session.
const COVER_TICK: Duration = Duration::from_millis(250);

/// Hides screens that appear while the overlay in `slot` is up, the wait for
/// lock-on-disconnect included. `cover` hands over that work from the overlay,
/// to run with the slot unlocked. Call once, from inside the tokio runtime.
pub fn spawn_cover_watch<T, C>(slot: Arc<Mutex<Option<T>>>, cover: fn(&T) -> C)
where
    T: Send + 'static,
    C: FnOnce() -> anyhow::Result<bool> + Send + 'static,
{
    tokio::spawn(async move {
        let mut backoff = Duration::ZERO;
        loop {
            tokio::time::sleep(COVER_TICK.max(backoff)).await;
            // A slot in use is being changed; look again on the next tick.
            let work = match slot.try_lock() {
                Ok(overlay) => overlay.as_ref().map(cover),
                Err(_) => None,
            };
            let Some(work) = work else { continue };
            // Display calls block; keep them off the runtime's workers.
            backoff = match tokio::task::spawn_blocking(work).await {
                Ok(Ok(_)) => Duration::ZERO,
                Ok(Err(e)) => {
                    warn!(
                        error = format!("{e:#}"),
                        "couldn't hide a screen that appeared during the session; it may be \
                         showing the desktop"
                    );
                    next_backoff(backoff)
                }
                Err(e) => {
                    warn!(error = ?e, "hiding a new screen panicked");
                    next_backoff(backoff)
                }
            };
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_unmirror_backs_off_to_a_cap() {
        let mut waits = vec![next_backoff(Duration::ZERO)];
        for _ in 0..7 {
            waits.push(next_backoff(*waits.last().unwrap()));
        }
        let secs: Vec<u64> = waits.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn the_mirror_goes_back_only_after_a_quiet_spell() {
        let long = Duration::from_secs(600);
        assert!(restore_due(long, long));
        // A resize or a reactivation between two streams.
        assert!(!restore_due(Duration::from_secs(2), long));
        // A connection that un-mirrored and then failed; it may retry.
        assert!(!restore_due(long, Duration::from_secs(3)));
    }
}
