//! Windows→Mac file clipboard download + NSPasteboard publication.
//!
//! Originally tried via `NSFilePromiseProvider` so Finder could lazy-fetch
//! on paste, but Finder's Cmd-V does NOT invoke `NSFilePromiseReceiver`
//! (it's a drag-and-drop-only path); paste reads `NSPasteboardTypeFileURL`
//! directly and beeps when the URL is missing. So we eagerly download the
//! file bytes to a per-paste temp directory in `/tmp` the moment Windows
//! announces the copy, then publish the temp paths as real file URLs on
//! the pasteboard. Finder's paste then does a normal `cp` from /tmp to
//! the destination.
//!
//! Trade-offs vs. the promise approach:
//! - Network + disk happen eagerly even if the user never pastes. Cost is
//!   bounded by the cap in `clipboard.rs::MAX_INCOMING_PAYLOAD` analog
//!   (we don't enforce one yet — Phase 3 should add it).
//! - Finder paste is instantaneous once the temp file exists.
//! - Temp files outlive the paste; we clean them up on the next remote
//!   copy and on process exit. Stale files in `/tmp` are fine until then.
//!
//! Threading: download tasks run on the tokio runtime captured at
//! `on_remote_file_list` time. The `cocoa` helper in this module writes
//! to NSPasteboard from whichever thread the calling task is on —
//! NSPasteboard's API is documented thread-safe.

#![cfg(target_os = "macos")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ironrdp_cliprdr::backend::ClipboardMessage;
use ironrdp_cliprdr::pdu::{FileContentsFlags, FileContentsRequest, FileContentsResponse};
use ironrdp_server::ServerEvent;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSArray, NSString, NSURL};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

/// Per-RANGE request size for the eager path. 1 MiB matches what mstsc
/// itself asks for when fetching files from us in the Mac→Windows
/// direction. Larger chunks (we tried 4 MiB) appeared to flood the SVC
/// channel and starve the display/audio path — the connection felt
/// unresponsive while a big download ran.
pub const EAGER_CHUNK_SIZE: u32 = 1024 * 1024;

/// Per-RANGE request size for the lazy path. 128 KiB combined with
/// `LAZY_PARALLEL_CHUNKS = 1` (serial fetch) keeps peak inbound
/// in-flight at 128 KiB. We tried bumping back to 256 KiB / 2 (peak
/// 512 KiB) after the `dispatch_audio` carve-out — paste was faster
/// (~73 s vs ~89 s for 500 MB) but TCP send-buffer pressure at that
/// in-flight level introduced a ~10 s audio/video stall near the end
/// of large pastes. The carve-out fixed the per-connection `Mutex<Self>`
/// contention, but at higher inbound bandwidth the bottleneck moved
/// down to the shared `SharedWriter` / kernel TCP send buffer itself.
/// Throughput tradeoff (~16 s slower for a 500 MB paste) is small
/// compared to the audio quality gain. If you want to revisit, see
/// option D in the audio-sync notes — splitting display writes from
/// audio at the SharedWriter level, or kernel send-buffer tuning.
pub const LAZY_CHUNK_SIZE: u32 = 128 * 1024;

/// Number of in-flight `FileContentsRequest` PDUs for the eager flow.
/// 8 × `EAGER_CHUNK_SIZE` of pending response data is enough to keep the
/// cliprdr round-trip pipelined on a LAN without head-of-line-blocking
/// other static virtual channels.
pub const EAGER_PARALLEL_CHUNKS: usize = 8;

/// Number of in-flight `FileContentsRequest` PDUs for the lazy flow.
/// Serial (1) — the lazy path runs *while the user is interacting*
/// (paste-time). Combined with `LAZY_CHUNK_SIZE = 128 KiB`, peak
/// inbound in-flight is 128 KiB. The `dispatch_audio` carve-out in
/// ironrdp-server fixed the per-connection `Mutex<Self>`
/// contention; at 2-in-flight 256 KiB we found TCP send-buffer
/// pressure introduces audio/video stalls. Serial fetch keeps inbound
/// pressure low enough that the shared writer / kernel buffer isn't
/// the bottleneck.
pub const LAZY_PARALLEL_CHUNKS: usize = 1;

