//! The login-window RDP credential (see `docs/login-window.md`).
//!
//! `/Library/Application Support/macrdp/loginwindow.cred` holds two lines: the
//! RDP username, then the RDP password. NLA checks connecting clients against
//! it. It is not the Mac account password (though the user may choose the
//! same one), and the mode never asks the Keychain or PAM about it.
//!
//! The file is read with the existing `--password-file` reader, unchanged
//! (`main.rs::read_password_file`): a regular file with no ACL, owned by the
//! user running macrdp (root, with `REQUIRE_ROOT`), with no access for group
//! or others (mode 600 or 400).

use std::path::Path;

use anyhow::{anyhow, Result};
use zeroize::Zeroizing;

/// The RDP username and password from the credential file.
pub struct Credential {
    pub username: String,
    pub password: Zeroizing<String>,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Credential")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Read and parse the credential file.
pub fn read(path: &Path) -> Result<Credential> {
    let raw = crate::read_password_file(path)?;
    parse(&raw)
}

/// Split the file's contents (one trailing newline already stripped) into
/// the username line and the password line. Error messages never include
/// the password.
pub fn parse(raw: &str) -> Result<Credential> {
    let (user, pass) = raw
        .split_once('\n')
        .ok_or_else(|| anyhow!("needs two lines: the RDP username, then the RDP password"))?;
    let username = user.trim_end_matches('\r').trim();
    if username.is_empty() {
        return Err(anyhow!("the first line (the RDP username) is empty"));
    }
    if pass.contains('\n') {
        return Err(anyhow!(
            "has more than two lines; it holds only the RDP username and password"
        ));
    }
    if pass.is_empty() {
        return Err(anyhow!("the second line (the RDP password) is empty"));
    }
    Ok(Credential {
        username: username.to_string(),
        password: Zeroizing::new(pass.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_lines() {
        let cred = parse("rdpuser\ns3cret pass").unwrap();
        assert_eq!(cred.username, "rdpuser");
        assert_eq!(cred.password.as_str(), "s3cret pass");
        // CRLF after the username, and spaces kept inside the password.
        let cred = parse(" rdpuser \r\n  pw  ").unwrap();
        assert_eq!(cred.username, "rdpuser");
        assert_eq!(cred.password.as_str(), "  pw  ");
    }

    #[test]
    fn rejects_bad_shapes_without_echoing_the_password() {
        for raw in ["onlyone", "\npw", "user\n", "user\npw\nextra"] {
            let err = format!("{:#}", parse(raw).unwrap_err());
            assert!(!err.contains("pw") && !err.contains("extra"), "{err}");
        }
    }

    #[test]
    fn debug_redacts_the_password() {
        let cred = parse("u\nhunter2").unwrap();
        assert!(!format!("{cred:?}").contains("hunter2"));
    }

    #[test]
    fn read_applies_the_password_file_rules() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("macrdp-lwcred-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("loginwindow.cred");
        std::fs::write(&path, "rdpuser\npw\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&path).is_err(), "mode 644 must be refused");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // Owned by the test user, who is also the euid, so it passes here.
        let cred = read(&path).unwrap();
        assert_eq!(
            (cred.username.as_str(), cred.password.as_str()),
            ("rdpuser", "pw")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
