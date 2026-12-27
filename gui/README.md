# macrdp Controller (menu-bar app)

A small AppKit menu-bar (tray) app that **controls** the macrdp LaunchAgent and
its `config.env` — start/stop the server, flip feature toggles, jump to the
permission panes, and open the log. It's a separate controller process, not the
server: quitting it leaves macrdp running under launchd.

## Why a separate process (not UI inside the Rust binary)

macrdp's tokio runtime owns the main thread, but AppKit's menu bar **must** run
on the main thread — so an in-process UI would mean restructuring the carefully
tuned threading/QoS model. The controller sidesteps that entirely: it drives
the server through `launchctl` and the shared `config.env`. TCC is unaffected —
the Screen Recording and input grants belong to the macrdp *binary* (the
API caller), and this controller needs none of them.

## Interface language

The status menu and settings sidebar share a language picker. The controller
stores `interfaceLanguage` in its own preferences. Open windows and menus update
without writing `config.env` or restarting the server. The server reads the
preference when it sends a notification about failed automatic unlock attempts.

See [Contributing translations](../docs/translations.md) for the resource layout,
English fallback and checks. Keep diagnostic logs and command-line output in
English so the controller can continue to recognize server messages.

## Build & install

Prereq: build the server bundle (`../packaging/make-app.sh`). You do **not**
need to run `install-launchagent.sh` — the controller **self-installs** the
LaunchAgent and onboards the Keychain password on first **Start** (see below).

```bash
./make-tray-app.sh                                  # -> /Applications/macrdpController.app
APP_DIR="$HOME/Applications" ./make-tray-app.sh     # or install without sudo
open "/Applications/macrdpController.app"            # display icon appears in the menu bar
```

Built with plain SwiftPM (no `.xcodeproj`): `swift build -c release` produces
the executable, `make-tray-app.sh` wraps it into a signed `LSUIElement` bundle
in `target/` and installs it.

The bundle-ID prefix is configurable with `BUNDLE_PREFIX` (default `com.clintcan`)
— the controller becomes `$BUNDLE_PREFIX.macrdp.controller` and derives the
server's LaunchAgent label by stripping `.controller` at runtime. **Use the same
`BUNDLE_PREFIX` here as in `../packaging/`**, or the controller drives the wrong
agent.

## First-run self-install