/// Shared event sender used by both the cliprdr backend (for ack PDUs) and
/// any eager-download task.
pub type EventSender = Arc<Mutex<Option<mpsc::UnboundedSender<ServerEvent>>>>;

/// Tracks the NSPasteboard `changeCount` value we ourselves set after
/// publishing remote files. The change-count poller in `clipboard.rs`
/// reads this and skips if the current changeCount matches — otherwise
/// the poller would see "new files on Mac pasteboard!" and round-trip
/// them back to Windows as a fresh Mac→Windows copy.
pub type SelfChangeCount = Arc<AtomicI64>;

/// Routes `FileContentsResponse` PDUs back to whichever download task is
/// awaiting them, keyed by `stream_id`. One instance lives on
/// `MacCliprdr` (the factory) and is cloned into the backend (which calls
/// `deliver` on each response) and into each spawned download task
/// (which calls `register` to allocate stream-ids).
#[derive(Clone, Debug, Default)]
pub struct DownloadRouter {
    pending: Arc<Mutex<HashMap<u32, oneshot::Sender<FileContentsResponse<'static>>>>>,
    next_stream_id: Arc<AtomicU32>,
}

impl DownloadRouter {
    /// Allocate a fresh stream-id and register the matching oneshot
    /// receiver. The id starts at 1 (mstsc treats 0 as "no stream") and
    /// skips zero on wrap-around.
    pub fn register(&self) -> (u32, oneshot::Receiver<FileContentsResponse<'static>>) {
        let mut sid = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
        if sid == 0 {
            sid = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
        }
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(sid, tx);
        (sid, rx)
    }

    /// Backend's `on_file_contents_response` calls this; routes the
    /// response to whichever task is awaiting this `stream_id`. Dropped
    /// silently if no one's waiting (e.g. paste was cancelled).
    pub fn deliver(&self, response: FileContentsResponse<'static>) {
        let stream_id = response.stream_id();
        if let Some(tx) = self.pending.lock().unwrap().remove(&stream_id) {
            let _ = tx.send(response);
        } else {
            debug!(stream_id, "no awaiter for FileContentsResponse; dropping");
        }
    }
}

/// One entry in a remote-copy batch — file OR directory. Directories
/// don't have an `index` worth fetching but DO have a path we need to
/// `mkdir -p` before any descendant file lands.
#[derive(Clone, Debug)]
pub struct RemoteEntry {
    pub index: i32,
    pub name: String,
    pub size: Option<u64>,
    pub is_dir: bool,
    /// MS-RDPECLIP relative directory path (using `\` as the separator),
    /// e.g. `MyFolder\sub`. `None` for top-level entries.
    pub relative_path: Option<String>,
    /// The lock (clipDataId) taken on the client's file list, sent with every
    /// FileContentsRequest so the client answers from that list even after a
    /// new copy there. Without it a copy on the client during a paste made
    /// the requests name the new clipboard and the paste failed.
    pub clip_data_id: Option<u32>,
}

/// A file of the client's file list: its index, and the lock on the list
/// (see [`RemoteEntry::clip_data_id`]).
#[derive(Clone, Copy, Debug)]
pub struct RemoteFile {
    pub index: i32,
    pub clip_data_id: Option<u32>,
}

impl RemoteEntry {
    pub fn file(&self) -> RemoteFile {
        RemoteFile {
            index: self.index,
            clip_data_id: self.clip_data_id,
        }
    }
}

