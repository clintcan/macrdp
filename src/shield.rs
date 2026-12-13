//! Shield-window IPC client.
//!
//! Drives the `macrdpshield` helper process, which draws an opaque black window
//! over each physical panel for the headless blanking modes. macrdp spawns the
//! helper with one end of a connected Unix socket pair as its stdin and keeps
//! the other end here ([`set_stream`]). Nothing listens on a port, so no other
//! process, of this user or another, can reach the helper.
//!
//! **This is deliberately NOT modelled on [`crate::switcher_hud`].** The HUD is
//! cosmetic, so it fires and forgets onto a bounded channel and drops commands
//! when the helper is down. A shield is a *privacy* mechanism: a dropped SHOW
//! means the physical panel keeps displaying the desktop while the operator
//! believes it is blanked. So every call here is **synchronous, waits for the
//! helper's reply, and returns the number of displays actually shielded**: a
//! successful write proves only that bytes reached a socket buffer, not that
//! any display was covered (one absent from `NSScreen.screens` is skipped).
//!
//! Any error (a timeout included) drops the stream: a late reply would
//! otherwise be read as the answer to the next request. The helper then sees
//! end-of-file and exits, which removes its shields. Failure is therefore
//! *fail-open*: the panel becomes visible. The alternative, a black screen with
//! no live process to dismiss it, would strand the machine. But be precise: when
//! a `--capture-primary` macrdp is SIGKILLed its gamma reverts *and the session
//! ends with it*. The session watcher detects a closed socket and stops
//! the connection. A crash can still expose a panel before lock.
//!
//! Wire framing mirrors [`crate::switcher_hud`] (opcode `u8` + big-endian):
//!   SHOW(1): [exclude_count:u16] then exclude_count×[display_id:u32]
//!            → reply [status:u8][shielded_count:u16]
//!   HIDE(3): (no payload) → reply [status:u8][shielded_count:u16=0]
//!
//! SHOW carries an **exclude** list (the virtual display), not an include list,
//! so the helper can re-derive "everything else" whenever the screen layout
//! changes — which is what covers a monitor plugged in mid-session. An include
//! list is a snapshot and silently misses those.

use anyhow::{anyhow, Context, Result};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::time::Duration;

const WRITE_TIMEOUT: Duration = Duration::from_millis(250);
/// Bounded so a wedged helper cannot hang the caller (which is a tokio worker).
const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// macrdp's end of the socket pair whose other end is the helper's stdin.
static STREAM: Mutex<Option<UnixStream>> = Mutex::new(None);

/// The display gate serializes sessions. Never reuse a socket after a
/// timeout or let an old helper outlive its session.
#[cfg(target_os = "macos")]
pub struct Session(std::process::Child);

#[cfg(target_os = "macos")]
impl Session {
    pub fn start(id: u32) -> Result<Self> {
        // A lock transition may briefly stall AppKit. Retry once with
        // an entirely new channel before admitting any viewer or input.
        let start = || -> Result<Self> {
            let helper = Self(crate::spawn_shield_helper()?);
            show(&[id])?;
            Ok(helper)
        };
        start().or_else(|error| {
            tracing::warn!(%error,"shield startup failed; retrying with a fresh helper");
            start()
        })
    }
}

