//! Detects an audio capture stream that has gone stale: ScreenCaptureKit keeps
//! delivering buffers, but every sample is zero while the Mac is in fact playing
//! sound.
//!
//! Seen live: a stream bound while the virtual display is being re-moded or
//! arranged can deliver only zeros for the rest of the session (2026-11-30, and
//! again 2026-12-08 on the first connection after a restart, when the one rebind
//! `capture.rs` asks for came 0.8 s after the re-mode and macOS was still
//! settling the displays). macrdp drops all-zero audio (`SilenceGate`), so the
//! client got no sound at all.
//!
//! Zeros alone prove nothing: a Mac that plays nothing also delivers zeros. So
//! the detector only acts when CoreAudio says some process is playing to the
//! default output device. Then a stream that has delivered only zeros for
//! [`ZERO_WINDOW`] is rebuilt, with a backoff and a cap per connection so a
//! source that plays digital silence can't make it rebuild in a loop.

use std::time::{Duration, Instant};

/// How long a stream may deliver only zeros, while something plays, before it
/// counts as stale.
pub const ZERO_WINDOW: Duration = Duration::from_millis(1500);

/// CoreAudio is asked at most this often while zeros keep coming.
const QUERY_EVERY: Duration = Duration::from_millis(500);

/// Rebuilds per connection, at most, until audible audio arrives again.
pub const MAX_REBUILDS: u32 = 5;

/// Wait after a rebuild before the next one may happen; doubles each time.
const BACKOFF_BASE: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Per-connection state of the detector.
#[derive(Debug, Default)]
pub struct StaleSilence {
    zero_since: Option<Instant>,
    last_query: Option<Instant>,
    rebuilds: u32,
    next_allowed: Option<Instant>,
}

impl StaleSilence {
    /// Rebuilds done since audible audio last arrived.
    pub fn rebuilds(&self) -> u32 {
        self.rebuilds
    }

    /// Feeds one captured buffer. `all_zero`: every sample in it is zero.
    /// `playing` is asked only when the answer matters, and returns whether
    /// some process plays to the default output (`None`: unknown, treated as
    /// not playing). Returns true when the stream should be rebuilt now.
    pub fn observe(
        &mut self,
        now: Instant,
        all_zero: bool,
        playing: impl FnOnce() -> Option<bool>,
    ) -> bool {
        if !all_zero {
            self.zero_since = None;
            self.rebuilds = 0;
            self.next_allowed = None;
            return false;
        }
        let since = *self.zero_since.get_or_insert(now);
        if now.duration_since(since) < ZERO_WINDOW || self.rebuilds >= MAX_REBUILDS {
            return false;
        }
        if self.next_allowed.is_some_and(|t| now < t) {
            return false;
        }
        if self
            .last_query
            .is_some_and(|t| now.duration_since(t) < QUERY_EVERY)
        {
            return false;
        }
        self.last_query = Some(now);
        if playing() != Some(true) {
            return false;
        }
        self.rebuilds += 1;
        self.next_allowed = Some(now + backoff(self.rebuilds));
        self.zero_since = None;
        true
    }
}

fn backoff(rebuilds: u32) -> Duration {
    let factor = 1u32 << rebuilds.saturating_sub(1).min(4);
    (BACKOFF_BASE * factor).min(BACKOFF_MAX)
}

/// Whether some process is playing to the default output device right now
/// (CoreAudio's `kAudioDevicePropertyDeviceIsRunningSomewhere`). `None` when
/// CoreAudio can't say.
#[cfg(target_os = "macos")]
pub fn output_playing() -> Option<bool> {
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
    const SYSTEM_OBJECT: u32 = 1; // kAudioObjectSystemObject
    const SCOPE_GLOBAL: u32 = fourcc(b"glob");
    const ELEMENT_MAIN: u32 = 0;

    fn get_u32(object: u32, selector: u32) -> Option<u32> {
        let address = AudioObjectPropertyAddress {
            selector,
            scope: SCOPE_GLOBAL,
            element: ELEMENT_MAIN,
        };
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: `address` and `value` are live for the call, and `size` is
        // the size of `value`; CoreAudio writes at most `size` bytes.
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                &address,
                0,
                std::ptr::null(),
                &mut size,
                (&mut value as *mut u32).cast(),
            )
        };
        (status == 0 && size as usize == std::mem::size_of::<u32>()).then_some(value)
    }

    let device = get_u32(SYSTEM_OBJECT, fourcc(b"dOut"))?; // kAudioHardwarePropertyDefaultOutputDevice
    if device == 0 {
        return None;
    }
    get_u32(device, fourcc(b"gone")).map(|running| running != 0) // kAudioDevicePropertyDeviceIsRunningSomewhere
}

