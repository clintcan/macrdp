//! One reading of an on/off setting, for `config.env` keys and the
//! environment variables they are bridged to.
//!
//! Before 0.19.3 each place had its own list: a `config.env` key was on only
//! for `1` (so `ENABLE_H264=true` turned H.264 off), `MACRDP_BLANK_RECOVERY`
//! was off only for `0` or `false` (so `off` left blank recovery on), and
//! `MACRDP_AUTO_RECONNECT` only for `0`, `false` or `FALSE`.

/// `Some(true)` for `1`, `true`, `yes`, `on`; `Some(false)` for `0`, `false`,
/// `no`, `off` (any case, surrounding whitespace ignored); `None` for anything
/// else, including an empty value, which callers treat as "not set".
pub fn parse(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// An on/off environment variable: its value if [`parse`] recognises it,
/// `default` when it is unset or not recognised.
pub fn env(name: &str, default: bool) -> bool {
    std::env::var(name)
        .ok()
        .and_then(|v| parse(&v))
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognised_spellings() {
        for v in ["1", "true", "TRUE", "Yes", "on", " ON "] {
            assert_eq!(parse(v), Some(true), "{v:?}");
        }
        for v in ["0", "false", "False", "no", "OFF", "\toff"] {
            assert_eq!(parse(v), Some(false), "{v:?}");
        }
        for v in ["", " ", "2", "enabled", "y", "1 # note", "auto"] {
            assert_eq!(parse(v), None, "{v:?}");
        }
    }
}
