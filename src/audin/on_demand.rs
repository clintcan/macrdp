//! On-demand microphone (`--mic-on-demand`, #453): the client's microphone is
//! opened only while a Mac app records from "macrdp Microphone".
//!
//! Without it the `AUDIO_INPUT` channel opens when the session connects and the
//! client streams its microphone for the whole session, so its "microphone in
//! use" indicator stays on and the audio costs uplink bandwidth while nobody
//! records. A Windows host instead opens `AUDIO_INPUT` when an app starts
//! recording and closes it when the app stops. MS-RDPEAI has no "close" message
//! of its own: stopping the microphone means closing the dynamic channel.
//!
//! How it works:
//! - When an authenticated session starts (`on_connection_info`), the feed of
//!   the virtual mic is created at once, so the device is listed (and silent)
//!   for the whole session, including with the plug-in's "show only during a
//!   session" setting. It goes when the session ends.
//! - A thread asks Core Audio four times a second whether any process is
//!   recording from the device (`kAudioDevicePropertyDeviceIsRunningSomewhere`
//!   on the plug-in's device). When one starts, it asks the server to create
//!   `AUDIO_INPUT` (upstream's `ServerEvent::CreateDynamicChannel`), with an
//!   `AudinServer` that feeds the session's feed; the usual handshake then opens
//!   the client's microphone.
//! - When nothing has recorded for [`IDLE_GRACE`], it closes the channel
//!   (`ServerEvent::CloseDynamicChannel`), which stops the client's microphone.
//!
//! The cost: speech in the first moment of a recording can be cut while the
//! client opens its microphone (the handshake takes a few round trips).
//!
//! The decisions are in [`Plan`], which is pure and unit-tested; this file's
//! other parts only carry them out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ironrdp_rdpsnd::pdu::AudioFormat;
use ironrdp_server::{
    AudinSampleSink, AudinServer, ConnectionHandler, ConnectionInfo, PostConnectionAction,
    ServerError, ServerEvent,
};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

/// How long no app may record before the client's microphone is closed. Long
/// enough that an app stopping and starting again (a call's mute button that
/// stops input, a dictation pause) doesn't close and reopen it.
pub const IDLE_GRACE: Duration = Duration::from_secs(5);

/// A request the server dropped without creating the channel (the client's
/// dynamic-channel layer wasn't ready yet, as when an app already records at
/// connect) is sent again after this long while an app still records. A
/// channel that was created but not opened by the client is not retried.
pub const RETRY_AFTER: Duration = Duration::from_secs(2);

/// A channel that has carried no format this long after it was asked for: the
/// client didn't open its microphone (mic redirection off in the client, or the
/// client refused the channel). Logged once.
pub const NO_ANSWER_AFTER: Duration = Duration::from_secs(5);

/// How often Core Audio is asked.
const POLL: Duration = Duration::from_millis(250);

/// What the controller should do after a [`Plan::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Ask the server to create `AUDIO_INPUT`.
    Open,
    /// Close the channel with this id.
    Close(u32),
    /// The client hasn't opened its microphone; say so once.
    NoAnswer,
}

/// The per-session decisions, from the device's use and the clock.
#[derive(Debug, Default)]
pub struct Plan {
    live: bool,
    /// The channel the client was asked to open, once the server created it.
    channel: Option<u32>,
    /// Whether that channel has carried a format (the client opened its mic).
    answered: bool,
    /// When `AUDIO_INPUT` was last asked for.
    requested_at: Option<Instant>,
    /// Since when no app has recorded, while a channel is open.
    idle_since: Option<Instant>,
    warned: bool,
}

impl Plan {
    /// A session started: nothing is open yet.
    pub fn start(&mut self) {
        *self = Plan {
            live: true,
            ..Plan::default()
        };
    }

    /// The session ended; its channels went with it.
    pub fn end(&mut self) {
        *self = Plan::default();
    }

