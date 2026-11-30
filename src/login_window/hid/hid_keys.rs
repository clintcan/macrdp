//! PS/2 set-1 scancode (plus the RDP extended flag) to USB HID usage
//! (Keyboard/Keypad page 0x07).
//!
//! This is the standard positional mapping (Microsoft's "Keyboard Scan Code
//! Specification" and the USB HID Usage Tables). The login window's own input
//! source turns usages into characters, so a non-US client typing on a non-US
//! login window gets the right characters. Pure data, no FFI.

/// First and last HID modifier usages (Left Control .. Right GUI). They go in
/// the report's modifier byte, bit `usage - 0xE0`, never in the key array.
pub const MODIFIER_FIRST: u16 = 0xE0;
pub const MODIFIER_LAST: u16 = 0xE7;

/// Caps Lock's usage, tapped by the Synchronize handling.
pub const CAPS_LOCK: u16 = 0x39;

/// The HID usage for a scancode, or `None` when it has no keyboard-page
/// usage (unknown codes, the E0 2A "fake shift" some clients send, media
/// keys that live on the consumer page).
pub fn scancode_to_usage(scancode: u8, extended: bool) -> Option<u16> {
    let entry = if extended {
        EXTENDED_TABLE[usize::from(scancode)]
    } else {
        NORMAL_TABLE[usize::from(scancode)]
    };
    (entry != 0).then_some(u16::from(entry))
}

/// The modifier-byte bit for a modifier usage (0xE0..=0xE7), else `None`.
pub fn modifier_bit(usage: u16) -> Option<u8> {
    (MODIFIER_FIRST..=MODIFIER_LAST)
        .contains(&usage)
        .then(|| 1u8 << (usage - MODIFIER_FIRST))
}

// 0 = no mapping (usage 0 is "no event" in HID, so it can't be a real entry).
// Every usage on page 7 we need is below 0x100, so the tables are u8.
const NORMAL_TABLE: [u8; 256] = build_normal();
const EXTENDED_TABLE: [u8; 256] = build_extended();

const fn build_normal() -> [u8; 256] {
    let mut t = [0u8; 256];
    t[0x01] = 0x29; // Escape
                    // 1..9 → 0x1E..0x26, 0 → 0x27
    let mut i = 0;
    while i < 9 {
        t[0x02 + i] = 0x1E + i as u8;
        i += 1;
    }
    t[0x0B] = 0x27; // 0
    t[0x0C] = 0x2D; // - _
    t[0x0D] = 0x2E; // = +
    t[0x0E] = 0x2A; // Backspace
    t[0x0F] = 0x2B; // Tab
    t[0x10] = 0x14; // Q
    t[0x11] = 0x1A; // W
    t[0x12] = 0x08; // E
    t[0x13] = 0x15; // R
    t[0x14] = 0x17; // T
    t[0x15] = 0x1C; // Y
    t[0x16] = 0x18; // U
    t[0x17] = 0x0C; // I
    t[0x18] = 0x12; // O
    t[0x19] = 0x13; // P
    t[0x1A] = 0x2F; // [ {
    t[0x1B] = 0x30; // ] }
    t[0x1C] = 0x28; // Return
    t[0x1D] = 0xE0; // Left Control
    t[0x1E] = 0x04; // A
    t[0x1F] = 0x16; // S
    t[0x20] = 0x07; // D
    t[0x21] = 0x09; // F
    t[0x22] = 0x0A; // G
    t[0x23] = 0x0B; // H
    t[0x24] = 0x0D; // J
    t[0x25] = 0x0E; // K
    t[0x26] = 0x0F; // L
    t[0x27] = 0x33; // ; :
    t[0x28] = 0x34; // ' "
    t[0x29] = 0x35; // ` ~ (left of 1)
    t[0x2A] = 0xE1; // Left Shift
    t[0x2B] = 0x31; // \ | (ISO: the key left of Return; macOS treats it the same)
    t[0x2C] = 0x1D; // Z
    t[0x2D] = 0x1B; // X
    t[0x2E] = 0x06; // C
    t[0x2F] = 0x19; // V
    t[0x30] = 0x05; // B
    t[0x31] = 0x11; // N
    t[0x32] = 0x10; // M
    t[0x33] = 0x36; // , <
    t[0x34] = 0x37; // . >
    t[0x35] = 0x38; // / ?
    t[0x36] = 0xE5; // Right Shift
    t[0x37] = 0x55; // Keypad *
    t[0x38] = 0xE2; // Left Alt (Option)
    t[0x39] = 0x2C; // Space
    t[0x3A] = 0x39; // Caps Lock
                    // F1..F10 → 0x3A..0x43
    let mut f = 0;
    while f < 10 {
        t[0x3B + f] = 0x3A + f as u8;
        f += 1;
    }
    t[0x45] = 0x53; // Num Lock (Keypad Clear on a Mac)
    t[0x46] = 0x47; // Scroll Lock
    t[0x47] = 0x5F; // Keypad 7
    t[0x48] = 0x60; // Keypad 8
    t[0x49] = 0x61; // Keypad 9
    t[0x4A] = 0x56; // Keypad -
    t[0x4B] = 0x5C; // Keypad 4
    t[0x4C] = 0x5D; // Keypad 5
    t[0x4D] = 0x5E; // Keypad 6
    t[0x4E] = 0x57; // Keypad +
    t[0x4F] = 0x59; // Keypad 1
    t[0x50] = 0x5A; // Keypad 2
    t[0x51] = 0x5B; // Keypad 3
    t[0x52] = 0x62; // Keypad 0
    t[0x53] = 0x63; // Keypad .
    t[0x54] = 0x46; // Alt+SysRq → Print Screen
    t[0x56] = 0x64; // ISO <> key left of Z (Non-US \ |)
    t[0x57] = 0x44; // F11
    t[0x58] = 0x45; // F12
    t[0x59] = 0x67; // Keypad =
                    // F13..F23 → 0x68..0x72 (scancodes 0x64..0x6E), F24 at 0x76
    let mut g = 0;
    while g < 11 {
        t[0x64 + g] = 0x68 + g as u8;
        g += 1;
    }
    t[0x76] = 0x73; // F24
    t[0x70] = 0x88; // Katakana/Hiragana (International2)
    t[0x71] = 0x91; // Hanja (LANG2)
    t[0x72] = 0x90; // Han/Yeong (LANG1)
    t[0x73] = 0x87; // JIS Ro, ABNT2 /? (International1)
    t[0x79] = 0x8A; // Henkan (International4)
    t[0x7B] = 0x8B; // Muhenkan (International5)
    t[0x7D] = 0x89; // JIS Yen (International3)
    t[0x7E] = 0x85; // ABNT2 keypad . (Keypad Comma)
    t[0xF1] = 0x91; // Hanja, as some clients send it (LANG2)
    t[0xF2] = 0x90; // Hangul, as some clients send it (LANG1)
    t
}

