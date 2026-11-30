//! US-layout character to HID key press, for RDP Unicode keyboard events.
//!
//! The virtual keyboard can only press keys, so a character becomes the key that types it
//! on a US layout, with or without Shift. A character outside that set has no
//! mapping and the caller drops it (and counts it, never logs it: a password
//! may pass through here).

/// A key press that types one character on a US layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsKey {
    pub usage: u16,
    pub shift: bool,
}

const fn key(usage: u16, shift: bool) -> Option<UsKey> {
    Some(UsKey { usage, shift })
}

/// The US-layout key for a UTF-16 unit, or `None`.
pub fn map_char(unit: u16) -> Option<UsKey> {
    let c = char::from_u32(u32::from(unit))?;
    match c {
        'a'..='z' => key(0x04 + (c as u16 - 'a' as u16), false),
        'A'..='Z' => key(0x04 + (c as u16 - 'A' as u16), true),
        '1'..='9' => key(0x1E + (c as u16 - '1' as u16), false),
        '0' => key(0x27, false),
        '!' => key(0x1E, true),
        '@' => key(0x1F, true),
        '#' => key(0x20, true),
        '$' => key(0x21, true),
        '%' => key(0x22, true),
        '^' => key(0x23, true),
        '&' => key(0x24, true),
        '*' => key(0x25, true),
        '(' => key(0x26, true),
        ')' => key(0x27, true),
        '\r' | '\n' => key(0x28, false),
        '\t' => key(0x2B, false),
        ' ' => key(0x2C, false),
        '-' => key(0x2D, false),
        '_' => key(0x2D, true),
        '=' => key(0x2E, false),
        '+' => key(0x2E, true),
        '[' => key(0x2F, false),
        '{' => key(0x2F, true),
        ']' => key(0x30, false),
        '}' => key(0x30, true),
        '\\' => key(0x31, false),
        '|' => key(0x31, true),
        ';' => key(0x33, false),
        ':' => key(0x33, true),
        '\'' => key(0x34, false),
        '"' => key(0x34, true),
        '`' => key(0x35, false),
        '~' => key(0x35, true),
        ',' => key(0x36, false),
        '<' => key(0x36, true),
        '.' => key(0x37, false),
        '>' => key(0x37, true),
        '/' => key(0x38, false),
        '?' => key(0x38, true),
        _ => None,
    }
}

/// True for the letter keys (A..Z), the only ones Caps Lock changes.
pub fn is_letter_usage(usage: u16) -> bool {
    (0x04..=0x1D).contains(&usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(c: char) -> Option<UsKey> {
        map_char(c as u16)
    }

    #[test]
    fn letters_and_digits() {
        assert_eq!(m('a'), key(0x04, false));
        assert_eq!(m('z'), key(0x1D, false));
        assert_eq!(m('Q'), key(0x14, true));
        assert_eq!(m('1'), key(0x1E, false));
        assert_eq!(m('0'), key(0x27, false));
    }

    #[test]
    fn shifted_digits_follow_the_number_row() {
        for (i, c) in "!@#$%^&*()".chars().enumerate() {
            assert_eq!(m(c), key(0x1E + i as u16, true), "{c}");
        }
    }

    #[test]
    fn punctuation_pairs_share_a_key() {
        for (plain, shifted) in [
            ('-', '_'),
            ('=', '+'),
            ('[', '{'),
            (']', '}'),
            ('\\', '|'),
            (';', ':'),
            ('\'', '"'),
            ('`', '~'),
            (',', '<'),
            ('.', '>'),
            ('/', '?'),
        ] {
            let p = m(plain).unwrap();
            let s = m(shifted).unwrap();
            assert_eq!(p.usage, s.usage);
            assert!(!p.shift && s.shift);
        }
    }

    #[test]
    fn whitespace() {
        assert_eq!(m(' ').unwrap().usage, 0x2C);
        assert_eq!(m('\t').unwrap().usage, 0x2B);
        assert_eq!(m('\r').unwrap().usage, 0x28);
    }

    #[test]
    fn unmappable_characters() {
        assert_eq!(m('é'), None);
        assert_eq!(m('€'), None);
        assert_eq!(map_char(0xD83D), None); // lone surrogate
        assert_eq!(map_char(0x0007), None); // control
    }

    #[test]
    fn every_printable_ascii_maps() {
        for b in 0x20u16..0x7F {
            assert!(map_char(b).is_some(), "0x{b:02X}");
        }
    }

    #[test]
    fn letter_usages() {
        assert!(is_letter_usage(0x04));
        assert!(is_letter_usage(0x1D));
        assert!(!is_letter_usage(0x1E));
        assert!(!is_letter_usage(0x2C));
    }
}