#[cfg(not(target_os = "macos"))]
pub fn output_playing() -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Feeds zero buffers every 20 ms from `start` for `span`, returning the
    /// offsets (ms) at which a rebuild was asked for.
    fn feed_zeros(
        d: &mut StaleSilence,
        start: Instant,
        span: u64,
        playing: Option<bool>,
    ) -> Vec<u64> {
        let mut out = vec![];
        let mut t = 0;
        while t <= span {
            if d.observe(start + ms(t), true, || playing) {
                out.push(t);
            }
            t += 20;
        }
        out
    }

    #[test]
    fn zeros_while_playing_rebuild_after_the_window() {
        let mut d = StaleSilence::default();
        let t0 = Instant::now();
        let hits = feed_zeros(&mut d, t0, 1600, Some(true));
        assert_eq!(hits, vec![1500]);
        assert_eq!(d.rebuilds(), 1);
    }

    #[test]
    fn zeros_while_nothing_plays_never_rebuild() {
        let mut d = StaleSilence::default();
        let t0 = Instant::now();
        assert!(feed_zeros(&mut d, t0, 60_000, Some(false)).is_empty());
        assert!(feed_zeros(&mut d, t0, 60_000, None).is_empty());
    }

    #[test]
    fn audible_audio_resets_the_window() {
        let mut d = StaleSilence::default();
        let t0 = Instant::now();
        for t in (0..1400).step_by(20) {
            assert!(!d.observe(t0 + ms(t), true, || Some(true)));
        }
        assert!(!d.observe(t0 + ms(1400), false, || Some(true)));
        // The window starts again after the audible buffer.
        assert!(!d.observe(t0 + ms(1420), true, || Some(true)));
        assert!(!d.observe(t0 + ms(2900), true, || Some(true)));
        assert!(d.observe(t0 + ms(2920), true, || Some(true)));
    }

    #[test]
    fn rebuilds_back_off_and_stop_at_the_cap() {
        let mut d = StaleSilence::default();
        let t0 = Instant::now();
        let hits = feed_zeros(&mut d, t0, 600_000, Some(true));
        assert_eq!(hits.len(), MAX_REBUILDS as usize);
        let gaps: Vec<u64> = hits.windows(2).map(|w| w[1] - w[0]).collect();
        // Each gap is at least the backoff for that rebuild (2, 4, 8, 16 s).
        for (i, gap) in gaps.iter().enumerate() {
            assert!(
                *gap >= backoff(i as u32 + 1).as_millis() as u64,
                "gap {i}: {gap}"
            );
        }
        assert!(gaps.windows(2).all(|w| w[1] > w[0]), "gaps grow: {gaps:?}");
    }

    #[test]
    fn audible_audio_restores_the_budget() {
        let mut d = StaleSilence::default();
        let t0 = Instant::now();
        feed_zeros(&mut d, t0, 600_000, Some(true));
        assert_eq!(d.rebuilds(), MAX_REBUILDS);
        let later = t0 + ms(700_000);
        assert!(!d.observe(later, false, || Some(true)));
        assert_eq!(d.rebuilds(), 0);
        assert_eq!(feed_zeros(&mut d, later, 1600, Some(true)), vec![1500]);
    }

    /// Live check of the CoreAudio query; run by hand with
    /// `MACRDP_EXPECT_PLAYING=1|0 cargo test -- --ignored output_playing_answers_live`
    /// while something plays (or nothing does).
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn output_playing_answers_live() {
        let expected = std::env::var("MACRDP_EXPECT_PLAYING")
            .ok()
            .map(|v| v == "1");
        let got = output_playing();
        assert!(got.is_some(), "CoreAudio gave no answer");
        if let Some(e) = expected {
            assert_eq!(got, Some(e));
        }
    }

    #[test]
    fn coreaudio_is_asked_only_when_it_matters() {
        let mut d = StaleSilence::default();
        let t0 = Instant::now();
        let mut asked = 0;
        for t in (0..1500).step_by(20) {
            d.observe(t0 + ms(t), true, || {
                asked += 1;
                Some(false)
            });
        }
        assert_eq!(asked, 0, "not before the window");
        for t in (1500..3000).step_by(20) {
            d.observe(t0 + ms(t), true, || {
                asked += 1;
                Some(false)
            });
        }
        assert!(asked <= 3, "rate-limited: {asked}");
    }
}
