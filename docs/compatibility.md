# Compatibility promise

**In effect from v1.0.0.** This is the promise macrdp makes from v1.0.0 on: what keeps
working across 1.x releases, what may change, and how a change is announced. The 0.x
releases before it made no such promise.

## Version numbers

macrdp follows [Semantic Versioning](https://semver.org/) from 1.0:

- **Patch (1.0.x):** bug and security fixes only. Nothing covered below changes.
- **Minor (1.x.0):** new features, new settings, new defaults where the old one was
  wrong, and **deprecations**. Everything covered below keeps working.
- **Major (2.0.0):** the only release that may **remove** or **change the meaning** of
  something covered below, and only after it was deprecated in a 1.x release.

The one exception is security: if keeping something working would leave users exposed,
it may change in any release, and the release notes say so plainly (as v0.16.0 did with
the login lockout and the local channels).

## What is covered

### Settings

- **`config.env` keys** listed in [`packaging/config.env.example`](../packaging/config.env.example)
  and [configuration.md](configuration.md): the key name, the values it accepts, and what
  it does. A key that worked in 1.0 still starts the server with the same meaning in every
  1.x release.
- **Command-line flags** listed in [cli.md](cli.md) and `macrdp --help`, on the same terms.
  This includes the `--config <file>` form the LaunchAgent uses.
- **Defaults** may change in a minor release when the old default was wrong or unsafe,
  never silently: the release notes name the setting, the old and new default, and how to
  get the old behaviour back.
- **`MACRDP_*` environment variables** are covered **only** when a documented `config.env`
  key sets them (the `GUARD_*` keys, `CONN_GUARD`, `AUDIT_LOG`, the `RELAY_*` keys and the
  like). Through the key they keep working; the variable name itself is an implementation
  detail.

### Outputs other programs read

- **The audit log's JSON stream** (`--audit-file`, [audit-log.md](audit-log.md)). Its
  contract is already versioned by `schema_version` (1 today). Within 1.x, fields are only
  ever **added**; a field is never removed, renamed or given a different type or meaning.
  A change that needs that bumps `schema_version` and waits for 2.0.
- **The stats endpoint** (`--stats-endpoint`): the socket path
  (`~/Library/Application Support/macrdp/stats.sock`, this user only) and the fields of
  its one JSON line: `connected`, `width`, `height`, `bitrate_bps`, `ceiling_bps`,
  `rtt_ms`, `queue_delay_ms`, `fps`, `frames_sent`, `adaptive`, `aac`. Fields may be added,
  not removed or changed.
- **The relay socket** (`--relay-socket`, [relay-socket.md](relay-socket.md)): its path
  and its contract, a PROXY protocol v2 header naming the client, then RDP.
- **Exit code 70** when the health watchdog restarts a wedged server.

### Installation

- **Where things live:** `/Applications/macrdp.app` and `macrdpController.app`; the
  LaunchAgent label `com.clintcan.macrdp`; the configuration in
  `~/Library/Application Support/macrdp/config.env`; the account password in the Keychain
  (service `macrdp`, account = the user); logs in `~/Library/Logs/` (`macrdp.log`,
  `macrdp-audit.log`). An update keeps the TCC permissions (Screen Recording,
  Accessibility), since the bundle ID, path and signing identity stay the same.
- **The Homebrew cask** `clintcan/tap/macrdp` keeps its name and installs the same
  notarized build as the release page.
- **Updating within 1.x** needs no manual steps beyond replacing the apps, unless the
  release notes say otherwise (for example, reinstalling the smart-card handler or the
  microphone driver after a change to them).

### Platform

- **Apple Silicon, macOS 14 or newer** for the server. Raising the minimum macOS version
  happens only in a minor release, announced in the release notes of the release before.
  Intel Macs aren't supported.

## What is not covered

These may change in any release. The release notes mention changes that users would
notice.

- **Experimental features**, marked EXPERIMENTAL in [cli.md](cli.md): `--multi-monitor`,
  `--lock-on-disconnect`, `--release-display-after-lock`, `--auto-unlock`, `--capture-nv12`, `--enable-usb-redirection`,
  `--enable-microphone-redirection` and `--udp-migrate-egfx` (and their `config.env`
  keys). When one becomes stable, the release notes say so, and from then on it is covered.
- **Hidden flags** (`--enable-h264`, `--lazy-paste`, `--network-autodetect`,
  `--no-keyframe-on-change`): accepted so old command lines keep starting; they may do
  nothing.
- **`MACRDP_*` environment variables without a `config.env` key:** tuning and diagnostic
  knobs (adaptive-bitrate thresholds, debug dumps and so on).
- **The blank-recovery tuning keys:** every `BLANK_RECOVERY_*` key except
  `BLANK_RECOVERY`, `BLANK_RECOVERY_REACTIVATE` and `BLANK_RECOVERY_MAX_RTT_MS`. They tune
  a detector that follows how clients behave, so their names, defaults and meaning may
  change. A key that goes away is still reported at startup, never dropped silently.
- **Human-readable log lines** in `macrdp.log`, and their levels. Read the audit JSON
  stream instead.
- **The controller's window layout, wording and translations.**
- **The channels between macrdp's own parts**: the app-switcher HUD and shield helpers,
  the smart-card bridge socket, the microphone's shared memory, the camera extension, the
  display helper modes (`--select-display-mode`, `--arrange`), `--permission-probe` and the
  `--usb-spike` research check.
  They ship together in one release and change together.
- **How a given RDP client behaves.** macrdp follows the RDP specifications; which client
  versions work well, and the workarounds for their quirks, can change with the clients.
- **Rust code.** macrdp is an application; there is no library API to depend on yet.

## How something is deprecated

1. **A minor release deprecates it.** It keeps working. At startup macrdp logs a warning
   that names it and what to use instead, the docs mark it deprecated, and the release
   notes list it.
2. **It is removed only in the next major release**, with at least one minor release in
   between. A removed `config.env` key or flag is then reported at startup (a key is
   ignored with a warning; a flag stops the server with an error naming the replacement),
   never silently dropped.

## What 1.0 needed (done)

What the promise above needed that 0.19 didn't do yet, all done before v1.0.0:

- [x] **Warn about unknown `config.env` keys at startup** (0.19.3). A key nothing reads
  (a typo, a removed key, or one from a newer release) is logged as a warning naming it,
  instead of being dropped silently. Inline comments (`KEY=1  # note`) are now comments,
  as in a shell; before, they became part of the value.
- [x] **A way to deprecate a key or flag** (0.19.3): `DEPRECATED_CONFIG_KEYS` and
  `DEPRECATED_FLAGS` in `src/main.rs`, each entry naming the replacement; startup logs a
  warning for each one in use. Both lists are empty so far.
- [x] **Review the covered lists against the code** (2026-12-27, for 1.0). Every key in
  `config.env.example` is read by the server; the keys it reads beyond those are in
  [configuration.md](configuration.md) or [cli.md](cli.md) (`CAPTURE_PRIMARY`, the old
  name `PRIMARY_MODE` replaced, was added then). Every flag in `macrdp --help` is now
  documented in [cli.md](cli.md) (14 were missing). The hidden and EXPERIMENTAL flags, the
  stats endpoint's eleven fields, exit code 70 and the server's minimum macOS (14.0) match
  this page. Fixed on the way: three outdated `--help` texts (`--config`,
  `--unminimize-on-switch`, `--no-network-autodetect`).