const fn build_extended() -> [u8; 256] {
    let mut t = [0u8; 256];
    t[0x1C] = 0x58; // Keypad Enter
    t[0x1D] = 0xE4; // Right Control
    t[0x35] = 0x54; // Keypad /
    t[0x37] = 0x46; // Print Screen
    t[0x38] = 0xE6; // Right Alt (Option)
    t[0x45] = 0x53; // Num Lock (Windows reports it extended)
    t[0x46] = 0x48; // Ctrl+Break → Pause
    t[0x47] = 0x4A; // Home
    t[0x48] = 0x52; // Up
    t[0x49] = 0x4B; // Page Up
    t[0x4B] = 0x50; // Left
    t[0x4D] = 0x4F; // Right
    t[0x4F] = 0x4D; // End
    t[0x50] = 0x51; // Down
    t[0x51] = 0x4E; // Page Down
    t[0x52] = 0x49; // Insert
    t[0x53] = 0x4C; // Delete (forward)
    t[0x5B] = 0xE3; // Left GUI (Windows → Command)
    t[0x5C] = 0xE7; // Right GUI
    t[0x5D] = 0x65; // Application (Menu)
    t[0x5E] = 0x66; // Power
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_and_punctuation_map() {
        assert_eq!(scancode_to_usage(0x1E, false), Some(0x04)); // A
        assert_eq!(scancode_to_usage(0x2C, false), Some(0x1D)); // Z
        assert_eq!(scancode_to_usage(0x10, false), Some(0x14)); // Q
        assert_eq!(scancode_to_usage(0x02, false), Some(0x1E)); // 1
        assert_eq!(scancode_to_usage(0x0A, false), Some(0x26)); // 9
        assert_eq!(scancode_to_usage(0x0B, false), Some(0x27)); // 0
        assert_eq!(scancode_to_usage(0x29, false), Some(0x35)); // `
        assert_eq!(scancode_to_usage(0x35, false), Some(0x38)); // /
        assert_eq!(scancode_to_usage(0x1C, false), Some(0x28)); // Return
        assert_eq!(scancode_to_usage(0x39, false), Some(0x2C)); // Space
    }

    #[test]
    fn every_letter_maps_to_its_usage() {
        // QWERTY rows: scancode order → letter.
        let rows: [(u8, &str); 3] = [(0x10, "qwertyuiop"), (0x1E, "asdfghjkl"), (0x2C, "zxcvbnm")];
        for (first, letters) in rows {
            for (i, ch) in letters.bytes().enumerate() {
                let usage = 0x04 + u16::from(ch - b'a');
                assert_eq!(
                    scancode_to_usage(first + i as u8, false),
                    Some(usage),
                    "{}",
                    ch as char
                );
            }
        }
    }

    #[test]
    fn function_keys_f1_to_f24() {
        let codes: [u8; 24] = [
            0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58, 0x64, 0x65,
            0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x76,
        ];
        for (i, sc) in codes.into_iter().enumerate() {
            let want = if i < 12 {
                0x3A + i as u16
            } else {
                0x68 + (i as u16 - 12)
            };
            assert_eq!(scancode_to_usage(sc, false), Some(want), "F{}", i + 1);
        }
    }

    #[test]
    fn modifiers_left_and_right() {
        assert_eq!(scancode_to_usage(0x1D, false), Some(0xE0)); // LCtrl
        assert_eq!(scancode_to_usage(0x2A, false), Some(0xE1)); // LShift
        assert_eq!(scancode_to_usage(0x38, false), Some(0xE2)); // LAlt
        assert_eq!(scancode_to_usage(0x5B, true), Some(0xE3)); // LWin
        assert_eq!(scancode_to_usage(0x1D, true), Some(0xE4)); // RCtrl
        assert_eq!(scancode_to_usage(0x36, false), Some(0xE5)); // RShift
        assert_eq!(scancode_to_usage(0x38, true), Some(0xE6)); // RAlt
        assert_eq!(scancode_to_usage(0x5C, true), Some(0xE7)); // RWin
        assert_eq!(modifier_bit(0xE0), Some(0x01));
        assert_eq!(modifier_bit(0xE3), Some(0x08));
        assert_eq!(modifier_bit(0xE7), Some(0x80));
        assert_eq!(modifier_bit(0x04), None);
    }

    #[test]
    fn extended_flag_selects_navigation_over_keypad() {
        assert_eq!(scancode_to_usage(0x48, false), Some(0x60)); // Keypad 8
        assert_eq!(scancode_to_usage(0x48, true), Some(0x52)); // Up
        assert_eq!(scancode_to_usage(0x50, true), Some(0x51)); // Down
        assert_eq!(scancode_to_usage(0x4B, true), Some(0x50)); // Left
        assert_eq!(scancode_to_usage(0x4D, true), Some(0x4F)); // Right
        assert_eq!(scancode_to_usage(0x47, true), Some(0x4A)); // Home
        assert_eq!(scancode_to_usage(0x4F, true), Some(0x4D)); // End
        assert_eq!(scancode_to_usage(0x49, true), Some(0x4B)); // PgUp
        assert_eq!(scancode_to_usage(0x51, true), Some(0x4E)); // PgDn
        assert_eq!(scancode_to_usage(0x52, true), Some(0x49)); // Insert
        assert_eq!(scancode_to_usage(0x53, true), Some(0x4C)); // Delete
        assert_eq!(scancode_to_usage(0x1C, true), Some(0x58)); // Keypad Enter
        assert_eq!(scancode_to_usage(0x35, true), Some(0x54)); // Keypad /
    }

    #[test]
    fn keypad_cluster() {
        let pad = [
            (0x47, 0x5F),
            (0x48, 0x60),
            (0x49, 0x61),
            (0x4B, 0x5C),
            (0x4C, 0x5D),
            (0x4D, 0x5E),
            (0x4F, 0x59),
            (0x50, 0x5A),
            (0x51, 0x5B),
            (0x52, 0x62),
            (0x53, 0x63),
            (0x37, 0x55),
            (0x4A, 0x56),
            (0x4E, 0x57),
            (0x59, 0x67),
            (0x45, 0x53),
        ];
        for (sc, usage) in pad {
            assert_eq!(scancode_to_usage(sc, false), Some(usage), "0x{sc:02X}");
        }
    }

    #[test]
    fn international_keys() {
        assert_eq!(scancode_to_usage(0x56, false), Some(0x64)); // ISO <>
        assert_eq!(scancode_to_usage(0x73, false), Some(0x87)); // Ro
        assert_eq!(scancode_to_usage(0x7D, false), Some(0x89)); // Yen
        assert_eq!(scancode_to_usage(0x70, false), Some(0x88)); // Kana
        assert_eq!(scancode_to_usage(0x79, false), Some(0x8A)); // Henkan
        assert_eq!(scancode_to_usage(0x7B, false), Some(0x8B)); // Muhenkan
        assert_eq!(scancode_to_usage(0x7E, false), Some(0x85)); // ABNT2 keypad
        assert_eq!(scancode_to_usage(0x72, false), Some(0x90)); // LANG1
        assert_eq!(scancode_to_usage(0x71, false), Some(0x91)); // LANG2
    }

    #[test]
    fn unmapped_codes_return_none() {
        assert_eq!(scancode_to_usage(0x00, false), None);
        assert_eq!(scancode_to_usage(0xFF, false), None);
        assert_eq!(scancode_to_usage(0x2A, true), None); // E0 2A fake shift
        assert_eq!(scancode_to_usage(0x5B, false), None);
        assert_eq!(scancode_to_usage(0x00, true), None);
    }

    #[test]
    fn caps_lock_constant_matches_the_table() {
        assert_eq!(scancode_to_usage(0x3A, false), Some(CAPS_LOCK));
    }
}
