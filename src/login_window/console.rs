//! Who owns the console: the login window, or a logged-in user.
//!
//! `/dev/console` belongs to root (uid 0) or the window server's role account
//! (uid 88) while the login window shows, and to the user once someone logs in
//! (observed on macOS 27). A plain `stat` answers it with no framework calls.
//!
//! When a user takes the console, the user's own macrdp agent is about to
//! start, so the login-window server must get out of the way at once: reset
//! every connection (no disconnect PDU, so clients treat it as a dropped link
//! and reconnect) and exit 0. launchd also sends SIGTERM about 120 ms after
//! the change; this poll is the backup for when that signal is late or
//! missing.
//!
//! "A user owns the console" counts only once it holds for
//! [`STEADY_READS`] reads in a row spanning at least [`STEADY_SPAN`]
//! ([`UserStreak`]), so a stale owner seen for a moment right after a log out
//! doesn't make the server exit for good.

use std::time::{Duration, Instant};

use tracing::{info, warn};

/// Console owners that mean "the login window is showing".
const LOGIN_WINDOW_UIDS: [u32; 2] = [0, 88];

/// Who owns the console now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    LoginWindow,
    User(u32),
    /// `/dev/console` could not be read.
    Unknown,
}

/// Classify a `/dev/console` owner uid.
pub fn classify(uid: u32) -> Owner {
    if LOGIN_WINDOW_UIDS.contains(&uid) {
        Owner::LoginWindow
    } else {
        Owner::User(uid)
    }
}

/// Reads in a row that must say "a user owns the console".
pub const STEADY_READS: u32 = 3;
/// The least time those reads must span.
pub const STEADY_SPAN: Duration = Duration::from_secs(2);

/// Debounces "a user owns the console" (see the module comment).
#[derive(Debug, Default)]
pub struct UserStreak {
    /// When the current run of user reads began, and how many there were.
    run: Option<(Instant, u32)>,
}

impl UserStreak {
    /// Notes one read taken at `now`. Returns the uid once a user has
    /// owned the console steadily; any other read starts over.
    pub fn observe(&mut self, owner: Owner, now: Instant) -> Option<u32> {
        let Owner::User(uid) = owner else {
            self.run = None;
            return None;
        };
        let (began, reads) = self.run.get_or_insert((now, 0));
        *reads += 1;
        (*reads >= STEADY_READS && now.duration_since(*began) >= STEADY_SPAN).then_some(uid)
    }
}

/// Read the current console owner.
pub fn owner() -> Owner {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata("/dev/console") {
        Ok(meta) => classify(meta.uid()),
        Err(_) => Owner::Unknown,
    }
}

/// Poll the console owner every `every` on a plain thread (independent of
/// the tokio runtime) and, once a user owns it steadily ([`UserStreak`]),
/// reset every connection and exit 0.
pub fn spawn_watch(every: Duration) {
    let spawned = std::thread::Builder::new()
        .name("console-watch".into())
        .spawn(move || {
            let mut warned = false;
            let mut streak = UserStreak::default();
            loop {
                let now_owner = owner();
                if let Some(uid) = streak.observe(now_owner, Instant::now()) {
                    info!(
                        uid = uid,
                        "a user logged in; closing the listener and resetting every \
                         connection so the client reconnects to the user's macrdp"
                    );
                    super::listener::reset_all_and_exit();
                }
                match now_owner {
                    Owner::Unknown if !warned => {
                        warn!("cannot read the owner of /dev/console; still polling");
                        warned = true;
                    }
                    _ => {}
                }
                std::thread::sleep(every);
            }
        });
    if let Err(err) = spawned {
        warn!(error = %err, "could not start the console watch; relying on launchd's SIGTERM at login");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_and_windowserver_mean_login_window() {
        assert_eq!(classify(0), Owner::LoginWindow);
        assert_eq!(classify(88), Owner::LoginWindow);
        assert_eq!(classify(501), Owner::User(501));
    }

    #[test]
    fn user_must_own_the_console_steadily() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut s = UserStreak::default();
        // A stale owner for a moment, then the login window again.
        assert_eq!(s.observe(Owner::User(501), at(0)), None);
        assert_eq!(s.observe(Owner::LoginWindow, at(500)), None);
        // Three reads are not enough until they span 2 s.
        assert_eq!(s.observe(Owner::User(501), at(1000)), None);
        assert_eq!(s.observe(Owner::User(501), at(1500)), None);
        assert_eq!(s.observe(Owner::User(501), at(2000)), None);
        assert_eq!(s.observe(Owner::User(501), at(3000)), Some(501));
        // An unreadable console also starts over.
        let mut s = UserStreak::default();
        s.observe(Owner::User(501), at(0));
        s.observe(Owner::Unknown, at(1000));
        s.observe(Owner::User(501), at(2000));
        assert_eq!(s.observe(Owner::User(501), at(3000)), None);
    }
}
