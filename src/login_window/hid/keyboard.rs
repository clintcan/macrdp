//! Keyboard state for the virtual HID keyboard: tracks what the client holds
//! and turns each RDP keyboard input into the helper messages to send.
//!
//! Pure logic (no FFI), so it is tested on every platform. Nothing here logs
//! a key or a character; the only things exposed are counts.

use super::hid_keys::{modifier_bit, scancode_to_usage, CAPS_LOCK};
use super::protocol::{HelperMsg, KeyboardReport, KEY_SLOTS};
use super::us_layout::{is_letter_usage, map_char};

/// Left Shift | Right Shift in the modifier byte.
const SHIFT_BITS: u8 = 0x02 | 0x20;
const LEFT_SHIFT: u8 = 0x02;

/// Gaps inside a synthesized key tap, in ms:
/// the Shift change lands before the key, the key is held long enough to
/// register, and consecutive taps don't run together.
const MODIFIER_SETTLE_MS: u8 = 15;
const KEY_HOLD_MS: u8 = 20;
const TAP_GAP_MS: u8 = 10;
/// Caps Lock is held longer: macOS ignores a very short Caps Lock press on
/// some keyboards (its accidental-press delay).
const CAPS_LOCK_HOLD_MS: u8 = 120;

/// Counts of input that could not be sent. Counts only, never contents.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct KeyboardDrops {
    /// Scancodes with no HID usage.
    pub unmapped_scancodes: u64,
    /// Unicode characters with no US-layout key.
    pub unmapped_characters: u64,
    /// Key presses past the report's 32 slots.
    pub overflow: u64,
}

#[derive(Debug, Default)]
pub struct KeyboardState {
    /// Held non-modifier usages, in press order (at most 32).
    held: Vec<u16>,
    /// Held modifiers, as the HID modifier byte.
    modifiers: u8,
    drops: KeyboardDrops,
}

