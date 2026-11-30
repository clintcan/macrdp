//! The login-window input handler: the same `RdpServerInputHandler` seam the
//! CGEvent handler (`input::MacInputHandler`) implements, but sending input
//! through the `macrdp-vhid` helper's virtual keyboard and mouse.
//!
//! Keyboard: scancodes go through `keyboard` (a report per change), Unicode
//! characters become US-layout taps, Synchronize taps Caps Lock when needed.
//! Pointer: every move is a direct cursor warp queued on the helper's ordered
//! path, and buttons and wheel go out as HID reports on the same path, in the
//! order they came.

use super::helper::{HelperClient, ReportSink};
use super::hid_keys::{scancode_to_usage, CAPS_LOCK};
use super::keyboard::KeyboardState;
use super::platform::{Platform, SystemPlatform};
use super::pointer::{button_bit, inside, map_client_to_display, WheelAccumulator};
use super::protocol::{HelperMsg, PointingReport};
use super::us_layout::{is_letter_usage, map_char};
use crate::capture::SharedDesktopSize;
use ironrdp_pdu::input::fast_path::SynchronizeFlags;
use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServerInputHandler};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tracing::{debug, info};

struct Inner {
    keyboard: KeyboardState,
    /// HID buttons bitmask currently held.
    buttons: u32,
    wheel: WheelAccumulator,
    /// Where the cursor was last sent (global points).
    last_target: Option<(f64, f64)>,
    sink: Arc<dyn ReportSink>,
    platform: Arc<dyn Platform>,
    /// The Caps Lock state a queued tap will leave, and until when it wins.
    /// The IOKit read lags the tap, so until a read matches this (or the
    /// deadline passes, or Caps Lock is pressed as a key), this is the state
    /// to go by (a second Synchronize right after the first must not tap
    /// again). The deadline is [`CAPS_EXPECT_FOR`] after the helper is
    /// expected to have run the tap ([`Self::busy_until`]).
    caps_expected: Option<(bool, Instant)>,
    /// When the helper should be done with the keyboard input queued so far:
    /// each batch adds its delays (the helper runs them one after another).
    busy_until: Instant,
}

/// How long a tap's Caps Lock state wins over the IOKit read, counted from
/// when the helper is expected to have applied it.
const CAPS_EXPECT_FOR: Duration = Duration::from_secs(1);