    /// The server created the channel the controller asked for. Returns a
    /// channel to close if one was already open (two requests both answered).
    pub fn channel_created(&mut self, id: u32) -> Option<u32> {
        let previous = self.channel.replace(id).filter(|&old| old != id);
        self.answered = false;
        self.warned = false;
        previous
    }

    /// The client sent its formats on channel `id`: its microphone is open.
    pub fn answered(&mut self, id: u32) {
        if self.channel == Some(id) {
            self.answered = true;
        }
    }

    /// One look at the device: `in_use` is whether some app records from it
    /// (`None` when Core Audio couldn't say, which changes nothing).
    pub fn step(&mut self, in_use: Option<bool>, now: Instant) -> Action {
        if !self.live {
            return Action::Nothing;
        }
        let Some(in_use) = in_use else {
            return Action::Nothing;
        };
        if in_use {
            self.idle_since = None;
            if self.channel.is_none() {
                let due = self
                    .requested_at
                    .is_none_or(|at| now.duration_since(at) >= RETRY_AFTER);
                if due {
                    self.requested_at = Some(now);
                    return Action::Open;
                }
                return Action::Nothing;
            }
            let silent_too_long = self
                .requested_at
                .is_some_and(|at| now.duration_since(at) >= NO_ANSWER_AFTER);
            if !self.answered && !self.warned && silent_too_long {
                self.warned = true;
                return Action::NoAnswer;
            }
            return Action::Nothing;
        }
        let Some(id) = self.channel else {
            // Nothing open; a request still on its way is closed once it lands
            // (the channel then sits idle), and the next recording asks again
            // straight away.
            self.requested_at = None;
            self.idle_since = None;
            return Action::Nothing;
        };
        let since = *self.idle_since.get_or_insert(now);
        if now.duration_since(since) < IDLE_GRACE {
            return Action::Nothing;
        }
        self.channel = None;
        self.answered = false;
        self.requested_at = None;
        self.idle_since = None;
        Action::Close(id)
    }
}

/// State shared by the hook, the thread and the channels' sinks.
struct Shared {
    plan: Mutex<Plan>,
    /// The session's feed of the virtual mic.
    feed: Mutex<Option<Box<dyn AudinSampleSink>>>,
    /// Bumped at every session start and end, so a close queued for one
    /// session is dropped if it reaches another (channel ids are reused).
    generation: AtomicU64,
    sender: OnceLock<UnboundedSender<ServerEvent>>,
    /// Makes a session's feed (the virtual mic's, or a test's).
    make_feed: Box<dyn Fn() -> Option<Box<dyn AudinSampleSink>> + Send + Sync>,
}

/// Answers "does some app record from the device?" (Core Audio, or a test's).
pub(crate) type InUse = Box<dyn Fn() -> Option<bool> + Send>;

/// The on-demand controller. Make one, add [`MicOnDemand::hook`] to the
/// server's connection hooks, and [`MicOnDemand::start`] it once the server
/// (and its event sender) exists.
#[derive(Clone)]
pub struct MicOnDemand(Arc<Shared>);

impl MicOnDemand {
    pub fn new() -> Self {
        Self::with_feed(Box::new(|| super::build_sink(true)))
    }

    pub(crate) fn with_feed(
        make_feed: Box<dyn Fn() -> Option<Box<dyn AudinSampleSink>> + Send + Sync>,
    ) -> Self {
        Self(Arc::new(Shared {
            plan: Mutex::new(Plan::default()),
            feed: Mutex::new(None),
            generation: AtomicU64::new(0),
            sender: OnceLock::new(),
            make_feed,
        }))
    }

    pub fn hook(&self) -> MicOnDemandHook {
        MicOnDemandHook(self.clone())
    }

    /// Start watching the device.
    pub fn start(&self, sender: UnboundedSender<ServerEvent>) {
        self.start_with(sender, Box::new(device_in_use));
    }

    pub(crate) fn start_with(&self, sender: UnboundedSender<ServerEvent>, in_use: InUse) {
        let _ = self.0.sender.set(sender);
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("macrdp-mic-on-demand".into())
            .spawn(move || this.run(in_use));
        if let Err(error) = spawned {
            warn!(%error, "mic on demand: couldn't start its thread; the client's microphone won't open");
        }
    }