/// Spawned by `on_remote_file_list`: downloads every entry in `entries`
/// into a fresh temp directory (recreating the directory structure from
/// the `relative_path` fields), then publishes the **top-level** paths
/// (entries where `relative_path` is `None`) to NSPasteboard so Finder
/// pastes the folder tree rather than 1000 leaf URLs.
pub fn spawn_remote_paste(
    entries: Vec<RemoteEntry>,
    router: DownloadRouter,
    sender: EventSender,
    current_temp_dir: Arc<Mutex<Option<PathBuf>>>,
    self_change_count: SelfChangeCount,
    rt_handle: tokio::runtime::Handle,
) {
    if entries.is_empty() {
        return;
    }
    rt_handle.spawn(async move {
        // Wipe any previous temp dir before starting the new download so
        // /tmp doesn't accumulate stale paste data across copies.
        if let Some(old) = current_temp_dir.lock().unwrap().take() {
            let _ = std::fs::remove_dir_all(&old);
        }
        let dir = match make_temp_dir() {
            Ok(d) => d,
            Err(e) => {
                warn!("failed to create paste temp dir: {e}");
                return;
            }
        };
        *current_temp_dir.lock().unwrap() = Some(dir.clone());

        // Compute every entry's full destination path up front. Path-
        // safety check rejects anything that escapes the temp root via
        // `..` or absolute components — a malicious remote could otherwise
        // craft a relative_path that writes outside the temp dir.
        let mut top_level: Vec<PathBuf> = Vec::new();
        let mut planned: Vec<(RemoteEntry, PathBuf)> = Vec::with_capacity(entries.len());
        for e in entries {
            let dst = match resolve_dest(&dir, &e) {
                Some(p) => p,
                None => {
                    warn!(name = %e.name, "rejecting entry with unsafe relative_path");
                    return;
                }
            };
            if e.relative_path.is_none() {
                top_level.push(dst.clone());
            }
            planned.push((e, dst));
        }

        // Create directories first so file fetches don't race the
        // mkdir. Sort directories shortest-path-first so parent dirs
        // exist before children.
        let mut dirs: Vec<&PathBuf> = planned
            .iter()
            .filter(|(e, _)| e.is_dir)
            .map(|(_, p)| p)
            .collect();
        dirs.sort_by_key(|p| p.components().count());
        for d in dirs {
            if let Err(err) = std::fs::create_dir_all(d) {
                warn!(?d, "create_dir_all failed: {err}");
                return;
            }
        }

        // Now fetch files. Sequential per-file (each file uses parallel
        // chunks internally), one failure aborts.
        for (e, dst) in &planned {
            if e.is_dir {
                continue;
            }
            // Some clients only put descendant files in the descriptor
            // list, not their parent directories. Ensure the dst's
            // parent exists in that case.
            if let Some(parent) = dst.parent() {
                if let Err(err) = std::fs::create_dir_all(parent) {
                    warn!(?parent, "create_dir_all for file parent failed: {err}");
                    return;
                }
            }
            match fetch_one_file(
                e.file(),
                e.size,
                dst,
                &router,
                &sender,
                EAGER_PARALLEL_CHUNKS,
                EAGER_CHUNK_SIZE,
            )
            .await
            {
                Ok(()) => {
                    debug!(name = %e.name, dest = ?dst, "downloaded remote file");
                }
                Err(err) => {
                    warn!(name = %e.name, "download failed: {err}");
                    return;
                }
            }
        }

        publish_to_pasteboard(&top_level, &self_change_count);
        info!(
            files = planned.iter().filter(|(e, _)| !e.is_dir).count(),
            roots = top_level.len(),
            "published remote paste to NSPasteboard"
        );
        ready_signal();
    });
}

/// Compute the on-disk destination for a remote entry, joining its
/// `relative_path` components under `root` while rejecting any
/// path-traversal attempts. Returns `None` on unsafe input so the caller
/// can abort the whole paste.
///
/// Shared with `file_promise_lazy` so both paths apply the same
/// `..`/forward-slash rejection rules — a malicious remote could
/// otherwise craft a `relative_path` that writes outside the temp dir.
pub fn resolve_dest(root: &Path, entry: &RemoteEntry) -> Option<PathBuf> {
    let mut p = root.to_path_buf();
    if let Some(rp) = &entry.relative_path {
        for component in rp.split('\\') {
            if component.is_empty() {
                continue;
            }
            if component == "." || component == ".." || component.contains('/') {
                return None;
            }
            p.push(component);
        }
    }
    if entry.name == "." || entry.name == ".." || entry.name.contains('/') {
        return None;
    }
    p.push(&entry.name);
    Some(p)
}

