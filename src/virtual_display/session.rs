//! One set of virtual displays per live desktop. Capture borrows these during
//! setup. The disconnect watcher restores overlays before releasing the set.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};

use super::{PrimaryOverride, VirtualDisplay};
use crate::multi_monitor::{ActiveMonitors, ExtraDisplays};

/// The configured target lives longer than a connection. The input and
/// audio handlers follow it, including any id change after sleep.
#[derive(Clone, Debug, Default)]
pub struct DisplayTarget(Arc<AtomicU32>);

impl DisplayTarget {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn id(&self) -> Option<u32> {
        let id = self.0.load(Ordering::Acquire);
        (id != 0).then(|| super::current_id(id))
    }

    #[cfg(target_os = "macos")]
    pub fn is_ready(&self) -> bool {
        self.0.load(Ordering::Acquire) != 0
    }

    pub fn clear(&self) {
        self.publish(0);
    }

    fn publish(&self, id: u32) {
        self.0.store(id, Ordering::Release);
        #[cfg(target_os = "macos")]
        crate::switcher_hud::set_display_id(id);
    }
}

/// A fresh snapshot is needed on each connection. A dock, monitor or the
/// user's choice of main display may have changed while the server was idle.
pub struct AttachedDisplays {
    pub primary: Arc<Mutex<VirtualDisplay>>,
    pub extras: Option<Arc<Mutex<ExtraDisplays>>>,
    pub physical_main: u32,
    active_monitors: ActiveMonitors,
    target: DisplayTarget,
    promotion: Option<Arc<Mutex<Option<PrimaryOverride>>>>,
    // Drop after the handles, so WindowServer sees the physical screens alone.
    layout: crate::main_display::OriginalLayout,
}

impl AttachedDisplays {
    #[allow(clippy::too_many_arguments)]
    pub fn attach(
        (width, height): (u16, u16),
        hidpi: bool,
        scale: u32,
        target: DisplayTarget,
        active_monitors: ActiveMonitors,
        promotion: Option<Arc<Mutex<Option<PrimaryOverride>>>>,
        multi_monitor: bool,
        main_while_connected: bool,
    ) -> Result<Self> {
        let layout = crate::main_display::OriginalLayout::snapshot();
        let physical_main = layout.main;
        crate::main_display::set_physical_main(physical_main);

        // New virtual displays created at the boosted QoS of Tokio's workers
        // have stayed invisible to SCK for a minute. Use a default-QoS thread,
        // and join it before returning so cancellation can't orphan a display.
        let vd = std::thread::Builder::new()
            .name("macrdp-display".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                unsafe {
                    unsafe extern "C" {
                        fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
                    }
                    pthread_set_qos_class_self_np(0x15, 0); // QOS_CLASS_DEFAULT
                }
                // 60 Hz describes the panel, independent of capture cadence.
                VirtualDisplay::new(u32::from(width), u32::from(height), 60, hidpi, scale)
            })?
            .join()
            .map_err(|_| anyhow!("virtual display creation thread panicked"))??;
        let id = vd.display_id();
        if let Some(slot) = &promotion {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = PrimaryOverride::install(id)?;
        }
        tracing::info!(
            display_id = id,
            width,
            height,
            scale,
            "session virtual display attached"
        );
        Ok(Self {
            primary: Arc::new(Mutex::new(vd)),
            extras: multi_monitor.then(|| {
                Arc::new(Mutex::new(
                    ExtraDisplays::default().with_main_while_connected(main_while_connected),
                ))
            }),
            physical_main,
            active_monitors,
            target,
            promotion,
            layout,
        })
    }

    /// Use the Linux unit struct to exercise the real session watcher
    /// without ever creating a display or touching WindowServer.
    #[cfg(all(test, not(target_os = "macos")))]
    pub fn stub() -> Self {
        Self {
            primary: Arc::new(Mutex::new(VirtualDisplay)),
            extras: None,
            physical_main: 0,
            active_monitors: Arc::default(),
            target: DisplayTarget::default(),
            promotion: None,
            layout: crate::main_display::OriginalLayout::default(),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn ids(&self) -> Vec<u32> {
        let mut ids = vec![self.id()];
        if let Some(extras) = &self.extras {
            ids.extend(extras.lock().unwrap_or_else(|e| e.into_inner()).ids());
        }
        ids
    }

    #[cfg(target_os = "macos")]
    pub fn preserve_extended(&self) {
        self.layout.preserve_extended(&self.ids());
    }

    // Only acknowledge a menu request after the display owner has exited
    // and WindowServer confirms removal. A failed query is not confirmation.
    pub fn disconnect(self) -> bool {
        #[cfg(target_os = "macos")]
        let ids = self.ids();
        drop(self);
        #[cfg(target_os = "macos")]
        return super::macos::online_displays()
            .is_ok_and(|online| ids.iter().all(|id| !online.contains(id)));
        #[cfg(not(target_os = "macos"))]
        true
    }

    pub fn park(&mut self) {
        // Extra monitors belong to the client's layout, not the server.
        if let Some(extras) = &self.extras {
            extras
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .release_all();
        }
        self.target.clear();
        *self
            .active_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(target_os = "macos")]
        {
            // --make-primary lasts for the attachment, including idle time.
            if self.promotion.is_none() {
                self.preserve_extended();
            }
            self.layout.forget();
        }
    }

    pub fn resume(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.layout = crate::main_display::OriginalLayout::snapshot_without(self.id());
            self.physical_main = self.layout.main;
            crate::main_display::set_physical_main(self.physical_main);
        }
    }

    pub fn ready(&self) {
        self.target.publish(self.id());
    }

    pub fn id(&self) -> u32 {
        let id = self
            .primary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display_id();
        super::current_id(id)
    }
}