Copy both apps to `/Applications` and open **macrdpController**. The
[setup guide](../docs/user-manual.md#first-start) opens on first use and when access is missing unless reminders are disabled.
**Start Server** looks for `macrdp.app` alongside the controller, then in
`/Applications` and `~/Applications`. It asks for your Mac account password if
needed, stores it in Keychain using `security` and installs the LaunchAgent.
The first start leaves the agent launched by `bootstrap` running so it can
finish presenting its permission prompt.

No Terminal, no `install-launchagent.sh`. For unattended/MDM deploys there's a
headless equivalent:

```bash
macrdpController.app/Contents/MacOS/macrdptray --install-agent   # locate + write + load agent
macrdpController.app/Contents/MacOS/macrdptray --print-paths      # diagnose resolved paths (no side effects)
```
(`--install-agent` assumes the Keychain password is set separately.)

## Checking permissions

The server publishes `permission-status.json` in `~/Library/Application Support/macrdp/`.
The controller checks the running agent's PID and start time before using that report
or writing `permission-request.json`. Requests target only the current process.

**Recheck** asks the server to run its own executable in `--permission-probe` mode.
This short-lived process checks both permissions and exits before initializing
credentials, capture or the listener. If it sees a grant the running process cannot
use yet, the controller marks that permission **Allowed, restart required**. The
controller can then send a separate `apply` request after both grants are confirmed.
The running agent rechecks grants and defers until connections, display restoration
and delayed locking are finished. A stopped agent stays stopped. Manual **Restart
Server…** disconnects active clients. A text-only denial can instead be retried
once on the next connection after both live and fresh recording checks pass.

Automatic restart requires PID 1 as the parent and an `XPC_SERVICE_NAME` matching
the server's bundle identifier, including any custom `BUNDLE_PREFIX`. A process
orphaned by a terminal can also have PID 1 as its parent. Without a matching
label, restart the server manually after granting access.

At startup the server requests at most one missing permission, starting with Screen
Recording. It waits 24 hours before asking automatically for the same missing grant
again. The server waits five seconds between manual requests for the same grant.
**Ask Again** requests access and opens the matching pane even if macOS suppresses
the dialog. **Open Settings** opens that pane without requesting access.

The [setup guide](../docs/user-manual.md#keyboard-and-mouse-control) and
**Advanced › Permissions** use the Mac's name for keyboard and mouse control.
Through macOS 26 it's **Accessibility**, and on 27.0–27.2 it's **Device Control and
Data Access**. Both support dragging the server app from the guide or adding it with **+**.

On 27.3 and later, **Set Up…** asks the server to request missing input access
and opens **System & App Protection Override**. A floating guide explains the **+**
menu. If the server is missing, use **Choose App…** and drag the icon from the
floating guide into the file picker. As a fallback, **Copy Path** copies the
server bundle's path only when clicked. **Limited** means the server has AX trust
but macOS hasn't confirmed it can post keyboard and mouse events system-wide.
The controller reads the running agent's executable path so a second copy
next to the controller won't be suggested by mistake. When stopped, it uses
the same app search as **Start Server**.

## Menu

- **Status header** — running (with pid) / stopped / not installed; a
  **⚠️ error** line appears when stopped and the log shows a known failure (login
  failed / port in use / crash). The menu-bar icon dims when not running.
- **Set Up Remote Desktop** — one click applies the recommended config (virtual
  display + detach + H.264 + app-switcher HUD + per-connection workers) and
  starts. Shown until that config is active.
- **Start · Stop · Restart** — self-installs on first run, then `kickstart -k` /
  `bootout` the agent (with EIO retry).
- **Options** — H.264 / AAC / HiDPI / **Un-minimize on Cmd+Tab** / **App-switcher HUD** /
  **Per-connection workers (reconnect fix)** checkmarks, **Drive / Smart-card
  redirection** toggles, **UDP multitransport** + **↳ Move video to UDP (clean
  link only)** (experimental; mutually exclusive with per-connection workers,
  enforced with an alert), plus **Allow network connections** (flips `BIND` between
  `127.0.0.1` and `0.0.0.0`, preserving the port, with a confirmation before
  exposing to the LAN); shows the current listening address. All write
  `config.env` and live-`kickstart` if running.
- **Install smart-card handler…** — one-time privileged install of the PC/SC IFD
  handler (the redirection toggle only flips the server flag). Pops up a list of
  your **attached USB devices** to pick the load trigger (macOS loads the driver
  only on a USB hotplug matching its VID/PID), passes the choice to the embedded
  installer as `IFD_VID`/`IFD_PID`, and runs it (one admin prompt). Choose
  *Keep default trigger* to leave the bundle's baked-in IDs.
- **Display** — **Virtual display (headless)** toggle, a **Primary screen** radio
  (`PRIMARY_MODE`: *Keep local screen on* / *Detach — move apps to remote* /
  *Blank — keep apps on Mac*), and a **Virtual display resolution** picker
  (1280×720 / 1600×900 / 1920×1080 default / 2560×1440). **Detach** disables the
  physical panel so macOS moves your real apps onto the virtual display (the
  responsive "remote into my desktop" setup); **Blank** (capture) just blacks the
  panel and leaves apps on it. Both need the virtual display, so picking either
  auto-enables it; turning the virtual display off resets the mode to *Keep on*.
  A virtual display at the client's resolution is captured 1:1 (no scaling), so
  it's snappier than mirroring a non-matching panel.
- **Edit config… · Set/Change Account Password…** — edit flags; (re)store the
  Keychain password.
- **Open Logs** — opens `~/Library/Logs/macrdp.log`.
- **Setup Guide…** opens the guide again. **Advanced › Permissions** shows
  the same report and offers **Refresh status**.
- **Quit Controller** — quits the menu-bar app only; the server keeps running.

## Distribution (paid product)

Ad-hoc signing is local-only. For a shippable build, sign with a Developer ID
and notarize (same env contract as `packaging/`):

```bash
xcrun notarytool store-credentials macrdp-notary \
  --apple-id you@example.com --team-id TEAMID --password <app-specific-pw>

CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" \
  NOTARIZE=1 NOTARY_PROFILE=macrdp-notary ./make-tray-app.sh
```

This is MIT-licensed; selling a productized, notarized build + support is fully
compatible with that (you're selling the product, not a license exemption).
The Mac App Store is not viable for the server it controls (private
`CGVirtualDisplay` API + system-wide input/capture) — ship a direct download.

## Notes
- To auto-launch the controller at login: System Settings → General →
  Login Items → add `macrdpController.app` (the server itself already
  autostarts via its own LaunchAgent).
