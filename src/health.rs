//! Health-check watchdog — turn a hung-but-alive process into a clean exit so
//! the launchd `KeepAlive` revives a fresh one.
//!
//! `launchd` only restarts macrdp when the process *dies*. A process that is
//! alive but **wedged** — the tokio runtime deadlocked, every worker thread
//! blocked on a poisoned mutex or a blocking syscall, the accept loop stuck —
//! keeps running and unreachable, and nothing revives it. That's the one
//! production gap `KeepAlive` can't close on its own; this watchdog closes it.
//!
//! ## Mechanism
//!
//! A dedicated **OS thread** (deliberately *not* a tokio task, so it keeps
//! ticking even when the runtime it watches is wedged) periodically submits a
//! trivial probe task onto the runtime and waits a bounded time for it to run.
//! A healthy runtime executes the probe in microseconds; a deadlocked one never
//! does. After `failures_before_exit` consecutive misses the watchdog logs and
//! [`std::process::exit`]s with a distinct code, so launchd starts a clean
//! process.
//!
//! It is intentionally conservative — a generous timeout plus a
//! multiple-consecutive-miss requirement — so a merely busy runtime (a heavy
//! encode burst, a GC pause) is never mistaken for a wedge. It only fires on a
//! genuine, sustained inability to run *any* task, which is exactly the
//! hung-but-alive failure mode.
//!
//! ## The RDP server thread
//!
//! The probe above only shows that the runtime's *worker* threads can run a
//! task. The RDP server itself (the accept loop, every session's client loop,
//! the input handler, capture and the channel callbacks) is one future that
//! `main` runs with `block_on`, so it is polled on the process's **main
//! thread**, not on a worker. A synchronous call there that never returns (a
//! hung Accessibility call, a stuck display reconfiguration) stops every
//! session and every new connection while the workers stay idle and answer
//! the probe. That is the likely cause of a two-hour freeze on a Mac mini on
//! 2026-12-16 (the log went silent and the watchdog never fired; no stack
//! sample was taken, so it isn't proven). So [`server_heartbeat`] runs beside
//! the server future, stamping the time once a second; a stamp older than the
//! probe timeout (at least [`MIN_SERVER_STALL`]) counts as a miss too.
//!
//! The heartbeat only shows the thread is running, not that the server is
//! making progress: a server future waiting forever on something that never
//! comes (an `await`, not a blocking call) leaves the thread free and isn't
//! caught.
//!
//! Before exiting, the watchdog saves a short stack sample of the process to
//! `~/Library/Logs/macrdp-stall-<time>.txt`, so a wedge says where it was
//! stuck.
//!
//! ## What it does NOT catch
//!
//! A logic bug that silently stops the *accept loop* while the runtime itself
//! stays healthy (tasks still run) is out of scope — detecting that without
//! false-positiving on a legitimately idle server needs a listener-level
//! heartbeat, a separate follow-up. This watchdog targets runtime-level hangs,
//! which are the common "alive but wedged" case.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

use tracing::{error, info, warn};

/// Exit code used when the watchdog fires. `launchd`'s `KeepAlive` restarts on
/// any nonzero exit; a distinct, stable code (EX_SOFTWARE from `sysexits.h`)
/// makes "the watchdog bounced us" greppable in the logs / crash reports.
pub const WATCHDOG_EXIT_CODE: i32 = 70;

/// Watchdog timing. Defaults are deliberately generous (a wedge must persist
/// ~60–90 s before a bounce) so normal load spikes never trip it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealthConfig {
    /// Delay between probes.
    pub probe_interval: Duration,
    /// Max time a single probe may take before it counts as a miss.
    pub timeout: Duration,
    /// Consecutive misses required before exiting.
    pub failures_before_exit: u32,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            probe_interval: Duration::from_secs(15),
            timeout: Duration::from_secs(30),
            failures_before_exit: 2,
        }
    }
}

impl HealthConfig {
    /// Read tunables from the environment, falling back to [`Self::default`] for
    /// any unset / unparsable / zero value:
    /// `MACRDP_HEALTHCHECK_INTERVAL_SECS`, `_TIMEOUT_SECS`, `_FAILURES`.
    pub fn from_env() -> Self {
        let d = Self::default();
        Self {
            probe_interval: parse_secs(
                std::env::var("MACRDP_HEALTHCHECK_INTERVAL_SECS")
                    .ok()
                    .as_deref(),
                d.probe_interval,
            ),
            timeout: parse_secs(
                std::env::var("MACRDP_HEALTHCHECK_TIMEOUT_SECS")
                    .ok()
                    .as_deref(),
                d.timeout,
            ),
            failures_before_exit: parse_u32(
                std::env::var("MACRDP_HEALTHCHECK_FAILURES").ok().as_deref(),
                d.failures_before_exit,
            ),
        }
    }
}

