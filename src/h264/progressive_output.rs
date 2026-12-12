//! Single-surface EGFX output for clients that explicitly disable AVC.
//! One blocking worker per active surface, one replaceable pending capture.
//! Only a frame handed to DRDYNVC becomes the next comparison baseline.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Result};
use ironrdp_dvc::encode_dvc_messages;
use ironrdp_egfx::pdu::{CapabilitiesV104Flags, CapabilitiesV107Flags, CapabilitySet, PixelFormat};
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
use ironrdp_server::{EgfxServerMessage, GfxServerHandle, ServerEvent};
use ironrdp_svc::ChannelFlags;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};

/// Restrict this path to the modern non-AVC sets. In particular, V8/8.1
/// THINCLIENT requires classic RemoteFX in place of Progressive.
pub(super) fn supported(caps: &CapabilitySet) -> bool {
    match caps {
        CapabilitySet::V10_4 { flags }
        | CapabilitySet::V10_5 { flags }
        | CapabilitySet::V10_6 { flags }
        | CapabilitySet::V10_6Err { flags } => flags.contains(CapabilitiesV104Flags::AVC_DISABLED),
        CapabilitySet::V10_7 { flags } => flags.contains(CapabilitiesV107Flags::AVC_DISABLED),
        _ => false,
    }
}

#[derive(Default)]
struct Frame {
    pixels: Vec<u8>,
    repaint: bool,
}

#[derive(Default)]
struct Encoder {
    surface: Option<u16>,
    previous: Option<Vec<u8>>,
    index: u32,
    next_at: Option<Instant>,
}

/// A late or missing old ACK must not throttle every future frame. On
/// reliable EGFX, decoding a later frame shows progress past earlier ones.
#[derive(Default)]
struct RecentFrames {
    ids: [Option<u32>; 2],
}

impl RecentFrames {
    fn sent(&mut self, id: u32) {
        self.ids = [self.ids[1], Some(id)];
    }

    fn acknowledged(&mut self, id: u32, suspended: bool) {
        for slot in &mut self.ids {
            if suspended || slot.is_some_and(|sent| id.wrapping_sub(sent) < 1 << 31) {
                *slot = None;
            }
        }
    }

    fn full(&self) -> bool {
        self.ids.iter().all(Option::is_some)
    }
}

struct Queue {
    recent: RecentFrames,
    // None while the worker owns the encoder. The idle handoff and the
    // last check for a pending frame happen under the same lock.
    idle: Option<Encoder>,
    pending: Option<Frame>,
}

struct Session {
    queue: Mutex<Queue>,
    cancelled: AtomicBool,
    dims: (u16, u16),
    bitrate: u32,
    handle: GfxServerHandle,
    sender: UnboundedSender<ServerEvent>,
    epoch: Instant,
}

pub(super) struct Output(Arc<Session>);

impl Drop for Output {
    fn drop(&mut self) {
        // Never join under the connection lock. The worker can be waiting
        // for the pipeline mutex held by the on_close/on_ready callback.
        // Serialize cancellation with the final enqueue. IronRDP drains
        // old connection events before the next client starts.
        let _guard = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
        self.0.cancelled.store(true, Ordering::Release);
    }
}

impl Output {
    pub(super) fn new(
        dims: (u16, u16),
        bitrate: u32,
        handle: GfxServerHandle,
        sender: UnboundedSender<ServerEvent>,
    ) -> Self {
        Self(Arc::new(Session {
            queue: Mutex::new(Queue {
                recent: RecentFrames::default(),
                idle: Some(Encoder::default()),
                pending: None,
            }),
            cancelled: AtomicBool::new(false),
            dims,
            bitrate,
            handle,
            sender,
            epoch: Instant::now(),
        }))
    }

    pub(super) fn acknowledged(&self, id: u32, suspended: bool) {
        self.0
            .queue
            .lock()
            .unwrap()
            .recent
            .acknowledged(id, suspended);
    }

    pub(super) fn submit(&self, bgra: &[u8], stride: usize, repaint: bool) -> Result<()> {
        let (w, h) = self.0.dims;
        let row = usize::from(w) * 4;
        let rows = usize::from(h);
        ensure!(
            row > 0 && rows > 0 && stride >= row && bgra.len() / stride >= rows,
            "invalid Progressive capture dimensions"
        );
        let mut queue = self.0.queue.lock().unwrap();
        let frame = queue.pending.get_or_insert_with(Frame::default);
        frame.repaint |= repaint;
        frame.pixels.clear();
        frame.pixels.reserve(row * rows);
        if stride == row {
            frame.pixels.extend_from_slice(&bgra[..row * rows]);
        } else {
            for line in bgra.chunks_exact(stride).take(rows) {
                frame.pixels.extend_from_slice(&line[..row]);
            }
        }
        if let Some(encoder) = queue.idle.take() {
            let session = self.0.clone();
            tokio::task::spawn_blocking(move || session.run(encoder));
        }
        Ok(())
    }
}

// A soft target: give a large redraw time to drain, but don't hold a
// subsequent keystroke for seconds after a large initial frame.
fn spacing(bytes: usize, bitrate: u32) -> Duration {
    Duration::from_secs_f64((bytes as f64 * 8.0 / f64::from(bitrate.max(1))).min(0.2))
}

