//! Input in login-window mode.
//!
//! Posted CGEvents never reach the logged-out login window, so the CGEvent
//! handler (`MacInputHandler`) is never built in this mode. Keyboard and
//! mouse go through the `macrdp-vhid` helper's virtual HID devices instead
//! (`hid/`): the pointer is warped to each position and buttons and the wheel
//! go out as HID reports.
//!
//! The helper is always the installed one, [`VHID_HELPER_PATH`] (not a
//! setting: a root process must not run a path a config names).
//! While the helper can't run or its devices aren't ready, input is dropped
//! (and that is logged), so the session is view only.
//!
//! Held keys and buttons are released when a connection ends
//! ([`HidReleaseHook`]) and when the process hands the console over to a
//! user (SIGTERM or the console watch, through [`release_for_exit`]).

use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;

use ironrdp_server::{
    ConnectionHandler, KeyboardEvent, MouseEvent, PostConnectionAction, RdpServerInputHandler,
    ServerError,
};
use tracing::info;

use super::hid::{HidInputHandler, HidInputRelease};
use crate::capture::SharedDesktopSize;

/// Where the installer puts the `macrdp-vhid` helper
/// (`packaging/install-loginwindow.sh`), and the only path login-window
/// mode runs it from.
pub const VHID_HELPER_PATH: &str = "/Library/PrivilegedHelperTools/macrdp-vhid";

/// The input handler `main.rs` hands the server: the normal CGEvent handler,
/// or the login-window HID one. A plain match, so the normal path costs
/// nothing extra.
pub enum InputSelect<H> {
    Full(H),
    Hid(HidInputHandler),
}

impl<H: RdpServerInputHandler> RdpServerInputHandler for InputSelect<H> {
    fn keyboard(&mut self, ev: KeyboardEvent) {
        match self {
            Self::Full(handler) => handler.keyboard(ev),
            Self::Hid(handler) => handler.keyboard(ev),
        }
    }

    fn mouse(&mut self, ev: MouseEvent) {
        match self {
            Self::Full(handler) => handler.mouse(ev),
            Self::Hid(handler) => handler.mouse(ev),
        }
    }
}

/// The release handle [`release_for_exit`] uses, set once by [`build`].
static EXIT_RELEASE: OnceLock<HidInputRelease> = OnceLock::new();

/// Builds the login-window input handler around the helper at
/// [`VHID_HELPER_PATH`]. The release handle comes back for
/// [`HidReleaseHook`].
pub fn build<H>(desktop_size: SharedDesktopSize) -> (InputSelect<H>, HidInputRelease) {
    info!(
        helper = VHID_HELPER_PATH,
        "login-window mode: keyboard and mouse go through virtual HID (macrdp-vhid)"
    );
    let handler = HidInputHandler::new(VHID_HELPER_PATH, desktop_size);
    let release = handler.release_handle();
    let _ = EXIT_RELEASE.set(release.clone());
    (InputSelect::Hid(handler), release)
}

/// Releases every held key and button before the process exits (SIGTERM or
/// the console watch): queues a reset, then sends the helper SIGTERM, so it
/// drops the input still queued for it, releases everything and exits on its
/// own. Does not wait.
pub fn release_for_exit(why: &'static str) {
    if let Some(release) = EXIT_RELEASE.get() {
        release.release_for_exit(why);
    }
}

/// Releases the keys and buttons a connection left pressed, when it ends
/// (the login-window counterpart of `conn_hooks::InputReleaseHook`).
pub struct HidReleaseHook(pub HidInputRelease);

impl ConnectionHandler for HidReleaseHook {
    fn on_disconnected(
        &mut self,
        _peer: SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.release_all("connection ended");
        PostConnectionAction::Continue
    }
}
