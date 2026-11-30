//! Runs the `macrdp-vhid` helper as a child process and feeds it.
//!
//! A supervisor thread owns the child: it writes queued message batches to
//! the child's stdin, a reader thread follows the status lines on its stdout,
//! and when the child exits the supervisor starts it again after
//! [`RESTART_BACKOFF`]. The input thread never blocks: [`HelperClient`]'s
//! `send` only queues. While the devices aren't ready, input is dropped and
//! that is logged; at boot the Karabiner daemon may come up after macrdp, so
//! "not ready" is normal there.
//!
//! The held state (keyboard report and buttons, from `remember`) is sent
//! after a reset as the first write to every new helper and again on every
//! not-ready to ready edge, so a helper never starts from a state that
//! differs from what the client holds.
//!
//! Cursor warps go through the same queue and the supervisor thread runs
//! them in order with the reports, so a click never overtakes the warp
//! before it. Warps don't need the helper.
//!
//! The queue is bounded ([`QUEUE_BATCHES`]): a batch or warp that finds it
//! full is dropped and counted, and once the queue drains the held state is
//! sent again, so a dropped key or button release still lands. A warp right
//! after a warp, with nothing queued between them, replaces its target. A
//! reset (a connection ended) never queues behind input: it bumps an epoch,
//! and the supervisor skips every write queued before it and sends the reset
//! and held state first. A helper of protocol 2 or later (its hello line)
//! also gets SIGUSR1, which makes it skip what is already in the pipe up to
//! the flush-end message with the matching id that comes before that reset.
//! An older helper, or one that hasn't said hello yet, is never signalled.
//!
//! The child's stderr is inherited, so its log lines (counts only) go
//! wherever macrdp's stderr goes: under the login-window LaunchAgent, that is
//! `/Library/Logs/macrdp/loginwindow.err.log`, not macrdp's own log file.
//!
//! The child runs in its own process group, so a signal sent to macrdp's
//! group (launchd stopping the job at a login) doesn't reach it. At the
//! hand-off macrdp sends it SIGTERM ([`ReportSink::stop_for_exit`]): it
//! cuts its delays short, discards the input still in its stdin, releases
//! every key and button, and exits. On stdin EOF it does the same after
//! playing what is left in the pipe.
//!
//! When the helper says it can't reach the Karabiner daemon, an ERROR names
//! the daemon job and the command that restores it ([`daemon_hint`]).

use super::platform::Platform;
use super::protocol::{
    encode_all, parse_hello_protocol, parse_status_line, HelperMsg, KeyboardReport, PointingReport,
    LINE_DAEMON_UNREACHABLE, PROTOCOL_SIGNALS,
};
use std::cell::Cell;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::{debug, error, info, warn};

/// Where input goes: the helper in production, a recorder in tests.
pub trait ReportSink: Send + Sync {
    /// Queues a batch, sent in order and back to back. False when dropped
    /// because the devices aren't ready or the queue is full.
    fn send(&self, msgs: &[HelperMsg]) -> bool;
    /// Drops the input queued before it, then sends a reset followed by the
    /// held state recorded with `remember`, even while the devices aren't
    /// ready.
    fn send_reset(&self);
    /// Queues a cursor warp, run in order with the reports.
    fn warp(&self, target: (f64, f64));
    /// Records the held keyboard report and buttons, resent after a reset to
    /// each new helper and when the devices become ready.
    fn remember(&self, _keyboard: KeyboardReport, _buttons: u32) {}
    /// The process is about to exit (hand-off): stop the helper now, so it
    /// drops the input still queued for it instead of playing it into the
    /// next session. Does not wait.
    fn stop_for_exit(&self) {}
}

/// Batches and warps the queue holds before new ones are dropped.
pub const QUEUE_BATCHES: usize = 1024;

/// The daemon job's label when the LaunchAgent doesn't name one
/// (`BUNDLE_PREFIX` left at its default).
pub const DEFAULT_DAEMON_LABEL: &str = "com.clintcan.macrdp.vhid-daemon";

/// The environment variable the installer's LaunchAgent plist sets to the
/// daemon job's label, which follows `BUNDLE_PREFIX`.
pub const DAEMON_LABEL_ENV: &str = "MACRDP_VHID_DAEMON_LABEL";

/// How often a helper that can't be run is logged at WARN; in between it
/// is logged at debug.
const SPAWN_WARN_EVERY: Duration = Duration::from_secs(600);

/// The daemon job's label: `value` (from [`DAEMON_LABEL_ENV`]) when it looks
/// like a launchd label, else [`DEFAULT_DAEMON_LABEL`].
pub fn daemon_label(value: Option<&str>) -> String {
    match value {
        Some(label)
            if !label.is_empty()
                && label.len() <= 128
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) =>
        {
            label.to_string()
        }
        _ => DEFAULT_DAEMON_LABEL.to_string(),
    }
}

/// The Karabiner daemon job and how to check and restore it, for the error
/// logged when the helper can't reach the daemon.
pub fn daemon_hint(label: &str) -> String {
    format!(
        "the Karabiner daemon (job {label}) isn't reachable, so login-window typing and clicks \
         can't work. Check it with: sudo launchctl print system/{label} | grep state. If the job \
         is loaded, restart it: sudo launchctl kickstart -k system/{label}. If it isn't loaded, \
         load it: sudo launchctl bootstrap system /Library/LaunchDaemons/{label}.plist"
    )
}

/// Whether a failed helper launch is logged at WARN: the first of a stretch
/// (`last` is `None`), then at most every [`SPAWN_WARN_EVERY`].
fn spawn_warn_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|at| now.duration_since(at) >= SPAWN_WARN_EVERY)
}

