//! The controller asks to apply verified grants. Only the running agent
//! can distinguish an idle socket from an idle, fully restored desktop.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// The installed plist and app share the same BUNDLE_PREFIX.macrdp ID.
// PID 1 also adopts orphaned development servers. The label is a guard
// against accidentally exiting those processes, not an authentication token.
fn matches_agent(parent: i32, label: Option<&str>, bundle: Option<&str>) -> bool {
    parent == 1 && bundle.is_some_and(|id| id.ends_with(".macrdp") && label == Some(id))
}

#[cfg(target_os = "macos")]
pub(super) fn is_launch_agent() -> bool {
    let label = std::env::var("XPC_SERVICE_NAME").ok();
    // SAFETY: getppid has no preconditions. Foundation returns a retained,
    // optional identifier, which we copy before leaving the pool.
    objc2::rc::autoreleasepool(|_| unsafe {
        let bundle = objc2_foundation::NSBundle::mainBundle()
            .bundleIdentifier()
            .map(|id| id.to_string());
        matches_agent(libc::getppid(), label.as_deref(), bundle.as_deref())
    })
}

#[derive(Default)]
struct Activity {
    connected: bool,
    last_transport: Option<Instant>,
}

impl Activity {
    fn idle(&self) -> bool {
        !self.connected
            && self
                .last_transport
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(3))
    }
}

#[derive(Clone, Default)]
pub(crate) struct ActivityHook(Arc<Mutex<Activity>>);

impl ironrdp_server::ConnectionHandler for ActivityHook {
    fn on_connection_info(&mut self, _: &ironrdp_server::ConnectionInfo) {
        self.0.lock().unwrap().connected = true;
    }

    fn on_authenticated_from(
        &mut self,
        _: Option<std::net::SocketAddr>,
        success: bool,
        _: Option<&str>,
    ) {
        if success {
            self.0.lock().unwrap().last_transport = Some(Instant::now());
        }
    }

    fn on_disconnected(
        &mut self,
        _: std::net::SocketAddr,
        _: Duration,
        _: Option<&ironrdp_server::ServerError>,
    ) -> ironrdp_server::PostConnectionAction {
        let mut activity = self.0.lock().unwrap();
        activity.connected = false;
        activity.last_transport = Some(Instant::now());
        ironrdp_server::PostConnectionAction::Continue
    }
}

impl ActivityHook {
    pub(super) fn when_idle(&self, tracker: &crate::capture::SessionTracker, apply: impl FnOnce()) {
        let Ok(activity) = self.0.try_lock() else {
            return;
        };
        if !activity.idle() {
            return;
        }
        // Signal shutdown explicitly tears down a live private session.
        // Here the slot must already be empty. Keep it locked through exit
        // and never re-enter its async lock from shared cleanup.
        // This slot stays occupied through grace and lock confirmation.
        // The watcher keeps its lock through physical restoration and Drop.
        let Ok(slot) = tracker.displays.try_lock() else {
            return;
        };
        if slot.is_none()
            && tracker.parked.lock().unwrap().is_none()
            && tracker.count.load(std::sync::atomic::Ordering::SeqCst) == 0
        {
            apply();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn auto_apply_requires_the_server_launch_agent() {
        let id = Some("org.example.macrdp");
        assert!(matches_agent(1, id, id));
        assert!(!matches_agent(42, id, id));
        assert!(!matches_agent(1, None, id));
        assert!(!matches_agent(1, None, None));
        assert!(!matches_agent(1, id, None));
        assert!(!matches_agent(1, Some("com.clintcan.macrdp"), id));
        assert!(!matches_agent(1, Some("org.example.macrdp.controller"), id));
        assert!(!matches_agent(1, Some("other"), Some("other")));
    }

    #[test]
    fn restart_requires_idle_transport_and_completed_display_teardown() {
        let hook = ActivityHook::default();
        let tracker = crate::capture::SessionTracker::default();
        let blocked = || panic!("restarted an occupied desktop");
        hook.0.lock().unwrap().connected = true;
        hook.when_idle(&tracker, blocked);
        hook.0.lock().unwrap().connected = false;
        hook.0.lock().unwrap().last_transport = Some(Instant::now());
        hook.when_idle(&tracker, blocked);
        hook.0.lock().unwrap().last_transport = None;
        tracker.count.store(1, Ordering::SeqCst);
        hook.when_idle(&tracker, blocked);
        tracker.count.store(0, Ordering::SeqCst);
        #[cfg(not(target_os = "macos"))]
        {
            *tracker.displays.try_lock().unwrap() =
                Some(crate::virtual_display::AttachedDisplays::stub());
            hook.when_idle(&tracker, blocked);
            drop(tracker.displays.try_lock().unwrap().take());
        }
        #[cfg(not(target_os = "macos"))]
        {
            *tracker.parked.lock().unwrap() =
                Some(crate::virtual_display::AttachedDisplays::stub());
            hook.when_idle(&tracker, blocked);
            drop(tracker.parked.lock().unwrap().take());
        }
        let cleanup = tracker.displays.try_lock().unwrap();
        hook.when_idle(&tracker, blocked);
        drop(cleanup);
        let mut applied = false;
        hook.when_idle(&tracker, || applied = true);
        assert!(applied);
    }
}
