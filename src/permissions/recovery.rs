//! Separate a cached preflight from evidence provided by a real video stream.
//! A fresh child never takes a screenshot and cannot grant access by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum State {
    #[default]
    Normal,
    Suspect,
    Armed,
    Trying,
    Blocked,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Gate {
    pub version: u64,
    pub state: State,
}

impl Gate {
    pub fn set(&mut self, state: State) {
        if self.state != state {
            self.version = self.version.wrapping_add(1);
            self.state = state;
        }
    }

    pub fn reject(&mut self, definite: bool) {
        // A late text error cannot downgrade a real denial or buy another try.
        let hard = definite || matches!(self.state, State::Blocked | State::Trying | State::Armed);
        self.version = self.version.wrapping_add(1);
        self.state = if hard { State::Blocked } else { State::Suspect };
    }

    pub fn reconcile(&mut self, version: u64, fresh: Option<bool>, live: bool) -> bool {
        if self.version != version {
            return false;
        }
        match fresh {
            Some(false) => self.set(State::Blocked),
            Some(true) if !live => self.set(State::Blocked),
            Some(true) if live && self.state == State::Suspect => self.set(State::Armed),
            _ => {}
        }
        true
    }

    pub fn begin(&mut self, live: bool) -> Result<Option<u64>, ()> {
        match self.state {
            State::Armed if !live => {
                self.set(State::Blocked);
                Err(())
            }
            State::Normal if live => Ok(None),
            State::Armed if live => {
                self.set(State::Trying);
                Ok(Some(self.version))
            }
            _ => Err(()),
        }
    }

    fn finish(&mut self, version: u64, valid: bool) {
        if self.version == version && self.state == State::Trying {
            self.set(if valid { State::Normal } else { State::Blocked });
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) static GATE: std::sync::Mutex<Gate> = std::sync::Mutex::new(Gate {
    version: 0,
    state: State::Normal,
});

#[cfg(target_os = "macos")]
pub(crate) struct Trial(u64);

#[cfg(target_os = "macos")]
impl Trial {
    pub(crate) fn begin() -> Result<Option<Self>, ()> {
        let live = core_graphics::access::ScreenCaptureAccess.preflight();
        GATE.lock().unwrap().begin(live).map(|v| v.map(Self))
    }

    pub(crate) fn first_picture(self) {
        GATE.lock().unwrap().finish(self.0, true);
    }
}

#[cfg(target_os = "macos")]
impl Drop for Trial {
    fn drop(&mut self) {
        // Cancelling setup or losing the stream before its first image also
        // consumes this attempt. A completed or superseded ticket is inert.
        GATE.lock().unwrap().finish(self.0, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_error_requires_two_checks_and_a_new_video_frame() {
        let mut g = Gate::default();
        assert_eq!(g.begin(true), Ok(None));
        g.reject(false);
        assert!(!g.reconcile(0, Some(true), true));
        assert!(g.reconcile(g.version, None, true));
        assert!(g.reconcile(g.version, None, false));
        assert!(g.begin(true).is_err());
        assert!(g.reconcile(g.version, Some(true), true));

        let ticket = g.begin(true).unwrap().unwrap();
        assert!(g.begin(true).is_err());
        g.finish(ticket, true);
        g.finish(ticket, false);
        assert_eq!(g.state, State::Normal);
    }

    #[test]
    fn cancellation_or_repeat_denial_cannot_loop_or_accept_a_late_frame() {
        for denial in [None, Some(true), Some(false)] {
            let mut g = Gate::default();
            g.reject(false);
            g.reconcile(g.version, Some(true), true);
            let ticket = g.begin(true).unwrap().unwrap();
            if let Some(hard) = denial {
                g.reject(hard);
            } else {
                g.finish(ticket, false);
            }
            g.finish(ticket, true);
            g.reconcile(g.version, Some(true), true);
            assert_eq!(g.state, State::Blocked);
            assert!(g.begin(true).is_err());
        }
    }

    #[test]
    fn stale_live_preflight_requires_restart_even_after_a_positive_probe() {
        let mut g = Gate::default();
        g.reject(false);
        g.reconcile(g.version, Some(true), false);
        assert_eq!(g.state, State::Blocked);
        assert!(g.begin(true).is_err());
    }

    #[test]
    fn revocation_overrides_cached_preflight_and_text() {
        let mut g = Gate::default();
        g.reconcile(0, Some(false), true);
        g.reject(false);
        g.reconcile(g.version, Some(true), true);
        assert!(g.begin(true).is_err());
    }
}
