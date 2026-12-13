//! Headless sessions share the console. Keep the physical barriers until
//! the lock decision. Without confirmation, keep the virtual display.
#[cfg(target_os = "macos")]
use crate::virtual_display as vd;
use crate::virtual_display::{CapturedPrimary, DetachedPrimary, ShieldedPrimary};
#[cfg(target_os = "macos")]
use anyhow::ensure;
use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Privacy {
    pub detach: bool,
    pub capture: bool,
    activity: Option<Arc<crate::lock_activity::ConnectionActivity>>,
    pub captured: Arc<Mutex<Option<CapturedPrimary>>>,
    pub shielded: Arc<Mutex<Option<ShieldedPrimary>>>,
    detached: Mutex<Option<DetachedPrimary>>,
    #[cfg(target_os = "macos")]
    input: Mutex<Option<local_input::Filter>>,
    #[cfg(target_os = "macos")]
    helper: Mutex<Option<crate::shield::Session>>,
    #[cfg(target_os = "macos")]
    excluded: Mutex<u32>,
    awake: Mutex<Option<std::process::Child>>,
    pub prevent_sleep: bool,
    changed: Mutex<Option<Instant>>,
}

impl Privacy {
    pub fn new(
        detach: bool,
        capture: bool,
        activity: Option<Arc<crate::lock_activity::ConnectionActivity>>,
        captured: Arc<Mutex<Option<CapturedPrimary>>>,
        shielded: Arc<Mutex<Option<ShieldedPrimary>>>,
        prevent_sleep: bool,
    ) -> Self {
        Self {
            detach,
            capture,
            activity,
            captured,
            shielded,
            prevent_sleep,
            ..Self::default()
        }
    }

