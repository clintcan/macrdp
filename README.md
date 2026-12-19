# macrdp

[![Latest release](https://img.shields.io/github/v/release/clintcan/macrdp?sort=semver&label=release)](https://github.com/clintcan/macrdp/releases/latest)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![Ko-fi](https://img.shields.io/badge/Ko--fi-buy%20me%20a%20coffee-FF5E5B?logo=ko-fi&logoColor=white)](https://ko-fi.com/clintcan)

A native RDP server for macOS, written in Rust on top of [IronRDP]. Connect from `mstsc`, the Windows App / Microsoft Remote Desktop, or FreeRDP and drive your Mac — authenticated against your local Mac account (NLA/CredSSP, TLS). What you get:

- **Desktop:** H.264 video (hardware-encoded, on by default, with optional adaptive bitrate) or legacy bitmaps; keyboard (non-US layouts auto-detected) and mouse with the real cursor shape; the session follows your client's resolution.
- **Clipboard & files:** text, images and rich text both ways; copy files and folders between Mac and Windows.
- **Audio:** Mac audio to the client; the client's microphone as a real Mac input device *(experimental)*.
- **Devices from the client:** drives mounted in Finder (read-write), smart cards for macOS apps, the webcam as a real Mac camera, and USB devices *(experimental)*.
- **Headless:** serve a virtual display so the Mac needs no monitor, with the physical screen blanked while you're connected.

This is the macOS equivalent of `xrdp`. Not a client, not a VNC bridge.

## Status

1.0 — daily-driver usable on a trusted LAN and over a VPN (ZeroTier, high-latency and mobile links included), with settings and outputs that stay compatible across 1.x ([compatibility promise](docs/compatibility.md)). Scope and limits: [Production readiness](#production-readiness).

**Latest: [v1.0.2](https://github.com/clintcan/macrdp/releases/latest)** — the virtual display back to its size after a phone, blank recovery for Windows App for macOS, Screen Recording on Intel Macs, and fixes for legacy bitmaps and the Settings window.

**Recent releases**

- **v1.0.1** (2026-12-31) — a security release (unauthenticated UDP peers, auto-unlock, smart-card reset), plus Print Screen as F13 and the mouse side buttons
- **v1.0.0** (2026-12-30) — the compatibility promise takes effect, after a 48-hour soak
- **v0.19.6** (2026-12-27) — the server's memory no longer grows with every keystroke and mouse move
- **v0.19.5** (2026-12-26) — the microphone from mstsc on Windows 11 at the right speed, faster connects on a Mac that has been up a long time, and a sooner first picture
- **v0.19.4** (2026-12-22) — a security release (the redirected drive and the stored password closed to other accounts on the Mac), and a file paste that survives a new copy on the client
- **v0.19.3** (2026-12-19) — config.env read the same way by the server and the controller, and a likely fix for mstsc drops after moving its window between monitors
- **v0.19.2** (2026-12-18) — hardened parsing of the client's login token, a cursor-size picker, window cycling and Spotlight that can't stall the server
- **v0.19.1** (2026-12-17) — a server stuck on a blocked call restarts itself, a relay-socket security fix, less wasted work for audio capture
- **v0.19.0** (2026-12-16) — the controller in Simplified Chinese, Traditional Chinese and Japanese, and a faster app switcher with clickable icons
- **v0.18.0** (2026-12-14) — a guided permission setup, a sharp picture on iPhone and other clients without H.264, a session-only microphone option, light and dark icons
- **v0.17.1** (2026-12-11) — sound on every connection (a capture stream gone silent after a display resize is rebuilt), and video that recovers after congestion
- **v0.17.0** (2026-12-09) — a local relay socket: a tunnel or reverse proxy on the Mac can pass on each client's real address (off by default, with a controller switch)
- **v0.16.1** (2026-12-08) — one virtual display identity across starts (macOS no longer gains a display on every start), plus notes on a switched-off monitor and two mstsc quirks
- **v0.16.0** (2026-12-07) — security release (two advisories): UDP multitransport and the login lockout hardened, local channels closed to other accounts on the Mac
- **v0.15.0** (2026-12-06) — H.264 video by default, keys released in another window no longer stay down, macrdp built on current upstream IronRDP
- **v0.14.0** (2026-12-04) — sharp text over H.264, sound about 25 ms sooner, steadier blank recovery on Windows 10 mstsc
- **v0.13.0** (2026-12-01) — snappier sessions (no longer a background daemon), a faster first connect, a simpler controller with a user manual
- **v0.12.0** (2026-11-27) — four security fixes, a quicker first connect after a restart, HiDPI with multi-monitor, the Dock and menu bar on the remote screen
- **v0.11.2** (2026-11-25) — USB redirection works again (broken since v0.10.10), and quieter logs
- **v0.11.1** (2026-11-25) — multi-monitor follows the client's monitor changes; a multi-monitor capture leak fixed
- **v0.11.0** (2026-11-25) — multi-monitor sessions (experimental), connection quality by default, windows that follow you
- **v0.10.10** (2026-11-24) — IronRDP rebased onto current upstream, lossy audio and video on two UDP tunnels, clipboard and cursor fixes
- **v0.10.9** (2026-11-21) — Windows App on Windows connects first time, connection-quality reporting, IronRDP from a fork
- **v0.10.7** (2026-11-20) — no frozen start on Windows 10 mstsc, an ack-lag cap, UDP out of experimental
- **v0.10.6** (2026-11-16) — no restart loop on a wrong password, a HiDPI virtual display, Windows 10 mstsc pictures
- **v0.10.5** (2026-11-13) — UDP multitransport fixes: mstsc's tunnel stays up, lossy audio plays again
- **v0.10.4** (2026-11-13) — true-colour cursors, native-style app switching, `--reverse-scroll`, pre-login timeout
- **v0.10.3** (2026-11-13) — Finder writes to redirected drives; the keyframe backoff works
- **v0.10.2** (2026-11-13) — no session freezes from Universal Clipboard items; no stuck drive mount after a restart
- **v0.10.1** (2026-11-12) — mstsc fixes: no drop after a blank-screen recovery, no adaptive-bitrate stutter on a LAN
- **v0.10.0** (2026-11-12) — IronRDP update: stalled-client timeout, iOS Windows App cursor, mute-on-minimize for FreeRDP/Thincast
- **v0.9.11** (2026-10-01) — input fixes: held modifiers on clicks, Ctrl+click→Cmd+click under `--map-ctrl-to-cmd`
- **v0.9.10** (2026-09-30) — microphone redirection *(experimental)*; `--lock-on-disconnect` no longer locks under a reconnecting client
- **v0.9.9** (2026-09-29) — rich-text clipboard in both directions
- **v0.9.8** (2026-09-27) — lock while away: `--lock-on-disconnect` + `--auto-unlock` *(experimental)*
- **v0.9.7** (2026-09-19) — security patch: rustls, cryptoki and h2 advisories
- **v0.9.6** (2026-08-16) — fixes a scroll-down regression and an unauthenticated denial of service
- **v0.9.5** (2026-08-06) — IronRDP update; two vendored forks retired
- **v0.9.4** (2026-08-05) — security hotfix for a pre-TLS denial of service
- **v0.9.3** (2026-07-29) — a second client takes over the session; blank-recovery storm-guard fix
- **v0.9.2** (2026-07-26) — blank recovery no longer drops a session that is working
- **v0.9.1** (2026-07-23) — `--shield-primary`: headless and still lockable
- **v0.9.0** (2026-07-20) — the client's webcam as a real Mac camera

Full per-release notes (what shipped, what was verified live, and the war stories): **[docs/release-history.md](docs/release-history.md)**.

## Production readiness

Short version: **production-ready for single-user use on a LAN or VPN** — soak-tested past 48 h four times with no leaks or panics, hardened, and abuse-tested. **Not an enterprise RDP server:** one session at a time, a solo project with no SLA, and features marked *experimental* (for example multi-monitor, USB, microphone, camera, lock-on-disconnect/auto-unlock) haven't been soak-tested. **Never expose it — or any RDP server — on a public IP;** reach it over a VPN or RD Gateway.

**Solid (verified on real mstsc / Microsoft Remote Desktop / FreeRDP):** TLS + NLA/CredSSP auth against your Mac account (Keychain-backed, real CA certs supported, per-IP rate-limiting + lockout + audit log); the full daily workflow (display, input incl. non-US layouts, clipboard/files both ways, audio, drive + smart-card redirection, headless virtual displays); H.264 with congestion-responsive rate control that degrades gracefully instead of freezing; signed/notarized packaging with a LaunchAgent, menu-bar controller, and a health-check watchdog; soak-tested past 48 h four times (v0.9.3, v0.9.6 and two IronRDP updates; no leaks, 0 panics) and abuse-tested; 470+ tests in CI.

**Know before relying on it:** single session/single user; no printer redirection (multi-monitor is experimental); DRM video and password-manager windows capture black (macOS policy, not fixable); synthetic input can't reach the login window/secure fields (same); reconnecting *mstsc* can briefly show a blank screen (client quirk — the server now auto-heals it in ~4 s by reactivating the RDP core in place, no user action); the UDP paths are opt-in and newer than the TCP core; it's a solo v0 on a fork of [IronRDP], no SLA. **Never expose any RDP server on a raw public IP — reach it over a VPN or RD Gateway.**

Details and the path to closing the gaps: [docs/production-readiness-roadmap.md](docs/production-readiness-roadmap.md). What stays stable from 1.0 on (settings, the audit and stats outputs, install paths) and how a setting is deprecated: [docs/compatibility.md](docs/compatibility.md) (draft).

## Quick start

**New to macrdp? Read the [user manual](docs/user-manual.md)**: installing, connecting, every
setting in the controller with screenshots, and troubleshooting.

**With Homebrew** (Apple Silicon, macOS 14+), installing the same notarized build as the releases:

```bash
brew tap clintcan/tap
brew trust clintcan/tap    # current Homebrew asks you to trust third-party taps
brew install --cask macrdp
```

Open **macrdpController** in Applications and click **Start Server** in the
[setup guide](docs/user-manual.md#first-start). The controller stores your Mac password
in Keychain and sets the server to start at login. Enable **Screen Recording** and
[keyboard and mouse control](docs/user-manual.md#keyboard-and-mouse-control) for **macrdp.app**.
On macOS 27.3 or later, click **Set Up…** and use **+** in **System & App Protection Override**
to add the server. Leave the controller running so it can restart the server when idle if needed.
Reopen **Setup Guide…** from the display icon in the menu bar.

After `brew upgrade`, restart the server with `launchctl kickstart -k gui/$UID/com.clintcan.macrdp`.
The cask ships the signed app with the USB redirection entitlement and a stable signing
identity so permissions survive upgrades.

**After a reboot, someone has to log in before you can connect.** macrdp runs in your user session, which only starts once you log in, so it can't show the login screen ([#237](https://github.com/clintcan/macrdp/issues/237)). With FileVault on, no remote-desktop server can, since the disk unlocks before macOS starts any network service. To get in after a reboot, log in once with macOS Screen Sharing (VNC) and then connect over RDP. For a planned reboot with FileVault on, `sudo fdesetup authrestart` unlocks the disk for that one restart. Automatic login (System Settings › Users & Groups, FileVault off only) also works, at the cost of the Mac booting straight to an unlocked desktop.

**From source:**

```bash
cargo build --release
codesign -s - --force target/release/macrdp   # ad-hoc sign: TCC grants hold for this build (re-grant after a rebuild)
./target/release/macrdp
```

Enter your Mac password at the terminal. macrdp checks it against your local account
with PAM `checkpw` and uses it as the RDP credential. At startup macrdp requests at most
one missing permission. In System Settings → Privacy & Security, enable **Screen Recording**
for the desktop. For the keyboard and mouse, use **Accessibility** through macOS 26,
**Device Control and Data Access** on 27.0–27.2 or **System & App Protection Override**
on 27.3 and later. Review the [access options](docs/user-manual.md#keyboard-and-mouse-control),
then restart macrdp.
If mstsc reports "the user account is not authorized for remote login", check Screen
Recording first. In mirror mode the server can listen before it can capture the desktop.

Then connect from a client to `<your-mac-ip>:3390` with your Mac username and password. `mstsc` will prompt for credentials in its own NLA dialog — no need to pre-type the username.

Common flags to try next (full reference: [docs/configuration.md](docs/configuration.md)):

```bash
./macrdp --adaptive-bitrate                 # congestion-responsive H.264 rate control (recommended off-LAN)
./macrdp --no-h264                          # legacy bitmaps only, not H.264
./macrdp --bind 0.0.0.0:3390                # accept LAN connections (keep it OFF public IPs)
./macrdp --virtual-display --width 2560 --height 1440   # headless second desktop; local screen untouched
./macrdp --map-ctrl-to-cmd                  # Windows Ctrl+C/V/X muscle memory drives macOS copy/paste
```

## Hotkeys

macrdp reimplements the macOS symbolic hotkeys in user space (WindowServer won't fire them for forwarded events). On a **Windows client the Cmd key is the Windows key**, so press the Win-key equivalent:

| Keys (on the client) | Action |
|---|---|
| **Cmd+Tab** / **Cmd+Shift+Tab** | Cycle apps (forward / back); the app you land on is surfaced |
| **Cmd+\`** / **Cmd+Shift+\`** | Cycle windows of the current app |
| **Cmd+Space** | Spotlight |
| **Cmd+Shift+3 / 4 / 5** | Screenshots (full screen / region / Screenshot.app) |
| **Ctrl+Alt+G** | Gather windows stranded off the virtual display (headless `--capture-primary`/`--detach-primary` modes) |
| **Ctrl+Alt+Shift+R** | On-demand A/V resync — repaint a stale/idle-blanked screen (forced keyframe) and re-sync drifted audio, without disconnecting. Handy for mstsc after hours idle. |

Optional flags: `--alt-tab-switch` / `--alt-backtick-switch` / `--alt-space-spotlight` accept **Option+Tab** / **Option+\`** / **Option+Space** as the same triggers; `--alt-q-quit` sends **Option+Q** (Alt+Q from the client) as **Cmd+Q** to quit apps; `--app-switcher-hud` draws a visible switcher overlay; `--map-ctrl-to-cmd` remaps Windows **Ctrl+C/V/X/…** editing shortcuts to their **Cmd** equivalents.

> **mstsc tip:** if **Cmd+Tab** seems ignored, set **Local Resources → Keyboard → "Apply Windows key combinations"** to **"On the remote computer"** (or go full-screen) — the windowed default eats **Win+Tab** locally as Task View.

## Auto-start at login (launchd)

```bash
dist/install.sh
```

Builds + signs + installs to `~/.local/bin/macrdp`, stores your Mac password in the macOS Keychain under service `macrdp`, drops a launchd plist at `~/Library/LaunchAgents/com.user.macrdp.plist`, and loads it. macrdp will start on every login and restart if it crashes. Re-run the script after `cargo build --release` to refresh the installed binary.

```bash
launchctl print gui/$UID/com.user.macrdp | head    # status
launchctl kickstart -k gui/$UID/com.user.macrdp    # restart
launchctl bootout gui/$UID/com.user.macrdp         # stop / uninstall
```

## Building the full app

`dist/install.sh` installs a bare binary. The signed **macrdp.app** includes background-agent
support and the smart-card IFD handler. The packaging tools also build the menu-bar controller
and a distributable DMG with optional notarization. Keeping TCC grants across rebuilds
requires a stable signing identity.

```bash
packaging/make-app.sh                                 # build + sign + install to /Applications
security add-generic-password -s macrdp -a "$(id -un)" -w 'YOUR_PASSWORD'
packaging/install-launchagent.sh                      # load LaunchAgent (label com.clintcan.macrdp)
```

Feature toggles, bind address, and extra flags live in `~/Library/Application Support/macrdp/config.env` — outside the bundle, so edits never disturb the signature or TCC grants. The full packaging guide (Developer-ID signing, notarization, the DMG, the controller app, icons, TCC notes): **[packaging/README.md](packaging/README.md)**.

## Release artifacts

Pushing a `v*` tag runs the [release workflow](.github/workflows/release.yml), which builds on an Apple-Silicon runner and attaches these to a draft GitHub Release (Apple Silicon / `aarch64-apple-darwin` only):

| File | What it is |
|------|------------|
| `macrdp-<ver>-aarch64-apple-darwin.tar.gz` | the **bare CLI binary** + `LICENSE`/`README` |
| `macrdp-<ver>-aarch64-apple-darwin-app.zip` | the full **`macrdp.app`**, with the embedded smart-card IFD handler + installer — the only artifact that carries everything `--enable-smartcard-redirection` needs |
| `SHA256SUMS` | checksums for both |

Both are **ad-hoc signed, not notarized** — open the app once via **right-click → Open** (or `xattr -dr com.apple.quarantine macrdp.app`).

Each release also carries **`macrdp-<ver>-usb.dmg`**, built and attached by hand rather than in CI: the **Developer-ID-signed, notarized, entitled** build with both the server and the menu-bar controller app. It's the only build in which `--enable-usb-redirection` works, and it's what the [Homebrew cask](#quick-start) installs. To make your own signed build, use [packaging/make-app.sh](packaging/README.md).

## Documentation

| Guide | What's in it |
|-------|--------------|
| **[User manual](docs/user-manual.md)** | Start here: install, first start, connecting from each client, every controller setting (with screenshots), bringing your drives, microphone, webcam and smart card along, shortcuts, troubleshooting, and removing macrdp. |
| **[Configuration & CLI](docs/configuration.md)** | Every flag, the auth-hardening environment variables (rate-limit/lockout/audit), headless mode (`--virtual-display`, `--detach-primary`/`--capture-primary`), and a full set of example invocations. |
| **[Video](docs/video.md)** | The H.264/EGFX pipeline, Retina capture (`--hidpi`), client-resolution auto-adopt and letterboxing, bitrate/keyframe tuning, the mstsc reconnect-blank quirk and its in-place auto-recovery, and the vImage color-conversion benchmarks. |
| **[Audio](docs/audio.md)** | RDPSND PCM, opt-in AAC compression (`--enable-aac`), the self-healing capture stream, mute-on-minimize — and the experimental **microphone redirection** (`--enable-microphone-redirection`): the client's mic as a real macOS input device. |
| **[File copy](docs/file-copy.md)** | Mac↔Windows clipboard file copy (files and folder trees), lazy vs eager paste, and the two Windows-side gotchas (Explorer folder-copy, archive shell extensions). |
| **[Drive redirection](docs/drive-redirection.md)** | Mounting the client's drives as read-write Finder volumes (`--enable-drive-redirection`) — how the in-process NFS bridge works and what to expect from permissions. |
| **[Camera redirection](docs/camera-extension-setup.md)** | Presenting the client's **webcam as a real macOS camera** (`--enable-camera-redirection`) — the one-time system-extension setup and activation, how the MS-RDPECAM → VideoToolbox → CoreMediaIO pipeline fits together, and the four CoreMediaIO failure modes that all fail *silently*. **For a webcam use this, not USB redirection** — it's the path mstsc feeds. |
| **[Smart-card redirection](docs/smart-card-redirection.md)** | Using the client's smart card from macOS apps (`--enable-smartcard-redirection`) — one-time IFD-handler install, the USB-trigger caveat, upgrade/reload notes, and why it's a user-space handler rather than USB passthrough. |
| **[Audit log & SIEM](docs/audit-log.md)** | The security audit events (accept / reject / auth / disconnect) — every field and how to interpret them — plus [forwarding the JSON stream](docs/siem-forwarding.md) to a SIEM/SOC collector (Vector / Fluent Bit / rsyslog) and a runnable [OpenSearch SIEM tutorial](docs/siem-tutorial.md) that detects an RDP brute-force end-to-end. |
| **[vs. other OSS RDP servers](docs/oss-rdp-server-comparison.md)** | Two parts. **Part 1** — the evidence behind every "first" claim in these docs, verified adversarially against FreeRDP/xrdp and re-checked in the source, including what macrdp is **not** first at and how to re-verify when upstreams move. **Part 2** — an honest head-to-head against the other native macOS RDP servers (`x6nux/macrdp`, `RDPonMAC`), written steelmanning theirs, including where they beat us. |
| **[Release history](docs/release-history.md)** | Per-release narrative of what shipped and what was live-verified. |
| [CLAUDE.md](CLAUDE.md) | Developer/agent index — current release, plus pointers to the feature list, architecture, macOS gotchas and known quirks. |

## Why this was made

This was done to scratch an itch. There are practically no active open source RDP servers for macOS. The closest project with this functionality is xrdp; however it only runs on Linux/Unix machines and has no homebrew equivalent on Macs. The initial POC was done in a few hours with the help of Claude and ran pretty well from the start. Additional combing through pcap files and documentation, and debugging each mstsc/FreeRDP connect, is what makes this work tedious yet rewarding when it finally works. Multi-monitor support was on the list for when I'm bored or need a distraction from real life; it arrived (experimental) in v0.11.0.

## Support this project

macrdp is free and open source, built and maintained by one person in their spare time. If it's helped you out, support is welcome — totally optional, no pressure.

- ☕ **[Buy me a coffee on Ko-fi](https://ko-fi.com/clintcan)**

It goes to what keeps macrdp working: the Apple developer membership that signs and notarizes every release, the Windows, Mac and mobile clients and USB devices it's tested against, and the time spent tracking down client-specific bugs and contributing fixes upstream to [IronRDP].

**Using macrdp at work?** If your team or an MSP relies on it, a sponsorship helps keep it maintained and secure. Get in touch through the Ko-fi page to talk about sponsoring, the issues that matter most to your team, or a supported build.

Other ways to help, just as welcome: report bugs with your client and its version, test releases with a client you use, or send a pull request (see [CONTRIBUTING.md](CONTRIBUTING.md)).

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option. Being permissively licensed, a productized/notarized build may be sold commercially with support — that's selling the product, not a license exemption.

[IronRDP]: https://github.com/Devolutions/IronRDP