/// The shortest server-thread silence counted as a stall, whatever
/// `MACRDP_HEALTHCHECK_TIMEOUT_SECS` says: work on that thread can legitimately
/// take a few seconds (a display re-mode, a helper process), and a timeout
/// lowered to tune the runtime probe mustn't turn that into a restart.
const MIN_SERVER_STALL: Duration = Duration::from_secs(30);

/// How often [`server_heartbeat`] stamps the time.
const SERVER_BEAT_INTERVAL: Duration = Duration::from_secs(1);

/// When [`server_heartbeat`] last ran, in ms since [`epoch`] plus one; 0
/// before it first ran.
static SERVER_BEAT_MS: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Milliseconds since [`epoch`], plus one so a stamp is never 0. `Instant`
/// doesn't advance while the Mac sleeps, so waking up isn't a stall.
fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64 + 1
}

/// Run beside the RDP server future (`select!` in the same task), so it is
/// polled on the same thread: if a call there blocks, the stamps stop. Never
/// returns.
pub async fn server_heartbeat() -> std::convert::Infallible {
    loop {
        SERVER_BEAT_MS.store(now_ms(), Ordering::Relaxed);
        tokio::time::sleep(SERVER_BEAT_INTERVAL).await;
    }
}

/// How long the server thread has gone without a stamp; `None` before the
/// first one (the server hasn't started).
fn server_silent_for(beat_ms: u64, now_ms: u64) -> Option<Duration> {
    (beat_ms != 0).then(|| Duration::from_millis(now_ms.saturating_sub(beat_ms)))
}

/// Decide whether to arm the watchdog for this process.
///
/// - An explicit `MACRDP_HEALTHCHECK=1/0` (on/off/true/false/yes/no) wins.
/// - Otherwise the default is **on when headless** (stdout is not a TTY, i.e.
///   running under launchd, which will restart a bounced process) and **off**
///   interactively (`cargo run` in a terminal — a false bounce there just kills
///   a dev session, and nothing would restart it anyway).
pub fn should_arm(stdout_is_tty: bool, env_override: Option<&str>) -> bool {
    match env_override
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1") | Some("on") | Some("true") | Some("yes") => true,
        Some("0") | Some("off") | Some("false") | Some("no") => false,
        _ => !stdout_is_tty,
    }
}

/// Spawn the watchdog OS thread against `handle` (a handle to the tokio runtime
/// whose liveness is probed). Returns immediately; the thread runs for the
/// process lifetime, or until it fires and exits the process.
pub fn spawn(handle: tokio::runtime::Handle, cfg: HealthConfig) {
    info!(
        interval_secs = cfg.probe_interval.as_secs(),
        timeout_secs = cfg.timeout.as_secs(),
        failures = cfg.failures_before_exit,
        "health-check watchdog armed"
    );
    let _ = std::thread::Builder::new()
        .name("macrdp-watchdog".into())
        .spawn(move || run(handle, cfg));
}

fn run(handle: tokio::runtime::Handle, cfg: HealthConfig) {
    let mut consecutive_misses: u32 = 0;
    loop {
        std::thread::sleep(cfg.probe_interval);
        let runtime_ok = probe_ok(&handle, cfg.timeout);
        let server_stall = server_silent_for(SERVER_BEAT_MS.load(Ordering::Relaxed), now_ms())
            .filter(|silent| *silent > cfg.timeout.max(MIN_SERVER_STALL));
        if runtime_ok && server_stall.is_none() {
            if consecutive_misses > 0 {
                info!("health-check watchdog: responsive again");
            }
            consecutive_misses = 0;
            continue;
        }
        consecutive_misses += 1;
        if !runtime_ok {
            warn!(
                miss = consecutive_misses,
                of = cfg.failures_before_exit,
                timeout_secs = cfg.timeout.as_secs(),
                "health-check watchdog: tokio runtime did not answer a liveness probe"
            );
        }
        if let Some(silent) = server_stall {
            warn!(
                miss = consecutive_misses,
                of = cfg.failures_before_exit,
                silent_secs = silent.as_secs(),
                "health-check watchdog: the RDP server thread hasn't run for this long; \
                 a call on it is blocked, so sessions and new connections are stuck"
            );
        }
        if consecutive_misses >= cfg.failures_before_exit {
            let sample = save_stack_sample();
            error!(
                exit_code = WATCHDOG_EXIT_CODE,
                misses = consecutive_misses,
                stack_sample = ?sample,
                "health-check watchdog: wedged across consecutive checks — \
                 exiting so launchd restarts a fresh process"
            );
            // `_exit`, not `exit`: exit runs atexit handlers and framework
            // destructors, and one that needs a lock the stuck thread holds
            // would hang the exit too. The log writer writes straight to its
            // file (no buffer), so the lines above are already written.
            // SAFETY: _exit only ends the process.
            unsafe { libc::_exit(WATCHDOG_EXIT_CODE) };
        }
    }
}

