//! Test doubles for the HID input path: a sink that records what it is sent
//! and a fake Mac.

use std::sync::Mutex;

use super::helper::ReportSink;
use super::platform::Platform;
use super::pointer::Bounds;
use super::protocol::{HelperMsg, KeyboardReport};

/// One thing a sink got, in order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SinkItem {
    Msg(HelperMsg),
    Warp((f64, f64)),
}

/// Records everything sent: messages in `sent`, and messages and warps in
/// order in `log`, plus the last remembered held state.
#[derive(Default)]
pub struct RecordingSink {
    pub sent: Mutex<Vec<HelperMsg>>,
    pub log: Mutex<Vec<SinkItem>>,
    pub held: Mutex<Option<(KeyboardReport, u32)>>,
    /// When set, `send` drops the batch and returns false, as the helper
    /// client does while the devices aren't ready.
    pub reject: std::sync::atomic::AtomicBool,
}

impl ReportSink for RecordingSink {
    fn send(&self, msgs: &[HelperMsg]) -> bool {
        if self.reject.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        self.sent.lock().unwrap().extend_from_slice(msgs);
        self.log
            .lock()
            .unwrap()
            .extend(msgs.iter().copied().map(SinkItem::Msg));
        true
    }
    fn send_reset(&self) {
        self.send(&[HelperMsg::Reset]);
    }
    fn warp(&self, target: (f64, f64)) {
        self.log.lock().unwrap().push(SinkItem::Warp(target));
    }
    fn remember(&self, keyboard: KeyboardReport, buttons: u32) {
        *self.held.lock().unwrap() = Some((keyboard, buttons));
    }
}

/// A fake Mac: a warp moves the cursor; Caps Lock is settable.
pub struct FakePlatform {
    pub bounds: Bounds,
    pub cursor: Mutex<(f64, f64)>,
    pub warps: Mutex<Vec<(f64, f64)>>,
    pub caps: Mutex<Option<bool>>,
}

impl FakePlatform {
    pub fn new() -> Self {
        Self {
            bounds: (0.0, 0.0, 1920.0, 1080.0),
            cursor: Mutex::new((0.0, 0.0)),
            warps: Mutex::new(Vec::new()),
            caps: Mutex::new(Some(false)),
        }
    }
}

impl Platform for FakePlatform {
    fn main_display_bounds(&self) -> Option<Bounds> {
        Some(self.bounds)
    }
    fn warp(&self, p: (f64, f64)) -> bool {
        self.warps.lock().unwrap().push(p);
        *self.cursor.lock().unwrap() = p;
        true
    }
    fn cursor_location(&self) -> Option<(f64, f64)> {
        Some(*self.cursor.lock().unwrap())
    }
    fn caps_lock(&self) -> Option<bool> {
        *self.caps.lock().unwrap()
    }
}