/// Audible "paste is ready" cue plus an opportunistic auto-Cmd-V if the
/// user is still in Finder.
///
/// We tried `osascript ... display notification` first but macOS attributes
/// the banner to the parent process (macrdp, unsigned, no notification
/// grant) and silently suppresses it. `afplay` doesn't go through the
/// notification permission system at all — it's just audio playback —
/// so the chime always plays. The Glass sound is short and unobtrusive.
///
/// The auto-paste piggy-backs on the same trigger because the typical
/// flow is "user copied in Windows, switched to Finder, hit Cmd-V, got
/// beep, is still staring at Finder." If Finder is the frontmost app
/// when our download finishes, fire `Cmd-V` via System Events so the
/// paste completes without the user having to do anything. If they've
/// switched focus to another app, the chime alone is the cue to switch
/// back and paste manually — we deliberately don't activate or steal
/// focus to avoid pasting into the wrong text field.
fn ready_signal() {
    play_glass();
    auto_paste_if_finder_front();
}

fn play_glass() {
    if let Err(e) = std::process::Command::new("/usr/bin/afplay")
        .arg("/System/Library/Sounds/Glass.aiff")
        .spawn()
    {
        debug!("afplay spawn failed: {e}");
    }
}

fn auto_paste_if_finder_front() {
    // AppleScript: only fire Cmd-V if Finder is the currently frontmost
    // process. System Events handles the keystroke; the user only needs
    // to have granted Accessibility access to System Events once.
    let script = r#"
        tell application "System Events"
            set frontApp to name of first application process whose frontmost is true
            if frontApp is "Finder" then
                keystroke "v" using command down
            end if
        end tell
    "#;
    let output = match std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            debug!("osascript spawn failed for auto-paste: {e}");
            return;
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        debug!(
            status = ?output.status,
            stderr = %stderr.trim(),
            "auto-paste osascript exited non-zero (typically: no Accessibility \
             grant for System Events, or Finder not running)"
        );
    } else {
        debug!("auto-paste check completed");
    }
}

