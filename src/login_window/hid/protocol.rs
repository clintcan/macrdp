//! The stdin/stdout protocol spoken with the `macrdp-vhid` helper
//! (`packaging/macrdp-vhid`, which must stay in step with this file). Pure
//! encoding and parsing, so it is tested on every platform.
//!
//! stdin (macrdp to helper): a stream of fixed-size binary messages. The
//! first byte is the type; multi-byte integers are little-endian.
//!
//! | Type | Message | Body | Total |
//! |---|---|---|---|
//! | `0x01` | keyboard report | modifiers `u8`, then 32 usages `u16` | 66 bytes |
//! | `0x02` | pointing report | buttons `u32`, x, y, vertical wheel, horizontal wheel (`i8` each) | 9 bytes |
//! | `0x03` | reset (release every key and button) | none | 1 byte |
//! | `0x04` | delay before the next message | milliseconds `u8` | 2 bytes |
//! | `0x06` | flush-end: ends a SIGUSR1 flush (protocol 2) | id `u32` | 5 bytes |
//!
//! A keyboard report is the whole keyboard state: the HID modifier byte and
//! the page-7 usages of the other pressed keys (0 = empty slot). An unknown
//! type byte makes the helper release everything and exit with code 2. On
//! stdin EOF it releases everything and exits 0.
//!
//! Signals (protocol 2): SIGUSR1 makes the helper skip what is in its stdin,
//! without posting it, up to a flush-end whose id differs from the last one
//! it honored; SIGTERM makes it drop its stdin, release everything and exit.
//! macrdp signals only a helper whose hello line says protocol 2 or more.
//!
//! stdout (helper to macrdp): text lines, `hello macrdp-vhid protocol=2`
//! once, then `ready keyboard=1 pointing=1` or
//! `not-ready keyboard=<0|1> pointing=<0|1>` at start and whenever the
//! virtual devices change state, and [`LINE_DAEMON_UNREACHABLE`] when it
//! can't connect to the Karabiner daemon. The helper's own log lines (counts
//! only, never key contents) go to stderr.

/// Usage slots in a keyboard report (the Karabiner keyboard report's size).
pub const KEY_SLOTS: usize = 32;

pub const MSG_KEYBOARD: u8 = 0x01;
pub const MSG_POINTING: u8 = 0x02;
pub const MSG_RESET: u8 = 0x03;
pub const MSG_DELAY: u8 = 0x04;
/// Protocol 2: ends the skip a SIGUSR1 started (+ id u32 LE).
pub const MSG_FLUSH_END: u8 = 0x06;

/// The first helper protocol that handles SIGUSR1 (flush) and SIGTERM (stop)
/// and knows [`MSG_FLUSH_END`]. An older helper is never signalled.
pub const PROTOCOL_SIGNALS: u32 = 2;

/// The stdout line the helper writes when it can't connect to the Karabiner
/// daemon (after a few failed tries in a row).
pub const LINE_DAEMON_UNREACHABLE: &str = "daemon-unreachable";

/// Bytes on the wire for each message, type byte included.
pub const KEYBOARD_LEN: usize = 2 + KEY_SLOTS * 2;
#[cfg(test)]
pub const POINTING_LEN: usize = 9;

/// A keyboard report: the HID modifier byte (bit 0 Left Control .. bit 7
/// Right GUI) and up to 32 pressed page-7 usages (0 = empty slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyboardReport {
    pub modifiers: u8,
    pub keys: [u16; KEY_SLOTS],
}

impl KeyboardReport {
    #[cfg(test)]
    pub fn pressed(&self) -> impl Iterator<Item = u16> + '_ {
        self.keys.iter().copied().filter(|k| *k != 0)
    }
}

/// A pointing report: buttons bitmask (bit 0 = button 1 = left, bit 1 right,
/// bit 2 middle, bit 3 back, bit 4 forward), relative motion and wheels, each
/// -127..=127 (the device's range).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PointingReport {
    pub buttons: u32,
    pub x: i8,
    pub y: i8,
    pub vertical_wheel: i8,
    pub horizontal_wheel: i8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperMsg {
    Keyboard(KeyboardReport),
    Pointing(PointingReport),
    /// Release every key and button.
    Reset,
    /// Pause the helper for this many milliseconds before the next message
    /// (spaces out a key tap without blocking macrdp's input thread).
    Delay(u8),
    /// Ends the skip of queued input that SIGUSR1 started, if this id is
    /// newer than the last one the helper honored (protocol 2).
    FlushEnd(u32),
}

/// The Karabiner pointing device's range is -127..=127, so -128 is sent as
/// -127 (a fact of the report format).
fn device_i8(v: i8) -> u8 {
    v.max(-127) as u8
}

