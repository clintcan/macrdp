//! Pure keyboard state for the input handler: the client's Num Lock, the
//! keycode each keypad key went down as, and the focus-in Synchronize.
//!
//! No platform calls, so it is unit-tested on every target. Ported from
//! macrdp-v1 (crates/macrdp-input/src/flags.rs and keyboard.rs, commits
//! d74b3cf, f708d80, 41eca74, d7a9e68, 236fb8b), relicensed to MIT OR
//! Apache-2.0 by the author.

/// RDP scancode of Num Lock (non-extended).
pub(super) const SCANCODE_NUM_LOCK: u8 = 0x45;

/// RDP scancode of Left Ctrl (non-extended; Right Ctrl is the extended one).
const SCANCODE_LEFT_CTRL: u8 = 0x1D;

/// The client's Num Lock state, as Windows keeps it. macOS has no Num Lock:
/// the server keeps it so that the keypad keys move the cursor when it is
/// off, as on Windows (`scancodes::keypad_navigation_vk`).
#[derive(Debug)]
pub(super) struct NumLock {
    on: bool,
    /// The Num Lock key is down (its press toggled the state).
    key_down: bool,
    /// The client's Left Ctrl (scancode 0x1D, not extended) is down.
    left_ctrl: bool,
}

impl Default for NumLock {
    /// On until the client's Synchronize says otherwise: keypad keys type
    /// digits, as before this state existed.
    fn default() -> Self {
        Self {
            on: true,
            key_down: false,
            left_ctrl: false,
        }
    }
}

impl NumLock {
    pub(super) fn is_on(&self) -> bool {
        self.on
    }

    /// Every scancode event, so that Pause can be told from Num Lock.
    pub(super) fn note_scancode(&mut self, scancode: u8, extended: bool, pressed: bool) {
        if scancode == SCANCODE_LEFT_CTRL && !extended {
            self.left_ctrl = pressed;
        }
    }

    /// Scancode 0x45 (not extended), pressed or released. A Num Lock press
    /// toggles the state. Returns whether the event belongs to the Num Lock
    /// key: false for Pause and for a release without a press. Nothing is
    /// posted to the Mac either way.
    ///
    /// mstsc and FreeRDP send Pause as Left Ctrl with KBDFLAGS_EXTENDED1, then
    /// 0x45 (MS-RDPBCGR 2.2.8.1.1.3.1.1.1). The server library passes on only
    /// the extended flag, so Pause looks like Ctrl+Num Lock, which Windows
    /// also reads as Pause. Pause does not toggle Num Lock.
    ///
    /// A held key repeats its key-down (typematic) until the key-up: only the
    /// first press toggles, as on Windows.
    pub(super) fn key(&mut self, pressed: bool) -> bool {
        if !pressed {
            return std::mem::take(&mut self.key_down);
        }
        if self.key_down {
            return true;
        }
        if self.left_ctrl {
            return false;
        }
        self.on = !self.on;
        self.key_down = true;
        true
    }

    /// RDP Synchronize: the client's Num Lock state; all keys are up.
    pub(super) fn synchronize(&mut self, on: bool) {
        self.on = on;
        self.left_ctrl = false;
    }

    /// The connection ended: the Num Lock key and Left Ctrl are no longer
    /// down. The state stays.
    pub(super) fn forget_key(&mut self) {
        self.key_down = false;
        self.left_ctrl = false;
    }
}

/// The keycode each held keypad key went down as. With Num Lock the keypad
/// 4 is keypad 4 or Left arrow; when Num Lock changes while the key is held,
/// its key-up must still release the keycode that went down.
#[derive(Debug, Default)]
pub(super) struct KeypadKeys {
    down: std::collections::HashMap<u8, u16>,
}

impl KeypadKeys {
    /// The keycode to post for this keypad event. `vk` is the keycode for
    /// the current Num Lock state. An auto-repeat keeps the first keycode.
    pub(super) fn route(&mut self, scancode: u8, down: bool, vk: u16) -> u16 {
        if down {
            *self.down.entry(scancode).or_insert(vk)
        } else {
            self.down.remove(&scancode).unwrap_or(vk)
        }
    }