/// The total of the delays in a batch.
fn batch_delay(msgs: &[HelperMsg]) -> Duration {
    let ms: u64 = msgs
        .iter()
        .map(|m| match m {
            HelperMsg::Delay(ms) => u64::from(*ms),
            _ => 0,
        })
        .sum();
    Duration::from_millis(ms)
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct HidInputHandler {
    inner: Arc<Mutex<Inner>>,
    /// Live session size, read per pointer input (as the CGEvent handler
    /// does) so a client-resolution change is followed.
    desktop_size: SharedDesktopSize,
}

/// Releases every key and button the ended connection left pressed. The
/// connection hook calls `release_all` when a connection ends, as it does
/// for `input::InputRelease`.
#[derive(Clone)]
pub struct HidInputRelease {
    inner: Arc<Mutex<Inner>>,
}

impl HidInputRelease {
    pub fn release_all(&self, why: &'static str) {
        lock(&self.inner).release_all(why);
    }

    /// The process is about to exit (hand-off): release, then stop the
    /// helper so it drops the input still queued for it.
    pub fn release_for_exit(&self, why: &'static str) {
        let mut inner = lock(&self.inner);
        inner.release_all(why);
        inner.sink.stop_for_exit();
    }
}

impl HidInputHandler {
    /// Runs the `macrdp-vhid` helper at `helper_path` and builds the
    /// handler around it.
    pub fn new(helper_path: impl Into<PathBuf>, desktop_size: SharedDesktopSize) -> Self {
        let platform: Arc<dyn Platform> = Arc::new(SystemPlatform);
        let sink: Arc<dyn ReportSink> =
            Arc::new(HelperClient::spawn(helper_path, Arc::clone(&platform)));
        Self::with_parts(sink, platform, desktop_size)
    }

    /// Builds the handler on a given sink and platform (tests).
    pub fn with_parts(
        sink: Arc<dyn ReportSink>,
        platform: Arc<dyn Platform>,
        desktop_size: SharedDesktopSize,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                keyboard: KeyboardState::new(),
                buttons: 0,
                wheel: WheelAccumulator::default(),
                last_target: None,
                sink,
                platform,
                caps_expected: None,
                busy_until: Instant::now(),
            })),
            desktop_size,
        }
    }

    /// The handle the connection hook uses when a connection ends.
    pub fn release_handle(&self) -> HidInputRelease {
        HidInputRelease {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl Inner {
    fn keyboard_input(&mut self, input: KeyboardEvent) {
        // The Caps Lock state a Synchronize tap or a Caps-wrapped letter will
        // leave, recorded only if the sink takes it (it drops input while not
        // ready).
        let mut tap_leaves = None;
        let msgs = match input {
            KeyboardEvent::Pressed { code, extended } => {
                // Caps Lock pressed as a key changes the Mac's state: the
                // IOKit read is right again.
                if scancode_to_usage(code, extended) == Some(CAPS_LOCK) {
                    self.caps_expected = None;
                }
                self.keyboard.key(code, extended, true)
            }
            KeyboardEvent::Released { code, extended } => self.keyboard.key(code, extended, false),
            KeyboardEvent::UnicodePressed(unit) => {
                // Caps Lock only matters for letters; read it just for them.
                let letter = map_char(unit).is_some_and(|k| is_letter_usage(k.usage));
                let caps = if letter { self.caps_lock() } else { None };
                // With Caps Lock on, a lowercase letter's tap turns it off
                // and on again; the IOKit read lags that, so the state the
                // queue leaves (on) is recorded for the next letter.
                if caps == Some(true) {
                    tap_leaves = Some(true);
                }
                self.keyboard.unicode(unit, caps)
            }
            KeyboardEvent::UnicodeReleased(_) => Vec::new(),
            KeyboardEvent::Synchronize(flags) => {
                let want = flags.contains(SynchronizeFlags::CAPS_LOCK);
                let current = self.caps_lock();
                if current.is_none() {
                    debug!("Caps Lock state unreadable; Synchronize not applied");
                }
                let tap = self.keyboard.sync_caps_lock(want, current);
                if !tap.is_empty() {
                    tap_leaves = Some(want);
                }
                tap
            }
        };
        self.remember_held();
        let sent = self.sink.send(&msgs);
        if sent && !msgs.is_empty() {
            self.busy_until = self.busy_until.max(Instant::now()) + batch_delay(&msgs);
            if let Some(on) = tap_leaves {
                self.caps_expected = Some((on, self.busy_until + CAPS_EXPECT_FOR));
            }
        }
    }

    /// The Mac's Caps Lock state: the IOKit read, or the state a queued tap
    /// will leave until a read catches up with it.
    fn caps_lock(&mut self) -> Option<bool> {
        let read = self.platform.caps_lock();
        match self.caps_expected {
            Some((expected, until)) if read == Some(expected) || Instant::now() >= until => {
                self.caps_expected = None;
                read
            }
            Some((expected, _)) => Some(expected),
            None => read,
        }
    }

    /// Tells the sink what is held, for its resync after a reset.
    fn remember_held(&self) {
        self.sink.remember(self.keyboard.report(), self.buttons);
    }

    fn mouse_input(&mut self, input: MouseEvent, dw: u16, dh: u16, letterbox: bool) {
        match input {
            MouseEvent::Move { x, y } => self.move_abs(x, y, dw, dh, letterbox),
            // A button carries the pointer position: move first, so the click
            // lands at the latest target.
            MouseEvent::Button {
                x,
                y,
                button,
                pressed,
            } => {
                self.move_abs(x, y, dw, dh, letterbox);
                self.button(button_bit(button), pressed);
            }
            MouseEvent::ButtonRel {
                x,
                y,
                button,
                pressed,
            } => {
                self.move_rel(x, y);
                self.button(button_bit(button), pressed);
            }
            MouseEvent::RelMove { x, y } => self.move_rel(x, y),
            // RDP: positive = up / right, the same sense as the HID wheels
            // (the CGEvent path negates horizontal for macOS's own sense).
            MouseEvent::VerticalScroll { value } => self.scroll(i32::from(value), 0),
            MouseEvent::HorizontalScroll { value } => self.scroll(0, i32::from(value)),
            // ainput wheel: the CGEvent path passes x straight to macOS
            // (positive = left), so HID gets it negated.
            MouseEvent::Scroll { x, y } => self.scroll(y, x.saturating_neg()),
            _ => {}
        }
    }

    fn move_abs(&mut self, x: u16, y: u16, dw: u16, dh: u16, letterbox: bool) {
        let Some(bounds) = self.platform.main_display_bounds() else {
            debug!("main display bounds unreadable; move skipped");
            return;
        };
        let target = map_client_to_display(x, y, dw, dh, bounds, letterbox);
        self.move_to(target);
    }

    fn move_rel(&mut self, dx: i32, dy: i32) {
        let Some(bounds) = self.platform.main_display_bounds() else {
            debug!("main display bounds unreadable; move skipped");
            return;
        };
        let Some(from) = self.last_target.or_else(|| self.platform.cursor_location()) else {
            debug!("cursor position unreadable; relative move skipped");
            return;
        };
        let target = inside((from.0 + f64::from(dx), from.1 + f64::from(dy)), bounds);
        self.move_to(target);
    }

    fn move_to(&mut self, target: (f64, f64)) {
        // Run in order with the reports, by the helper's supervisor.
        self.sink.warp(target);
        self.last_target = Some(target);
    }

    fn button(&mut self, bit: Option<u32>, pressed: bool) {
        let Some(bit) = bit else { return };
        let next = if pressed {
            self.buttons | bit
        } else {
            self.buttons & !bit
        };
        if next == self.buttons {
            return;
        }
        self.buttons = next;
        self.remember_held();
        self.pointing(PointingReport {
            buttons: next,
            ..Default::default()
        });
    }

    fn scroll(&mut self, vertical: i32, horizontal: i32) {
        for (v, h) in self.wheel.add(vertical, horizontal) {
            self.pointing(PointingReport {
                buttons: self.buttons,
                vertical_wheel: v,
                horizontal_wheel: h,
                ..Default::default()
            });
        }
    }

    fn pointing(&mut self, report: PointingReport) {
        self.sink.send(&[HelperMsg::Pointing(report)]);
    }

    fn release_all(&mut self, why: &'static str) {
        let keys = self.keyboard.release_all();
        let buttons = self.buttons.count_ones();
        self.buttons = 0;
        self.wheel.clear();
        // The next connection goes by a fresh IOKit read, and the helper
        // drops the queued input (flush), so it isn't busy with it.
        self.caps_expected = None;
        self.busy_until = Instant::now();
        self.remember_held();
        self.sink.send_reset();
        let drops = self.keyboard.drops();
        // Counts only: never which keys or characters.
        info!(
            why = why,
            keys_and_modifiers = keys,
            buttons = buttons,
            unmapped_scancodes = drops.unmapped_scancodes,
            unmapped_characters = drops.unmapped_characters,
            over_32_keys = drops.overflow,
            "login-window input released"
        );
    }
}

impl RdpServerInputHandler for HidInputHandler {
    fn keyboard(&mut self, input: KeyboardEvent) {
        lock(&self.inner).keyboard_input(input);
    }

    fn mouse(&mut self, input: MouseEvent) {
        let (w, h) = self.desktop_size.get();
        let letterbox = self.desktop_size.letterbox();
        lock(&self.inner).mouse_input(input, w, h, letterbox);
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::KeyboardReport;
    use super::super::test_support::{FakePlatform, RecordingSink, SinkItem};
    use super::*;
    use ironrdp_server::MouseButton;

    fn rig() -> (HidInputHandler, Arc<RecordingSink>, Arc<FakePlatform>) {
        let sink = Arc::new(RecordingSink::default());
        let platform = Arc::new(FakePlatform::new());
        let h = HidInputHandler::with_parts(
            sink.clone(),
            platform.clone(),
            SharedDesktopSize::new(1920, 1080),
        );
        (h, sink, platform)
    }

    fn sent(sink: &RecordingSink) -> Vec<HelperMsg> {
        sink.sent.lock().unwrap().clone()
    }

    fn warps(sink: &RecordingSink) -> Vec<(f64, f64)> {
        sink.log
            .lock()
            .unwrap()
            .iter()
            .filter_map(|i| match i {
                SinkItem::Warp(p) => Some(*p),
                SinkItem::Msg(_) => None,
            })
            .collect()
    }

    fn btn(buttons: u32) -> HelperMsg {
        HelperMsg::Pointing(PointingReport {
            buttons,
            ..Default::default()
        })
    }

    #[test]
    fn warp_then_click_lands_at_the_button_position() {
        let (mut h, sink, platform) = rig();
        h.mouse(MouseEvent::Move { x: 10, y: 20 });
        h.mouse(MouseEvent::Button {
            x: 100,
            y: 200,
            button: MouseButton::Left,
            pressed: true,
        });
        h.mouse(MouseEvent::Button {
            x: 100,
            y: 200,
            button: MouseButton::Left,
            pressed: false,
        });
        // Every positioned input warps (no dedupe) on the sink's ordered
        // path, then its button follows; nothing warps around that path.
        assert_eq!(
            *sink.log.lock().unwrap(),
            vec![
                SinkItem::Warp((10.0, 20.0)),
                SinkItem::Warp((100.0, 200.0)),
                SinkItem::Msg(btn(1)),
                SinkItem::Warp((100.0, 200.0)),
                SinkItem::Msg(btn(0)),
            ]
        );
        assert!(platform.warps.lock().unwrap().is_empty());
    }

    #[test]
    fn right_and_middle_buttons_combine() {
        let (mut h, sink, _) = rig();
        for (b, p) in [
            (MouseButton::Right, true),
            (MouseButton::Middle, true),
            (MouseButton::Right, false),
            (MouseButton::Middle, false),
        ] {
            h.mouse(MouseEvent::Button {
                x: 0,
                y: 0,
                button: b,
                pressed: p,
            });
        }
        assert_eq!(sent(&sink), vec![btn(2), btn(6), btn(4), btn(0)]);
    }

    #[test]
    fn wheel_goes_out_as_hid_counts_with_held_buttons() {
        let (mut h, sink, _) = rig();
        h.mouse(MouseEvent::Button {
            x: 0,
            y: 0,
            button: MouseButton::Left,
            pressed: true,
        });
        h.mouse(MouseEvent::VerticalScroll { value: -240 });
        h.mouse(MouseEvent::HorizontalScroll { value: 120 });
        h.mouse(MouseEvent::VerticalScroll { value: 30 }); // reversal, no count yet
        let got = sent(&sink);
        assert_eq!(
            got,
            vec![
                btn(1),
                HelperMsg::Pointing(PointingReport {
                    buttons: 1,
                    vertical_wheel: -2,
                    ..Default::default()
                }),
                HelperMsg::Pointing(PointingReport {
                    buttons: 1,
                    horizontal_wheel: 1,
                    ..Default::default()
                }),
            ]
        );
    }

    #[test]
    fn relative_moves_follow_the_last_target() {
        let (mut h, sink, platform) = rig();
        *platform.cursor.lock().unwrap() = (500.0, 500.0);
        h.mouse(MouseEvent::RelMove { x: 10, y: -10 });
        h.mouse(MouseEvent::RelMove { x: -5000, y: 0 });
        assert_eq!(warps(&sink), vec![(510.0, 490.0), (0.0, 490.0)]);
    }

    #[test]
    fn keys_and_unicode_reach_the_sink() {
        let (mut h, sink, platform) = rig();
        h.keyboard(KeyboardEvent::Pressed {
            code: 0x1E,
            extended: false,
        });
        h.keyboard(KeyboardEvent::Released {
            code: 0x1E,
            extended: false,
        });
        assert_eq!(sent(&sink).len(), 2);
        // Caps Lock on at the Mac: a Unicode 'a' is wrapped in Caps Lock
        // taps and typed without Shift.
        *platform.caps.lock().unwrap() = Some(true);
        sink.sent.lock().unwrap().clear();
        h.keyboard(KeyboardEvent::UnicodePressed('a' as u16));
        h.keyboard(KeyboardEvent::UnicodeReleased('a' as u16));
        let pressed: Vec<(u8, Vec<u16>)> = sent(&sink)
            .iter()
            .filter_map(|m| match m {
                HelperMsg::Keyboard(r) => Some((r.modifiers, r.pressed().collect())),
                _ => None,
            })
            .filter(|(_, keys): &(u8, Vec<u16>)| !keys.is_empty())
            .collect();
        assert_eq!(
            pressed,
            vec![(0, vec![0x39]), (0, vec![0x04]), (0, vec![0x39])]
        );
    }

    #[test]
    fn synchronize_taps_caps_lock_when_it_differs() {
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(false);
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert_eq!(sent(&sink).len(), 3); // down, hold, up
        sink.sent.lock().unwrap().clear();
        *platform.caps.lock().unwrap() = Some(true);
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert!(sent(&sink).is_empty());
        *platform.caps.lock().unwrap() = None;
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::empty()));
        assert!(sent(&sink).is_empty());
    }

    #[test]
    fn synchronize_twice_before_iokit_catches_up_taps_once() {
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(false);
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        // IOKit still reads off: the queued tap counts, so no second tap.
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert_eq!(sent(&sink).len(), 3);
        // And a lowercase letter meanwhile goes by the expected state (on).
        h.keyboard(KeyboardEvent::UnicodePressed('a' as u16));
        assert!(sent(&sink)[3..]
            .iter()
            .any(|m| { matches!(m, HelperMsg::Keyboard(r) if r.pressed().any(|u| u == 0x39)) }));
        // Once IOKit reads on, the read is what counts again.
        *platform.caps.lock().unwrap() = Some(true);
        sink.sent.lock().unwrap().clear();
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert!(sent(&sink).is_empty());
        *platform.caps.lock().unwrap() = Some(false);
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert_eq!(sent(&sink).len(), 3);
    }

    #[test]
    fn dropped_caps_tap_records_no_expectation() {
        use std::sync::atomic::Ordering;
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(false);
        // Not ready: the tap is dropped, so nothing may assume Caps Lock on.
        sink.reject.store(true, Ordering::Relaxed);
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        sink.reject.store(false, Ordering::Relaxed);
        assert!(sent(&sink).is_empty());
        // A lowercase letter goes by the IOKit read (off): no Caps taps.
        h.keyboard(KeyboardEvent::UnicodePressed('a' as u16));
        assert!(!sent(&sink)
            .iter()
            .any(|m| { matches!(m, HelperMsg::Keyboard(r) if r.pressed().any(|u| u == 0x39)) }));
        // And the next Synchronize taps again.
        sink.sent.lock().unwrap().clear();
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert_eq!(sent(&sink).len(), 3);
    }

    #[test]
    fn fast_letters_under_caps_lock_all_get_wrapped() {
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(true);
        h.keyboard(KeyboardEvent::UnicodePressed('a' as u16));
        // Mid-wrap, IOKit reads Caps Lock off; the second letter must still
        // be wrapped (typed lowercase), not sent bare (uppercase).
        *platform.caps.lock().unwrap() = Some(false);
        sink.sent.lock().unwrap().clear();
        h.keyboard(KeyboardEvent::UnicodePressed('b' as u16));
        let caps_taps = sent(&sink)
            .iter()
            .filter(|m| matches!(m, HelperMsg::Keyboard(r) if r.pressed().any(|u| u == 0x39)))
            .count();
        assert_eq!(caps_taps, 2);
    }

    #[test]
    fn caps_lock_key_press_clears_the_expectation() {
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(true);
        h.keyboard(KeyboardEvent::UnicodePressed('a' as u16));
        // The user turns Caps Lock off with the key; IOKit reads off.
        h.keyboard(KeyboardEvent::Pressed {
            code: 0x3A,
            extended: false,
        });
        h.keyboard(KeyboardEvent::Released {
            code: 0x3A,
            extended: false,
        });
        *platform.caps.lock().unwrap() = Some(false);
        sink.sent.lock().unwrap().clear();
        h.keyboard(KeyboardEvent::UnicodePressed('b' as u16));
        assert!(!sent(&sink)
            .iter()
            .any(|m| { matches!(m, HelperMsg::Keyboard(r) if r.pressed().any(|u| u == 0x39)) }));
    }

    #[test]
    fn caps_expectation_expires() {
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(true);
        h.keyboard(KeyboardEvent::UnicodePressed('a' as u16));
        // Toggled at the Mac meanwhile; long after the last tap, IOKit wins.
        *platform.caps.lock().unwrap() = Some(false);
        if let Some((_, until)) = lock(&h.inner).caps_expected.as_mut() {
            *until = Instant::now();
        }
        sink.sent.lock().unwrap().clear();
        h.keyboard(KeyboardEvent::UnicodePressed('b' as u16));
        assert!(!sent(&sink)
            .iter()
            .any(|m| { matches!(m, HelperMsg::Keyboard(r) if r.pressed().any(|u| u == 0x39)) }));
    }

    #[test]
    fn caps_expectation_counts_from_when_the_tap_runs() {
        let (mut h, _sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(true);
        let start = Instant::now();
        for c in "abcde".encode_utf16() {
            h.keyboard(KeyboardEvent::UnicodePressed(c));
        }
        // Five Caps-wrapped letters queue well over a second of delays; the
        // expectation lasts 1 s past their end, not 1 s past now.
        let (_, until) = lock(&h.inner).caps_expected.unwrap();
        assert!(until >= start + CAPS_EXPECT_FOR + Duration::from_millis(5 * 250));
    }

    #[test]
    fn release_clears_the_caps_expectation() {
        let (mut h, sink, platform) = rig();
        *platform.caps.lock().unwrap() = Some(false);
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        h.release_handle().release_all("test");
        sink.sent.lock().unwrap().clear();
        // IOKit still reads off; the next connection goes by that read.
        h.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::CAPS_LOCK));
        assert_eq!(sent(&sink).len(), 3);
    }

    #[test]
    fn held_state_is_remembered_for_resync() {
        let (mut h, sink, _) = rig();
        h.keyboard(KeyboardEvent::Pressed {
            code: 0x2A,
            extended: false,
        });
        h.mouse(MouseEvent::Button {
            x: 0,
            y: 0,
            button: MouseButton::Right,
            pressed: true,
        });
        let shift_only = KeyboardReport {
            modifiers: 0x02,
            ..Default::default()
        };
        assert_eq!(*sink.held.lock().unwrap(), Some((shift_only, 2)));
        h.release_handle().release_all("test");
        assert_eq!(
            *sink.held.lock().unwrap(),
            Some((KeyboardReport::default(), 0))
        );
    }

    #[test]
    fn release_resets_everything() {
        let (mut h, sink, _) = rig();
        h.keyboard(KeyboardEvent::Pressed {
            code: 0x2A,
            extended: false,
        });
        h.mouse(MouseEvent::Button {
            x: 0,
            y: 0,
            button: MouseButton::Left,
            pressed: true,
        });
        h.release_handle().release_all("test");
        assert_eq!(sent(&sink).last(), Some(&HelperMsg::Reset));
        // After the release, the next key starts from nothing held.
        h.keyboard(KeyboardEvent::Pressed {
            code: 0x1E,
            extended: false,
        });
        let last = sent(&sink).last().copied();
        let mut keys = [0u16; 32];
        keys[0] = 0x04;
        assert_eq!(
            last,
            Some(HelperMsg::Keyboard(KeyboardReport { modifiers: 0, keys }))
        );
        // And a button press is a fresh press, not a no-op.
        h.mouse(MouseEvent::Button {
            x: 0,
            y: 0,
            button: MouseButton::Left,
            pressed: true,
        });
        assert_eq!(sent(&sink).last(), Some(&btn(1)));
    }
}
