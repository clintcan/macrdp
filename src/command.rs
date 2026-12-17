//! Running a helper command without letting it hang the caller.

use std::time::Duration;

/// Run `cmd` to completion, or kill it once `timeout` has passed. Returns its
/// output, or why there is none.
pub fn run_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start: {e}"))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| e.to_string()),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {timeout:?}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_with_timeout_returns_output_or_kills_a_stuck_command() {
        let ok = run_with_timeout(
            std::process::Command::new("/bin/echo"),
            Duration::from_secs(5),
        )
        .expect("echo runs");
        assert!(ok.status.success());

        let failed = run_with_timeout(
            std::process::Command::new("/usr/bin/false"),
            Duration::from_secs(5),
        )
        .expect("false runs");
        assert!(!failed.status.success());

        // A command that would outlive the bound is killed, promptly.
        let mut sleep = std::process::Command::new("/bin/sleep");
        sleep.arg("30");
        let started = std::time::Instant::now();
        let stuck = run_with_timeout(sleep, Duration::from_millis(200));
        assert!(
            matches!(&stuck, Err(e) if e.contains("timed out")),
            "{stuck:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