    fn run(&self, device_in_use: InUse) {
        let mut was_in_use = false;
        loop {
            std::thread::sleep(POLL);
            let live = self.0.plan.lock().map(|p| p.live).unwrap_or(false);
            if !live {
                was_in_use = false;
                continue;
            }
            let in_use = device_in_use();
            if let Some(now_in_use) = in_use.filter(|&u| u != was_in_use) {
                was_in_use = now_in_use;
                info!(
                    in_use = now_in_use,
                    "mic on demand: {}",
                    if now_in_use {
                        "an app started recording from macrdp Microphone"
                    } else {
                        "no app records from macrdp Microphone"
                    }
                );
            }
            let action = match self.0.plan.lock() {
                Ok(mut plan) => plan.step(in_use, Instant::now()),
                Err(_) => return,
            };
            match action {
                Action::Nothing => {}
                Action::Open => self.open(),
                Action::Close(id) => {
                    info!(
                        channel_id = id,
                        idle_secs = IDLE_GRACE.as_secs(),
                        "mic on demand: closing the client's microphone"
                    );
                    self.close(id);
                }
                Action::NoAnswer => warn!(
                    "mic on demand: the client hasn't opened its microphone; check that \
                     microphone redirection is on in the client (mstsc: Local Resources -> \
                     Remote audio -> Record from this computer)"
                ),
            }
        }
    }

    fn open(&self) {
        let Some(sender) = self.0.sender.get() else {
            return;
        };
        info!("mic on demand: opening the client's microphone");
        let this = self.clone();
        let build = Box::new(move |channel_id: u32| {
            let stale = this
                .0
                .plan
                .lock()
                .ok()
                .and_then(|mut plan| plan.channel_created(channel_id));
            if let Some(old) = stale {
                this.close(old);
            }
            let sink = FeedSink {
                shared: Arc::clone(&this.0),
                channel_id,
            };
            Box::new(AudinServer::new(Some(Box::new(sink))))
                as Box<dyn ironrdp_dvc::DvcServerProcessor>
        });
        if sender
            .send(ServerEvent::CreateDynamicChannel(build))
            .is_err()
        {
            warn!("mic on demand: the server is gone; can't open the client's microphone");
        }
    }

    fn close(&self, channel_id: u32) {
        let Some(sender) = self.0.sender.get() else {
            return;
        };
        let shared = Arc::clone(&self.0);
        let generation = shared.generation.load(Ordering::Acquire);
        let is_current = Box::new(move || shared.generation.load(Ordering::Acquire) == generation);
        let _ = sender.send(ServerEvent::CloseDynamicChannel {
            channel_id,
            is_current,
        });
    }

    fn session_started(&self) {
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        let feed = (self.0.make_feed)();
        if let Ok(mut slot) = self.0.feed.lock() {
            *slot = feed;
        }
        if let Ok(mut plan) = self.0.plan.lock() {
            plan.start();
        }
        info!("mic on demand: the microphone opens when an app records from macrdp Microphone");
    }

    fn session_ended(&self) {
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut plan) = self.0.plan.lock() {
            plan.end();
        }
        // Dropping the feed wipes and removes it.
        let feed = self.0.feed.lock().ok().and_then(|mut slot| slot.take());
        drop(feed);
    }
}

impl Default for MicOnDemand {
    fn default() -> Self {
        Self::new()
    }
}

/// Starts and ends the session's feed with each served connection:
/// `on_connection_info` comes once per connection, after authentication (not
/// on a reactivation), and a takeover's old connection reports
/// `on_disconnected` before the new one's `on_connection_info`.
pub struct MicOnDemandHook(MicOnDemand);

impl ConnectionHandler for MicOnDemandHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        self.0.session_started();
    }

    fn on_disconnected(
        &mut self,
        _peer: std::net::SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.session_ended();
        PostConnectionAction::Continue
    }
}

