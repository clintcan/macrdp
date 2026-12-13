//! A session event tap filters ordinary console input while leaving our
//! own posted events alone. Secure input and system shortcuts can bypass
//! session taps. This is not an independent login session.
use anyhow::{ensure, Result};
use core_foundation::base::CFRelease;
use std::ffi::c_void;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::thread;
use std::time::Duration;

type Ref = *mut c_void;
extern "C" {
    fn CGEventTapCreate(
        location: u32,
        placement: u32,
        options: u32,
        mask: u64,
        callback: extern "C" fn(Ref, u32, Ref, Ref) -> Ref,
        context: Ref,
    ) -> Ref;
    fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    fn CGEventTapIsEnabled(tap: Ref) -> bool;
    fn CFMachPortCreateRunLoopSource(allocator: Ref, port: Ref, order: isize) -> Ref;
    fn CFMachPortInvalidate(port: Ref);
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(runloop: Ref, source: Ref, mode: Ref);
    fn CFRunLoopRunInMode(mode: Ref, seconds: f64, return_after_source: u8) -> i32;
    static kCFRunLoopDefaultMode: Ref;
}

extern "C" fn filter(_: Ref, kind: u32, event: Ref, _: Ref) -> Ref {
    // Disabled notifications carry no event. Field 41 is
    // kCGEventSourceUnixProcessID. Never read keycodes or text.
    if event.is_null()
        || kind >= u32::MAX - 1
        || unsafe { CGEventGetIntegerValueField(event, 41) } == i64::from(std::process::id())
    {
        event
    } else {
        std::ptr::null_mut()
    }
}

pub struct Filter {
    active: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Filter {
    pub fn start() -> Result<Self> {
        let active = Arc::new(AtomicBool::new(true));
        let running = active.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("macrdp-local-input".into())
            .spawn(move || unsafe {
                // Mouse buttons, motion, drag, keyboard, flags, scroll, tablet
                // and other buttons. kCGSessionEventTap, head insert, active.
                let mask = (1..=12)
                    .chain(22..=27)
                    .fold(0u64, |bits, n| bits | (1u64 << n));
                let tap = CGEventTapCreate(1, 0, 0, mask, filter, std::ptr::null_mut());
                if tap.is_null() {
                    return;
                }
                let source = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), tap, 0);
                if !source.is_null() {
                    CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
                    if CGEventTapIsEnabled(tap) && tx.send(()).is_ok() {
                        while running.load(Ordering::Acquire) && CGEventTapIsEnabled(tap) {
                            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0);
                        }
                    }
                    CFRelease(source);
                }
                running.store(false, Ordering::Release);
                CFMachPortInvalidate(tap);
                CFRelease(tap);
            })?;
        let guard = Self {
            active,
            worker: Some(worker),
        };
        ensure!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "cannot filter console input; check Accessibility permission"
        );
        Ok(guard)
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
