# Security policy

macrdp is a network-facing server that gives remote control of a Mac, so security reports are
welcome and taken seriously.

## Reporting a vulnerability

**Please don't open a public issue for a security problem.** Report it privately instead:

1. Go to the repository's **Security** tab.
2. Click **Report a vulnerability** and fill in the form.

Only the maintainer sees the report. Please include:

- the macrdp version (`macrdp --version`) and macOS version;
- the settings involved (from `config.env`, or the command-line flags), with any secrets removed;
- what an attacker needs: network access only, a valid login, or a local account on the Mac;
- steps or a proof of concept to reproduce it, and what you expected instead;
- any client details that matter (mstsc, Windows App, FreeRDP, and their versions).

## What to expect

macrdp is maintained by one person, so timings are best effort:

- an acknowledgement within a few days;
- an assessment, and a fix or a mitigation, as soon as practical: issues that need no login or
  can lead to code execution come first;
- a fixed release before any public discussion, with an advisory and credit to you unless you
  prefer to stay anonymous.

If the problem is in [IronRDP](https://github.com/Devolutions/IronRDP), the RDP library macrdp is
built on, please also report it to Devolutions following their policy. macrdp carries some
IronRDP changes of its own in a fork (see [docs/ironrdp-divergences.md](docs/ironrdp-divergences.md));
when in doubt, report it here and the right place gets sorted out together.

## Supported versions

Only the **latest release** gets security fixes. Fixes ship as a new release rather than as
patches to older ones, so please update before reporting, and check whether `main` already
fixes it.

## Scope

In scope:

- the server's network-facing code: the TCP and UDP listeners, everything that runs before a
  client has logged in, TLS and NLA/CredSSP, the login rate limit and lockout;
- what a logged-in client can do beyond its own session (for example, reach files or devices it
  wasn't given);
- the redirection channels (clipboard, drives, audio, microphone, camera, USB, smart cards);
- the menu-bar controller, the bundled helpers, and the release packages (DMG, Homebrew cask).

Known limits, documented and outside the threat model:

- **Local processes running as the same user.** The optional helper channels (stats endpoint,
  smart-card bridge, app-switcher overlay, screen shield, redirected-drive mount) are closed to
  other accounts on the Mac, but not to processes running as your own user, as with most desktop
  IPC. A hostile process already running as your user is out of scope; note that such a process
  can also read your login password from the Keychain without a prompt, because the item trusts
  `/usr/bin/security` so the headless server can read it. The microphone feed is the
  exception the other way: other accounts can read a live redirected mic, because Core Audio
  reads it as a system account. See "The feature-gated helper channels…" in
  [docs/macos-gotchas.md](docs/macos-gotchas.md).
- **Settings documented as unsafe:** `--skip-auth`, a password passed with `--password` (visible
  in `ps` to every account on the Mac), or exposing the server directly to the internet. macrdp is meant for a trusted LAN or
  a VPN; see [Production readiness](README.md#production-readiness).
- **macOS behaviour macrdp can't change:** for example, the Mac can't be locked while
  `--capture-primary` is engaged (use `--shield-primary`), and protected content (DRM video,
  password-manager windows) is excluded from screen capture by design.

## Hardening already in place

The login path is rate-limited with a lockout, authentication events can go to a JSON audit log
for a SIEM ([docs/audit-log.md](docs/audit-log.md)), dependencies are scanned daily with
`cargo-deny`, the UDP transport's parsers are fuzzed, and each release's DMG (also what the Homebrew cask
installs) is signed with a Developer ID and notarized by Apple.