/// Restart delay for the helper: starts at `min`, doubles per quick exit up
/// to `max`, and goes back to `min` after a run of at least `stable`.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    pub min: Duration,
    pub max: Duration,
    pub stable: Duration,
}

/// The helper-restart backoff: 0.5 s doubling to 30 s.
pub const RESTART_BACKOFF: Backoff = Backoff {
    min: Duration::from_millis(500),
    max: Duration::from_secs(30),
    stable: Duration::from_secs(60),
};

enum Cmd {
    /// Bytes for the helper, queued in this reset epoch.
    Write(u64, Vec<u8>),
    /// Warp to the target in this cell. A newer warp may replace it while
    /// this marker is still the last thing queued (`Shared::warp_slot`).
    Warp(Arc<Mutex<(f64, f64)>>),
    /// The child of this generation closed its stdout.
    ChildGone(u64),
    /// Look at the flags in `Shared` (a resync or a shutdown is pending).
    Wake,
}

/// What the client holds right now.
#[derive(Default, Clone, Copy)]
struct Held {
    keyboard: KeyboardReport,
    buttons: u32,
}

impl Held {
    /// Reset, then the held keyboard report and buttons.
    fn resync_bytes(&self) -> Vec<u8> {
        let mut out = encode_all(&[HelperMsg::Reset]);
        out.extend_from_slice(&self.state_bytes());
        out
    }

    /// The held keyboard report and buttons.
    fn state_bytes(&self) -> Vec<u8> {
        encode_all(&[
            HelperMsg::Keyboard(self.keyboard),
            HelperMsg::Pointing(PointingReport {
                buttons: self.buttons,
                ..Default::default()
            }),
        ])
    }
}

/// The target cell of the warp marker that is the last thing queued, if
/// any. A batch queued after it, or the pump taking it, closes it.
#[derive(Default)]
struct WarpSlot {
    open: Option<Arc<Mutex<(f64, f64)>>>,
}

fn lock_cell(cell: &Mutex<(f64, f64)>) -> MutexGuard<'_, (f64, f64)> {
    cell.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct Shared {
    /// Held state. Sends check readiness under this lock, and the ready edge
    /// queues its resync and flips readiness under it, so nothing slips in
    /// between the resync and the first report after it.
    held: Mutex<Held>,
    ready: AtomicBool,
    shutdown: AtomicBool,
    /// "Dropping input" was logged for the current not-ready stretch.
    warned_not_ready: AtomicBool,
    dropped_not_ready: AtomicU64,
    launches: AtomicU64,
    /// Batches and warps dropped because the queue was full.
    dropped_full: AtomicU64,
    /// Bumped by every reset: writes queued in an older epoch are skipped.
    epoch: AtomicU64,
    /// Send a reset and the held state before the next write.
    resync_pending: AtomicBool,
    /// Send a bare reset before the next write: the devices went not-ready,
    /// and input is dropped until they are back, so a held key mustn't
    /// auto-repeat meanwhile (the ready edge then resends the held state).
    reset_pending: AtomicBool,
    /// "Can't reach the daemon" was logged for the current stretch.
    warned_daemon: AtomicBool,
    /// The generation of the running helper, 0 while none runs. Status
    /// lines from any other generation (still buffered from an old helper)
    /// are ignored. Changed and checked under `held`.
    generation: AtomicU64,
    /// The queue filled up and dropped something: send the held state again
    /// once it drains.
    resync_after_full: AtomicBool,
    /// The open warp marker: a warp queued while the last queued item is
    /// still a warp marker replaces its target instead of taking a slot.
    warp_slot: Mutex<WarpSlot>,
    /// The running helper's protocol from its hello line, 0 until then.
    /// Signals go only to protocol >= `PROTOCOL_SIGNALS`. Under `held`.
    child_protocol: AtomicU32,
    /// The id of the last flush (SIGUSR1) asked of the helper.
    flush_id: AtomicU32,
    /// Write the flush-end message for `flush_id` before the next write.
    flush_pending: AtomicBool,
    /// The running child's pid, 0 when none. Cleared under the lock before
    /// the child is reaped, so a signal never reaches a reused pid.
    child_pid: Mutex<i32>,
}

impl Shared {
    fn lock_held(&self) -> MutexGuard<'_, Held> {
        self.held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_warp(&self) -> MutexGuard<'_, WarpSlot> {
        self.warp_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The target of a marker the pump got. The marker stops being open, so
    /// a later warp queues a marker of its own.
    fn take_warp(&self, cell: &Arc<Mutex<(f64, f64)>>) -> (f64, f64) {
        let mut slot = self.lock_warp();
        if slot.open.as_ref().is_some_and(|o| Arc::ptr_eq(o, cell)) {
            slot.open = None;
        }
        *lock_cell(cell)
    }
}

/// Counts for tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperStats {
    pub ready: bool,
    pub dropped_not_ready: u64,
    pub launches: u64,
    pub dropped_full: u64,
}

pub struct HelperClient {
    tx: SyncSender<Cmd>,
    shared: Arc<Shared>,
    supervisor: Option<JoinHandle<()>>,
}

impl HelperClient {
    /// Runs the helper at `path` (and keeps it running); warps go to
    /// `platform`.
    pub fn spawn(path: impl Into<PathBuf>, platform: Arc<dyn Platform>) -> Self {
        Self::spawn_with(path, Vec::new(), RESTART_BACKOFF, platform)
    }