/// An `AUDIO_INPUT` channel's sink: passes the audio to the session's feed.
struct FeedSink {
    shared: Arc<Shared>,
    channel_id: u32,
}

impl AudinSampleSink for FeedSink {
    fn on_format(&mut self, format: &AudioFormat) {
        if let Ok(mut plan) = self.shared.plan.lock() {
            plan.answered(self.channel_id);
        }
        if let Some(sink) = self
            .shared
            .feed
            .lock()
            .ok()
            .as_mut()
            .and_then(|f| f.as_mut())
        {
            sink.on_format(format);
        }
    }

    fn on_data(&mut self, data: &[u8]) {
        if let Some(sink) = self
            .shared
            .feed
            .lock()
            .ok()
            .as_mut()
            .and_then(|f| f.as_mut())
        {
            sink.on_data(data);
        }
    }
}

/// The plug-in's device UID (`kDeviceUID` in `audioplugin/macrdp_mic.c`).
#[cfg(target_os = "macos")]
const DEVICE_UID: &str = "macrdpMicrophone_UID";

/// Whether some process records from "macrdp Microphone" right now. `None`
/// when Core Audio can't say (the plug-in isn't installed, say).
#[cfg(target_os = "macos")]
fn device_in_use() -> Option<bool> {
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};
    use std::ffi::c_void;

    #[repr(C)]
    struct AudioObjectPropertyAddress {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(
            object_id: u32,
            address: *const AudioObjectPropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: *mut u32,
            data: *mut c_void,
        ) -> i32;
    }

    const fn fourcc(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }
    let address = |selector| AudioObjectPropertyAddress {
        selector,
        scope: fourcc(b"glob"),
        element: 0,
    };

    // kAudioHardwarePropertyTranslateUIDToDevice: the UID as the qualifier.
    let uid = CFString::from_static_string(DEVICE_UID);
    let uid_ref: CFStringRef = uid.as_concrete_TypeRef();
    let mut device: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the address, qualifier and output are live for the call, `size`
    // is the size of `device`, and the qualifier is a CFStringRef as the
    // property expects; Core Audio writes at most `size` bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            1, // kAudioObjectSystemObject
            &address(fourcc(b"uidd")),
            std::mem::size_of::<CFStringRef>() as u32,
            (&uid_ref as *const CFStringRef).cast(),
            &mut size,
            (&mut device as *mut u32).cast(),
        )
    };
    if status != 0 || device == 0 {
        return None;
    }

    // kAudioDevicePropertyDeviceIsRunningSomewhere.
    let mut running: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: as above, with no qualifier.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address(fourcc(b"gone")),
            0,
            std::ptr::null(),
            &mut size,
            (&mut running as *mut u32).cast(),
        )
    };
    (status == 0 && size as usize == std::mem::size_of::<u32>()).then_some(running != 0)
}