fn make_temp_dir() -> std::io::Result<PathBuf> {
    // Pid + nanos is unique enough for a single-process tool; we don't
    // need /dev/urandom for collision avoidance.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("macrdp-paste-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Reap eager-paste temp dirs (`$TMPDIR/macrdp-paste-<pid>-<nanos>`) left by a
/// PRIOR macrdp process that died uncleanly (SIGKILL/panic skip the backend's
/// Drop + the signal handler's cleanup). Dead-pid-gated, never our own, so it's
/// safe with another instance live. Best-effort; called once at startup.
pub fn reap_stale() {
    crate::reaper::for_each_stale(
        &std::env::temp_dir(),
        "macrdp-paste-",
        false,
        std::process::id() as i32,
        &crate::reaper::process_is_alive,
        &mut |dir| {
            let _ = std::fs::remove_dir_all(dir);
            debug!(stale_dir = ?dir, "eager paste: reaped temp dir from a dead prior macrdp process");
        },
    );
}

fn publish_to_pasteboard(paths: &[PathBuf], self_change_count: &SelfChangeCount) {
    if paths.is_empty() {
        return;
    }
    let urls: Vec<Retained<NSURL>> = paths
        .iter()
        .filter_map(|p| {
            let s = p.to_str()?;
            let ns = NSString::from_str(s);
            unsafe { NSURL::fileURLWithPath(&ns) }.into()
        })
        .collect();
    if urls.is_empty() {
        return;
    }
    // NSPasteboard.writeObjects takes NSArray<NSPasteboardWriting>; NSURL
    // conforms to NSPasteboardWriting (under the `NSPasteboard` feature
    // we already enable).
    let writers: Vec<Retained<ProtocolObject<dyn objc2_app_kit::NSPasteboardWriting>>> = urls
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    let array = NSArray::from_vec(writers);
    // Serialize against the advertise poller + every other pasteboard toucher
    // (NSPasteboard is not thread-safe). The changeCount read stays inside the
    // guard so no other writer can bump it between our write and the capture.
    let _pb_guard = crate::clipboard::pasteboard_guard();
    let new_change_count = unsafe {
        let pb = crate::clipboard::pasteboard();
        crate::clipboard::begin_local_write(&pb);
        pb.writeObjects(&array);
        pb.changeCount() as i64
    };
    // Tell the Mac-side poller "we just wrote these; ignore the next
    // changeCount tick."
    self_change_count.store(new_change_count, Ordering::Relaxed);
}

/// Download a single file as a fan-out of RANGE chunks. Up to
/// `max_parallel_chunks` requests are in flight at once; each completes
/// independently and writes its slice into the pre-allocated destination
/// at the matching offset. Returns `Ok(())` once every chunk has been
/// written.
///
/// Each chunk task opens its own `File` handle and `seek`s to its
/// position before writing. On Unix that's race-free: each open fd has
/// its own offset, and `pwrite`-like behavior via `seek+write` works as
/// long as no two tasks write the same byte range (which by construction
/// they don't — chunks are disjoint by `position`).
/// Download a single remote file's bytes into `dst`, parallelized as a
/// fan-out of RANGE requests. The destination is pre-allocated to the
/// final size so concurrent chunk writers don't race on extending it,
/// and all chunks share a single `Arc<File>` and write via `pwrite`
/// (`FileExt::write_at`) — race-free because the offset is per-call,
/// not per-fd, and it avoids the open+seek+close-per-chunk syscall
/// overhead of the earlier seek+write_all design.
///
/// Used by the eager paste flow (sequential per file, parallel chunks
/// internally) and by `file_promise_lazy::LazyPresenter` (one call per
/// file on the read-coordination block).
pub async fn fetch_one_file(
    file_ref: RemoteFile,
    size_hint: Option<u64>,
    dst: &Path,
    router: &DownloadRouter,
    sender: &EventSender,
    max_parallel_chunks: usize,
    chunk_size: u32,
) -> Result<(), String> {
    let total = match size_hint {
        Some(s) => s,
        None => fetch_size(file_ref, router, sender).await?,
    };
    // The size is the client's claim. Refuse one that can't fit before
    // `set_len` makes a sparse file of that size.
    if let Some(free) = free_bytes(dst.parent().unwrap_or(dst)) {
        if total > free {
            return Err(format!(
                "{dst:?}: the client says the file is {total} bytes, more than the {free} bytes free"
            ));
        }
    }

    // Open + pre-allocate the file to its final size once, then share
    // the handle across all chunk tasks. `set_len` writes a sparse hole
    // on APFS; the actual blocks materialize as chunks land.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dst)
        .map_err(|e| format!("create {dst:?}: {e}"))?;
    file.set_len(total)
        .map_err(|e| format!("set_len {dst:?}: {e}"))?;
    // Mark it as downloaded, so Gatekeeper checks a pasted app or script before
    // it runs, as for AirDrop or a browser download. Finder carries the
    // attribute along when it copies the file to where it was pasted.
    if let Err(e) = quarantine(dst) {
        tracing::warn!(path = ?dst, error = %e, "could not mark a pasted file as downloaded");
    }
    let file = Arc::new(file);

    if total == 0 {
        return Ok(());
    }

    // Chunks are generated as the window drains, so memory follows the
    // window, not the size the client claims.
    let mut plan = chunk_ranges(total, chunk_size);

    let mut set: tokio::task::JoinSet<Result<(), String>> = tokio::task::JoinSet::new();

    // Prime the in-flight window.
    while set.len() < max_parallel_chunks {
        let Some((p, sz)) = plan.next() else { break };
        set.spawn(chunk_task(
            file_ref,
            p,
            sz,
            router.clone(),
            sender.clone(),
            file.clone(),
        ));
    }

    // As each chunk completes, refill the window until the plan is
    // exhausted; collect any error and abort the rest.
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                set.abort_all();
                return Err(e);
            }
            Err(join_err) => {
                set.abort_all();
                return Err(format!("chunk task panicked: {join_err}"));
            }
        }
        if let Some((p, sz)) = plan.next() {
            set.spawn(chunk_task(
                file_ref,
                p,
                sz,
                router.clone(),
                sender.clone(),
                file.clone(),
            ));
        }
    }
    Ok(())
}

