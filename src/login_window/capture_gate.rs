//! Check that screen capture works before the listener opens.
//!
//! Without a Screen Recording grant, ScreenCaptureKit refuses the agent as
//! soon as the server starts. The agent used to bind first, so it exited
//! about 60 ms after opening the port and launchd restarted it every 10 s;
//! clients saw only "can't connect". Now the agent
//! checks capture first and, while it fails, logs the fix once and waits
//! without opening the port. A grant made from a logged-in session takes
//! effect at the next login window, when launchd starts the agent again.

use std::time::Duration;

use tracing::{debug, error, info};

/// Pause between capture checks while the grant is missing.
const RECHECK: Duration = Duration::from_secs(30);

/// Wait until ScreenCaptureKit lists the displays. Returns only once capture
/// works; the console watch ends the process if a user logs in meanwhile.
pub async fn wait_for_capture() {
    let mut logged = false;
    loop {
        match crate::capture::primary_display_size().await {
            Ok(_) => {
                if logged {
                    info!("screen capture works now; opening the listener");
                }
                return;
            }
            Err(err) if !logged => {
                error!(
                    error = %format!("{err:#}"),
                    "screen capture is refused, so the listener stays closed. {}",
                    fix_text()
                );
                logged = true;
            }
            Err(err) => debug!(error = %format!("{err:#}"), "screen capture still refused"),
        }
        tokio::time::sleep(RECHECK).await;
    }
}

/// The steps that fix a missing grant, with this binary's own path.
fn fix_text() -> String {
    let path = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "/Library/PrivilegedHelperTools/macrdp-loginwindow".into());
    format!(
        "Fix: log in, open System Settings > Privacy & Security > Screen Recording, \
         click +, press Cmd+Shift+G, enter {path}, choose Open and turn it on, then \
         log out. An ad hoc signed build needs this again after every reinstall."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_text_names_the_settings_pane_and_a_path() {
        let text = fix_text();
        assert!(text.contains("Screen Recording"));
        assert!(text.contains("Cmd+Shift+G"));
        assert!(text.contains('/'));
    }
}