impl KeyboardState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn drops(&self) -> KeyboardDrops {
        self.drops
    }

    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.held.is_empty() && self.modifiers == 0
    }

    /// The report for what is held now.
    pub fn report(&self) -> KeyboardReport {
        report_with(self.modifiers, &self.held)
    }

    /// A scancode press or release. Returns the new report if it changed
    /// (a repeated press of a held key changes nothing: macOS repeats a held
    /// HID key itself).
    pub fn key(&mut self, scancode: u8, extended: bool, pressed: bool) -> Vec<HelperMsg> {
        let Some(usage) = scancode_to_usage(scancode, extended) else {
            self.drops.unmapped_scancodes += 1;
            return Vec::new();
        };
        if let Some(bit) = modifier_bit(usage) {
            let next = if pressed {
                self.modifiers | bit
            } else {
                self.modifiers & !bit
            };
            if next == self.modifiers {
                return Vec::new();
            }
            self.modifiers = next;
        } else if pressed {
            if self.held.contains(&usage) {
                return Vec::new();
            }
            if self.held.len() >= KEY_SLOTS {
                self.drops.overflow += 1;
                return Vec::new();
            }
            self.held.push(usage);
        } else {
            let Some(pos) = self.held.iter().position(|u| *u == usage) else {
                return Vec::new();
            };
            self.held.remove(pos);
        }
        vec![HelperMsg::Keyboard(self.report())]
    }

    /// An RDP Unicode key press: typed as a complete US-layout tap (press,
    /// hold, release) on the press, since the virtual keyboard has no "type
    /// this character" report. Unicode releases need nothing.
    ///
    /// `caps_lock` is the Mac's current Caps Lock state if known. With it
    /// on, macOS types a letter uppercase whether or not Shift is down, so an
    /// uppercase letter is typed as usual and a lowercase one is wrapped in
    /// Caps Lock taps: off, the letter, back on (same hold as Synchronize).
    /// Other held modifiers (Control, Option, Command) stay as they are; Shift
    /// is set to what the character needs and restored afterwards. When the
    /// character's key is already held, it is let go first and stays up
    /// after the tap (pressing it again would type one more character); the
    /// client's later release of it then changes nothing.
    pub fn unicode(&mut self, unit: u16, caps_lock: Option<bool>) -> Vec<HelperMsg> {
        let Some(k) = map_char(unit) else {
            self.drops.unmapped_characters += 1;
            return Vec::new();
        };
        let shift = k.shift;
        let wrap_in_caps = caps_lock == Some(true) && is_letter_usage(k.usage) && !shift;
        let tap_modifiers = (self.modifiers & !SHIFT_BITS) | if shift { LEFT_SHIFT } else { 0 };
        let was_held = self.held.contains(&k.usage);
        if !was_held && self.held.len() >= KEY_SLOTS {
            self.drops.overflow += 1;
            return Vec::new();
        }
        // What stays down around the tap: the held keys minus this one.
        let base: Vec<u16> = self
            .held
            .iter()
            .copied()
            .filter(|u| *u != k.usage)
            .collect();
        let mut down_keys = base.clone();
        down_keys.push(k.usage);
        if was_held {
            // From here on the key counts as up (see above), so the Caps taps
            // and the final report leave it up.
            self.held = base.clone();
        }

        let caps_tap = if wrap_in_caps {
            match self.caps_lock_tap() {
                Some(tap) => tap,
                None => return Vec::new(),
            }
        } else {
            Vec::new()
        };

        let mut out = Vec::with_capacity(7 + 2 * (caps_tap.len() + 1));
        if wrap_in_caps {
            out.extend_from_slice(&caps_tap);
            out.push(HelperMsg::Delay(TAP_GAP_MS));
        }
        if was_held {
            out.push(HelperMsg::Keyboard(report_with(self.modifiers, &base)));
            out.push(HelperMsg::Delay(TAP_GAP_MS));
        }
        let modifiers_change = tap_modifiers != self.modifiers;
        if modifiers_change {
            // Shift first, so the key never arrives before the flag change.
            out.push(HelperMsg::Keyboard(report_with(tap_modifiers, &base)));
            out.push(HelperMsg::Delay(MODIFIER_SETTLE_MS));
        }
        out.push(HelperMsg::Keyboard(report_with(tap_modifiers, &down_keys)));
        out.push(HelperMsg::Delay(KEY_HOLD_MS));
        out.push(HelperMsg::Keyboard(report_with(tap_modifiers, &base)));
        if modifiers_change {
            // Shift back to what the client holds.
            out.push(HelperMsg::Delay(MODIFIER_SETTLE_MS));
            out.push(HelperMsg::Keyboard(self.report()));
        }
        out.push(HelperMsg::Delay(TAP_GAP_MS));
        if wrap_in_caps {
            out.extend_from_slice(&caps_tap);
            out.push(HelperMsg::Delay(TAP_GAP_MS));
        }
        out
    }

    /// Synchronize: tap Caps Lock when the client's state (`want`) differs
    /// from the Mac's (`current`). An unknown current state does nothing.
    pub fn sync_caps_lock(&mut self, want: bool, current: Option<bool>) -> Vec<HelperMsg> {
        if current != Some(!want) {
            return Vec::new();
        }
        self.caps_lock_tap().unwrap_or_default()
    }

    /// One Caps Lock tap (down, hold, up) over what is held. None (counted)
    /// when the report has no free slot.
    fn caps_lock_tap(&mut self) -> Option<Vec<HelperMsg>> {
        let mut down_keys = self.held.clone();
        if !down_keys.contains(&CAPS_LOCK) {
            if down_keys.len() >= KEY_SLOTS {
                self.drops.overflow += 1;
                return None;
            }
            down_keys.push(CAPS_LOCK);
        }
        Some(vec![
            HelperMsg::Keyboard(report_with(self.modifiers, &down_keys)),
            HelperMsg::Delay(CAPS_LOCK_HOLD_MS),
            HelperMsg::Keyboard(self.report()),
        ])
    }

    /// Forgets every held key and modifier (the caller sends a reset).
    /// Returns how many keys and modifiers were held.
    pub fn release_all(&mut self) -> usize {
        let n = self.held.len() + self.modifiers.count_ones() as usize;
        self.held.clear();
        self.modifiers = 0;
        n
    }
}

