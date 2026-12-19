//! macrdp owns the screen capture and remote input grants.
//! Publish the server's observations before requesting anything. The tray
//! can ask this process to recheck or request ONE grant without a restart.
//! No screen contents, credentials or user-supplied paths cross this interface.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

mod apply;
mod recovery;
#[cfg(target_os = "macos")]
pub(crate) use apply::ActivityHook;
#[cfg(target_os = "macos")]
pub(crate) use recovery::Trial;
#[cfg(target_os = "macos")]
use recovery::{State, GATE};
mod fresh;
#[cfg(target_os = "macos")]
mod screen;
#[cfg(target_os = "macos")]
pub use fresh::{run_probe, PROBE_ARG};

const STATUS: &str = "permission-status.json";
const REQUEST: &str = "permission-request.json";
const AUTOMATIC_INTERVAL: u64 = 24 * 60 * 60;
const RETRY_INTERVAL: u64 = 5;
const MAX_REQUEST_AGE: Duration = Duration::from_secs(30);
const MAX_FILE_BYTES: u64 = 4096;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Apply,
    Check,
    Screen,
    Accessibility,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    pid: u32,
    #[serde(rename = "requestID")]
    id: String,
    action: Action,
}

impl Request {
    fn valid(&self) -> bool {
        self.pid == std::process::id()
            && self.id.len() == 36
            && self.id.as_bytes().iter().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    *b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct Access {
    screen: bool,
    // Older controllers use this field alone to decide whether input is ready.
    accessibility: bool,
    #[serde(default, rename = "inputRestricted")]
    input_restricted: bool,
}

impl Access {
    // Starting with macOS 27.3, per-app AX trust can coexist with a denial
    // of global CGEventPost. We send keyboard and mouse events at the HID tap.
    fn preflight(
        screen: bool,
        ax_trusted: bool,
        macos: (isize, isize),
        can_post: impl FnOnce() -> bool,
    ) -> Self {
        let input_restricted = ax_trusted && macos >= (27, 3) && !can_post();
        Self {
            screen,
            accessibility: ax_trusted && !input_restricted,
            input_restricted,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Reminders {
    screen: Option<u64>,
    accessibility: Option<u64>,
}

impl Reminders {
    /// None = server startup. A check (including a check after a settings
    /// change) never issues a request. Record the timestamp BEFORE the API
    /// call so even a launchd bounce during a prompt respects the cooldown.
    fn update(&mut self, grants: Access, action: Option<Action>, now: u64) -> Option<Action> {
        if grants.screen {
            self.screen = None;
        }
        // A scoped grant already satisfies AX. Repeating its prompt cannot
        // change the scope the user selected in System Settings.
        let needs_ax = !grants.accessibility && !grants.input_restricted;
        if !needs_ax {
            self.accessibility = None;
        }
        let target = match action {
            None if !grants.screen => Action::Screen,
            None if needs_ax => Action::Accessibility,
            Some(Action::Screen) if !grants.screen => Action::Screen,
            Some(Action::Accessibility) if needs_ax => Action::Accessibility,
            _ => return None,
        };
        let last = match target {
            Action::Screen => &mut self.screen,
            Action::Accessibility => &mut self.accessibility,
            Action::Check | Action::Apply => unreachable!(),
        };
        // Asking for one grant should never silence the other button.
        let interval = if action.is_none() {
            AUTOMATIC_INTERVAL
        } else {
            RETRY_INTERVAL
        };
        if last.is_some_and(|then| now.saturating_sub(then) < interval) {
            return None;
        }
        *last = Some(now);
        Some(target)
    }
}

/// Keep the cooldowns alongside the snapshot so a single atomic write
/// records both. The controller ignores the additional reminders field.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    pid: u32,
    #[serde(flatten)]
    grants: Access,
    checked_at: u64,
    #[serde(rename = "requestID")]
    request_id: String,
    restart_needed: bool,
    #[serde(default)]
    idle_apply: bool,
    #[serde(default)]
    restart_deferred: bool,
    #[serde(default)]
    capture_retry_pending: bool,
    // Older snapshots encode only the aggregate restart flag.
    #[serde(default)]
    screen_restart_needed: bool,
    #[serde(default)]
    accessibility_restart_needed: bool,
    #[serde(default)]
    fresh_check_failed: bool,
    #[serde(default)]
    reminders: Reminders,
}

impl Status {
    fn new(grants: Access, reminders: Reminders) -> Self {
        Self {
            pid: std::process::id(),
            grants,
            checked_at: 0,
            request_id: String::new(),
            restart_needed: false,
            idle_apply: false,
            restart_deferred: false,
            capture_retry_pending: false,
            screen_restart_needed: false,
            accessibility_restart_needed: false,
            fresh_check_failed: false,
            reminders,
        }
    }

    /// A failed check cannot turn a previously rejected stream into a grant.
    fn capture_rejected(&mut self) {
        self.grants.screen = false;
        self.screen_restart_needed = false;
        self.restart_needed = true;
    }

    /// A fresh preflight alone cannot prove a live stream works.
    fn refresh(&mut self, initial: Access, active: Access, fresh: Option<Access>, now: u64) {
        self.checked_at = now;
        self.fresh_check_failed = fresh.is_none();
        self.grants = fresh.unwrap_or(active);
        // ScreenCaptureKit can still require a relaunch when preflight
        // becomes true mid-session. AX can take effect immediately while
        // event posting still reflects the live process's cached denial.
        self.screen_restart_needed = self.grants.screen && (!initial.screen || !active.screen);
        self.accessibility_restart_needed = self.grants.accessibility && !active.accessibility;
        self.restart_needed = self.screen_restart_needed || self.accessibility_restart_needed;
        // Passive refreshes can clear cooldowns but never trigger prompts
        // or overwrite the last request ID before the controller reads it.
        self.reminders.update(self.grants, Some(Action::Check), now);
    }

    fn startup(&mut self, now: u64) -> Option<Action> {
        self.checked_at = now;
        self.reminders.update(self.grants, None, now)
    }

    fn can_apply(&self) -> bool {
        self.restart_needed
            && !self.capture_retry_pending
            && !self.fresh_check_failed
            && self.grants.screen
            && self.grants.accessibility
            && self.idle_apply
    }

    /// Give manual requests an acknowledgement only after the post-request
    /// check. A silent check or a suppressed prompt can be answered now.
    fn accept(&mut self, request: Request, busy: bool, now: u64) -> Option<(Action, String)> {
        if !busy {
            if let Some(action) = self
                .reminders
                .update(self.grants, Some(request.action), now)
            {
                return Some((action, request.id));
            }
        }
        self.request_id = request.id;
        None
    }
}

fn trusted(meta: &fs::Metadata) -> bool {
    meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0
}

fn check_directory(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || !trusted(&meta) {
        return Err(io::Error::other("unsafe permissions directory"));
    }
    Ok(())
}

// Use only an owned, non-shared Application Support directory. Do not
// let --config or --cert-dir redirect a controller request or snapshot.
fn prepare(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() {
        return Err(io::Error::other(
            "expected an absolute permissions directory",
        ));
    }
    for parent in dir.ancestors().skip(1).take(3) {
        check_directory(parent)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        other => other?,
    }
    check_directory(dir)
}

fn read_file(path: &Path) -> io::Result<(Vec<u8>, SystemTime)> {
    // Refuse links, pipes and oversized input even if the file changes
    // between the directory entry check and open.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !trusted(&meta) || meta.nlink() != 1 {
        return Err(io::Error::other("unsafe permissions file"));
    }
    let mut data = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    Ok((data, meta.modified()?))
}

fn publish(dir: &Path, status: &Status) -> io::Result<()> {
    check_directory(dir)?;
    let bytes = serde_json::to_vec(status)?;
    let mut nonce = [0_u8; 8];
    getrandom::getrandom(&mut nonce).map_err(|_| io::Error::other("no randomness"))?;
    let tmp = dir.join(format!(
        ".permission-status-{:016x}",
        u64::from_ne_bytes(nonce)
    ));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = f
        .write_all(&bytes)
        .and_then(|_| fs::rename(&tmp, dir.join(STATUS)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn load_reminders(dir: &Path) -> io::Result<Reminders> {
    match read_file(&dir.join(STATUS)) {
        Ok((data, _)) => {
            if let Ok(previous) = serde_json::from_slice::<Status>(&data) {
                return Ok(previous.reminders);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Reminders::default()),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {}
        Err(e) => return Err(e),
    }
    // Repair malformed snapshots on publication. Suppress the automatic
    // dialog for one day but leave explicit requests available immediately.
    let then = timestamp().saturating_sub(RETRY_INTERVAL);
    Ok(Reminders {
        screen: Some(then),
        accessibility: Some(then),
    })
}

struct Inbox {
    started: SystemTime,
    last_file: Option<(u64, SystemTime)>,
    recent: VecDeque<String>,
}

impl Inbox {
    fn new() -> Self {
        Self {
            started: SystemTime::now(),
            last_file: None,
            recent: VecDeque::new(),
        }
    }

    /// The controller replaces one file atomically. Leave its last request
    /// in place rather than risk unlinking the next one during a refresh.
    fn take(&mut self, dir: &Path) -> Option<Request> {
        let path = dir.join(REQUEST);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || Some((meta.ino(), meta.modified().ok()?)) == self.last_file {
            return None;
        }
        check_directory(dir).ok()?;
        let (data, modified) = read_file(&path).ok()?;
        self.last_file = Some((meta.ino(), modified));
        if modified < self.started || modified.elapsed().ok()? > MAX_REQUEST_AGE {
            return None;
        }
        let req = serde_json::from_slice::<Request>(&data).ok()?;
        if !req.valid()
            || self
                .recent
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&req.id))
        {
            return None;
        }
        // One request per second. Keep more IDs than can be in the freshness window.
        if self.recent.len() == 64 {
            self.recent.pop_front();
        }
        self.recent.push_back(req.id.clone());
        Some(req)
    }
}

#[cfg(target_os = "macos")]
pub fn record_capture_rejection(definite: bool) {
    GATE.lock().unwrap().reject(definite);
}

#[cfg(target_os = "macos")]
pub fn screen_allowed() -> bool {
    GATE.lock().unwrap().state == State::Normal && screen::preflight()
}

#[cfg(target_os = "macos")]
fn probe() -> Access {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightPostEventAccess() -> bool;
    }

    let version = objc2::rc::autoreleasepool(|_| {
        objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion()
    });
    Access::preflight(
        screen::preflight(),
        crate::input::accessibility_access(false),
        (version.majorVersion, version.minorVersion),
        // SAFETY: Public since macOS 10.15. No arguments, no prompt, no events.
        || unsafe { CGPreflightPostEventAccess() },
    )
}

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(target_os = "macos")]
fn prompt(action: Action) {
    match action {
        Action::Screen if !screen_allowed() => {
            let _ = screen::request();
        }
        Action::Accessibility => {
            crate::input::accessibility_access(true);
        }
        _ => {}
    }
}

#[cfg(target_os = "macos")]
pub fn start(
    tracker: crate::capture::SessionTracker,
    activity: ActivityHook,
    shutdown: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    let initial = probe();
    if initial.screen {
        tracing::info!("Screen Recording permission already granted");
    } else {
        tracing::warn!("Screen Recording missing. The RDP listener can still start. Authenticated clients will be disconnected with ERRINFO_SERVER_INSUFFICIENT_PRIVILEGES before desktop capture. Grant Screen Recording to macrdp.app in System Settings (Setup Guide).");
    }
    if initial.accessibility {
        tracing::info!("Remote keyboard and mouse permission already granted");
    } else if initial.input_restricted {
        tracing::warn!("Global input is restricted despite AX trust. Review macrdp.app in Privacy & Security → System & App Protection Override.");
    } else {
        tracing::warn!("Remote keyboard and mouse permission missing. Open Setup Guide in macrdp Controller to review access for macrdp.app.");
    }

    // Keep requests off the RDP runtime. A system dialog can remain open
    // indefinitely and must never delay the listener or watchdog.
    if let Err(error) = std::thread::Builder::new().name("macrdp-permissions".into()).spawn(move || {
        if let Err(error) = monitor(initial, tracker, activity, shutdown.as_ref()) {
            tracing::warn!(%error, "could not start permission reporting; no automatic prompts");
        }
    }) {
        tracing::warn!(%error, "could not start the permission monitor");
    }
}

/// AX's prompt is asynchronous. The screen prompt can also block the
/// caller. Neither should hold up Recheck, or the listener, while visible.
#[cfg(target_os = "macos")]
fn start_prompt(action: Action) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("macrdp-permission-prompt".into())
        .spawn(move || prompt(action))
        .map_err(|error| tracing::warn!(%error, "could not present the permission request"))
        .ok()
}

#[cfg(target_os = "macos")]
fn monitor(
    initial: Access,
    tracker: crate::capture::SessionTracker,
    activity: ActivityHook,
    shutdown: &dyn Fn(),
) -> anyhow::Result<()> {
    let dir = crate::default_cert_dir()?;
    prepare(&dir)?;
    let mut inbox = Inbox::new();
    let mut status = Status::new(initial, load_reminders(&dir)?);
    status.idle_apply = apply::is_launch_agent();
    let startup = status.startup(timestamp());
    publish(&dir, &status)?;
    let mut worker = startup.and_then(start_prompt);
    let mut post_request = None;
    let mut seen = 0;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let request = inbox.take(&dir);
        let finished = worker.as_ref().is_some_and(|task| task.is_finished());
        if finished {
            if let Some(task) = worker.take() {
                let _ = task.join();
            }
        }
        let version = GATE.lock().unwrap().version;
        if request.is_none() && post_request.is_none() && !finished && version == seen {
            continue;
        }
        // One passive check per state transition, never an SCK capture.
        let fresh = fresh::query()
            .map_err(|error| tracing::warn!(%error, "could not refresh permission preflight"))
            .ok();
        let mut live = probe();
        let apply = request.as_ref().is_some_and(|r| r.action == Action::Apply);
        {
            let mut gate = GATE.lock().unwrap();
            status.restart_deferred = false;
            if gate.reconcile(
                version,
                fresh.map(|x| x.screen),
                live.screen && initial.screen,
            ) {
                seen = gate.version;
                status.capture_retry_pending = matches!(gate.state, State::Armed | State::Trying);
                live.screen &= gate.state == State::Normal || status.capture_retry_pending;
                status.refresh(initial, live, fresh, timestamp());
                if gate.state == State::Suspect || (gate.state == State::Blocked && fresh.is_none())
                {
                    status.capture_rejected();
                }
                if apply && worker.is_none() && status.can_apply() {
                    activity.when_idle(&tracker, || {
                        tracing::info!("Applying verified permissions on an idle desktop; launchd will restart macrdp");
                        shutdown();
                    });
                    status.restart_deferred = true;
                }
            } else {
                // A denial, cancellation or first frame overtook the probe.
                // The next tick will publish a current observation.
                status.fresh_check_failed = true;
            }
        }
        if let Some(id) = post_request.take() {
            status.request_id = id;
        }
        let ask = request.and_then(|req| status.accept(req, worker.is_some(), timestamp()));
        // Record the cooldown before invoking a native API. The next
        // iteration answers even when the native sheet remains open.
        if let Err(error) = publish(&dir, &status) {
            tracing::warn!(%error, "could not report current permissions");
        } else if let Some((action, id)) = ask {
            post_request = Some(id);
            worker = start_prompt(action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const UUID: &str = "a79b2d12-1255-48a6-a531-1d7231229e6f";

    fn test_dir(name: &str) -> std::path::PathBuf {
        let mut nonce = [0_u8; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let home =
            std::env::temp_dir().join(format!("macrdp-{name}-{:x}", u64::from_ne_bytes(nonce)));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home.join("Library/Application Support"))
            .unwrap();
        home
    }

    #[test]
    fn capture_rejection_overrides_a_stale_preflight_without_prompting() {
        let mut status = Status::new(BOTH, Reminders::default());
        status.capture_rejected();
        assert!(!status.grants.screen);
        assert!(status.grants.accessibility);
        assert!(status.restart_needed);
        assert!(status.reminders.screen.is_none());
    }

    const BOTH: Access = Access {
        screen: true,
        accessibility: true,
        input_restricted: false,
    };

    #[test]
    fn check_event_posting_only_for_trusted_clients_on_macos_27_3_or_later() {
        let unexpected = || -> bool { panic!("unexpected post-event preflight") };
        for version in [(13, 0), (26, 6), (27, 0), (27, 2)] {
            let access = Access::preflight(false, true, version, unexpected);
            assert!(access.accessibility && !access.input_restricted);
        }
        for version in [(27, 3), (27, 10), (28, 0)] {
            let denied = Access::preflight(true, false, version, unexpected);
            assert!(!denied.accessibility && !denied.input_restricted);
            let limited = Access::preflight(true, true, version, || false);
            assert!(!limited.accessibility && limited.input_restricted);
            let allowed = Access::preflight(true, true, version, || true);
            assert!(allowed.accessibility && !allowed.input_restricted);
        }
    }

    #[test]
    fn restricted_input_neither_repeats_ax_prompts_nor_applies_a_partial_grant() {
        let limited = Access::preflight(true, true, (27, 3), || false);
        let mut status = Status::new(limited, Reminders::default());
        status.idle_apply = true;
        assert_eq!(status.startup(1), None);
        let request = Request {
            pid: status.pid,
            id: UUID.into(),
            action: Action::Accessibility,
        };
        assert!(status.accept(request, false, 2).is_none());
        assert_eq!(status.request_id, UUID);
        let mut fields = serde_json::to_value(&status).unwrap();
        assert_eq!(fields["accessibility"], false);
        assert_eq!(fields["inputRestricted"], true);
        fields.as_object_mut().unwrap().remove("inputRestricted");
        let legacy: Status = serde_json::from_value(fields).unwrap();
        assert!(!legacy.grants.input_restricted);

        // A fresh denial wins even when screen access needs a restart and
        // the live process still reports the previous, wider input grant.
        status.refresh(Access::default(), BOTH, Some(limited), 3);
        assert!(status.restart_needed && !status.accessibility_restart_needed);
        assert!(status.grants.input_restricted && !status.can_apply());
        // A newly granted permission can remain cached as denied until relaunch.
        status.refresh(limited, limited, Some(BOTH), 4);
        assert!(status.accessibility_restart_needed && status.can_apply());
        assert!(!status.grants.input_restricted);
        status.refresh(limited, limited, None, 5);
        assert!(status.fresh_check_failed && !status.can_apply());
        status.refresh(limited, BOTH, Some(BOTH), 6);
        assert!(!status.restart_needed && !status.can_apply());
    }

    #[test]
    fn cached_denial_is_not_the_same_as_missing_access() {
        let none = Access::default();
        let mut status = Status::new(none, Reminders::default());
        status.refresh(none, none, Some(BOTH), 1);
        assert!(status.grants.screen && status.grants.accessibility);
        assert!(status.screen_restart_needed && status.accessibility_restart_needed);
        // AX is sometimes immediately usable. Screen recording still needs a restart.
        status.refresh(none, BOTH, Some(BOTH), 2);
        assert!(status.screen_restart_needed && !status.accessibility_restart_needed);
        assert!(status.restart_needed);
        status.refresh(BOTH, BOTH, Some(BOTH), 3);
        assert!(!status.restart_needed);
    }

    #[test]
    fn revocation_and_subsequent_grant_do_not_override_a_live_capture_denial() {
        let mut status = Status::new(BOTH, Reminders::default());
        status.refresh(BOTH, BOTH, Some(Access::default()), 1);
        assert!(!status.grants.screen && !status.grants.accessibility);
        status.capture_rejected();
        let runtime = Access {
            screen: false,
            ..BOTH
        };
        status.refresh(BOTH, runtime, Some(BOTH), 2);
        assert!(status.grants.screen && status.screen_restart_needed && status.restart_needed);
        status.refresh(BOTH, runtime, None, 3);
        assert!(status.fresh_check_failed && !status.grants.screen);
        assert!(status.grants.accessibility);
        status.refresh(BOTH, runtime, Some(BOTH), 4);
        assert!(!status.fresh_check_failed && status.screen_restart_needed);
    }

    #[test]
    fn prompt_is_not_its_own_receipt_and_a_busy_prompt_does_not_block_recheck() {
        let none = Access::default();
        let mut status = Status::new(none, Reminders::default());
        let request = |action| Request {
            pid: std::process::id(),
            id: UUID.into(),
            action,
        };
        let ask = status.accept(request(Action::Screen), false, 100).unwrap();
        assert_eq!(ask.0, Action::Screen);
        assert!(status.request_id.is_empty());
        status.refresh(none, none, Some(BOTH), 101);
        assert!(status.accept(request(Action::Check), true, 101).is_none());
        assert_eq!(status.request_id, UUID);
        status.refresh(none, none, Some(BOTH), 102);
        assert_eq!(status.request_id, UUID);
        assert!(status.accept(request(Action::Screen), false, 102).is_none());
        assert!(status.reminders.screen.is_none());
    }

    #[test]
    fn passive_checks_never_prompt_and_automatic_reminders_are_per_grant() {
        let both = Access::default();
        let screen = Access {
            screen: true,
            ..Access::default()
        };
        let mut reminders = Reminders::default();
        let day = AUTOMATIC_INTERVAL;
        assert_eq!(reminders.update(both, Some(Action::Check), 0), None);
        assert_eq!(reminders.update(both, None, 0), Some(Action::Screen));
        for now in [1, 20, day - 1] {
            assert_eq!(reminders.update(both, None, now), None);
        }
        assert_eq!(reminders.update(both, None, day), Some(Action::Screen));
        assert_eq!(reminders.update(screen, Some(Action::Check), day + 1), None);
        assert_eq!(reminders.screen, None);
        assert_eq!(
            reminders.update(screen, None, day + 10),
            Some(Action::Accessibility)
        );
        assert_eq!(reminders.update(screen, None, day + 20), None);
        assert_eq!(
            reminders.update(BOTH, Some(Action::Accessibility), day + 30),
            None
        );
        assert_eq!(reminders.accessibility, None);
    }

    #[test]
    fn explicit_retry_targets_one_missing_grant_and_is_debounced() {
        let mut reminders = Reminders::default();
        let both = Access::default();
        assert_eq!(reminders.update(both, None, 100), Some(Action::Screen));
        assert_eq!(
            reminders.update(both, Some(Action::Accessibility), 102),
            Some(Action::Accessibility)
        );
        assert_eq!(
            reminders.update(both, Some(Action::Accessibility), 105),
            None
        );
        assert_eq!(
            reminders.update(both, Some(Action::Accessibility), 106),
            None
        );
        assert_eq!(
            reminders.update(both, Some(Action::Screen), 110),
            Some(Action::Screen)
        );
        assert_eq!(reminders.update(both, None, 111), None);
    }

    #[test]
    fn tray_contract_survives_restarts_but_never_replays_stale_requests() {
        let home = test_dir("status");
        let dir = home.join("Library/Application Support/macrdp");
        prepare(&dir).unwrap();
        let initial = Access::default();
        let mut status = Status::new(initial, load_reminders(&dir).unwrap());
        assert_eq!(status.startup(10), Some(Action::Screen));
        publish(&dir, &status).unwrap();
        let mut status = Status::new(initial, load_reminders(&dir).unwrap());
        assert_eq!(status.startup(15), None);
        let path = dir.join(REQUEST);
        let json = |id: &str, pid: u32| {
            serde_json::json!({
                "pid":pid, "requestID":id, "action":"check"
            })
            .to_string()
        };
        let pid = std::process::id();
        let mut inbox = Inbox::new();
        // Some filesystems coarsen modification times below clock precision.
        inbox.started -= Duration::from_secs(1);
        let write = |id: &str, pid: u32| {
            let tmp = dir.join("write.tmp");
            fs::write(&tmp, json(id, pid)).unwrap();
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).unwrap();
            fs::rename(tmp, &path).unwrap();
        };
        write(UUID, pid + 1);
        assert!(inbox.take(&dir).is_none());
        write("not a uuid", pid);
        assert!(inbox.take(&dir).is_none());
        write(UUID, pid);
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(60))
            .unwrap();
        assert!(inbox.take(&dir).is_none());
        write(UUID, pid);
        let request = inbox.take(&dir).unwrap();
        assert!(inbox.take(&dir).is_none());
        write(&UUID.to_uppercase(), pid);
        assert!(inbox.take(&dir).is_none());
        status.refresh(initial, initial, Some(BOTH), 20);
        assert_eq!(status.accept(request, false, 20), None);
        publish(&dir, &status).unwrap();
        let dest = dir.join(STATUS);
        let fields =
            serde_json::from_slice::<serde_json::Value>(&fs::read(&dest).unwrap()).unwrap();
        assert_eq!(fields["pid"], pid);
        assert_eq!(fields["checkedAt"], 20);
        assert_eq!(fields["requestID"], UUID);
        assert_eq!(fields["screen"], true);
        assert_eq!(fields["accessibility"], true);
        assert_eq!(fields["restartNeeded"], true);
        assert_eq!(fields["screenRestartNeeded"], true);
        assert_eq!(fields["accessibilityRestartNeeded"], true);
        assert_eq!(fields["freshCheckFailed"], false);
        assert_eq!(fs::metadata(&dest).unwrap().mode() & 0o777, 0o600);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn repairs_a_damaged_snapshot_without_prompting() {
        let home = test_dir("repair");
        let dir = home.join("Library/Application Support/macrdp");
        prepare(&dir).unwrap();
        let previous = dir.join(STATUS);
        fs::write(&previous, b"{").unwrap();
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o600)).unwrap();
        let missing = Access::default();
        let mut status = Status::new(missing, load_reminders(&dir).unwrap());
        assert_eq!(status.startup(timestamp()), None);
        publish(&dir, &status).unwrap();
        let mut saved = load_reminders(&dir).unwrap();
        assert_eq!(
            saved.update(missing, Some(Action::Screen), timestamp()),
            Some(Action::Screen)
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn rejects_untrusted_controller_files() {
        let home = test_dir("links");
        let dir = home.join("Library/Application Support/macrdp");
        prepare(&dir).unwrap();
        let target = home.join("untouched");
        fs::write(&target, "keep").unwrap();
        symlink(&target, dir.join(STATUS)).unwrap();
        assert!(load_reminders(&dir).is_err());
        symlink(&target, dir.join(REQUEST)).unwrap();
        assert!(Inbox::new().take(&dir).is_none());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(prepare(&dir).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "keep");
        fs::remove_dir_all(home).unwrap();
    }
}