#[cfg(not(target_os = "macos"))]
fn device_in_use() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn nothing_happens_outside_a_session() {
        let mut plan = Plan::default();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Nothing);
    }

    #[test]
    fn recording_opens_and_a_pause_closes_after_the_grace() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(
            plan.step(Some(false), t),
            Action::Nothing,
            "idle at connect: closed"
        );
        assert_eq!(plan.step(Some(true), at(t, 250)), Action::Open);
        assert_eq!(
            plan.step(Some(true), at(t, 500)),
            Action::Nothing,
            "asked once"
        );
        assert_eq!(plan.channel_created(7), None);
        plan.answered(7);
        assert_eq!(plan.step(Some(true), at(t, 9_000)), Action::Nothing);
        // The app stops: the channel stays for the grace, then closes.
        assert_eq!(plan.step(Some(false), at(t, 10_000)), Action::Nothing);
        assert_eq!(plan.step(Some(false), at(t, 14_900)), Action::Nothing);
        assert_eq!(plan.step(Some(false), at(t, 15_000)), Action::Close(7));
        assert_eq!(
            plan.step(Some(false), at(t, 16_000)),
            Action::Nothing,
            "closed once"
        );
        // A new recording opens again at once.
        assert_eq!(plan.step(Some(true), at(t, 20_000)), Action::Open);
    }

    #[test]
    fn a_short_pause_keeps_the_microphone_open() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        plan.channel_created(3);
        plan.answered(3);
        assert_eq!(plan.step(Some(false), at(t, 1_000)), Action::Nothing);
        assert_eq!(plan.step(Some(true), at(t, 4_000)), Action::Nothing);
        // The grace starts again from the next pause.
        assert_eq!(plan.step(Some(false), at(t, 5_000)), Action::Nothing);
        assert_eq!(plan.step(Some(false), at(t, 9_000)), Action::Nothing);
        assert_eq!(plan.step(Some(false), at(t, 10_000)), Action::Close(3));
    }

    #[test]
    fn an_unanswered_request_is_retried_while_recording() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        assert_eq!(plan.step(Some(true), at(t, 1_999)), Action::Nothing);
        assert_eq!(plan.step(Some(true), at(t, 2_000)), Action::Open);
    }

    #[test]
    fn a_client_that_never_opens_its_microphone_is_reported_once() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        plan.channel_created(5);
        // An answer on another channel doesn't count.
        plan.answered(4);
        assert_eq!(plan.step(Some(true), at(t, 4_999)), Action::Nothing);
        assert_eq!(plan.step(Some(true), at(t, 5_000)), Action::NoAnswer);
        assert_eq!(plan.step(Some(true), at(t, 6_000)), Action::Nothing, "once");
        // It still closes when the app stops.
        assert_eq!(plan.step(Some(false), at(t, 7_000)), Action::Nothing);
        assert_eq!(plan.step(Some(false), at(t, 12_000)), Action::Close(5));
    }

    #[test]
    fn a_request_that_lands_after_the_app_stopped_is_closed_after_the_grace() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        assert_eq!(plan.step(Some(false), at(t, 250)), Action::Nothing);
        plan.channel_created(9);
        assert_eq!(plan.step(Some(false), at(t, 500)), Action::Nothing);
        assert_eq!(plan.step(Some(false), at(t, 5_500)), Action::Close(9));
    }

    #[test]
    fn a_new_recording_asks_again_at_once_after_an_unanswered_request() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        assert_eq!(plan.step(Some(false), at(t, 250)), Action::Nothing);
        assert_eq!(
            plan.step(Some(true), at(t, 1_000)),
            Action::Open,
            "not after RETRY_AFTER"
        );
    }

    #[test]
    fn a_channel_that_answered_is_not_reported() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        plan.channel_created(5);
        plan.answered(5);
        assert_eq!(plan.step(Some(true), at(t, 6_000)), Action::Nothing);
    }

    #[test]
    fn a_second_channel_replaces_the_first() {
        let mut plan = Plan::default();
        plan.start();
        assert_eq!(plan.channel_created(2), None);
        assert_eq!(plan.channel_created(6), Some(2));
        assert_eq!(plan.channel_created(6), None);
    }

    #[test]
    fn unknown_device_state_changes_nothing() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        plan.channel_created(1);
        assert_eq!(plan.step(Some(false), at(t, 1_000)), Action::Nothing);
        assert_eq!(
            plan.step(None, at(t, 7_000)),
            Action::Nothing,
            "no close on an unknown state"
        );
        assert_eq!(plan.step(Some(false), at(t, 7_250)), Action::Close(1));
    }

    #[test]
    fn a_session_end_forgets_its_channel() {
        let mut plan = Plan::default();
        plan.start();
        let t = Instant::now();
        assert_eq!(plan.step(Some(true), t), Action::Open);
        plan.channel_created(4);
        plan.end();
        assert_eq!(plan.step(Some(false), at(t, 10_000)), Action::Nothing);
        plan.start();
        assert_eq!(
            plan.step(Some(true), at(t, 10_250)),
            Action::Open,
            "a new session asks again"
        );
    }
}