fn report_with(modifiers: u8, held: &[u16]) -> KeyboardReport {
    let mut keys = [0u16; KEY_SLOTS];
    for (slot, usage) in keys.iter_mut().zip(held) {
        *slot = *usage;
    }
    KeyboardReport { modifiers, keys }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reports(msgs: &[HelperMsg]) -> Vec<KeyboardReport> {
        msgs.iter()
            .filter_map(|m| match m {
                HelperMsg::Keyboard(r) => Some(*r),
                _ => None,
            })
            .collect()
    }

    fn last_report(msgs: &[HelperMsg]) -> KeyboardReport {
        *reports(msgs).last().expect("a keyboard report")
    }

    fn keys_of(r: &KeyboardReport) -> Vec<u16> {
        r.pressed().collect()
    }

    #[test]
    fn press_and_release_a_key() {
        let mut k = KeyboardState::new();
        let r = last_report(&k.key(0x1E, false, true)); // A
        assert_eq!(keys_of(&r), vec![0x04]);
        assert_eq!(r.modifiers, 0);
        let r = last_report(&k.key(0x1E, false, false));
        assert!(keys_of(&r).is_empty());
        assert!(k.is_idle());
    }

    #[test]
    fn modifiers_go_in_the_modifier_byte() {
        let mut k = KeyboardState::new();
        let r = last_report(&k.key(0x2A, false, true)); // LShift
        assert_eq!(r.modifiers, 0x02);
        assert!(keys_of(&r).is_empty());
        let r = last_report(&k.key(0x5C, true, true)); // RWin
        assert_eq!(r.modifiers, 0x82);
        let r = last_report(&k.key(0x1E, false, true));
        assert_eq!((r.modifiers, keys_of(&r)), (0x82, vec![0x04]));
        let r = last_report(&k.key(0x2A, false, false));
        assert_eq!(r.modifiers, 0x80);
    }

    #[test]
    fn repeats_and_stray_releases_send_nothing() {
        let mut k = KeyboardState::new();
        assert_eq!(k.key(0x1E, false, true).len(), 1);
        assert!(k.key(0x1E, false, true).is_empty()); // auto-repeat
        assert!(k.key(0x30, false, false).is_empty()); // B was never down
        assert!(k.key(0x1D, false, false).is_empty()); // LCtrl was never down
    }

    #[test]
    fn unicode_of_a_held_key_still_types() {
        let mut k = KeyboardState::new();
        k.key(0x1E, false, true); // A held
        let keys: Vec<Vec<u16>> = reports(&k.unicode('a' as u16, Some(false)))
            .iter()
            .map(keys_of)
            .collect();
        // Let go, then one tap; the key stays up (no extra character).
        assert_eq!(keys, vec![vec![], vec![0x04], vec![]]);
        assert!(keys_of(&k.report()).is_empty());
        // The client's release of it then sends nothing.
        assert!(k.key(0x1E, false, false).is_empty());
        // Under Caps Lock the wrap doesn't press it again either.
        k.key(0x1E, false, true);
        let reports = reports(&k.unicode('a' as u16, Some(true)));
        assert!(!reports.last().is_some_and(|r| keys_of(r).contains(&0x04)));
        assert_eq!(
            reports
                .iter()
                .filter(|r| keys_of(r).contains(&0x04))
                .count(),
            1
        );
    }

    #[test]
    fn unmapped_scancodes_are_counted() {
        let mut k = KeyboardState::new();
        assert!(k.key(0x00, false, true).is_empty());
        assert!(k.key(0x2A, true, true).is_empty()); // fake shift
        assert_eq!(k.drops().unmapped_scancodes, 2);
    }

    #[test]
    fn report_holds_at_most_32_keys() {
        let mut k = KeyboardState::new();
        let codes: Vec<u8> = (0x02..=0x0D)
            .chain(0x10..=0x1B)
            .chain(0x1E..=0x28)
            .collect();
        assert!(codes.len() > 32);
        for c in &codes {
            k.key(*c, false, true);
        }
        assert_eq!(k.report().pressed().count(), 32);
        assert_eq!(k.drops().overflow, codes.len() as u64 - 32);
    }

    #[test]
    fn unicode_lowercase_is_a_plain_tap() {
        let mut k = KeyboardState::new();
        let r = reports(&k.unicode('a' as u16, Some(false)));
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].modifiers, keys_of(&r[0])), (0, vec![0x04]));
        assert!(keys_of(&r[1]).is_empty());
        assert!(k.is_idle());
    }

    #[test]
    fn unicode_uppercase_presses_shift_first() {
        let mut k = KeyboardState::new();
        let r = reports(&k.unicode('A' as u16, Some(false)));
        assert_eq!(r.len(), 4);
        assert_eq!((r[0].modifiers, keys_of(&r[0])), (LEFT_SHIFT, vec![]));
        assert_eq!((r[1].modifiers, keys_of(&r[1])), (LEFT_SHIFT, vec![0x04]));
        assert_eq!((r[2].modifiers, keys_of(&r[2])), (LEFT_SHIFT, vec![]));
        assert_eq!((r[3].modifiers, keys_of(&r[3])), (0, vec![]));
    }

    #[test]
    fn unicode_lowercase_under_caps_lock_taps_caps_lock_around_it() {
        let mut k = KeyboardState::new();
        let msgs = k.unicode('a' as u16, Some(true));
        let caps_down =
            |m: &HelperMsg| matches!(m, HelperMsg::Keyboard(r) if keys_of(r) == vec![CAPS_LOCK]);
        // Caps Lock off (held as long as a Synchronize tap), the letter
        // unshifted, Caps Lock back on.
        assert!(caps_down(&msgs[0]));
        assert_eq!(msgs[1], HelperMsg::Delay(CAPS_LOCK_HOLD_MS));
        let r = reports(&msgs);
        assert_eq!(
            r.iter()
                .map(|r| (r.modifiers, keys_of(r)))
                .collect::<Vec<_>>(),
            vec![
                (0, vec![CAPS_LOCK]),
                (0, vec![]),
                (0, vec![0x04]),
                (0, vec![]),
                (0, vec![CAPS_LOCK]),
                (0, vec![]),
            ]
        );
        assert!(k.is_idle());
    }

    #[test]
    fn unicode_under_caps_lock_leaves_uppercase_and_non_letters_alone() {
        let mut k = KeyboardState::new();
        // 'A' is typed with Shift as usual (Caps Lock + Shift is uppercase on
        // macOS); '1' and '!' don't care about Caps Lock.
        for (c, shift) in [('A', true), ('1', false), ('!', true)] {
            let on = reports(&k.unicode(c as u16, Some(true)));
            let off = reports(&k.unicode(c as u16, Some(false)));
            assert_eq!(on, off);
            assert!(!on.iter().any(|r| keys_of(r).contains(&CAPS_LOCK)));
            assert_eq!(on[0].modifiers == LEFT_SHIFT, shift);
        }
    }

    #[test]
    fn unicode_keeps_other_modifiers_and_restores_shift() {
        let mut k = KeyboardState::new();
        k.key(0x36, false, true); // RShift held
        k.key(0x1D, false, true); // LCtrl held
        let r = reports(&k.unicode('a' as u16, None));
        // Shift lifted for the lowercase letter, Control kept, then restored.
        assert_eq!(r[1].modifiers, 0x01);
        assert_eq!(r.last().unwrap().modifiers, 0x21);
        assert_eq!(k.report().modifiers, 0x21);
    }

    #[test]
    fn unmappable_unicode_is_dropped_and_counted() {
        let mut k = KeyboardState::new();
        assert!(k.unicode('é' as u16, None).is_empty());
        assert!(k.unicode(0xD83D, None).is_empty());
        assert_eq!(k.drops().unmapped_characters, 2);
    }

    #[test]
    fn caps_lock_sync_taps_only_on_a_known_difference() {
        let mut k = KeyboardState::new();
        assert!(k.sync_caps_lock(true, Some(true)).is_empty());
        assert!(k.sync_caps_lock(false, Some(false)).is_empty());
        assert!(k.sync_caps_lock(true, None).is_empty());
        let msgs = k.sync_caps_lock(true, Some(false));
        let r = reports(&msgs);
        assert_eq!(r.len(), 2);
        assert_eq!(keys_of(&r[0]), vec![CAPS_LOCK]);
        assert!(keys_of(&r[1]).is_empty());
        assert!(msgs.contains(&HelperMsg::Delay(CAPS_LOCK_HOLD_MS)));
        assert_eq!(reports(&k.sync_caps_lock(false, Some(true))).len(), 2);
    }

    #[test]
    fn release_all_forgets_everything() {
        let mut k = KeyboardState::new();
        k.key(0x2A, false, true);
        k.key(0x1E, false, true);
        k.key(0x30, false, true);
        assert_eq!(k.release_all(), 3);
        assert!(k.is_idle());
        assert_eq!(k.report(), KeyboardReport::default());
        // A release after the reset is a no-op, not a stale report.
        assert!(k.key(0x1E, false, false).is_empty());
    }
}