impl Drop for AttachedDisplays {
    fn drop(&mut self) {
        self.target.clear();
        *self
            .active_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(slot) = &self.promotion {
            drop(slot.lock().unwrap_or_else(|e| e.into_inner()).take());
        }
        if let Some(extras) = &self.extras {
            extras
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .release_all();
        }
        tracing::info!(display_id = self.id(), "releasing session virtual display");
        #[cfg(target_os = "macos")]
        {
            // Explicitly retire the owner even if a capture callback still
            // holds an Arc. Wait for removal before allowing the next client.
            let mut display = self.primary.lock().unwrap_or_else(|e| e.into_inner());
            let id = super::current_id(display.display_id());
            display.release_owner();
            for _ in 0..30 {
                if !super::online_display_ids().contains(&id) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if super::online_display_ids().contains(&id) {
                tracing::warn!(
                    display_id = id,
                    "virtual display still listed after owner exit"
                );
            }
        }
        #[cfg(target_os = "macos")]
        super::ID_REMAP
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run only on a disposable macOS desktop. This uses the real
    /// CGVirtualDisplay API and the test-only macT product identifier.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "attaches real displays and changes their modes"]
    fn session_display_windowserver_cycles() {
        use core_graphics::display::CGDisplay;
        use std::time::Duration;

        fn screens() -> Vec<(u32, i32, i32, u32, u32)> {
            let mut screens: Vec<_> = CGDisplay::active_displays()
                .unwrap()
                .into_iter()
                .map(|id| {
                    let b = CGDisplay::new(id).bounds();
                    (
                        id,
                        b.origin.x as i32,
                        b.origin.y as i32,
                        b.size.width as u32,
                        b.size.height as u32,
                    )
                })
                .collect();
            screens.sort_unstable();
            screens
        }

        fn profiles() -> std::collections::BTreeSet<String> {
            let entries = match std::fs::read_dir("/Library/ColorSync/Profiles/Displays") {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Default::default(),
                Err(e) => panic!("listing ColorSync display profiles: {e}"),
            };
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("macrdp-") && name.ends_with(".icc"))
                .collect()
        }

        let original = screens();
        let start = profiles();
        let target = DisplayTarget::default();
        let mut observed = std::collections::BTreeSet::new();
        for (w, h) in [
            (1200, 590),
            (600, 1252),
            (1280, 720),
            (1440, 900),
            (1920, 1080),
        ] {
            let mut displays = AttachedDisplays::attach(
                (w, h),
                false,
                1,
                target.clone(),
                Arc::default(),
                None,
                false,
                false,
            )
            .expect("creating the session display");
            displays.preserve_extended();
            displays.ready();
            let id = displays.id();
            assert_eq!(target.id(), Some(id));
            assert_eq!(displays.primary.lock().unwrap().refresh_id(), Some(id));
            assert!(screens().iter().any(|s| s.0 == id));
            assert_eq!(
                displays.primary.lock().unwrap().serial(),
                crate::virtual_display::display_serial()
            );
            for (rw, rh) in [(w, h), (h, w), (w, h)] {
                {
                    let mut vd = displays.primary.lock().unwrap();
                    if vd.mode_px() != (u32::from(rw), u32::from(rh)) {
                        vd.resize(rw.into(), rh.into(), 1)
                            .expect("changing the session mode");
                    }
                }
                displays.preserve_extended();
                assert_eq!(displays.id(), id);
                let bounds = CGDisplay::new(id).bounds();
                assert_eq!(
                    (bounds.size.width as u16, bounds.size.height as u16),
                    (rw, rh)
                );
                std::thread::sleep(Duration::from_millis(200));
                observed.extend(profiles().difference(&start).cloned());
            }
            // Default service lifetime, including an idle menu disconnect.
            displays.park();
            assert_eq!(target.id(), None);
            assert!(screens().iter().any(|s| s.0 == id));
            displays.resume();
            displays.ready();
            assert_eq!(target.id(), Some(id));
            let retained = displays.primary.clone();
            if w == 1200 {
                displays.park();
                assert!(displays.disconnect(), "menu release was not confirmed");
            } else {
                drop(displays);
            }
            assert_eq!(retained.lock().unwrap().handle_id(), 0);
            assert_eq!(target.id(), None);
            for _ in 0..40 {
                if screens() == original
                    && !crate::virtual_display::online_display_ids().contains(&id)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(screens(), original);
            assert!(!crate::virtual_display::online_display_ids().contains(&id));
            std::thread::sleep(Duration::from_millis(250));
            observed.extend(profiles().difference(&start).cloned());
            println!("WindowServer {w}x{h}: rotation and removal verified, original layout restored, {} distinct new macrdp ICC profiles", observed.len());
            assert!(
                observed.len() <= 1,
                "one stable identity accumulated multiple profiles"
            );
        }
    }

    #[test]
    fn handlers_follow_each_session_and_do_not_target_a_display_while_idle() {
        let target = DisplayTarget::default();
        let input = target.clone();
        assert_eq!(input.id(), None);
        target.publish(130_101);
        assert_eq!(input.id(), Some(130_101));
        target.publish(0);
        assert_eq!(input.id(), None);
        target.publish(130_102);
        assert_eq!(input.id(), Some(130_102));
    }
}
