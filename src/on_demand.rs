//! The decisions behind opening a client's device (microphone, camera) only
//! while a Mac app uses it: when to open its channel, when to close it, when to
//! say the client never answered. Pure and unit-tested; `audin::on_demand` and
//! `camera::on_demand` carry them out.

use std::time::{Duration, Instant};

/// How long no app may use the device before the client's device is closed.
/// Long enough that an app stopping and starting again (a call's mute button
/// that stops input, a dictation pause, switching camera apps) doesn't close
/// and reopen it.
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

/// How often the device's use is checked.
pub const POLL: Duration = Duration::from_millis(250);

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

    /// Whether a session is being served.
    pub fn is_live(&self) -> bool {
        self.live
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

    /// The client answered on channel `id`: its device is open.
    pub fn answered(&mut self, id: u32) {
        if self.channel == Some(id) {
            self.answered = true;
        }
    }

    /// The client answered on the current channel, whichever it is (a device
    /// whose sink doesn't know its channel id).
    pub fn answered_current(&mut self) {
        if self.channel.is_some() {
            self.answered = true;
        }
    }

    /// One look at the device: `in_use` is whether some app uses it (`None`
    /// when that can't be told, which changes nothing).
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
