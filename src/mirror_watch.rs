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

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::warn;

use crate::capture::SessionTracker;
use crate::virtual_display::{self, Unmirror, VirtualDisplay};

const TICK: Duration = Duration::from_secs(1);

/// The longest wait between attempts while macOS won't stop the mirror. Each
/// attempt reconfigures the displays, which resets `--capture-primary`'s gamma.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// No client for this long before a mirror is put back: past the gap a resize
/// or a reactivation leaves between two display streams.
const IDLE_BEFORE_RESTORE: Duration = Duration::from_secs(5);

/// A connection un-mirrors as its capture starts, before it is counted as
/// connected, so a fresh un-mirror isn't undone under it.
const SETTLE_AFTER_UNMIRROR: Duration = Duration::from_secs(20);

/// The wait after an attempt that left the display mirrored: 2 s, then
/// doubling up to [`MAX_BACKOFF`].
fn next_backoff(previous: Duration) -> Duration {
    (previous * 2).clamp(TICK * 2, MAX_BACKOFF)
}

/// Whether the mirror broken `unmirrored_ago` can go back, with no client
/// counted for `idle`.
fn restore_due(idle: Duration, unmirrored_ago: Duration) -> bool {
    idle >= IDLE_BEFORE_RESTORE && unmirrored_ago >= SETTLE_AFTER_UNMIRROR
}

/// Un-mirrors the display now, unless the server is using it (it un-mirrors
/// for itself at capture start; the next tick looks again). Returns whether
/// the display is free of a mirror.
fn check(vd: &Mutex<VirtualDisplay>) -> bool {
    // Taken so this can't interleave with a resize.
    let mut vd = match vd.try_lock() {
        Ok(vd) => vd,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return true,
    };
    match vd.unmirror() {
        Ok(Unmirror::StillMirrored) => false,
        Ok(Unmirror::NotMirrored | Unmirror::Done) => true,
        Err(e) => {
            warn!(error = ?e, "un-mirroring the virtual display failed");
            false
        }
    }
}

/// Puts a broken mirror back, holding the display so a connection's capture
/// start waits for it (and then un-mirrors again).
fn restore(vd: &Mutex<VirtualDisplay>, tracker: &SessionTracker) {
    // Overlay work (a connect, a teardown, a pending lock) holds a lease; its
    // own disconnect edge restores the mirror in the right order.
    let Ok(_idle) = tracker.overlay_work.try_write() else {
        return;
    };
    let vd = vd.lock().unwrap_or_else(|e| e.into_inner());
    if tracker.count.load(Ordering::SeqCst) == 0 {
        virtual_display::restore_unmirrored(vd.display_id());
    }
}

/// Starts the watch. Call once, from inside the tokio runtime.
pub fn spawn(vd: Arc<Mutex<VirtualDisplay>>, tracker: SessionTracker) {
    tokio::spawn(async move {
        let mut last_connected = Instant::now();
        let mut backoff = Duration::ZERO;
        loop {
            tokio::time::sleep(TICK.max(backoff)).await;
            let connected = tracker.count.load(Ordering::SeqCst) > 0;
            let vd = Arc::clone(&vd);
            // Display calls block; keep them off the runtime's workers.
            let task = if connected {
                last_connected = Instant::now();
                tokio::task::spawn_blocking(move || check(&vd))
            } else {
                backoff = Duration::ZERO;
                let due = virtual_display::unmirrored_ago()
                    .is_some_and(|ago| restore_due(last_connected.elapsed(), ago));
                if !due {
                    continue;
                }
                let tracker = tracker.clone();
                tokio::task::spawn_blocking(move || {
                    restore(&vd, &tracker);
                    true
                })
            };
            match task.await {
                Ok(true) => backoff = Duration::ZERO,
                Ok(false) => backoff = next_backoff(backoff),
                Err(e) => {
                    warn!(error = ?e, "the un-mirror check panicked");
                    backoff = next_backoff(backoff);
                }
            }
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
    fn the_mirror_goes_back_only_once_nobody_is_connecting() {
        let long = Duration::from_secs(600);
        assert!(restore_due(long, long));
        // A resize or a reactivation between two streams.
        assert!(!restore_due(Duration::from_secs(2), long));
        // A connection that un-mirrored and isn't counted yet.
        assert!(!restore_due(long, Duration::from_secs(3)));
    }
}
