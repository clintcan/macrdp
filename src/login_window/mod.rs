//! Login-window mode (`--login-window`, config `LOGIN_WINDOW=1`): serve the
//! macOS login screen before any user has logged in, so a Mac can be logged
//! into over RDP after a reboot or a log out.
//!
//! The same `macrdp` binary, run as root by a global LaunchAgent limited to
//! the `LoginWindow` session (see `docs/login-window.md`). This module is the
//! whole feature; `main.rs` reaches it through a few `if args.login_window`
//! seams and is unchanged when the flag is off.
//!
//! What the mode does:
//! - refuses `--skip-auth` and refuses to run unless root;
//! - turns off every channel and helper except display, cursor and input
//!   ([`force_off`]) and binds the wildcard address (port 3389 unless the
//!   config names another);
//! - reads its settings from [`CONFIG_PATH`], its TLS pair from
//!   [`SETTINGS_DIR`] and the RDP credential NLA checks from [`CRED_PATH`]
//!   (`credential.rs`), never the Keychain or PAM;
//! - exits 0 before binding when a user already owns the console, and
//!   retries a busy port for a while before exiting 0 (`listener.rs`);
//! - checks that screen capture works before it opens the port, and while
//!   it doesn't, logs the Screen Recording fix and waits instead of
//!   exiting (`capture_gate.rs`);
//! - sends keyboard and mouse through the `macrdp-vhid` helper's virtual
//!   HID devices, or stays view only when the helper is missing
//!   (`input.rs`, `hid/`);
//! - exits 0 the moment a user owns the console, or on SIGTERM, releasing
//!   held input and resetting every connection (`console.rs`,
//!   `listener.rs`).

pub mod capture_gate;
pub mod console;
pub mod credential;
pub mod hid;
pub mod input;
pub mod listener;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tracing::{info, warn};

/// Root-owned folder for the mode's config, credential and TLS pair.
pub const SETTINGS_DIR: &str = "/Library/Application Support/macrdp";
/// Settings, same keys as the user's `config.env`.
pub const CONFIG_PATH: &str = "/Library/Application Support/macrdp/loginwindow.env";
/// The RDP username and password (two lines).
pub const CRED_PATH: &str = "/Library/Application Support/macrdp/loginwindow.cred";
/// Log folder and file name.
pub const LOG_DIR: &str = "/Library/Logs/macrdp";
pub const LOG_FILE: &str = "loginwindow.log";

/// Port used when neither the config nor the command line sets `BIND`.
pub const DEFAULT_PORT: u16 = 3389;

/// How often the console owner is polled.
const CONSOLE_POLL: Duration = Duration::from_millis(500);
/// Pause between start-up console reads while a user seems to own it.
const CONSOLE_RECHECK: Duration = Duration::from_secs(1);

/// What [`begin`] hands back to `main.rs` for the rest of startup.
pub struct Started {
    pub credential: credential::Credential,
    pub listener: tokio::net::TcpListener,
}

/// The config file `--login-window` reads when no `--config` is given, if it
/// exists. Without one, the built-in defaults apply.
pub fn default_config() -> Option<PathBuf> {
    let path = Path::new(CONFIG_PATH);
    path.exists().then(|| path.to_path_buf())
}

/// Refuse `--skip-auth`: this mode faces the network as root.
pub fn refuse_skip_auth(args: &crate::Args) -> Result<()> {
    if args.skip_auth {
        return Err(anyhow!(
            "--skip-auth is refused with --login-window: the login-window server faces \
             the network as root and checks the RDP credential in {CRED_PATH}"
        ));
    }
    Ok(())
}