#[cfg(target_os = "macos")]
impl Drop for Session {
    fn drop(&mut self) {
        // EOF removes all windows, including after a failed HIDE. Bound
        // shutdown in case the helper is blocked on its AppKit thread.
        drop(STREAM.lock().unwrap_or_else(|e| e.into_inner()).take());
        for _ in 0..20 {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Hand over macrdp's end of the helper's socket pair for this session.
pub fn set_stream(stream: UnixStream) {
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok();
    *STREAM.lock().unwrap_or_else(|e| e.into_inner()) = Some(stream);
}

/// Check for EOF without taking a reply from another thread. The stream
/// mutex spans each exchange, so no response can be outstanding here.
#[cfg(target_os = "macos")]
pub fn connected() -> bool {
    use std::os::fd::AsRawFd;
    let guard = STREAM.lock().unwrap_or_else(|e| e.into_inner());
    let Some(stream) = guard.as_ref() else {
        return false;
    };
    let mut byte = 0u8;
    let result = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            std::ptr::addr_of_mut!(byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    result < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
}

/// Send a frame and wait for the helper's `[status:u8][count:u16]` reply.
/// Returns the number of displays the helper reports it actually shielded.
fn send(frame: &[u8]) -> Result<u16> {
    let mut guard = STREAM.lock().unwrap_or_else(|e| e.into_inner());
    let stream = guard.as_mut().ok_or_else(|| {
        anyhow!(
            "the macrdpshield helper is not connected (it exited, or a previous request failed)"
        )
    })?;
    let result = exchange(stream, frame);
    if result.is_err() {
        // A late reply must never answer the next request: drop the stream.
        *guard = None;
    }
    result
}

fn exchange(stream: &mut (impl Read + Write), frame: &[u8]) -> Result<u16> {
    stream
        .write_all(frame)
        .context("writing to the macrdpshield helper")?;
    stream
        .flush()
        .context("flushing to the macrdpshield helper")?;
    let mut reply = [0u8; 3];
    stream
        .read_exact(&mut reply)
        .context("no reply from the macrdpshield helper — it may be wedged or gone")?;
    if reply[0] != 0 {
        return Err(anyhow!("macrdpshield reported failure status {}", reply[0]));
    }
    Ok(u16::from_be_bytes([reply[1], reply[2]]))
}

/// Encode SHOW. Split out so it can be unit-tested without a live helper.
fn encode_show(exclude_ids: &[u32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(3 + exclude_ids.len() * 4);
    b.push(1);
    let count = u16::try_from(exclude_ids.len()).unwrap_or(u16::MAX);
    b.extend_from_slice(&count.to_be_bytes());
    for id in exclude_ids.iter().take(count as usize) {
        b.extend_from_slice(&id.to_be_bytes());
    }
    b
}

fn encode_hide() -> Vec<u8> {
    vec![3]
}

/// Shield every screen EXCEPT `exclude_ids` (the virtual display the client is
/// watching). Returns the number of displays actually shielded.
///
/// Idempotent — re-sending reconciles rather than stacking — so this doubles as
/// the "re-fit after a display change" call.
///
/// Refuses an empty exclude list: that would tell the helper to shield *every*
/// screen including the virtual display, blacking out the remote session too.
/// Every real caller has a vd id to exclude, so an empty list is a bug.
pub fn show(exclude_ids: &[u32]) -> Result<u16> {
    if exclude_ids.is_empty() {
        return Err(anyhow!(
            "shield show called with an empty exclude list — that would shield \
             the virtual display too and black out the remote session"
        ));
    }
    send(&encode_show(exclude_ids))
}

/// Tear every shield down. Best-effort by contract — the caller is usually a
/// `Drop`, and the helper exiting also removes the shields, so a failure here is
/// logged rather than propagated.
pub fn hide() -> Result<()> {
    send(&encode_hide()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_frame_is_opcode_count_then_ids() {
        assert_eq!(
            encode_show(&[0x0102_0304, 0x0A0B_0C0D]),
            vec![1, 0, 2, 0x01, 0x02, 0x03, 0x04, 0x0A, 0x0B, 0x0C, 0x0D]
        );
    }

    #[test]
    fn show_frame_with_one_display() {
        assert_eq!(encode_show(&[7]), vec![1, 0, 1, 0, 0, 0, 7]);
    }

    #[test]
    fn hide_frame_is_bare_opcode() {
        assert_eq!(encode_hide(), vec![3]);
    }

    #[test]
    fn a_request_reads_the_helpers_reply() {
        let (mut ours, mut helper) = UnixStream::pair().unwrap();
        let h = std::thread::spawn(move || {
            let mut op = [0u8; 7];
            helper.read_exact(&mut op).unwrap();
            assert_eq!(op, [1, 0, 1, 0, 0, 0, 7]);
            helper.write_all(&[0, 0, 2]).unwrap();
        });
        assert_eq!(exchange(&mut ours, &encode_show(&[7])).unwrap(), 2);
        h.join().unwrap();
    }

    #[test]
    fn a_timed_out_hide_does_not_poison_the_next_session() {
        // The helper never answers: the request times out, and the stream is
        // dropped so a late reply can't answer the next request.
        let (ours, helper) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut guard = STREAM.lock().unwrap();
        *guard = Some(ours);
        drop(guard);
        assert!(send(&encode_hide()).is_err());
        assert!(STREAM.lock().unwrap().is_none(), "the stream was dropped");
        assert!(
            send(&encode_hide()).is_err(),
            "and later requests fail fast"
        );
        drop(helper);
        let (next, mut fresh) = UnixStream::pair().unwrap();
        set_stream(next);
        let worker = std::thread::spawn(move || {
            let mut request = [0u8; 7];
            fresh.read_exact(&mut request).unwrap();
            assert_eq!(request.to_vec(), encode_show(&[46]));
            fresh.write_all(&[0, 0, 2]).unwrap();
        });
        assert_eq!(show(&[46]).unwrap(), 2);
        worker.join().unwrap();
        drop(STREAM.lock().unwrap().take());
    }

    #[test]
    fn show_rejects_an_empty_display_list() {
        // Guards against silently "blanking nothing" and reporting success.
        assert!(show(&[]).is_err());
    }
}