impl Session {
    fn run(&self, mut encoder: Encoder) {
        while !self.cancelled.load(Ordering::Acquire) && !self.sender.is_closed() {
            {
                let mut queue = self.queue.lock().unwrap();
                if queue.pending.is_none() {
                    queue.idle = Some(encoder);
                    return;
                }
            }
            // Wait BEFORE taking the pending image. Motion during the wait
            // replaces it, and the final update is sent even if SCK goes idle.
            let start = Instant::now();
            loop {
                if self.cancelled.load(Ordering::Acquire) || self.sender.is_closed() {
                    return;
                }
                // New surfaces reset outstanding credit. Never wait for
                // ACKs belonging to a surface destroyed by a rotation.
                let busy = encoder.surface.is_some() && {
                    let server = self.handle.lock().unwrap();
                    // The server tracks each ACK individually. Bound its
                    // outstanding map even when it has no hard credit limit.
                    if server.frames_in_flight() >= 64
                        || (server.should_backpressure()
                            && start.elapsed() >= Duration::from_secs(5))
                    {
                        // A client can abandon an unacknowledged frame on
                        // minimize. Rebuild once with the latest full image.
                        warn!("EGFX Progressive frame credit stalled; resetting the surface");
                        encoder = Encoder::default();
                        false
                    } else {
                        server.should_backpressure()
                            || (server.frames_in_flight() >= 2
                                && start.elapsed() < Duration::from_millis(500)
                                && self.queue.lock().unwrap().recent.full())
                    }
                };
                if !busy && encoder.next_at.is_none_or(|at| at <= Instant::now()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let frame = self.queue.lock().unwrap().pending.take().unwrap();
            if let Err(error) = self.send(&mut encoder, frame) {
                warn!(
                    ?error,
                    "EGFX Progressive update failed; repainting on the next capture"
                );
                encoder.previous = None;
            }
        }
    }

    fn send(&self, encoder: &mut Encoder, frame: Frame) -> Result<()> {
        let (w, h) = self.dims;
        let previous = if frame.repaint {
            None
        } else {
            encoder.previous.as_deref()
        };
        let Some(data) = crate::progressive::encode(w, h, &frame.pixels, previous, encoder.index)?
        else {
            return Ok(());
        };
        let bytes = data.len();
        // No capture, comparison, or wavelet transform under the pipeline
        // lock. A reset cancels the previous worker, even for the same size.
        let mut server = self.handle.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) || !server.is_ready() {
            return Ok(());
        }
        let channel = server
            .channel_id()
            .ok_or_else(|| anyhow!("missing EGFX channel"))?;
        let surface = match encoder.surface {
            Some(id) => id,
            None => {
                server.resize_with_monitors(
                    w,
                    h,
                    vec![Monitor {
                        left: 0,
                        top: 0,
                        right: i32::from(w) - 1,
                        bottom: i32::from(h) - 1,
                        flags: MonitorFlags::PRIMARY,
                    }],
                );
                let id = server
                    .create_surface_with_format(w, h, PixelFormat::XRgb)
                    .ok_or_else(|| anyhow!("creating Progressive surface"))?;
                ensure!(
                    server.map_surface_to_output(id, 0, 0),
                    "mapping Progressive surface"
                );
                encoder.surface = Some(id);
                id
            }
        };
        let timestamp = self.epoch.elapsed().as_millis() as u32;
        let id = server
            .send_remotefx_progressive_frame(surface, u32::from(surface), data, timestamp)
            .ok_or_else(|| anyhow!("queueing Progressive frame"))?;
        let messages =
            encode_dvc_messages(channel, server.drain_output(), ChannelFlags::SHOW_PROTOCOL)
                .map_err(|e| anyhow!("framing Progressive update: {e}"))?;
        let mut queue = self.queue.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        self.sender
            .send(ServerEvent::Egfx(EgfxServerMessage::SendMessages {
                messages,
            }))
            .map_err(|_| anyhow!("EGFX sender closed"))?;
        if encoder.index == 0 {
            queue.recent = RecentFrames::default();
        }
        queue.recent.sent(id);
        drop(queue);
        drop(server);
        debug!(id, bytes, w, h, "EGFX shipped Progressive frame");
        if let Some(s) = crate::stats::global() {
            s.frames_sent.store(u64::from(id), Ordering::Relaxed);
        }
        encoder.next_at = Some(Instant::now() + spacing(bytes, self.bitrate));
        encoder.previous = Some(frame.pixels);
        encoder.index = encoder.index.wrapping_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_old_acks_do_not_throttle_a_restored_desktop() {
        let mut recent = RecentFrames::default();
        recent.sent(u32::MAX - 1);
        recent.sent(u32::MAX);
        assert!(recent.full());
        // After a timeout, send the latest capture. Only that ACK arrives.
        recent.sent(0);
        recent.acknowledged(0, false);
        assert!(!recent.full());
        recent.sent(1);
        assert!(!recent.full());
        recent.sent(2);
        recent.acknowledged(u32::MAX, false);
        assert!(recent.full());
        recent.acknowledged(1, false);
        assert!(!recent.full());
        recent.sent(3);
        assert!(recent.full());
        recent.acknowledged(2, true);
        assert!(!recent.full());
    }

    #[test]
    fn pace_big_updates_but_keep_small_updates_responsive() {
        assert_eq!(spacing(2_000, 2_000_000), Duration::from_millis(8));
        assert_eq!(spacing(1_000_000, 2_000_000), Duration::from_millis(200));
    }
}