/// Turn off everything except display, cursor and input, whatever the config
/// says, and return the names of the settings that were on. Clipboard and
/// audio have no flag to turn on; `main.rs` leaves their factories out.
pub fn force_off(args: &mut crate::Args) -> Vec<&'static str> {
    let mut off = Vec::new();
    let mut cut = |flag: &mut bool, name: &'static str| {
        if std::mem::take(flag) {
            off.push(name);
        }
    };
    cut(&mut args.enable_aac, "--enable-aac");
    cut(
        &mut args.enable_drive_redirection,
        "--enable-drive-redirection",
    );
    cut(
        &mut args.enable_smartcard_redirection,
        "--enable-smartcard-redirection",
    );
    cut(&mut args.enable_usb_redirection, "--enable-usb-redirection");
    cut(
        &mut args.enable_camera_redirection,
        "--enable-camera-redirection",
    );
    cut(
        &mut args.enable_microphone_redirection,
        "--enable-microphone-redirection",
    );
    cut(
        &mut args.enable_udp_multitransport,
        "--enable-udp-multitransport",
    );
    cut(&mut args.udp_migrate_egfx, "--udp-migrate-egfx");
    cut(&mut args.enable_lossy_audio, "--enable-lossy-audio");
    cut(&mut args.virtual_display, "--virtual-display");
    cut(&mut args.multi_monitor, "--multi-monitor");
    cut(&mut args.make_primary, "--make-primary");
    cut(&mut args.detach_primary, "--detach-primary");
    cut(&mut args.capture_primary, "--capture-primary");
    cut(&mut args.shield_primary, "--shield-primary");
    cut(
        &mut args.restore_windows_on_disconnect,
        "--restore-windows-on-disconnect",
    );
    cut(
        &mut args.main_display_while_connected,
        "--main-display-while-connected",
    );
    cut(&mut args.lock_on_disconnect, "--lock-on-disconnect");
    cut(&mut args.auto_unlock, "--auto-unlock");
    cut(&mut args.stats_endpoint, "--stats-endpoint");
    cut(&mut args.app_switcher_hud, "--app-switcher-hud");
    cut(&mut args.usb_spike, "--usb-spike");
    // Reads the Mac cursor position through a CGEventSource, which blocks at
    // the login window (see `crate::cursor::disable_event_source`).
    cut(
        &mut args.enable_mac_pointer_moves,
        "--enable-mac-pointer-moves",
    );
    if args.virtual_display_hidpi.take().is_some() {
        off.push("--virtual-display-hidpi");
    }
    // The credential comes from CRED_PATH only. USE_KEYCHAIN and USERNAME
    // have defaults in config.env, so they are cleared without a log line.
    args.keychain = false;
    args.username = None;
    if args.password_file.take().is_some() {
        off.push("--password-file");
    }
    if args.password.take().is_some() {
        off.push("--password");
    }
    off
}

/// Set when blank recovery defaults to off (login-window mode). Read by
/// `h264.rs` when MACRDP_BLANK_RECOVERY is unset; a flag instead of
/// `set_var`, which isn't safe once other threads run.
static BLANK_RECOVERY_DEFAULT_OFF: AtomicBool = AtomicBool::new(false);

/// True when blank recovery is off unless MACRDP_BLANK_RECOVERY says on.
pub fn blank_recovery_default_off() -> bool {
    BLANK_RECOVERY_DEFAULT_OFF.load(Ordering::Relaxed)
}

/// Blank recovery is gated on the link RTT, which reads as 0 (unknown) in
/// this mode (`listener::LoginWindowSource` can't set it), so it defaults
/// to off unless the config (BLANK_RECOVERY, bridged earlier) or the
/// environment set MACRDP_BLANK_RECOVERY. Called once, before any connection.
fn default_blank_recovery_off() {
    BLANK_RECOVERY_DEFAULT_OFF.store(true, Ordering::Relaxed);
    if std::env::var_os("MACRDP_BLANK_RECOVERY").is_none() {
        info!("login-window mode: blank recovery off (set BLANK_RECOVERY=1 to turn it on)");
    }
}

/// The address the mode binds: always the wildcard of the configured family
/// (a specific-address listener can sit beside a wildcard one on the same
/// port, so both agents bind the wildcard for a busy port to be detected),
/// on the configured port when BIND (or `--bind`) was given, else on
/// [`DEFAULT_PORT`].
pub fn wildcard_bind(configured: SocketAddr, explicit: bool) -> SocketAddr {
    let port = if explicit {
        configured.port()
    } else {
        DEFAULT_PORT
    };
    let ip = match configured.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    SocketAddr::new(ip, port)
}