/// Submit a trivial task onto the runtime and wait up to `timeout` for it to
/// run. Returns `false` only if the runtime could not execute it in time.
fn probe_ok(handle: &tokio::runtime::Handle, timeout: Duration) -> bool {
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    // Spawning on a runtime that is being torn down (clean process shutdown)
    // can panic; catch it so the watchdog thread can never itself crash the
    // process on the exit path. A missing runtime means we're already exiting —
    // report healthy so we don't race a spurious bounce against a clean stop.
    let spawned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        handle.spawn(async move {
            let _ = tx.send(());
        });
    }));
    if spawned.is_err() {
        return true;
    }
    // Blocks this OS thread (not a runtime thread) until the probe runs or the
    // deadline passes. If the runtime is merely slow, a later-arriving probe
    // just sends on the already-dropped receiver and is discarded — no leak.
    rx.recv_timeout(timeout).is_ok()
}

/// Prefix of the stack-sample files in `~/Library/Logs`.
const STALL_SAMPLE_PREFIX: &str = "macrdp-stall-";

/// Stack-sample files kept; older ones are removed.
const STALL_SAMPLES_KEPT: usize = 5;

/// Saves a three-second stack sample of this process (`/usr/bin/sample`) to
/// `~/Library/Logs/macrdp-stall-<unix time>.txt`, keeping the newest few.
/// `None` when it couldn't; the exit goes ahead either way.
#[cfg(target_os = "macos")]
fn save_stack_sample() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs");
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let path = dir.join(format!("{STALL_SAMPLE_PREFIX}{secs}.txt"));
    let mut cmd = std::process::Command::new("/usr/bin/sample");
    cmd.arg(std::process::id().to_string())
        .arg("3")
        .arg("-mayDie")
        .arg("-file")
        .arg(&path);
    match crate::command::run_with_timeout(cmd, Duration::from_secs(20)) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            warn!(status = %out.status, "health-check watchdog: couldn't take a stack sample");
            return None;
        }
        Err(e) => {
            warn!(error = %e, "health-check watchdog: couldn't take a stack sample");
            return None;
        }
    }
    remove_old_samples(&dir);
    Some(path)
}

#[cfg(not(target_os = "macos"))]
fn save_stack_sample() -> Option<PathBuf> {
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn remove_old_samples(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let names = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    for name in samples_to_remove(names, STALL_SAMPLES_KEPT) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Which stack-sample files to remove so the newest `keep` remain. The names
/// carry the unix time in seconds, which has the same number of digits until
/// the year 2286, so they sort by age.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn samples_to_remove(names: Vec<String>, keep: usize) -> Vec<String> {
    let mut samples: Vec<String> = names
        .into_iter()
        .filter(|n| n.starts_with(STALL_SAMPLE_PREFIX) && n.ends_with(".txt"))
        .collect();
    samples.sort();
    let excess = samples.len().saturating_sub(keep);
    samples.truncate(excess);
    samples
}

/// Parse a positive-seconds env value, falling back to `default` for
/// unset/unparsable/zero.
fn parse_secs(raw: Option<&str>, default: Duration) -> Duration {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs)
        .unwrap_or(default)
}

