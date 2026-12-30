//! On-demand camera (`--camera-on-demand`): the client's camera is opened only
//! while a Mac app watches "macrdp Camera".
//!
//! Without it each camera's channel opens when the client announces it, and the
//! client streams its camera for the whole session, so its camera light stays
//! on and the video uses uplink bandwidth while nobody watches.
//!
//! How it works:
//! - The camera factory takes each camera the client announces
//!   ([`CameraOnDemand::take`]) instead of letting the server open its channel.
//! - A thread reads, four times a second, how many apps watch the extension's
//!   output (its `mvwr` property, `feed::viewers`). The device's own "running
//!   somewhere" can't say this: macrdp feeding the sink counts as running.
//! - When an app starts watching, every taken camera's channel is opened
//!   ([`CameraDevice::open`]); the device processor's usual handshake then starts
//!   the client's camera. When nothing has watched for `IDLE_GRACE`, the
//!   channels are closed (upstream's `ServerEvent::CloseDynamicChannel`), which
//!   stops the client's cameras.
//!
//! The decisions are the shared [`Plan`] (`crate::on_demand`), as for the
//! microphone. Cost: an app sees the extension's test pattern for about a
//! second while the client starts its camera.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ironrdp_server::{
    CameraDevice, ConnectionHandler, ConnectionInfo, PostConnectionAction, ServerError, ServerEvent,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

use crate::on_demand::{Action, Plan, IDLE_GRACE, POLL};

/// Answers "how many apps watch the camera?" (the extension, or a test's).
pub(crate) type Viewers = Box<dyn Fn() -> Option<u32> + Send>;

struct Shared {
    plan: Mutex<Plan>,
    /// The cameras this session's client announced.
    devices: Mutex<Vec<CameraDevice>>,
    /// Their channels that are open now.
    open: Mutex<Vec<u32>>,
    /// Bumped at every session start and end, so a close queued for one
    /// session is dropped if it reaches another (channel ids are reused).
    generation: AtomicU64,
    sender: OnceLock<UnboundedSender<ServerEvent>>,
}

/// The on-demand controller. The camera factory hands it the cameras
/// ([`take`](Self::take)), [`hook`](Self::hook) goes into the server's
/// connection hooks, and [`start`](Self::start) runs it once the server (and
/// its event sender) exists.
#[derive(Clone)]
pub struct CameraOnDemand(Arc<Shared>);