/// Set `com.apple.quarantine` on `path`, as macOS does for a download
/// (flags 0081: downloaded, not yet opened).
fn quarantine(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let value = format!("0081;{secs:08x};macrdp;");
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: valid NUL-terminated path and name, and a value of the given length.
    let rc = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The `(position, size)` ranges that cover `total` bytes in chunks of at
/// most `chunk_size`, generated lazily. A `chunk_size` of 0 is treated as 1.
fn chunk_ranges(total: u64, chunk_size: u32) -> impl Iterator<Item = (u64, u32)> {
    let chunk = u64::from(chunk_size.max(1));
    let mut pos = 0u64;
    std::iter::from_fn(move || {
        if pos >= total {
            return None;
        }
        let req = (total - pos).min(chunk);
        let range = (pos, req as u32);
        pos += req;
        Some(range)
    })
}

/// Bytes available to this user on the filesystem holding `dir`, or `None`
/// when it can't be read (the caller then doesn't check).
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain old data, and `path` is a valid C string.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)] // the field types differ across platforms
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

async fn chunk_task(
    file_ref: RemoteFile,
    position: u64,
    requested_size: u32,
    router: DownloadRouter,
    sender: EventSender,
    file: Arc<std::fs::File>,
) -> Result<(), String> {
    fill_range(position, requested_size, &file, |pos, size| {
        let (router, sender) = (router.clone(), sender.clone());
        async move { fetch_range(file_ref, pos, size, &router, &sender).await }
    })
    .await
}

/// Fills `size` bytes of `file` at `position` from `fetch(position, size)`
/// answers. MS-RDPECLIP lets the client answer a RANGE request with fewer
/// bytes than asked, so this asks again for the rest until the range is full:
/// writing one short answer and moving on left the remainder as zeros in the
/// pasted file, with no error. An empty answer (the file is shorter than its
/// size said) fails, and so does an answer longer than asked for, which would
/// otherwise be written over the next range.
async fn fill_range<F, Fut>(
    position: u64,
    size: u32,
    file: &std::fs::File,
    mut fetch: F,
) -> Result<(), String>
where
    F: FnMut(u64, u32) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<u8>, String>>,
{
    use std::os::unix::fs::FileExt;
    let end = position + u64::from(size);
    let mut pos = position;
    while pos < end {
        // Each answer is non-empty and at most what's left, so `pos` advances
        // and stays within the range.
        let want = (end - pos) as u32;
        let bytes = fetch(pos, want).await?;
        if bytes.is_empty() {
            return Err(format!(
                "short read at {pos}; expected {want} more bytes, got 0"
            ));
        }
        if bytes.len() > want as usize {
            return Err(format!(
                "range at {pos}: asked for {want} bytes, got {}",
                bytes.len()
            ));
        }
        // pwrite (write_at) is positional — no shared offset on the fd, so
        // concurrent chunk tasks writing to disjoint byte ranges are safe on
        // the same file. It may write less than asked; loop until done.
        let mut written = 0usize;
        while written < bytes.len() {
            let at = pos + written as u64;
            let n = file
                .write_at(&bytes[written..], at)
                .map_err(|e| format!("write_at @ {at}: {e}"))?;
            if n == 0 {
                return Err(format!("write_at @ {at} returned 0 bytes"));
            }
            written += n;
        }
        pos += bytes.len() as u64;
    }
    Ok(())
}

/// A SIZE request for `file`, naming the lock on its list.
fn size_request(stream_id: u32, file: RemoteFile) -> FileContentsRequest {
    FileContentsRequest {
        stream_id,
        index: file.index,
        flags: FileContentsFlags::SIZE,
        position: 0,
        requested_size: 8,
        data_id: file.clip_data_id,
    }
}

/// A RANGE request for `file`, naming the lock on its list.
fn range_request(
    stream_id: u32,
    file: RemoteFile,
    position: u64,
    requested_size: u32,
) -> FileContentsRequest {
    FileContentsRequest {
        stream_id,
        index: file.index,
        flags: FileContentsFlags::RANGE,
        position,
        requested_size,
        data_id: file.clip_data_id,
    }
}

async fn fetch_size(
    file: RemoteFile,
    router: &DownloadRouter,
    sender: &EventSender,
) -> Result<u64, String> {
    let (stream_id, rx) = router.register();
    push_request(sender, size_request(stream_id, file))?;
    let resp = rx.await.map_err(|_| "size: channel closed".to_string())?;
    if resp.is_error() {
        return Err("size: remote returned CB_RESPONSE_FAIL".into());
    }
    resp.data_as_size().map_err(|e| format!("size decode: {e}"))
}