    /// Forget all held keys (their key-ups were posted by `release_all`).
    pub(super) fn clear(&mut self) {
        self.down.clear();
    }
}

/// RDP scancode of Tab (non-extended).
const SCANCODE_TAB: u8 = 0x0F;

/// How long after its Tab key-up a Synchronize still counts as a focus-in.
/// Measured at the server: mstsc (Windows 10) sends the Synchronize 0.1-1 ms
/// after the Tab key-up, FreeRDP 3 0.2 ms. guacd sends its lock Synchronize
/// only with the next key, a keystroke later, so a typed Tab followed by such
/// a Synchronize is not taken for a focus-in.
pub(super) const FOCUS_IN_WINDOW_MS: u64 = 20;

/// Tells a focus-in Synchronize from one that only changes a lock state.
///
/// MS-RDPBCGR 2.2.8.1.1.3.1.1.5 says a Synchronize sets all keys up, and the
/// client then sends key-downs for the keys still down. Clients do not all
/// work that way:
/// - mstsc and FreeRDP send it when their window gets the focus back, as Tab
///   up, Synchronize (mstsc: with the modifier key-ups after it and a key-down
///   for a modifier still held). mstsc does not send the key-ups of keys
///   released in another window, so those keys must be released here.
/// - guacd also sends it in the middle of typing, when the next key needs
///   another lock state (guacamole-server src/protocols/rdp/keyboard.c
///   `guac_rdp_keyboard_update_locks`), without a Tab up and without sending
///   the held keys again. Releasing there would let go of a Ctrl the user
///   still holds.
///
/// So the keys are released only on a Synchronize that follows a Tab key-up
/// within `FOCUS_IN_WINDOW_MS`, with no key-down in between.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct FocusIn {
    /// When the last Tab key-up came, if no key went down after it.
    tab_up_ms: Option<u64>,
}

impl FocusIn {
    /// Every scancode key event.
    pub(super) fn note_key(&mut self, scancode: u8, extended: bool, pressed: bool, now_ms: u64) {
        if pressed {
            self.tab_up_ms = None;
        } else if scancode == SCANCODE_TAB && !extended {
            self.tab_up_ms = Some(now_ms);
        }
    }

    /// Every Unicode key event.
    pub(super) fn note_unicode(&mut self, pressed: bool) {
        if pressed {
            self.tab_up_ms = None;
        }
    }

