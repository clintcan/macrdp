//! Login-window input through a virtual HID keyboard and mouse.
//!
//! Posted CGEvents never reach the logged-out login window, but the
//! Karabiner DriverKit virtual keyboard and mouse do. Their client library is
//! header-only C++23 on asio, so it lives in a separate helper process,
//! `packaging/macrdp-vhid`, and this module drives it over a small stdin
//! protocol. [`HidInputHandler`] implements the same `RdpServerInputHandler`
//! seam as the CGEvent handler, so `--login-window` mode uses it in place of
//! `input::MacInputHandler`.
//!
//! One concern per file:
//! - `hid_keys`: PS/2 set-1 scancode to HID usage table.
//! - `us_layout`: character to US-layout key (RDP Unicode input).
//! - `keyboard`: held-key state and report building, Caps Lock sync.
//! - `pointer`: client-to-display pointer mapping, buttons and wheel.
//! - `protocol`: the helper's wire format.
//! - `helper`: runs and feeds the helper process.
//! - `platform`: the few macOS calls (warp, cursor, Caps Lock via IOKit).
//! - `handler`: the input handler itself.
//!
//! Everything but `platform`'s macOS half is plain Rust and tested on
//! every platform.

mod handler;
mod helper;
mod hid_keys;
mod keyboard;
mod platform;
mod pointer;
mod protocol;
mod us_layout;

pub use handler::{HidInputHandler, HidInputRelease};

#[cfg(test)]
mod test_support;
