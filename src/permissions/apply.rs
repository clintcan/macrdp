//! The controller asks to apply verified grants. Only the running agent
//! can distinguish an idle socket from an idle, fully restored desktop.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    fn when_idle(&self, tracker: &crate::capture::SessionTracker, apply: impl FnOnce()) {
        let Ok(activity) = self.0.try_lock() else {
            return;
        };
        if !activity.idle() {
            return;
        }
        // A read guard follows the overlay and any delayed lock worker.
        let Ok(_idle) = tracker.overlay_work.try_write() else {
            return;
        };
        if tracker.count.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            apply();
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn apply(&self, tracker: &crate::capture::SessionTracker) {
        self.when_idle(tracker, || {
            tracing::info!(
                "Applying verified permissions on an idle desktop; launchd will restart macrdp"
            );
            crate::file_promise_lazy::shutdown_cleanup();
            crate::rdpdr::shutdown_cleanup();
            std::process::exit(0);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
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
        let cleanup = tracker.overlay_work.try_read().unwrap();
        hook.when_idle(&tracker, blocked);
        drop(cleanup);
        let mut applied = false;
        hook.when_idle(&tracker, || applied = true);
        assert!(applied);
    }
}