async fn fetch_range(
    file: RemoteFile,
    position: u64,
    requested_size: u32,
    router: &DownloadRouter,
    sender: &EventSender,
) -> Result<Vec<u8>, String> {
    let (stream_id, rx) = router.register();
    push_request(
        sender,
        range_request(stream_id, file, position, requested_size),
    )?;
    let resp = rx.await.map_err(|_| "range: channel closed".to_string())?;
    if resp.is_error() {
        return Err(format!(
            "range at {position}: remote returned CB_RESPONSE_FAIL"
        ));
    }
    Ok(resp.data().to_vec())
}

fn push_request(sender: &EventSender, req: FileContentsRequest) -> Result<(), String> {
    let guard = sender.lock().unwrap();
    let s = guard
        .as_ref()
        .ok_or_else(|| "event sender unavailable (server shutting down?)".to_string())?;
    s.send(ServerEvent::Clipboard(
        ClipboardMessage::SendFileContentsRequest(req),
    ))
    .map_err(|_| "event channel closed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_file_is_marked_as_downloaded() {
        let path = std::env::temp_dir().join(format!("macrdp-quarantine-{}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        quarantine(&path).unwrap();
        let out = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&path)
            .output()
            .unwrap();
        let value = String::from_utf8_lossy(&out.stdout);
        assert!(
            value.starts_with("0081;") && value.trim_end().ends_with(";macrdp;"),
            "{value:?}"
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn chunk_ranges_cover_the_file_exactly() {
        let ranges: Vec<_> = chunk_ranges(2 * 1024 + 500, 1024).collect();
        assert_eq!(ranges, vec![(0, 1024), (1024, 1024), (2048, 500)]);
        assert_eq!(chunk_ranges(0, 1024).count(), 0);
        assert_eq!(
            chunk_ranges(3, 0).count(),
            3,
            "a zero chunk size is treated as 1"
        );
    }

    #[test]
    fn chunk_ranges_are_generated_lazily() {
        // A client-claimed size near u64::MAX must not be planned up front.
        let first: Vec<_> = chunk_ranges(u64::MAX, LAZY_CHUNK_SIZE).take(2).collect();
        assert_eq!(
            first,
            vec![
                (0, LAZY_CHUNK_SIZE),
                (u64::from(LAZY_CHUNK_SIZE), LAZY_CHUNK_SIZE)
            ]
        );
        // The last range ends exactly at the size, with no overflow.
        let total = (1u64 << 40) + 7;
        let last = chunk_ranges(total, u32::MAX).last();
        assert_eq!(last.map(|(p, s)| p + u64::from(s)), Some(total));
    }

    #[test]
    fn a_claimed_size_beyond_the_free_space_is_refused() {
        let dst = std::env::temp_dir().join(format!("macrdp-huge-{}", std::process::id()));
        let _ = std::fs::remove_file(&dst);
        assert!(free_bytes(&std::env::temp_dir()).is_some_and(|f| f > 0));
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let result = rt.block_on(fetch_one_file(
            RemoteFile {
                index: 0,
                clip_data_id: None,
            },
            Some(1 << 55),
            &dst,
            &DownloadRouter::default(),
            &EventSender::default(),
            EAGER_PARALLEL_CHUNKS,
            EAGER_CHUNK_SIZE,
        ));
        let err = result.expect_err("a 32 PiB file is refused");
        assert!(err.contains("free"), "{err}");
        assert!(!dst.exists(), "nothing is created for a refused file");
    }

    /// A source file and a fake client that answers a RANGE request with at
    /// most `cap` bytes from it.
    fn short_answers(
        source: &[u8],
        cap: usize,
    ) -> impl FnMut(u64, u32) -> std::future::Ready<Result<Vec<u8>, String>> + '_ {
        move |pos, size| {
            let start = pos as usize;
            let end = (start + (size as usize).min(cap)).min(source.len());
            std::future::ready(Ok(source[start..end].to_vec()))
        }
    }

    fn temp_file(name: &str, len: u64) -> (std::path::PathBuf, std::fs::File) {
        let path = std::env::temp_dir().join(format!("macrdp-fill-{name}-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_len(len).unwrap();
        (path, file)
    }

    #[tokio::test]
    async fn a_short_answer_is_completed_not_left_as_zeros() {
        let source: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8 + 1).collect();
        let (path, file) = temp_file("short", source.len() as u64);
        // Two ranges, as the download splits a file; the client caps every
        // answer at 1000 bytes.
        let mut calls = 0;
        let mut fetch = short_answers(&source, 1000);
        let mut counting = |pos, size| {
            calls += 1;
            fetch(pos, size)
        };
        fill_range(0, 6000, &file, &mut counting).await.unwrap();
        fill_range(6000, 4000, &file, &mut counting).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), source, "the file has holes");
        assert_eq!(calls, 10, "one request per 1000-byte answer");
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn an_empty_or_over_long_answer_fails() {
        let (path, file) = temp_file("bad", 100);
        // The file is shorter than its announced size: the second request
        // gets nothing back.
        let source = vec![7u8; 60];
        let err = fill_range(0, 100, &file, short_answers(&source, 1000))
            .await
            .unwrap_err();
        assert!(err.contains("short read at 60"), "{err}");
        // A client answering with more than asked for.
        let err = fill_range(0, 10, &file, |_, _| std::future::ready(Ok(vec![1u8; 20])))
            .await
            .unwrap_err();
        assert!(err.contains("asked for 10 bytes, got 20"), "{err}");
        std::fs::remove_file(&path).ok();
    }

    fn entry(name: &str, rp: Option<&str>) -> RemoteEntry {
        RemoteEntry {
            index: 0,
            name: name.to_owned(),
            size: None,
            is_dir: false,
            relative_path: rp.map(|s| s.to_owned()),
            clip_data_id: None,
        }
    }

    /// Every request names the locked list, so the client answers from it
    /// even after a new copy there (the 1.0 paste gate).
    #[test]
    fn requests_name_the_locked_file_list() {
        let locked = RemoteFile {
            index: 2,
            clip_data_id: Some(7),
        };
        assert_eq!(size_request(1, locked).data_id, Some(7));
        let r = range_request(1, locked, 4096, 512);
        assert_eq!(
            (r.data_id, r.index, r.position, r.requested_size),
            (Some(7), 2, 4096, 512)
        );
        assert_eq!(r.flags, FileContentsFlags::RANGE);
        // No lock (the client can't lock): no clipDataId, as before.
        let unlocked = RemoteFile {
            index: 2,
            clip_data_id: None,
        };
        assert_eq!(range_request(1, unlocked, 0, 1).data_id, None);
    }

    #[test]
    fn resolve_dest_top_level_file() {
        let root = std::path::Path::new("/tmp/root");
        assert_eq!(
            resolve_dest(root, &entry("a.txt", None)).unwrap(),
            std::path::PathBuf::from("/tmp/root/a.txt")
        );
    }

    #[test]
    fn resolve_dest_joins_backslash_relative_path() {
        let root = std::path::Path::new("/tmp/root");
        assert_eq!(
            resolve_dest(root, &entry("foo.txt", Some("MyFolder\\sub"))).unwrap(),
            std::path::PathBuf::from("/tmp/root/MyFolder/sub/foo.txt")
        );
    }

    #[test]
    fn resolve_dest_rejects_dot_dot_in_relative_path() {
        let root = std::path::Path::new("/tmp/root");
        assert!(resolve_dest(root, &entry("p.txt", Some("..\\evil"))).is_none());
    }

    #[test]
    fn resolve_dest_rejects_dot_dot_in_name() {
        let root = std::path::Path::new("/tmp/root");
        assert!(resolve_dest(root, &entry("..", Some("MyFolder"))).is_none());
    }

    #[test]
    fn resolve_dest_rejects_forward_slash_in_component() {
        // A remote whose relative_path contains a literal `/` is trying
        // to smuggle an extra path component past our `\`-split. Reject.
        let root = std::path::Path::new("/tmp/root");
        assert!(resolve_dest(root, &entry("p.txt", Some("MyFolder/sub"))).is_none());
    }

    #[test]
    fn resolve_dest_handles_empty_relative_path() {
        let root = std::path::Path::new("/tmp/root");
        // Some clients send "" for top-level entries instead of None.
        assert_eq!(
            resolve_dest(root, &entry("a.txt", Some(""))).unwrap(),
            std::path::PathBuf::from("/tmp/root/a.txt")
        );
    }
}
