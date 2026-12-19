//! A fresh process can observe changes that the running server has cached.
//! Only the server launches this copy of itself, preserving its TCC identity.
//! The result is for the setup guide, never an authorization to start capture.

use super::Access;
use std::io;
use std::process::Child;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
pub const PROBE_ARG: &str = "--permission-probe";

// A distinct range keeps ordinary exits, argument errors and crashes from
// looking like valid replies. No pipes, log output or temporary files.
const BASE: i32 = 80;

fn encode(access: Access) -> i32 {
    let input = (i32::from(access.accessibility) << 1) | (i32::from(access.input_restricted) << 2);
    BASE | i32::from(access.screen) | input
}

fn decode(code: Option<i32>) -> io::Result<Access> {
    match code {
        // 80–83 retain their old meanings. 84–85 indicate restricted input.
        // A grant and a restriction cannot both be true.
        Some(value) if (BASE..=BASE + 5).contains(&value) => Ok(Access {
            screen: value & 1 != 0,
            accessibility: value & 2 != 0,
            input_restricted: value & 4 != 0,
        }),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected permission probe exit: {code:?}"),
        )),
    }
}

#[cfg(target_os = "macos")]
pub fn run_probe() -> i32 {
    encode(super::probe())
}

#[cfg(target_os = "macos")]
pub(super) fn query() -> io::Result<Access> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::current_exe()?)
        .arg(PROBE_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    wait(&mut child, Duration::from_millis(2500))
}

fn wait(child: &mut Child, timeout: Duration) -> io::Result<Access> {
    let deadline = Instant::now() + timeout;
    let error = loop {
        match child.try_wait() {
            Ok(Some(status)) => return decode(status.code()),
            Err(error) => break error,
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break io::Error::new(io::ErrorKind::TimedOut, "permission probe timed out");
                }
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn only_deliberate_exit_codes_report_permissions() {
        for (code, screen, accessibility, restricted) in [
            (80, false, false, false),
            (81, true, false, false),
            (82, false, true, false),
            (83, true, true, false),
            (84, false, false, true),
            (85, true, false, true),
        ] {
            let access = decode(Some(code)).unwrap();
            assert_eq!(
                (access.screen, access.accessibility, access.input_restricted),
                (screen, accessibility, restricted)
            );
            assert_eq!(encode(access), code);
        }
        for code in [None, Some(0), Some(1), Some(79), Some(86), Some(101)] {
            assert_eq!(decode(code).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn stalled_probe_is_terminated_and_reaped() {
        let mut child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
        let err = wait(&mut child, Duration::from_millis(50)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(child.try_wait().unwrap().is_some());
    }
}