    // Called with the display gate held. Store each guard immediately, so
    // cancelling setup between steps takes the same protected exit path.
    pub async fn engage(&self, id: u32) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            *self.input.lock().unwrap() = Some(local_input::Filter::start()?);
            if self.prevent_sleep {
                *self.awake.lock().unwrap() = crate::prevent_sleep("-d");
            }
            *self.helper.lock().unwrap() = Some(crate::shield::Session::start(id)?);
            *self.excluded.lock().unwrap() = id;
        }
        if self.detach {
            let guard = crate::install_overlay("detach", DetachedPrimary::install, id).await?;
            *self.detached.lock().unwrap() = Some(guard);
            self.settle().await?;
        } else if self.capture {
            let guard = crate::install_overlay("capture", CapturedPrimary::install, id).await?;
            *self.captured.lock().unwrap() = Some(guard);
            *self.changed.lock().unwrap() = Some(Instant::now());
        } else {
            let guard = crate::install_overlay("shield", ShieldedPrimary::install, id).await?;
            *self.shielded.lock().unwrap() = Some(guard);
        }
        Ok(())
    }

    pub async fn settle(&self) -> Result<()> {
        // WindowServer can report a successful transaction before the
        // panel actually disappears. Require two clean samples.
        let mut clean = false;
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let stable = !self.reconcile()?;
            if stable && clean {
                return Ok(());
            }
            clean = stable;
        }
        anyhow::bail!("physical displays did not stay detached");
    }

    pub fn reconcile(&self) -> Result<bool> {
        #[cfg(target_os = "macos")]
        {
            ensure!(
                crate::shield::connected(),
                "physical shield helper disconnected"
            );
            ensure!(
                self.input
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(local_input::Filter::active),
                "local input filter stopped"
            );
            // A wake can change the virtual display number. Leaving the
            // old exclusion in place could black out the new desktop and
            // expose a physical panel that inherited the previous number.
            let mut excluded = self.excluded.lock().unwrap();
            let live = vd::current_id(*excluded);
            if live != *excluded {
                crate::shield::show(&[live])?;
                *excluded = live;
            }
            if let Some(guard) = self.detached.lock().unwrap().as_mut() {
                if guard.reconcile()? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Retain all barriers until a reconnect has had the original grace
    /// plus the configured delay. Handshake extensions are bounded by
    /// ConnectionActivity. Only accepted sessions can resume the display.
    pub fn hold(&self, elapsed: Duration) -> bool {
        let delay = self
            .activity
            .as_ref()
            .map(|_| crate::lock_on_disconnect_delay_ms());
        let wait = reconnect_window(delay);
        if elapsed < wait {
            return true;
        }
        self.activity.as_ref().is_some_and(|activity| {
            let since = activity.now_ms().saturating_sub(elapsed.as_millis() as u64);
            activity.decide(false, since, since.saturating_add(wait.as_millis() as u64))
                == crate::lock_activity::LockDecision::Hold
        })
    }

    // A captured panel cannot show loginwindow. Re-establish the opaque
    // helper *before* surrendering CGDisplayCapture, including after EOF.
    #[cfg(target_os = "macos")]
    fn cover_capture(&self) -> Result<()> {
        if self.captured.lock().unwrap().is_none() {
            return Ok(());
        }
        let id = vd::current_id(*self.excluded.lock().unwrap());
        let covered = || -> Result<()> {
            let panels = core_graphics::display::CGDisplay::active_displays()
                .map_err(|e| anyhow::anyhow!("cannot enumerate captured panels: {e}"))?
                .into_iter()
                .filter(|panel| *panel != id)
                .count();
            let count = usize::from(crate::shield::show(&[id])?);
            ensure!(count >= panels, "not all physical panels covered");
            Ok(())
        };
        if covered().is_err() {
            tracing::warn!("replacing lost shield before releasing capture");
            let mut helper = self.helper.lock().unwrap();
            drop(helper.take());
            *helper = Some(crate::shield::Session::start(id)?);
            covered()?;
        }
        Ok(())
    }

    fn prepare_return(&self, normal: bool) -> Return {
        #[cfg(target_os = "macos")]
        if let Err(error) = self.cover_capture() {
            tracing::error!(%error, "cannot cover captured panels; exiting with capture held");
            std::process::exit(crate::DETACH_STUCK_EXIT_CODE);
        }
        drop(self.captured.lock().unwrap().take());
        // Keep the helper and input filter through the capture settle time.
        if let Some(t) = self.changed.lock().unwrap().take() {
            std::thread::sleep(Duration::from_secs(3).saturating_sub(t.elapsed()));
        }
        decide_return(self.activity.is_some(), normal, lock)
    }

    pub async fn finish(self: &Arc<Self>, normal: bool, release: impl FnOnce(Return)) {
        // Leave the Tokio worker free. An OS call can wedge even if polling
        // itself is bounded. Never let a late worker touch a new session.
        let privacy = self.clone();
        let task = tokio::task::spawn_blocking(move || privacy.prepare_return(normal));
        let Ok(Ok(outcome)) = tokio::time::timeout(Duration::from_secs(20), task).await else {
            tracing::error!("display protection worker stalled or failed; exiting to release console input and display guards");
            std::process::exit(crate::DETACH_STUCK_EXIT_CODE);
        };
        if outcome == Return::Unconfirmed {
            tracing::error!("LOCK NOT CONFIRMED after two attempts; restoring local input and panels WITHOUT a lock, retaining remote windows on the virtual display. Check Require password immediately.");
        }
        let physical = (
            self.detached.lock().unwrap().take(),
            self.shielded.lock().unwrap().take(),
        );
        restore_console(physical, outcome, release);
        // Keep the display assertion through physical recovery. Sleeping
        // between enable and layout restoration caused CGError 1014.
        if let Some(mut child) = self.awake.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }

        #[cfg(target_os = "macos")]
        {
            // A fresh helper is installed on every new desktop. Shutdown
            // even if AppKit never acknowledged the last layout change.
            drop(self.helper.lock().unwrap().take());
            drop(self.input.lock().unwrap().take());
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Return {
    Locked,
    Keep,
    Unconfirmed,
}

// Only the disconnect path can request a lock. A failed setup or lost
// barrier still gets a bounded emergency attempt even with locking off.
fn decide_return(configured: bool, normal: bool, mut attempt: impl FnMut() -> bool) -> Return {
    if normal && !configured {
        return Return::Keep;
    }
    for _ in 0..2 {
        if attempt() {
            return if configured {
                Return::Locked
            } else {
                Return::Keep
            };
        }
    }
    Return::Unconfirmed
}

#[cfg(not(target_os = "macos"))]
fn lock() -> bool {
    true
}

#[cfg(target_os = "macos")]
fn lock() -> bool {
    let state = vd::screen_is_locked();
    if state == Some(false) {
        use std::sync::atomic::Ordering;
        crate::AUTO_UNLOCK_SUBMISSIONS.store(0, Ordering::SeqCst);
        crate::AUTO_UNLOCK_GAVE_UP.store(false, Ordering::SeqCst);
    }
    if state != Some(true) && !vd::request_lock() {
        let _ = std::process::Command::new("/usr/bin/open")
            .arg("/System/Library/CoreServices/ScreenSaverEngine.app")
            .status();
    }
    confirm_lock(vd::screen_is_locked, || {
        std::thread::sleep(Duration::from_millis(100))
    })
}

fn restore_console<T>(physical: T, outcome: Return, release: impl FnOnce(Return)) {
    drop(physical);
    release(outcome);
}

fn reconnect_window(delay: Option<u64>) -> Duration {
    Duration::from_millis(2500u64.saturating_add(delay.unwrap_or_default()))
}

fn confirm_lock(mut read: impl FnMut() -> Option<bool>, mut poll: impl FnMut()) -> bool {
    let mut confirmed = false;
    for _ in 0..30 {
        let locked = read() == Some(true);
        if locked && confirmed {
            return true;
        }
        confirmed = locked;
        poll();
    }
    false
}

#[cfg(target_os = "macos")]
mod local_input;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_policy_and_unconfirmed_lock_are_bounded() {
        assert_eq!(decide_return(false, true, || panic!()), Return::Keep);
        assert_eq!(decide_return(false, false, || true), Return::Keep);
        assert_eq!(decide_return(true, true, || true), Return::Locked);
        for configured in [false, true] {
            let mut attempts = 0;
            let outcome = decide_return(configured, configured, || {
                attempts += 1;
                false
            });
            assert_eq!(outcome, Return::Unconfirmed);
            assert_eq!(attempts, 2);
        }
    }

    #[test]
    fn configured_delay_is_added_to_grace() {
        assert_eq!(reconnect_window(None), Duration::from_millis(2500));
        assert_eq!(reconnect_window(Some(0)), Duration::from_millis(2500));
        assert_eq!(reconnect_window(Some(5000)), Duration::from_millis(7500));
        assert_eq!(reconnect_window(Some(22500)), Duration::from_secs(25));
    }

    #[test]
    fn installed_guard_survives_until_lock_and_drops_before_virtual_display() {
        use std::cell::RefCell;
        struct Guard<'a>(&'a RefCell<Vec<&'static str>>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.borrow_mut().push("physical");
            }
        }
        let events = RefCell::new(Vec::new());
        restore_console(
            Some(Guard(&events)),
            decide_return(true, true, || {
                events.borrow_mut().push("locked");
                true
            }),
            |outcome| {
                assert_eq!(outcome, Return::Locked);
                events.borrow_mut().push("virtual");
            },
        );
        assert_eq!(*events.borrow(), ["locked", "physical", "virtual"]);
    }

    #[test]
    fn lock_requires_consecutive_positive_readings() {
        let mut states = [Some(true), None, Some(false), Some(true), Some(true)].into_iter();
        let mut polls = 0;
        assert!(confirm_lock(|| states.next().unwrap(), || polls += 1));
        assert_eq!(polls, 4);
        assert!(!confirm_lock(|| None, || {}));
        assert!(!confirm_lock(|| Some(false), || {}));
    }
}
