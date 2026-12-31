//! Ask macOS about Screen Recording access.
//!
//! core-graphics 0.24 has these calls too, but declares them as returning
//! `boolean_t` (4 bytes) and compares that with 1. They return a C `bool`: on
//! x86_64 only the lowest byte is defined, and the others can hold leftovers.
//! A grant then reads as a denial on Intel Macs. Fixed in core-graphics 0.25.

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// Whether this process has access. Never shows a dialog.
pub(super) fn preflight() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Ask for access. Can show the system dialog and block while it is open.
pub(super) fn request() -> bool {
    unsafe { CGRequestScreenCaptureAccess() }
}