    /// A Synchronize: true when it is a focus-in, so the held keys go up.
    pub(super) fn synchronize(&mut self, now_ms: u64) -> bool {
        self.tab_up_ms
            .take()
            .is_some_and(|t| now_ms.saturating_sub(t) <= FOCUS_IN_WINDOW_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_synchronize_right_after_a_tab_up_is_a_focus_in() {
        let mut f = FocusIn::default();
        f.note_key(SCANCODE_TAB, false, false, 1_000);
        assert!(f.synchronize(1_000 + FOCUS_IN_WINDOW_MS));
        // Once only: the next Synchronize (mstsc sends several) needs its own
        // Tab up.
        assert!(!f.synchronize(1_000 + FOCUS_IN_WINDOW_MS));
    }

    #[test]
    fn a_late_synchronize_is_not_a_focus_in() {
        let mut f = FocusIn::default();
        f.note_key(SCANCODE_TAB, false, false, 1_000);
        assert!(!f.synchronize(1_000 + FOCUS_IN_WINDOW_MS + 1));
    }

    #[test]
    fn a_synchronize_without_a_tab_up_is_not_a_focus_in() {
        // guacd: a lock Synchronize in the middle of typing.
        let mut f = FocusIn::default();
        assert!(!f.synchronize(5));
        f.note_key(0x1D, false, true, 10); // Ctrl down
        f.note_key(0x1E, false, false, 11); // A up
        assert!(!f.synchronize(12));
        // Right Ctrl + 0x0F extended is not Tab.
        f.note_key(SCANCODE_TAB, true, false, 13);
        assert!(!f.synchronize(14));
    }

    #[test]
    fn a_key_down_after_the_tab_up_cancels_the_focus_in() {
        let mut f = FocusIn::default();
        f.note_key(SCANCODE_TAB, false, false, 1);
        f.note_key(0x1E, false, true, 2);
        assert!(!f.synchronize(3));

        f.note_key(SCANCODE_TAB, false, false, 4);
        f.note_unicode(false);
        assert!(f.synchronize(5), "a Unicode key-up keeps it");

        f.note_key(SCANCODE_TAB, false, false, 6);
        f.note_unicode(true);
        assert!(!f.synchronize(7), "a Unicode key-down cancels it");
    }

    #[test]
    fn num_lock_starts_on_and_follows_synchronize() {
        let mut n = NumLock::default();
        assert!(n.is_on());
        n.synchronize(false);
        assert!(!n.is_on());
        n.synchronize(true);
        assert!(n.is_on());
    }

    #[test]
    fn num_lock_key_toggles_on_press_only() {
        let mut n = NumLock::default();
        assert!(n.key(true));
        assert!(!n.is_on());
        assert!(n.key(false));
        assert!(!n.is_on());
        assert!(n.key(true));
        assert!(n.is_on());
    }

    /// A held Num Lock: the client repeats the key-down (typematic) until the
    /// key-up. Only the first press toggles, as on Windows.
    #[test]
    fn num_lock_auto_repeat_toggles_once() {
        let mut n = NumLock::default();
        assert!(n.key(true));
        assert!(!n.is_on());
        for _ in 0..5 {
            assert!(n.key(true), "a repeat belongs to the held key");
            assert!(!n.is_on(), "a repeat does not toggle");
        }
        assert!(n.key(false));
        assert!(!n.is_on());
        assert!(n.key(true), "a new press toggles again");
        assert!(n.is_on());
    }

    #[test]
    fn a_release_without_a_press_is_not_num_lock() {
        let mut n = NumLock::default();
        assert!(!n.key(false));
        assert!(n.key(true));
        n.forget_key();
        assert!(!n.key(false), "the connection end forgot the press");
        assert!(!n.is_on(), "the state stays");
    }

    /// mstsc Pause: Left Ctrl (EXTENDED1) down, 0x45 down, Ctrl up, 0x45 up.
    #[test]
    fn pause_is_not_num_lock() {
        let mut n = NumLock::default();
        n.note_scancode(0x1D, false, true);
        assert!(!n.key(true), "Pause is not the Num Lock key");
        n.note_scancode(0x1D, false, false);
        assert!(!n.key(false));
        assert!(n.is_on(), "Pause does not toggle Num Lock");
        // The next Num Lock press is Num Lock again.
        assert!(n.key(true));
        assert!(!n.is_on());
    }

    #[test]
    fn right_ctrl_is_not_the_pause_prefix() {
        let mut n = NumLock::default();
        n.note_scancode(0x1D, true, true);
        assert!(n.key(true));
        assert!(!n.is_on());
    }

    #[test]
    fn synchronize_forgets_a_held_left_ctrl() {
        let mut n = NumLock::default();
        n.note_scancode(0x1D, false, true);
        n.synchronize(true);
        assert!(n.key(true), "Ctrl went up with the Synchronize");
    }

    #[test]
    fn a_keypad_key_up_posts_the_keycode_of_its_down() {
        let mut k = KeypadKeys::default();
        // Keypad 4 down with Num Lock off: Left arrow.
        assert_eq!(k.route(0x4B, true, 0x7B), 0x7B);
        // Num Lock goes on while it is held: the repeat and the up stay Left.
        assert_eq!(k.route(0x4B, true, 0x56), 0x7B);
        assert_eq!(k.route(0x4B, false, 0x56), 0x7B);
        // The next press follows the new state.
        assert_eq!(k.route(0x4B, true, 0x56), 0x56);
        k.clear();
        // A key-up with no recorded down posts the current keycode.
        assert_eq!(k.route(0x4B, false, 0x7B), 0x7B);
    }
}
