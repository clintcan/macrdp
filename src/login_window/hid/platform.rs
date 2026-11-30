//! The few macOS calls the HID input path needs, behind one trait so the
//! logic above it is testable anywhere. Direct `extern "C"` FFI (small call
//! surface, see `docs/conventions.md`).
//!
//! Login-window constraints (observed on macOS 27): `CGEventSource*` calls
//! block for about a minute in the root LoginWindow agent, so Caps Lock is
//! read through IOKit (`IOHIDGetModifierLockState`), which needs no
//! WindowServer session. `CGEventCreate(NULL)` + `CGEventGetLocation` and
//! `CGWarpMouseCursorPosition` work there.

use super::pointer::Bounds;

pub trait Platform: Send + Sync {
    /// The main display's bounds in global points.
    fn main_display_bounds(&self) -> Option<Bounds>;
    /// Moves the cursor to a global point without generating events.
    ///
    /// macOS suppresses local hardware events (virtual HID included) for
    /// about 0.25 s after a warp by default, which could swallow a click
    /// right after it. `CGSetLocalEventsSuppressionInterval(0)` would lift
    /// that, but it is deliberately NOT called in login-window mode: it may
    /// block there like the `CGEventSource*` calls do.
    fn warp(&self, p: (f64, f64)) -> bool;
    /// The cursor's current global position.
    fn cursor_location(&self) -> Option<(f64, f64)>;
    /// The Mac's Caps Lock state.
    fn caps_lock(&self) -> Option<bool>;
}

/// The real thing on macOS; on other targets every call reports "unknown".
pub struct SystemPlatform;

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::{c_char, c_void};

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CGSize {
        pub width: f64,
        pub height: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CGRect {
        pub origin: CGPoint,
        pub size: CGSize,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        pub fn CGMainDisplayID() -> u32;
        pub fn CGDisplayBounds(display: u32) -> CGRect;
        pub fn CGWarpMouseCursorPosition(point: CGPoint) -> i32;
        pub fn CGEventCreate(source: *const c_void) -> *mut c_void;
        pub fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn CFRelease(cf: *const c_void);
    }

    pub type MachPort = u32;
    pub type IoObject = u32;
    pub type KernReturn = i32;
    pub const KERN_SUCCESS: KernReturn = 0;
    /// kIOMainPortDefault (MACH_PORT_NULL).
    pub const IO_MAIN_PORT_DEFAULT: MachPort = 0;
    /// kIOHIDParamConnectType.
    pub const IOHID_PARAM_CONNECT_TYPE: u32 = 1;
    /// kIOHIDCapsLockState.
    pub const IOHID_CAPS_LOCK_STATE: i32 = 1;

    extern "C" {
        /// What the `mach_task_self()` macro reads.
        pub static mach_task_self_: MachPort;
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        pub fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        pub fn IOServiceGetMatchingService(main_port: MachPort, matching: *mut c_void) -> IoObject;
        pub fn IOServiceOpen(
            service: IoObject,
            owning_task: MachPort,
            kind: u32,
            connect: *mut IoObject,
        ) -> KernReturn;
        pub fn IOServiceClose(connect: IoObject) -> KernReturn;
        pub fn IOObjectRelease(object: IoObject) -> KernReturn;
        pub fn IOHIDGetModifierLockState(
            handle: IoObject,
            selector: i32,
            state: *mut bool,
        ) -> KernReturn;
    }
}

#[cfg(target_os = "macos")]
impl Platform for SystemPlatform {
    fn main_display_bounds(&self) -> Option<Bounds> {
        // SAFETY: plain CoreGraphics getters with no pointer arguments.
        let r = unsafe { ffi::CGDisplayBounds(ffi::CGMainDisplayID()) };
        (r.size.width > 0.0 && r.size.height > 0.0).then_some((
            r.origin.x,
            r.origin.y,
            r.size.width,
            r.size.height,
        ))
    }

    fn warp(&self, p: (f64, f64)) -> bool {
        // SAFETY: takes a point by value.
        unsafe { ffi::CGWarpMouseCursorPosition(ffi::CGPoint { x: p.0, y: p.1 }) == 0 }
    }

    fn cursor_location(&self) -> Option<(f64, f64)> {
        // SAFETY: CGEventCreate(NULL) returns an owned event or NULL; it is
        // released once read.
        unsafe {
            let ev = ffi::CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let p = ffi::CGEventGetLocation(ev);
            ffi::CFRelease(ev);
            Some((p.x, p.y))
        }
    }

    fn caps_lock(&self) -> Option<bool> {
        // SAFETY: standard IOKit service lookup and open; every object
        // obtained is released or closed before returning. The matching
        // dictionary is consumed by IOServiceGetMatchingService.
        unsafe {
            let matching = ffi::IOServiceMatching(c"IOHIDSystem".as_ptr());
            if matching.is_null() {
                return None;
            }
            let service = ffi::IOServiceGetMatchingService(ffi::IO_MAIN_PORT_DEFAULT, matching);
            if service == 0 {
                return None;
            }
            let mut connect: ffi::IoObject = 0;
            let kr = ffi::IOServiceOpen(
                service,
                ffi::mach_task_self_,
                ffi::IOHID_PARAM_CONNECT_TYPE,
                &mut connect,
            );
            ffi::IOObjectRelease(service);
            if kr != ffi::KERN_SUCCESS {
                tracing::debug!(
                    kr,
                    "IOServiceOpen(IOHIDSystem) failed; Caps Lock state unknown"
                );
                return None;
            }
            let mut state = false;
            let kr =
                ffi::IOHIDGetModifierLockState(connect, ffi::IOHID_CAPS_LOCK_STATE, &mut state);
            ffi::IOServiceClose(connect);
            (kr == ffi::KERN_SUCCESS).then_some(state)
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl Platform for SystemPlatform {
    fn main_display_bounds(&self) -> Option<Bounds> {
        None
    }
    fn warp(&self, _p: (f64, f64)) -> bool {
        false
    }
    fn cursor_location(&self) -> Option<(f64, f64)> {
        None
    }
    fn caps_lock(&self) -> Option<bool> {
        None
    }
}