    pub fn spawn_with(
        path: impl Into<PathBuf>,
        args: Vec<OsString>,
        backoff: Backoff,
        platform: Arc<dyn Platform>,
    ) -> Self {
        let path = path.into();
        let (tx, rx) = mpsc::sync_channel(QUEUE_BATCHES);
        let shared = Arc::new(Shared::default());
        let supervisor = {
            let tx = tx.clone();
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("macrdp-vhid".into())
                .spawn(move || {
                    Supervisor {
                        path,
                        args,
                        backoff,
                        rx,
                        tx,
                        shared,
                        platform,
                        warp_failures: Cell::new(0),
                        spawn_warned_at: Cell::new(None),
                    }
                    .run()
                })
                .expect("spawn the macrdp-vhid supervisor thread")
        };
        Self {
            tx,
            shared,
            supervisor: Some(supervisor),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.shared.ready.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn stats(&self) -> HelperStats {
        HelperStats {
            ready: self.is_ready(),
            dropped_not_ready: self.shared.dropped_not_ready.load(Ordering::Relaxed),
            launches: self.shared.launches.load(Ordering::Relaxed),
            dropped_full: self.shared.dropped_full.load(Ordering::Relaxed),
        }
    }

    /// Sends a reset, closes the helper's stdin and waits for the supervisor
    /// to finish (the helper releases everything and exits on EOF). `Drop`
    /// does the same without waiting.
    #[cfg(test)]
    pub fn close(mut self) {
        self.begin_shutdown();
        if let Some(thread) = self.supervisor.take() {
            let _ = thread.join();
        }
    }

    /// The supervisor finishes what is queued, then stops (the flag is
    /// enough when the wake-up doesn't fit in a full queue).
    fn begin_shutdown(&self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(Cmd::Wake);
    }

    /// Sends `signal` to the running helper, if any and if its hello said
    /// it handles signals (whether kill worked). An older helper's default
    /// action for SIGUSR1 would kill it.
    fn signal_child(&self, signal: libc::c_int) -> Option<bool> {
        let pid = self
            .shared
            .child_pid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.shared.child_protocol.load(Ordering::SeqCst) < PROTOCOL_SIGNALS {
            return None;
        }
        // SAFETY: plain kill(2) on our own unreaped child (see `child_pid`).
        (*pid > 0).then(|| unsafe { libc::kill(*pid, signal) } == 0)
    }

    /// Queues `cmd` unless the queue is full. False when dropped.
    fn try_queue(&self, cmd: Cmd) -> bool {
        match self.tx.try_send(cmd) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.shared.resync_after_full.store(true, Ordering::SeqCst);
                let n = self.shared.dropped_full.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    warn!(dropped = n, "macrdp-vhid queue full; input dropped");
                }
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

impl ReportSink for HelperClient {
    fn send(&self, msgs: &[HelperMsg]) -> bool {
        if msgs.is_empty() {
            return true;
        }
        let _held = self.shared.lock_held();
        if !self.is_ready() {
            self.shared
                .dropped_not_ready
                .fetch_add(1, Ordering::Relaxed);
            if !self.shared.warned_not_ready.swap(true, Ordering::Relaxed) {
                info!("dropping input until the virtual keyboard and mouse are ready");
            }
            return false;
        }
        let epoch = self.shared.epoch.load(Ordering::SeqCst);
        let queued = self.try_queue(Cmd::Write(epoch, encode_all(msgs)));
        if queued {
            // A later warp must queue after this batch, not merge before it.
            self.shared.lock_warp().open = None;
        }
        queued
    }

    /// Drops everything queued so far and sends a reset (with the held
    /// state) ahead of anything queued after this. Never dropped.
    fn send_reset(&self) {
        // Epoch first: the pump must never see the reset pending while an
        // older batch still looks current.
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        // The helper skips what is already in its pipe, up to the flush-end
        // written (with this id) just before the reset below.
        if self.signal_child(libc::SIGUSR1) == Some(true) {
            self.shared.flush_id.fetch_add(1, Ordering::SeqCst);
            self.shared.flush_pending.store(true, Ordering::SeqCst);
        }
        self.shared.resync_pending.store(true, Ordering::SeqCst);
        // A full queue is being drained, and the flag is read before every
        // write, so a missing wake-up is harmless.
        let _ = self.tx.try_send(Cmd::Wake);
    }

    fn warp(&self, target: (f64, f64)) {
        let mut slot = self.shared.lock_warp();
        if let Some(cell) = &slot.open {
            // The last queued item is a warp: it runs this newer target.
            *lock_cell(cell) = target;
            return;
        }
        let cell = Arc::new(Mutex::new(target));
        if self.try_queue(Cmd::Warp(Arc::clone(&cell))) {
            slot.open = Some(cell);
        }
    }

    fn stop_for_exit(&self) {
        // No restart after this.
        self.shared.shutdown.store(true, Ordering::SeqCst);
        if let Some(ok) = self.signal_child(libc::SIGTERM) {
            info!(ok = ok, "macrdp-vhid told to stop (queued input dropped)");
        }
    }

    fn remember(&self, keyboard: KeyboardReport, buttons: u32) {
        *self.shared.lock_held() = Held { keyboard, buttons };
    }
}

impl Drop for HelperClient {
    /// Sends a reset and closes the helper's stdin; the supervisor thread
    /// finishes in the background.
    fn drop(&mut self) {
        if self.supervisor.is_some() {
            self.begin_shutdown();
        }
    }
}

struct Supervisor {
    path: PathBuf,
    args: Vec<OsString>,
    backoff: Backoff,
    rx: Receiver<Cmd>,
    tx: SyncSender<Cmd>,
    shared: Arc<Shared>,
    platform: Arc<dyn Platform>,
    warp_failures: Cell<u64>,
    /// When a failed launch was last logged at WARN; `None` once a launch
    /// works.
    spawn_warned_at: Cell<Option<Instant>>,
}

enum PumpEnd {
    Shutdown(ChildStdin),
    Gone,
}

impl Supervisor {
    fn run(self) {
        let mut delay = self.backoff.min;
        let mut generation = 0u64;
        loop {
            if self.shared.shutdown.load(Ordering::Relaxed) {
                return;
            }
            generation += 1;
            let launched = Instant::now();
            match self.launch(generation) {
                Ok((mut child, stdin)) => {
                    self.spawn_warned_at.set(None);
                    match self.pump_after_resync(stdin, generation) {
                        PumpEnd::Shutdown(stdin) => {
                            self.retire_generation();
                            self.forget_child();
                            finish(&mut child, stdin);
                            return;
                        }
                        PumpEnd::Gone => {
                            self.retire_generation();
                            self.forget_child();
                            let _ = child.kill();
                            let status = child.wait();
                            if launched.elapsed() >= self.backoff.stable {
                                delay = self.backoff.min;
                            }
                            warn!(
                                status = ?status.ok(),
                                restart_in_ms = delay.as_millis() as u64,
                                "macrdp-vhid exited; restarting it"
                            );
                        }
                    }
                }
                Err(err) => {
                    let now = Instant::now();
                    if spawn_warn_due(self.spawn_warned_at.get(), now) {
                        self.spawn_warned_at.set(Some(now));
                        warn!(
                            path = %self.path.display(),
                            error = %err,
                            "couldn't run macrdp-vhid (input is dropped; retrying, and this \
                             is logged again in 10 minutes if it still fails)"
                        );
                    } else {
                        debug!(
                            path = %self.path.display(),
                            error = %err,
                            restart_in_ms = delay.as_millis() as u64,
                            "couldn't run macrdp-vhid"
                        );
                    }
                }
            }
            if self.pause(delay) {
                return;
            }
            delay = (delay * 2).min(self.backoff.max);
        }
    }

    /// No helper runs now: not ready, and late status lines are ignored.
    fn retire_generation(&self) {
        let _held = self.shared.lock_held();
        self.shared.generation.store(0, Ordering::SeqCst);
        self.shared.child_protocol.store(0, Ordering::SeqCst);
        // A flush-end is for the helper that was signalled, not the next.
        self.shared.flush_pending.store(false, Ordering::SeqCst);
        set_ready(&self.shared, false);
    }

    fn launch(&self, generation: u64) -> std::io::Result<(Child, ChildStdin)> {
        {
            let _held = self.shared.lock_held();
            self.shared.generation.store(generation, Ordering::SeqCst);
            self.shared.child_protocol.store(0, Ordering::SeqCst);
        }
        let mut child = Command::new(&self.path)
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            // Own process group: see the module comment.
            .process_group(0)
            .spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        *self.lock_pid() = i32::try_from(child.id()).unwrap_or(0);
        self.shared.launches.fetch_add(1, Ordering::Relaxed);
        debug!(pid = child.id(), generation, "macrdp-vhid running");
        let tx = self.tx.clone();
        let shared = Arc::clone(&self.shared);
        let reader = std::thread::Builder::new()
            .name("macrdp-vhid-status".into())
            .spawn(move || read_status(stdout, &shared, &tx, generation));
        if let Err(err) = reader {
            self.forget_child();
            self.retire_generation();
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        Ok((child, stdin))
    }

    fn lock_pid(&self) -> MutexGuard<'_, i32> {
        self.shared
            .child_pid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Call before reaping the child: no signal goes to its pid after this.
    fn forget_child(&self) {
        *self.lock_pid() = 0;
    }

    /// First write to a new helper: reset, then the held state. Then pump.
    fn pump_after_resync(&self, mut stdin: ChildStdin, generation: u64) -> PumpEnd {
        // A resync still pending is left for the pump: sending it twice is
        // harmless, and the ready edge may already have set it.
        let resync = self.shared.lock_held().resync_bytes();
        if let Err(err) = stdin.write_all(&resync) {
            debug!(error = %err, "write to macrdp-vhid failed");
            return PumpEnd::Gone;
        }
        self.pump(stdin, generation)
    }

    fn pump(&self, mut stdin: ChildStdin, generation: u64) -> PumpEnd {
        loop {
            // Stop on a shutdown only once the queue is empty, so what was
            // queued before it still goes out in order.
            let cmd = match self.rx.try_recv() {
                Ok(cmd) => cmd,
                Err(TryRecvError::Empty) => {
                    // Drained after an overflow: the held state again, so a
                    // dropped release still lands (no reset needed).
                    if self.shared.resync_after_full.swap(false, Ordering::SeqCst) {
                        let held = *self.shared.lock_held();
                        if let Err(err) = stdin.write_all(&held.state_bytes()) {
                            debug!(error = %err, "write to macrdp-vhid failed");
                            return PumpEnd::Gone;
                        }
                        continue;
                    }
                    if self.shared.shutdown.load(Ordering::SeqCst) {
                        return PumpEnd::Shutdown(stdin);
                    }
                    match self.rx.recv() {
                        Ok(cmd) => cmd,
                        Err(_) => return PumpEnd::Shutdown(stdin),
                    }
                }
                Err(TryRecvError::Disconnected) => return PumpEnd::Shutdown(stdin),
            };
            // The end of a flush the helper was signalled for, then a pending
            // reset or ready edge, go out before anything else.
            if self.shared.flush_pending.swap(false, Ordering::SeqCst) {
                let id = self.shared.flush_id.load(Ordering::SeqCst);
                if let Err(err) = stdin.write_all(&encode_all(&[HelperMsg::FlushEnd(id)])) {
                    debug!(error = %err, "write to macrdp-vhid failed");
                    return PumpEnd::Gone;
                }
            }
            if self.shared.reset_pending.swap(false, Ordering::SeqCst) {
                if let Err(err) = stdin.write_all(&encode_all(&[HelperMsg::Reset])) {
                    debug!(error = %err, "write to macrdp-vhid failed");
                    return PumpEnd::Gone;
                }
            }
            if self.shared.resync_pending.swap(false, Ordering::SeqCst) {
                let resync = self.shared.lock_held().resync_bytes();
                if let Err(err) = stdin.write_all(&resync) {
                    debug!(error = %err, "write to macrdp-vhid failed");
                    return PumpEnd::Gone;
                }
            }
            match cmd {
                Cmd::Write(epoch, buf) => {
                    if epoch != self.shared.epoch.load(Ordering::SeqCst) {
                        // Queued before a reset: the connection it came from
                        // has ended.
                        continue;
                    }
                    if let Err(err) = stdin.write_all(&buf) {
                        debug!(error = %err, "write to macrdp-vhid failed");
                        return PumpEnd::Gone;
                    }
                }
                Cmd::Warp(cell) => self.run_warp(&cell),
                Cmd::ChildGone(g) if g == generation => return PumpEnd::Gone,
                Cmd::ChildGone(_) | Cmd::Wake => {}
            }
        }
    }

    fn run_warp(&self, cell: &Arc<Mutex<(f64, f64)>>) {
        let target = self.shared.take_warp(cell);
        self.do_warp(target);
    }

    /// Warps directly (no timeout) and tells the cursor tracker.
    fn do_warp(&self, target: (f64, f64)) {
        if self.platform.warp(target) {
            crate::cursor::moves::note_client_move(target);
        } else {
            let failures = self.warp_failures.get() + 1;
            self.warp_failures.set(failures);
            if failures == 1 || failures.is_multiple_of(100) {
                warn!(failures = failures, "CGWarpMouseCursorPosition failed");
            }
        }
    }

    /// Waits out the restart delay while the helper is down, dropping queued
    /// input (warps still run). True if a shutdown came in.
    fn pause(&self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        loop {
            if self.shared.shutdown.load(Ordering::Relaxed) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            match self.rx.recv_timeout(left) {
                Ok(Cmd::Write(..)) => {
                    self.shared
                        .dropped_not_ready
                        .fetch_add(1, Ordering::Relaxed);
                }
                Ok(Cmd::Warp(cell)) => self.run_warp(&cell),
                Ok(Cmd::ChildGone(_) | Cmd::Wake) => {}
                Err(RecvTimeoutError::Disconnected) => return true,
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }
}

fn set_ready(shared: &Shared, ready: bool) {
    let was = shared.ready.swap(ready, Ordering::Relaxed);
    if was == ready {
        return;
    }
    if ready {
        let dropped = shared.dropped_not_ready.load(Ordering::Relaxed);
        shared.warned_not_ready.store(false, Ordering::Relaxed);
        shared.warned_daemon.store(false, Ordering::Relaxed);
        info!(
            dropped_batches_so_far = dropped,
            "virtual keyboard and mouse ready"
        );
    } else {
        info!("virtual keyboard and mouse not ready");
    }
}

fn read_status(stdout: impl std::io::Read, shared: &Shared, tx: &SyncSender<Cmd>, generation: u64) {
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        if let Some(status) = parse_status_line(&line) {
            debug!(
                keyboard = status.keyboard,
                pointing = status.pointing,
                "macrdp-vhid status"
            );
            // Ready edge: queue reset + held state, then flip readiness,
            // both under the held lock (see `Shared::held`).
            let _held = shared.lock_held();
            if shared.generation.load(Ordering::SeqCst) != generation {
                debug!("status line from an old macrdp-vhid ignored");
                continue;
            }
            if status.ready {
                if !shared.ready.load(Ordering::Relaxed) {
                    shared.resync_pending.store(true, Ordering::SeqCst);
                    // A full queue is being drained, and the flag is read
                    // before every write, so a missing wake-up is harmless.
                    let _ = tx.try_send(Cmd::Wake);
                }
                set_ready(shared, true);
            } else {
                if shared.ready.load(Ordering::Relaxed) {
                    // Not-ready edge: release now, past the readiness gate.
                    // Epoch first, so batches queued before the edge are
                    // skipped and can't press a key again after the reset
                    // (its release would be dropped while not ready).
                    shared.epoch.fetch_add(1, Ordering::SeqCst);
                    shared.reset_pending.store(true, Ordering::SeqCst);
                    let _ = tx.try_send(Cmd::Wake);
                }
                set_ready(shared, false);
            }
        } else if let Some(protocol) = parse_hello_protocol(&line) {
            debug!(line = %line, "macrdp-vhid hello");
            let _held = shared.lock_held();
            if shared.generation.load(Ordering::SeqCst) == generation {
                shared.child_protocol.store(protocol, Ordering::SeqCst);
            }
        } else if line.split_whitespace().next() == Some(LINE_DAEMON_UNREACHABLE) {
            note_daemon_unreachable(shared);
        }
    }
    // Blocking is fine on this thread: the supervisor always drains.
    let _ = tx.send(Cmd::ChildGone(generation));
}

/// The helper can't reach the Karabiner daemon: one ERROR per stretch
/// (until the devices are ready again).
fn note_daemon_unreachable(shared: &Shared) {
    if !shared.warned_daemon.swap(true, Ordering::Relaxed) {
        let label = daemon_label(std::env::var(DAEMON_LABEL_ENV).ok().as_deref());
        error!("macrdp-vhid: {}", daemon_hint(&label));
    }
}

/// Clean stop: reset, close stdin (the helper releases everything and exits
/// on EOF), then reap it.
fn finish(child: &mut Child, mut stdin: ChildStdin) {
    let mut reset = Vec::new();
    HelperMsg::Reset.encode(&mut reset);
    let _ = stdin.write_all(&reset);
    drop(stdin);
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn daemon_label_follows_the_installer_value() {
        assert_eq!(daemon_label(None), DEFAULT_DAEMON_LABEL);
        assert_eq!(
            daemon_label(Some("org.example.macrdp.vhid-daemon")),
            "org.example.macrdp.vhid-daemon"
        );
        // Anything that isn't a plain label falls back to the default.
        assert_eq!(daemon_label(Some("")), DEFAULT_DAEMON_LABEL);
        assert_eq!(daemon_label(Some("a b")), DEFAULT_DAEMON_LABEL);
        assert_eq!(daemon_label(Some("x;rm -rf /")), DEFAULT_DAEMON_LABEL);
        assert_eq!(daemon_label(Some(&"a".repeat(129))), DEFAULT_DAEMON_LABEL);
        let hint = daemon_hint("org.example.macrdp.vhid-daemon");
        assert!(hint.contains("kickstart -k system/org.example.macrdp.vhid-daemon"));
        assert!(hint.contains("/Library/LaunchDaemons/org.example.macrdp.vhid-daemon.plist"));
        assert!(!hint.contains("com.clintcan"));
    }

    #[test]
    fn spawn_failures_warn_once_then_every_ten_minutes() {
        let t0 = Instant::now();
        assert!(spawn_warn_due(None, t0));
        assert!(!spawn_warn_due(Some(t0), t0 + Duration::from_secs(30)));
        assert!(!spawn_warn_due(Some(t0), t0 + Duration::from_secs(599)));
        assert!(spawn_warn_due(Some(t0), t0 + SPAWN_WARN_EVERY));
    }
    use crate::login_window::hid::protocol::MSG_RESET;
    use crate::login_window::hid::test_support::FakePlatform;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn scratch(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "macrdp-vhid-test-{}-{}-{}",
            name,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn script(dir: &Path, body: &str) -> PathBuf {
        let p = dir.join("fake-vhid.sh");
        // A real helper handles SIGUSR1 (sent with every reset); a shell
        // would die of it.
        std::fs::write(&p, format!("#!/bin/sh\ntrap '' USR1\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// A short backoff so the restart test is quick.
    const FAST: Backoff = Backoff {
        min: Duration::from_millis(20),
        max: Duration::from_millis(40),
        stable: Duration::from_secs(60),
    };

    fn fake() -> Arc<FakePlatform> {
        Arc::new(FakePlatform::new())
    }

    fn client(path: &Path, args: Vec<OsString>) -> HelperClient {
        HelperClient::spawn_with(path, args, FAST, fake())
    }

    /// Polls `check` until it holds; the test harness's own timeout covers
    /// a helper that never gets there.
    fn until(check: impl Fn() -> bool) {
        while !check() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn writes_batches_and_resets_on_close() {
        let dir = scratch("write");
        let out = dir.join("stdin.bin");
        let path = script(
            &dir,
            "echo 'hello macrdp-vhid protocol=1'\necho 'ready keyboard=1 pointing=1'\ncat > \"$1\"",
        );
        let client = client(&path, vec![out.clone().into()]);
        until(|| client.is_ready());
        let mut report = KeyboardReport::default();
        report.keys[0] = 0x04;
        let batch = [HelperMsg::Keyboard(report), HelperMsg::Delay(5)];
        assert!(client.send(&batch));
        client.close();
        let bytes = std::fs::read(&out).unwrap();
        // Launch resync, ready-edge resync, the batch, the shutdown reset.
        let resync = Held::default().resync_bytes();
        let mut want = resync.clone();
        want.extend_from_slice(&resync);
        want.extend_from_slice(&encode_all(&batch));
        want.push(MSG_RESET);
        assert_eq!(bytes, want);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn drops_input_while_not_ready() {
        let dir = scratch("notready");
        let out = dir.join("stdin.bin");
        let path = script(&dir, "echo 'not-ready keyboard=1 pointing=0'\ncat > \"$1\"");
        let client = client(&path, vec![out.clone().into()]);
        until(|| client.stats().launches == 1);
        assert!(!client.send(&[HelperMsg::Reset]));
        assert_eq!(client.stats().dropped_not_ready, 1);
        client.close();
        // Only the launch resync and the shutdown reset reached the helper.
        let mut want = Held::default().resync_bytes();
        want.push(MSG_RESET);
        assert_eq!(std::fs::read(&out).unwrap(), want);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ready_edge_resends_the_held_state() {
        let dir = scratch("resync");
        let out = dir.join("stdin.bin");
        let go = dir.join("go");
        // Not ready until the test creates `go`.
        let path = script(
            &dir,
            "echo 'not-ready keyboard=0 pointing=0'\nwhile [ ! -e \"$2\" ]; do sleep 0.01; done\necho 'ready keyboard=1 pointing=1'\ncat > \"$1\"",
        );
        let client = client(&path, vec![out.clone().into(), go.clone().into()]);
        until(|| client.stats().launches == 1);
        let mut keyboard = KeyboardReport {
            modifiers: 0x02,
            ..Default::default()
        };
        keyboard.keys[0] = 0x04;
        client.remember(keyboard, 1);
        std::fs::write(&go, b"").unwrap();
        until(|| client.is_ready());
        client.close();
        let bytes = std::fs::read(&out).unwrap();
        let launch_len = Held::default().resync_bytes().len();
        let mut want = Held {
            keyboard,
            buttons: 1,
        }
        .resync_bytes();
        want.push(MSG_RESET);
        assert_eq!(&bytes[launch_len..], &want[..]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn warps_run_in_order_even_while_not_ready() {
        let platform = fake();
        let client = HelperClient::spawn_with(
            "/nonexistent/macrdp-vhid",
            Vec::new(),
            FAST,
            platform.clone(),
        );
        client.warp((1.0, 2.0));
        client.warp((3.0, 4.0));
        // The second may replace the first if it was still queued.
        until(|| platform.warps.lock().unwrap().last() == Some(&(3.0, 4.0)));
        let warps = platform.warps.lock().unwrap().clone();
        assert!(warps == vec![(3.0, 4.0)] || warps == vec![(1.0, 2.0), (3.0, 4.0)]);
        client.close();
    }

    #[test]
    fn warp_after_a_click_never_moves_the_click() {
        let dir = scratch("coalesce");
        // Reads nothing for a while: once the pipe is full the supervisor is
        // stuck, so what comes next stays queued.
        let path = script(
            &dir,
            "echo 'ready keyboard=1 pointing=1'\nsleep 0.5\ncat > /dev/null",
        );
        let platform = fake();
        let client = HelperClient::spawn_with(&path, Vec::new(), FAST, platform.clone());
        until(|| client.is_ready());
        // More than a 64 KiB pipe holds; let the supervisor fill it and block.
        for _ in 0..1000 {
            client.send(&[key(0x04)]);
        }
        std::thread::sleep(Duration::from_millis(200));
        // Warp P, press, warp Q: the press must stay at P.
        client.warp((1.0, 1.0));
        let first = client.shared.lock_warp().open.clone().unwrap();
        assert!(client.send(&[HelperMsg::Pointing(PointingReport {
            buttons: 1,
            ..Default::default()
        })]));
        assert!(client.shared.lock_warp().open.is_none());
        client.warp((2.0, 2.0));
        assert_eq!(*lock_cell(&first), (1.0, 1.0));
        // Warps with nothing between them merge into the last marker.
        client.warp((3.0, 3.0));
        {
            let slot = client.shared.lock_warp();
            let open = slot.open.as_ref().unwrap();
            assert!(!Arc::ptr_eq(open, &first));
            assert_eq!(*lock_cell(open), (3.0, 3.0));
        }
        client.close();
        assert_eq!(
            *platform.warps.lock().unwrap(),
            vec![(1.0, 1.0), (3.0, 3.0)]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Runs a fake helper that says hello with `protocol`, sends one
    /// reset, and returns (got SIGUSR1, its stdin).
    fn reset_with_protocol(protocol: u32) -> (bool, Vec<u8>) {
        let dir = scratch("flush");
        let mark = dir.join("usr1");
        let out = dir.join("stdin.bin");
        // sh runs the trap once cat has finished (at EOF).
        let path = script(
            &dir,
            &format!(
                "trap 'touch \"$1\"' USR1\necho 'hello macrdp-vhid protocol={protocol}'\n\
                 echo 'ready keyboard=1 pointing=1'\ncat > \"$2\""
            ),
        );
        let client = client(&path, vec![mark.clone().into(), out.clone().into()]);
        until(|| client.is_ready());
        client.send_reset();
        client.close();
        std::thread::sleep(Duration::from_millis(50));
        let got = (mark.exists(), std::fs::read(&out).unwrap());
        let _ = std::fs::remove_dir_all(dir);
        got
    }

    #[test]
    fn reset_flushes_a_protocol_2_helper() {
        let (signalled, bytes) = reset_with_protocol(2);
        assert!(signalled);
        // The flush-end (id 1) comes right before the reset's resync.
        let mut want = encode_all(&[HelperMsg::FlushEnd(1)]);
        want.extend_from_slice(&Held::default().resync_bytes());
        want.push(MSG_RESET);
        assert!(bytes.ends_with(&want), "{bytes:?}");
    }

    #[test]
    fn an_old_helper_is_never_signalled() {
        let (signalled, bytes) = reset_with_protocol(1);
        assert!(!signalled);
        assert!(!bytes.contains(&crate::login_window::hid::protocol::MSG_FLUSH_END));
    }

    #[test]
    fn held_state_is_resent_after_an_overflow() {
        let dir = scratch("overflow");
        let out = dir.join("stdin.bin");
        let path = script(
            &dir,
            "echo 'ready keyboard=1 pointing=1'\nsleep 0.5\ncat > \"$1\"",
        );
        let client = client(&path, vec![out.clone().into()]);
        until(|| client.is_ready());
        // Overflow the queue, as a burst would.
        while client.stats().dropped_full == 0 {
            client.send(&[key(0x04)]);
        }
        // The release was dropped too, but it is what the handler remembers.
        client.remember(KeyboardReport::default(), 0);
        client.close();
        let bytes = std::fs::read(&out).unwrap();
        // After the queue drained: the held state (nothing held), then the
        // shutdown reset.
        let mut tail = Held::default().state_bytes();
        tail.push(MSG_RESET);
        assert!(bytes.ends_with(&tail));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restarts_a_helper_that_exits() {
        let dir = scratch("restart");
        let path = script(&dir, "echo 'ready keyboard=1 pointing=1'\nexit 3");
        let client = client(&path, Vec::new());
        until(|| client.stats().launches >= 3);
        client.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn key(usage: u16) -> HelperMsg {
        let mut report = KeyboardReport::default();
        report.keys[0] = usage;
        HelperMsg::Keyboard(report)
    }

    #[test]
    fn reset_skips_input_queued_before_it() {
        let dir = scratch("epoch");
        let out = dir.join("stdin.bin");
        // Reads nothing for a while, so the pipe fills and input queues up.
        let path = script(
            &dir,
            "echo 'ready keyboard=1 pointing=1'\nsleep 0.5\ncat > \"$1\"",
        );
        let client = client(&path, vec![out.clone().into()]);
        until(|| client.is_ready());
        // More than a 64 KiB pipe holds, but never more than the queue holds
        // (a slot or two may hold wake-ups).
        const SENT: usize = QUEUE_BATCHES - 8;
        for _ in 0..SENT {
            assert!(client.send(&[key(0x04)]));
        }
        client.send_reset();
        assert!(client.send(&[key(0x05)]));
        client.close();
        let bytes = std::fs::read(&out).unwrap();
        let mut tail = Held::default().resync_bytes();
        tail.extend_from_slice(&encode_all(&[key(0x05)]));
        tail.push(MSG_RESET);
        assert!(bytes.ends_with(&tail));
        // Some of the old input never reached the helper.
        let all_old = SENT * encode_all(&[key(0x04)]).len();
        assert!(bytes.len() < all_old, "{} bytes", bytes.len());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn full_queue_drops_and_stop_for_exit_signals_the_helper() {
        let dir = scratch("full");
        // Never reads stdin; SIGTERM ends it.
        let path = script(
            &dir,
            "echo 'hello macrdp-vhid protocol=2'\necho 'ready keyboard=1 pointing=1'\nexec sleep 30",
        );
        let client = client(&path, Vec::new());
        until(|| client.is_ready());
        let accepted = (0..(QUEUE_BATCHES * 4))
            .filter(|_| client.send(&[key(0x04)]))
            .count();
        assert!(accepted < QUEUE_BATCHES * 4);
        assert!(client.stats().dropped_full > 0);
        client.stop_for_exit();
        // The helper dies, and no new one is started.
        client.close();
        assert_eq!(client_launches_after_close(&path), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Launch count of a fresh client that is stopped for exit right away.
    fn client_launches_after_close(path: &Path) -> u64 {
        let c = client(path, Vec::new());
        until(|| c.is_ready());
        c.stop_for_exit();
        std::thread::sleep(Duration::from_millis(100));
        let n = c.stats().launches;
        c.close();
        n
    }

    #[test]
    fn daemon_unreachable_is_noted_once() {
        let dir = scratch("daemon");
        let path = script(
            &dir,
            "echo 'not-ready keyboard=0 pointing=0'\necho daemon-unreachable\necho daemon-unreachable\ncat > /dev/null",
        );
        let client = client(&path, Vec::new());
        until(|| client.shared.warned_daemon.load(Ordering::Relaxed));
        client.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_from_an_old_generation_is_ignored() {
        let (tx, rx) = mpsc::sync_channel(8);
        let shared = Shared::default();
        shared.generation.store(2, Ordering::SeqCst);
        // Generation 1's buffered "ready" arrives after generation 2 started.
        read_status(&b"ready keyboard=1 pointing=1\n"[..], &shared, &tx, 1);
        assert!(!shared.ready.load(Ordering::SeqCst));
        assert!(matches!(rx.try_recv(), Ok(Cmd::ChildGone(1))));
        read_status(&b"ready keyboard=1 pointing=1\n"[..], &shared, &tx, 2);
        assert!(shared.ready.load(Ordering::SeqCst));
        // And none at all once the helper is retired (generation 0).
        shared.generation.store(0, Ordering::SeqCst);
        read_status(&b"not-ready keyboard=0 pointing=0\n"[..], &shared, &tx, 2);
        assert!(shared.ready.load(Ordering::SeqCst));
    }

    #[test]
    fn not_ready_edge_releases_everything() {
        let dir = scratch("notready-edge");
        let out = dir.join("stdin.bin");
        let go = dir.join("go");
        // Ready, then (when the test says) only the mouse drops.
        let path = script(
            &dir,
            "echo 'ready keyboard=1 pointing=1'\nwhile [ ! -e \"$2\" ]; do sleep 0.01; done\necho 'not-ready keyboard=1 pointing=0'\ncat > \"$1\"",
        );
        let client = client(&path, vec![out.clone().into(), go.clone().into()]);
        until(|| client.is_ready());
        let mut keyboard = KeyboardReport::default();
        keyboard.keys[0] = 0x28; // Return held
        client.remember(keyboard, 0);
        assert!(client.send(&[HelperMsg::Keyboard(keyboard)]));
        std::fs::write(&go, b"").unwrap();
        until(|| !client.is_ready());
        // The release of Return is dropped while not ready...
        client.remember(KeyboardReport::default(), 0);
        assert!(!client.send(&[HelperMsg::Keyboard(KeyboardReport::default())]));
        client.close();
        // ...but the not-ready edge already sent a bare reset.
        let bytes = std::fs::read(&out).unwrap();
        let tail = [MSG_RESET, MSG_RESET]; // edge reset, shutdown reset
        assert!(bytes.ends_with(&tail), "{bytes:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn not_ready_edge_drops_batches_queued_before_it() {
        let (tx, rx) = mpsc::sync_channel(8);
        let shared = Shared::default();
        shared.generation.store(1, Ordering::SeqCst);
        read_status(&b"ready keyboard=1 pointing=1\n"[..], &shared, &tx, 1);
        let before = shared.epoch.load(Ordering::SeqCst);
        // A key-down queued (epoch before) while ready, then only the
        // mouse drops: the edge moves the epoch on, so the pump skips it.
        read_status(&b"not-ready keyboard=1 pointing=0\n"[..], &shared, &tx, 1);
        assert_eq!(shared.epoch.load(Ordering::SeqCst), before + 1);
        assert!(shared.reset_pending.load(Ordering::SeqCst));
        drop(rx);
    }

    #[test]
    fn missing_helper_keeps_retrying_without_panicking() {
        let client = client(Path::new("/nonexistent/macrdp-vhid"), Vec::new());
        std::thread::sleep(Duration::from_millis(100));
        assert!(!client.is_ready());
        assert_eq!(client.stats().launches, 0);
        client.close();
    }
}
