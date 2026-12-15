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
    // Invalidate an encode already running when capture paused, even if
    // restore raced ahead of its final enqueue.
    generation: u64,
    waiting_for_ack: bool,
}

struct Session {
    queue: Mutex<Queue>,
    cancelled: AtomicBool,
    dims: (u16, u16),
    bitrate: u32,
    handle: GfxServerHandle,
    sender: UnboundedSender<ServerEvent>,
    epoch: Instant,
    runtime: tokio::runtime::Handle,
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
                generation: 0,
                waiting_for_ack: false,
            }),
            cancelled: AtomicBool::new(false),
            dims,
            bitrate,
            handle,
            sender,
            epoch: Instant::now(),
            runtime: tokio::runtime::Handle::current(),
        }))
    }

    pub(super) fn acknowledged(&self, id: u32, suspended: bool) {
        let mut queue = self.0.queue.lock().unwrap();
        queue.recent.acknowledged(id, suspended);
        if queue.waiting_for_ack {
            queue.waiting_for_ack = false;
            self.start_pending(&mut queue);
        }
    }

    pub(super) fn pause(&self) {
        let mut queue = self.0.queue.lock().unwrap();
        queue.generation = queue.generation.wrapping_add(1);
        queue.pending = None;
        // Capture retains the last image and submits a full repaint on resume.
        // Keep the existing surface, its frame sequence and any ACK debt.
    }

    fn start_pending(&self, queue: &mut Queue) {
        if queue.waiting_for_ack || queue.pending.is_none() {
            return;
        }
        if let Some(encoder) = queue.idle.take() {
            let session = self.0.clone();
            self.0.runtime.spawn_blocking(move || session.run(encoder));
        }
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
        self.start_pending(&mut queue);
        Ok(())
    }
}

// A soft target: give a large redraw time to drain, but don't hold a
// subsequent keystroke for seconds after a large initial frame.
fn spacing(bytes: usize, bitrate: u32) -> Duration {
    Duration::from_secs_f64((bytes as f64 * 8.0 / f64::from(bitrate.max(1))).min(0.2))
}

fn credit_exhausted(outstanding: u32, backpressure: bool) -> bool {
    outstanding >= 64 || backpressure
}

impl Session {
    // This guard must outlive the enqueue. Drop and pause take the same lock.
    fn commit_guard(&self, generation: u64) -> Option<std::sync::MutexGuard<'_, Queue>> {
        let queue = self.queue.lock().unwrap();
        (!self.cancelled.load(Ordering::Acquire) && generation == queue.generation).then_some(queue)
    }

    fn run(&self, mut encoder: Encoder) {
        while !self.cancelled.load(Ordering::Acquire) && !self.sender.is_closed() {
            // Take only the newest image after pacing. The pipeline lock
            // precedes the queue lock, as in the ACK callback and send().
            let start = Instant::now();
            let (frame, generation) = loop {
                if self.cancelled.load(Ordering::Acquire) || self.sender.is_closed() {
                    return;
                }
                {
                    let server = self.handle.lock().unwrap();
                    let mut queue = self.queue.lock().unwrap();
                    if queue.pending.is_none() {
                        queue.idle = Some(encoder);
                        return;
                    }
                    let sent = encoder.surface.is_some();
                    let outstanding = server.frames_in_flight();
                    if sent && credit_exhausted(outstanding, server.should_backpressure()) {
                        // Park under both locks so no ACK can be lost between
                        // observing the limit and publishing the idle worker.
                        // Never manufacture credit by deleting a live surface.
                        queue.waiting_for_ack = true;
                        queue.idle = Some(encoder);
                        return;
                    }
                    let wait_for_recent = sent
                        && outstanding >= 2
                        && queue.recent.full()
                        && start.elapsed() < Duration::from_millis(500);
                    if !wait_for_recent && encoder.next_at.is_none_or(|at| at <= Instant::now()) {
                        break (queue.pending.take().unwrap(), queue.generation);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            if let Err(error) = self.send(&mut encoder, frame, generation) {
                warn!(
                    ?error,
                    "EGFX Progressive update failed; repainting on the next capture"
                );
                encoder.previous = None;
            }
        }
    }

    fn send(&self, encoder: &mut Encoder, frame: Frame, generation: u64) -> Result<()> {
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
        // Drop and pause take this same lock. Once we mutate the pipeline,
        // commit the entire batch (including surface setup) before either
        // can invalidate our output. Never check cancellation after drain.
        let Some(mut queue) = self.commit_guard(generation) else {
            return Ok(());
        };
        if !server.is_ready() {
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
    fn credit_is_bounded_even_when_ironrdp_has_no_limit() {
        assert!(!credit_exhausted(63, false));
        assert!(credit_exhausted(64, false));
        assert!(credit_exhausted(1, true));
    }

    #[tokio::test]
    async fn parked_worker_keeps_latest_pixels_and_invalidates_old_commits() {
        let server =
            super::super::GraphicsPipelineServer::new(Box::new(super::super::GfxHandler {
                ctx: Arc::new(Mutex::new(None)),
                mac_client: Arc::default(),
            }));
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let output = Output::new((1, 1), 1_000_000, Arc::new(Mutex::new(server)), sender);
        let session = output.0.clone();
        {
            let mut queue = session.queue.lock().unwrap();
            queue.waiting_for_ack = true;
            queue.idle.as_mut().unwrap().surface = Some(7);
        }
        output.submit(&[1; 4], 4, true).unwrap();
        output.submit(&[2; 4], 4, false).unwrap();
        {
            let guard = session.commit_guard(0).unwrap();
            assert!(session.queue.try_lock().is_err());
            let pending = guard.pending.as_ref().unwrap();
            assert_eq!(pending.pixels, [2; 4]);
            assert!(pending.repaint);
        }
        output.pause();
        assert!(session.commit_guard(0).is_none());
        output.acknowledged(12, false);
        {
            let guard = session.commit_guard(1).unwrap();
            assert!(!guard.waiting_for_ack);
            assert!(guard.pending.is_none());
            assert_eq!(guard.idle.as_ref().unwrap().surface, Some(7));
        }
        drop(output);
        assert!(session.commit_guard(1).is_none());
    }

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
