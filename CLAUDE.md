# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

> Layout note: this file is a lean index. The rules-and-gotchas docs are pulled in via
> `@import` below and load every session; the reference docs load ON DEMAND — read the
> matching one before working in its area. Keep each topic file self-contained and add
> new long-form material to the matching file rather than growing this one.
> - `@docs/macos-gotchas.md` — TCC, CGVirtualDisplay, QoS, activation (always loaded)
> - `@docs/known-quirks.md` — hard-won client/codec/audio behavioural notes (always loaded)
> - `@docs/conventions.md` — conventions worth keeping when adding code (always loaded)
> - `docs/user-manual.md` — the user-facing manual (install, connect, every controller setting with
>   screenshots, troubleshooting). **When the controller's settings window changes, regenerate its
>   screenshots** (`gui/.build/release/macrdptray --render-screenshots docs/images/manual`, drawn
>   offscreen from a sample config) **and update the manual's text.**
> - `docs/features.md` — what works today, per-feature caveats. Read before changing or
>   describing a feature's behaviour.
> - `docs/architecture.md` — module map + cross-cutting design (TLS, auth, session and
>   process model, audio rate). Read before adding a module or touching a cross-cutting path.
> - `docs/cli.md` — build/run/test commands, the full CLI flag + env-var reference.
>   Read before adding or changing a flag, or when a command/tunable is needed.
> - `docs/compatibility.md` — the 1.0 compatibility promise (draft): which flags, `config.env` keys,
>   audit/stats fields and install paths are stable, and how deprecation works. Read before renaming or
>   removing any of them, or changing a default.
> - `docs/oss-rdp-server-comparison.md` — the verified evidence behind the "first OSS
>   RDP server to…" claims (and what NOT to claim). Read before repeating any of them.
> - `docs/ironrdp-divergences.md` — macrdp's divergences in the `ironrdp-*` crates, which
>   come from clintcan/IronRDP (branch `macrdp-fc998f1c`). Read before changing an IronRDP crate.

## Status

Functional v0 — daily-driver usable on a trusted LAN and over the internet
(VPN/ZeroTier). **Latest release: v0.19.2** (picky-asn1-der 0.5.9 for the pre-auth NTLM/SPNEGO token #395; CURSOR_SCALE key +
controller picker #398; Cmd+`/Spotlight off the server thread #405; v0.19.1: stuck server thread ends in a restart with a
stack sample #401, relay socket no longer exempts loopback #400, audio stream stops capturing video #399; v0.16.0:
security release, GHSA-hj29-c88f-pgxc and GHSA-cq74-q9j5-33c7).
**Per-release detail — what shipped, what was verified live, the war stories — lives in
`docs/release-history.md`; read it before reasoning about when/why something changed.**
Release cuts update that file, the README Status (replace the **Latest** line and push the
previous release down as a one-line bullet in **Recent releases** — keep it a list, never a
paragraph), and this Status line. **Build the `-usb` DMG exactly as `packaging/README.md` ("The
release DMG") says: the server with its USB profile, the controller with `CAMERA_EXTENSION=1` and
both camera profiles, after tagging; then run the checks listed there on the mounted DMG before
publishing.** The v0.11.2 DMG shipped without the camera extension (#319).

## Before you call a change "live"

- **`/Applications/macrdp.app` is not `target/release/macrdp`.** Restarting the LaunchAgent
  re-launches the *installed* bundle; it never rebuilds. And a quiet startup proves
  nothing: a stale binary doesn't know a new setting. Since 0.19.3 it at least logs
  `config.env key X is not one this version of macrdp reads` at startup; older binaries
  drop it silently. Rebuild, verify and watch the log using the steps in `docs/cli.md`
  ("Deploying a change to the installed bundle").
- **Synthetic-input bugs: ask the user what they *saw*.** The log often records only a
  pass/fail outcome. Five different auto-unlock failures logged identically; "the field
  shook" or "one dot short" is what found the causes.
- **Connect-edge features need a real disconnect + reconnect to test.** Auto-unlock,
  restore-windows and the connect-time gather run on the session watcher's 0→1 edge;
  locking and unlocking inside a session that stays open never runs them.

## Project goal

A native RDP server for macOS written in Rust on top of [`ironrdp`](https://github.com/Devolutions/IronRDP). Functionally analogous to `xrdp` on Linux: Windows / cross-platform RDP clients connect to the Mac and see its desktop, with keyboard/mouse forwarded back.

Not a client, not a VNC bridge, not a proxy — the server terminates the RDP protocol itself and renders/feeds the local macOS session.

@docs/macos-gotchas.md

@docs/known-quirks.md

@docs/conventions.md