/// Set up login-window mode after logging: apply the forced settings, check
/// who owns the console, read the credential, bind, and start the console
/// watch. `Ok(None)` means exit 0 now (a user owns the console, or the port
/// stayed busy); launchd's `KeepAlive {SuccessfulExit = false}` then leaves
/// the job stopped.
pub async fn begin(args: &mut crate::Args) -> Result<Option<Started>> {
    refuse_skip_auth(args)?;
    info!("login-window mode: serving the macOS login screen");
    // Root only. With that, the reused `--password-file` owner check
    // (owner == euid) means the credential file must be owned by root.
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if euid != 0 {
        return Err(anyhow!(
            "--login-window must run as root (it is started by the LoginWindow \
             LaunchAgent); running as uid {euid}"
        ));
    }
    // SIGTERM from here on releases input, resets connections and exits 0
    // (main's own handler, installed later, ends up in the same run-once
    // exit path). Without it a SIGTERM during the capture wait or the bind
    // retry would kill the process, and launchd would restart the job.
    spawn_sigterm_exit();

    let off = force_off(args);
    default_blank_recovery_off();
    // CGEventSource calls can block for about a minute at the login window.
    crate::cursor::disable_event_source();
    for name in &off {
        info!(setting = name, "login-window mode: turned off");
    }
    info!(
        "login-window mode: only display, cursor and input run; clipboard, audio, \
         redirection, UDP, virtual display and the loopback helpers stay off"
    );
    let bind = wildcard_bind(args.bind, args.bind_set);
    if bind != args.bind {
        info!(configured = %args.bind, bind = %bind, "login-window mode binds the wildcard address");
    }
    args.bind = bind;
    args.cert_dir = Some(PathBuf::from(SETTINGS_DIR));
    if args.cert.take().is_some() | args.key.take().is_some() {
        warn!(
            "login-window mode ignores TLS_CERT/TLS_KEY; it uses cert.pem and key.pem in {SETTINGS_DIR}"
        );
    }

    // A user owner must hold over a few reads; a stale one right after a log
    // out passes.
    let mut streak = console::UserStreak::default();
    loop {
        let owner = console::owner();
        if let Some(uid) = streak.observe(owner, std::time::Instant::now()) {
            info!(
                uid = uid,
                "a user already owns the console; the user's own macrdp serves it. Exiting."
            );
            return Ok(None);
        }
        if !matches!(owner, console::Owner::User(_)) {
            break;
        }
        tokio::time::sleep(CONSOLE_RECHECK).await;
    }

    let credential = credential::read(Path::new(CRED_PATH))
        .with_context(|| format!("reading the login-window RDP credential {CRED_PATH}"))?;
    // Not the username: the log is readable by every local account.
    info!("login-window RDP credential loaded");

    // The console watch starts before the capture check so a login ends
    // the process even while it waits for capture or for the port.
    console::spawn_watch(CONSOLE_POLL);
    capture_gate::wait_for_capture().await;

    let listener = match listener::bind_with_retry(bind).await? {
        listener::BindOutcome::Bound(bound) => bound,
        listener::BindOutcome::GaveUp(waited) => {
            info!(
                addr = %bind,
                waited_s = waited.as_secs(),
                "the port is in use (another macrdp holds it); exiting"
            );
            return Ok(None);
        }
        listener::BindOutcome::UserOwnsConsole => {
            info!("a user logged in while waiting for the port; exiting");
            return Ok(None);
        }
    };
    info!(addr = %bind, "login-window listener bound");

    Ok(Some(Started {
        credential,
        listener,
    }))
}

/// Waits for SIGTERM on a task, then takes the hand-off exit path.
fn spawn_sigterm_exit() {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::terminate()) {
        Ok(mut sigterm) => {
            tokio::spawn(async move {
                if sigterm.recv().await.is_some() {
                    info!("login-window mode: SIGTERM");
                    listener::reset_all_and_exit();
                }
            });
        }
        Err(err) => warn!(error = %err, "could not install the login-window SIGTERM handler"),
    }
}