/// Parse a positive `u32` env value, falling back to `default` for
/// unset/unparsable/zero.
fn parse_u32(raw: Option<&str>, default: u32) -> u32 {
    raw.and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_env_override_wins_over_tty() {
        // Forced on even in an interactive terminal.
        assert!(should_arm(true, Some("1")));
        assert!(should_arm(true, Some("on")));
        assert!(should_arm(true, Some(" TRUE ")));
        // Forced off even when headless.
        assert!(!should_arm(false, Some("0")));
        assert!(!should_arm(false, Some("off")));
    }

    #[test]
    fn default_is_on_headless_off_interactive() {
        assert!(should_arm(false, None)); // headless -> on
        assert!(!should_arm(true, None)); // TTY -> off
                                          // An unrecognized override falls through to the TTY default.
        assert!(should_arm(false, Some("maybe")));
    }

    #[test]
    fn parse_secs_falls_back_on_bad_or_zero() {
        let d = Duration::from_secs(30);
        assert_eq!(parse_secs(Some("45"), d), Duration::from_secs(45));
        assert_eq!(parse_secs(Some("0"), d), d); // zero is nonsensical -> default
        assert_eq!(parse_secs(Some("nope"), d), d);
        assert_eq!(parse_secs(None, d), d);
    }

    #[test]
    fn parse_u32_falls_back_on_bad_or_zero() {
        assert_eq!(parse_u32(Some("3"), 2), 3);
        assert_eq!(parse_u32(Some("0"), 2), 2); // must fail at least once
        assert_eq!(parse_u32(Some(""), 2), 2);
        assert_eq!(parse_u32(None, 2), 2);
    }

    #[test]
    fn default_config_is_conservative() {
        let c = HealthConfig::default();
        // A wedge must persist well over a minute before a bounce.
        let worst = (c.probe_interval + c.timeout) * c.failures_before_exit;
        assert!(worst >= Duration::from_secs(60));
    }

    #[test]
    fn server_silence_is_measured_from_the_last_stamp() {
        assert_eq!(server_silent_for(0, 90_000), None, "not started yet");
        assert_eq!(
            server_silent_for(10_000, 41_000),
            Some(Duration::from_secs(31))
        );
        // A stamp read just after `now` was taken isn't a negative silence.
        assert_eq!(server_silent_for(5_001, 5_000), Some(Duration::ZERO));
    }

    /// The heartbeat stamps only while its thread polls it: a blocking call
    /// on that thread (like a hung call in the RDP server) stops the stamps,
    /// which is what lets the watchdog see it. A multi-thread runtime, as in
    /// `main`: `block_on` still polls its future on the calling thread, and
    /// idle workers don't keep the stamps going.
    #[test]
    fn the_heartbeat_stops_while_its_thread_is_blocked() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build test runtime");
        rt.block_on(async {
            tokio::select! {
                never = server_heartbeat() => match never {},
                () = async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let before = SERVER_BEAT_MS.load(Ordering::Relaxed);
                    assert_ne!(before, 0, "stamped once polled");
                    // Block the thread, as a hung synchronous call would.
                    std::thread::sleep(Duration::from_millis(1_500));
                    assert_eq!(
                        SERVER_BEAT_MS.load(Ordering::Relaxed),
                        before,
                        "no stamps while the thread is blocked"
                    );
                    let silent = server_silent_for(before, now_ms()).unwrap();
                    assert!(silent >= Duration::from_millis(1_400), "{silent:?}");
                } => {}
            }
        });
    }

    #[test]
    fn only_the_newest_stack_samples_are_kept() {
        let names = [
            "macrdp-stall-1765800000.txt",
            "macrdp.log",
            "macrdp-stall-1765900000.txt",
            "macrdp-stall-1765700000.txt",
            "macrdp-stall-notes.md",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            samples_to_remove(names.clone(), 2),
            vec!["macrdp-stall-1765700000.txt"]
        );
        assert!(samples_to_remove(names, 5).is_empty());
    }

    #[test]
    fn probe_reports_healthy_on_a_live_runtime() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build test runtime");
        // A healthy runtime runs the probe well within the deadline.
        assert!(probe_ok(&rt.handle().clone(), Duration::from_secs(5)));
    }

    #[test]
    fn probe_reports_wedged_when_the_runtime_is_blocked() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        // A single-worker runtime whose only worker we occupy with a task that
        // never yields to the scheduler (no `.await`) — the deadlock the
        // watchdog exists to catch. The probe task can then never be polled.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build test runtime");
        let handle = rt.handle().clone();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = stop.clone();
        handle.spawn(async move {
            while !stop_worker.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        // Let the blocker get scheduled onto the sole worker before we probe.
        std::thread::sleep(Duration::from_millis(150));

        // The wedge is detected: the probe cannot complete within the deadline.
        assert!(!probe_ok(&handle, Duration::from_millis(400)));

        // Release the worker so the runtime shuts down cleanly at drop.
        stop.store(true, Ordering::Relaxed);
    }
}