impl CameraOnDemand {
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            plan: Mutex::new(Plan::default()),
            devices: Mutex::new(Vec::new()),
            open: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
            sender: OnceLock::new(),
        }))
    }

    pub fn hook(&self) -> CameraOnDemandHook {
        CameraOnDemandHook(self.clone())
    }

    /// Start watching the extension.
    pub fn start(&self, sender: UnboundedSender<ServerEvent>) {
        self.start_with(sender, Box::new(super::viewers));
    }

    pub(crate) fn start_with(&self, sender: UnboundedSender<ServerEvent>, viewers: Viewers) {
        let _ = self.0.sender.set(sender);
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("macrdp-camera-on-demand".into())
            .spawn(move || this.run(viewers));
        if let Err(error) = spawned {
            warn!(%error, "camera on demand: couldn't start its thread; the client's camera won't open");
        }
    }

    /// A camera the client announced. Opened at once if the cameras are open
    /// now (an app is watching), else when one starts watching.
    pub fn take(&self, device: CameraDevice) {
        info!(
            device = %device.device_name,
            virtual_channel = %device.channel_name,
            "camera on demand: the camera opens when an app watches macrdp Camera"
        );
        let open_now = self.0.open.lock().map(|o| !o.is_empty()).unwrap_or(false);
        if open_now {
            self.open_device(&device);
        }
        if let Ok(mut devices) = self.0.devices.lock() {
            devices.push(device);
        }
    }

    /// The client removed a camera.
    pub fn removed(&self, channel_name: &str) {
        if let Ok(mut devices) = self.0.devices.lock() {
            devices.retain(|d| d.channel_name != channel_name);
        }
    }

    /// A camera's stream started (its sink got a media type): the client
    /// answered.
    pub fn answered(&self) {
        if let Ok(mut plan) = self.0.plan.lock() {
            plan.answered_current();
        }
    }

    fn run(&self, viewers: Viewers) {
        let mut was_watched = false;
        loop {
            std::thread::sleep(POLL);
            let live = self.0.plan.lock().map(|p| p.is_live()).unwrap_or(false);
            if !live {
                was_watched = false;
                continue;
            }
            let watched = viewers().map(|n| n > 0);
            if let Some(now_watched) = watched.filter(|&w| w != was_watched) {
                was_watched = now_watched;
                info!(
                    watched = now_watched,
                    "camera on demand: {}",
                    if now_watched {
                        "an app started watching macrdp Camera"
                    } else {
                        "no app watches macrdp Camera"
                    }
                );
            }
            let action = match self.0.plan.lock() {
                Ok(mut plan) => plan.step(watched, Instant::now()),
                Err(_) => return,
            };
            match action {
                Action::Nothing => {}
                Action::Open => self.open_all(),
                Action::Close(_) => self.close_all(),
                Action::NoAnswer => warn!(
                    "camera on demand: the client hasn't started its camera; check that camera \
                     redirection is on in the client"
                ),
            }
        }
    }

    fn open_all(&self) {
        let devices = self.0.devices.lock().map(|d| d.clone()).unwrap_or_default();
        if devices.is_empty() {
            return;
        }
        info!(
            cameras = devices.len(),
            "camera on demand: opening the client's camera"
        );
        for device in &devices {
            self.open_device(device);
        }
    }

    fn open_device(&self, device: &CameraDevice) {
        let this = self.clone();
        let created = Box::new(move |channel_id: u32| {
            let first = match this.0.open.lock() {
                Ok(mut open) => {
                    open.push(channel_id);
                    open.len() == 1
                }
                Err(_) => false,
            };
            // The plan follows one channel; the controller closes them all.
            if first {
                if let Ok(mut plan) = this.0.plan.lock() {
                    plan.channel_created(channel_id);
                }
            }
        });
        if !device.open(created) {
            warn!("camera on demand: the server is gone; can't open the client's camera");
        }
    }

    fn close_all(&self) {
        let ids = self
            .0
            .open
            .lock()
            .map(|mut o| std::mem::take(&mut *o))
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        info!(
            cameras = ids.len(),
            idle_secs = IDLE_GRACE.as_secs(),
            "camera on demand: closing the client's camera"
        );
        let Some(sender) = self.0.sender.get() else {
            return;
        };
        let generation = self.0.generation.load(Ordering::Acquire);
        for channel_id in ids {
            let shared = Arc::clone(&self.0);
            let is_current =
                Box::new(move || shared.generation.load(Ordering::Acquire) == generation);
            let _ = sender.send(ServerEvent::CloseDynamicChannel {
                channel_id,
                is_current,
            });
        }
    }

    fn reset(&self, live: bool) {
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut devices) = self.0.devices.lock() {
            devices.clear();
        }
        if let Ok(mut open) = self.0.open.lock() {
            open.clear();
        }
        if let Ok(mut plan) = self.0.plan.lock() {
            if live {
                plan.start();
            } else {
                plan.end();
            }
        }
    }
}

impl Default for CameraOnDemand {
    fn default() -> Self {
        Self::new()
    }
}

/// Starts and ends the session with each served connection (see
/// `audin::on_demand::MicOnDemandHook` for why these two hooks).
pub struct CameraOnDemandHook(CameraOnDemand);

impl ConnectionHandler for CameraOnDemandHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        self.0.reset(true);
    }

    fn on_disconnected(
        &mut self,
        _peer: std::net::SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.reset(false);
        PostConnectionAction::Continue
    }
}