/// Serve RDP connections from the pre-bound listener until the server stops.
pub async fn serve(
    server: &mut ironrdp_server::RdpServer,
    listener: tokio::net::TcpListener,
) -> Result<()> {
    let mut source = listener::LoginWindowSource::new(listener);
    server.serve(&mut source).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn parse(argv: &[&str]) -> crate::Args {
        crate::Args::try_parse_from(std::iter::once("macrdp").chain(argv.iter().copied())).unwrap()
    }

    #[test]
    fn wildcard_bind_defaults_to_3389() {
        let default = parse(&[]).bind;
        assert_eq!(
            wildcard_bind(default, false),
            "0.0.0.0:3389".parse().unwrap()
        );
        // An explicit value keeps its port, even one equal to the default.
        assert_eq!(
            wildcard_bind("127.0.0.1:3390".parse().unwrap(), true),
            "0.0.0.0:3390".parse().unwrap()
        );
        assert_eq!(
            wildcard_bind("192.0.2.10:3390".parse().unwrap(), true),
            "0.0.0.0:3390".parse().unwrap()
        );
        assert_eq!(
            wildcard_bind("127.0.0.1:4000".parse().unwrap(), true),
            "0.0.0.0:4000".parse().unwrap()
        );
        assert_eq!(
            wildcard_bind("[::1]:3390".parse().unwrap(), true),
            "[::]:3390".parse().unwrap()
        );
    }

    #[test]
    fn bind_set_follows_the_command_line() {
        assert!(!crate::argv_names_bind(["--login-window"]));
        assert!(crate::argv_names_bind(["--bind", "127.0.0.1:3390"]));
        assert!(crate::argv_names_bind(["--bind=127.0.0.1:3390"]));
        assert!(!crate::argv_names_bind(["--bindx"]));
    }

    #[test]
    fn force_off_keeps_only_display_cursor_input() {
        let mut a = parse(&[
            "--login-window",
            "--enable-aac",
            "--enable-drive-redirection",
            "--enable-smartcard-redirection",
            "--enable-usb-redirection",
            "--enable-camera-redirection",
            "--enable-microphone-redirection",
            "--enable-udp-multitransport",
            "--udp-migrate-egfx",
            "--enable-lossy-audio",
            "--virtual-display",
            "--multi-monitor",
            "--virtual-display-hidpi",
            "--make-primary",
            "--shield-primary",
            "--restore-windows-on-disconnect",
            "--main-display-while-connected",
            "--lock-on-disconnect",
            "--auto-unlock",
            "--stats-endpoint",
            "--app-switcher-hud",
            "--keychain",
            "--username",
            "someone",
            "--enable-h264",
            "--enable-mac-pointer-moves",
        ]);
        let off = force_off(&mut a);
        assert!(off.contains(&"--enable-aac") && off.contains(&"--auto-unlock"));
        assert!(off.contains(&"--virtual-display-hidpi"));
        assert!(!off.contains(&"--enable-h264"));
        assert!(!a.enable_aac && !a.enable_drive_redirection && !a.enable_smartcard_redirection);
        assert!(!a.enable_usb_redirection && !a.enable_camera_redirection);
        assert!(!a.enable_microphone_redirection && !a.enable_udp_multitransport);
        assert!(!a.udp_migrate_egfx && !a.enable_lossy_audio && !a.virtual_display);
        assert!(!a.multi_monitor && a.virtual_display_hidpi.is_none() && !a.make_primary);
        assert!(!a.shield_primary && !a.restore_windows_on_disconnect);
        assert!(!a.main_display_while_connected && !a.lock_on_disconnect && !a.auto_unlock);
        assert!(!a.stats_endpoint && !a.app_switcher_hud && !a.keychain);
        assert!(a.username.is_none() && a.password.is_none() && a.password_file.is_none());
        // H.264 stays a choice; Mac-side pointer moves need a CGEventSource.
        assert!(a.enable_h264 && !a.enable_mac_pointer_moves && a.login_window);
    }

    #[test]
    fn skip_auth_is_refused() {
        assert!(refuse_skip_auth(&parse(&["--login-window", "--skip-auth"])).is_err());
        assert!(refuse_skip_auth(&parse(&["--login-window"])).is_ok());
    }
}