impl HelperMsg {
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            HelperMsg::Keyboard(r) => {
                out.push(MSG_KEYBOARD);
                out.push(r.modifiers);
                for k in r.keys {
                    out.extend_from_slice(&k.to_le_bytes());
                }
            }
            HelperMsg::Pointing(r) => {
                out.push(MSG_POINTING);
                out.extend_from_slice(&r.buttons.to_le_bytes());
                out.push(device_i8(r.x));
                out.push(device_i8(r.y));
                out.push(device_i8(r.vertical_wheel));
                out.push(device_i8(r.horizontal_wheel));
            }
            HelperMsg::Reset => out.push(MSG_RESET),
            HelperMsg::Delay(ms) => {
                out.push(MSG_DELAY);
                out.push(*ms);
            }
            HelperMsg::FlushEnd(id) => {
                out.push(MSG_FLUSH_END);
                out.extend_from_slice(&id.to_le_bytes());
            }
        }
    }
}

/// Encodes a batch into one buffer, written to the helper in one go.
pub fn encode_all(msgs: &[HelperMsg]) -> Vec<u8> {
    let mut out = Vec::with_capacity(msgs.len() * KEYBOARD_LEN);
    for m in msgs {
        m.encode(&mut out);
    }
    out
}

/// The helper's view of the virtual devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HelperStatus {
    /// The line said `ready` (both devices ready).
    pub ready: bool,
    pub keyboard: bool,
    pub pointing: bool,
}

/// The protocol number in a `hello macrdp-vhid protocol=N` line.
pub fn parse_hello_protocol(line: &str) -> Option<u32> {
    let mut words = line.split_whitespace();
    if words.next()? != "hello" {
        return None;
    }
    words.find_map(|w| w.strip_prefix("protocol=")?.parse().ok())
}

/// Parses a `ready …` / `not-ready …` line. Other lines (`hello …`, anything
/// a newer helper adds) are `None`.
pub fn parse_status_line(line: &str) -> Option<HelperStatus> {
    let mut words = line.split_whitespace();
    let head = words.next()?;
    if head != "ready" && head != "not-ready" {
        return None;
    }
    let mut status = HelperStatus {
        ready: head == "ready",
        ..Default::default()
    };
    for w in words {
        match w.split_once('=') {
            Some(("keyboard", v)) => status.keyboard = v == "1",
            Some(("pointing", v)) => status.pointing = v == "1",
            _ => {}
        }
    }
    Some(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_report_layout() {
        let mut keys = [0u16; KEY_SLOTS];
        keys[0] = 0x04;
        keys[31] = 0x0139;
        let bytes = encode_all(&[HelperMsg::Keyboard(KeyboardReport {
            modifiers: 0x22,
            keys,
        })]);
        assert_eq!(bytes.len(), KEYBOARD_LEN);
        assert_eq!(bytes[0], MSG_KEYBOARD);
        assert_eq!(bytes[1], 0x22);
        assert_eq!(&bytes[2..4], &[0x04, 0x00]);
        assert_eq!(&bytes[64..66], &[0x39, 0x01]);
    }

    #[test]
    fn pointing_report_layout() {
        let r = PointingReport {
            buttons: 0x0000_0105,
            x: -128,
            y: 127,
            vertical_wheel: -1,
            horizontal_wheel: 3,
        };
        let bytes = encode_all(&[HelperMsg::Pointing(r)]);
        assert_eq!(bytes.len(), POINTING_LEN);
        assert_eq!(
            bytes,
            vec![MSG_POINTING, 0x05, 0x01, 0, 0, 0x81, 0x7F, 0xFF, 0x03]
        );
    }

    #[test]
    fn short_messages() {
        let bytes = encode_all(&[HelperMsg::Reset, HelperMsg::Delay(20)]);
        assert_eq!(bytes, vec![MSG_RESET, MSG_DELAY, 20]);
        assert_eq!(
            encode_all(&[HelperMsg::FlushEnd(0x0102_0304)]),
            vec![MSG_FLUSH_END, 4, 3, 2, 1]
        );
    }

    #[test]
    fn status_lines() {
        assert_eq!(
            parse_status_line("ready keyboard=1 pointing=1"),
            Some(HelperStatus {
                ready: true,
                keyboard: true,
                pointing: true
            })
        );
        assert_eq!(
            parse_status_line("not-ready keyboard=1 pointing=0\n"),
            Some(HelperStatus {
                ready: false,
                keyboard: true,
                pointing: false
            })
        );
        assert!(parse_status_line("ready").unwrap().ready);
        assert_eq!(parse_status_line("hello macrdp-vhid protocol=1"), None);
        assert_eq!(parse_status_line(""), None);
        assert_eq!(parse_status_line("readyish keyboard=1"), None);
        assert_eq!(parse_status_line(LINE_DAEMON_UNREACHABLE), None);
        assert_eq!(
            parse_hello_protocol("hello macrdp-vhid protocol=2"),
            Some(2)
        );
        assert_eq!(
            parse_hello_protocol("hello macrdp-vhid protocol=1"),
            Some(1)
        );
        assert_eq!(parse_hello_protocol("ready keyboard=1"), None);
        assert_eq!(parse_hello_protocol("hello macrdp-vhid"), None);
    }
}
