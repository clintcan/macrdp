# Login window: sign in over RDP after a log out or reboot

Normally macrdp runs inside your user session, so after a log out or a reboot
nothing answers until someone signs in at the Mac. Login-window mode closes that
gap: a second copy of macrdp, run as root by a LaunchAgent limited to the login
window, serves the macOS login screen. You connect, sign in at the login window
as you would at the Mac, and the client then reconnects to your own macrdp.

Posted keyboard and mouse events never reach the login window (macOS blocks
them there), so input goes through a virtual keyboard and mouse:
Karabiner-DriverKit-VirtualHIDDevice, driven by a small helper, `macrdp-vhid`.

## How it works

| Piece | What it does |
|---|---|
| `macrdp --login-window` | Serves only the login screen: display, cursor and input. Everything else (clipboard, audio, drives, USB, smart card, camera, virtual display, UDP) is off. `--skip-auth` is refused. |
| `macrdp-vhid` | Started by macrdp; turns RDP keyboard and mouse input into reports for the Karabiner virtual keyboard and mouse. The pointer is moved by warping the cursor; clicks, wheel and keys go through the virtual devices. |
| `com.clintcan.macrdp.loginwindow` | Global LaunchAgent, `LimitLoadToSessionType = LoginWindow`, runs the above as root. launchd starts it at the login window and ends it when a user logs in. |
| `com.clintcan.macrdp.vhid-daemon` | LaunchDaemon that keeps the Karabiner virtual HID daemon running from boot. |
| RDP login | A username and password stored root-only for this mode. NLA checks clients against it before they see the screen. It is not your Mac password (you may choose the same one); at the login window you then sign in as usual. |

At login the login-window server drops the connection and exits; your own
macrdp starts in your session on the same port, and the client reconnects to
it. Both must listen on the wildcard address (`0.0.0.0`, or `[::]` for IPv6) on the same port: a
specific-address listener can sit beside a wildcard one on the same port, and
the client would land on the wrong one.

## Setup, in order

Everything below is done once, from your logged-in session, before you log out.

### 1. Install the Karabiner virtual HID driver

Download the `.pkg` of Karabiner-DriverKit-VirtualHIDDevice (by pqrs-org,
public domain) from its releases page and install it:
<https://github.com/pqrs-org/Karabiner-DriverKit-VirtualHIDDevice/releases>.
Use the release that matches the client version pinned in
`packaging/macrdp-vhid/build.sh`.

Activate the driver, then approve it when macOS asks:

```bash
/Applications/.Karabiner-VirtualHIDDevice-Manager.app/Contents/MacOS/Karabiner-VirtualHIDDevice-Manager activate
```

System Settings > General > Login Items & Extensions > Driver Extensions:
switch on Karabiner-DriverKit-VirtualHIDDevice. (On older macOS releases the
Allow button is in System Settings > Privacy & Security.)

If you already use Karabiner-Elements, its driver is the same one; keep the
versions in step.

### 2. Build and install

```bash
cargo build --release
packaging/macrdp-vhid/build.sh            # or: packaging/macrdp-vhid/build.sh macrdp-dev
sudo packaging/install-loginwindow.sh target/release/macrdp \
    packaging/macrdp-vhid/build/macrdp-vhid \
    ~/Library/Application\ Support/macrdp
```

The first argument can also be the binary in your app bundle,
`/Applications/macrdp.app/Contents/MacOS/macrdp`. The third argument, your own
macrdp folder, is optional but recommended:

- its `cert.pem` and `key.pem` are copied, so the client sees the same
  certificate before and after login and doesn't warn twice;
- the port is taken from its `config.env` (`BIND`), so both servers use the
  same one. Without it the port is 3390.

The installer asks for the **RDP username and password for the login window**
(typed twice, hidden). This is what the RDP client sends; it is not your Mac
password.

Make sure your own macrdp listens on the wildcard address on that port:
`BIND="0.0.0.0:<port>"` in `~/Library/Application Support/macrdp/config.env`
(the default `127.0.0.1:3390` only answers on the Mac itself). The installer
warns when it differs.

When it finishes, the installer prints the remaining steps, which are below.

### 3. Grant Screen Recording

macOS never shows a permission prompt for a root process, so add the binary by
hand:

1. System Settings > Privacy & Security > Screen Recording.
2. Click **+**, press **Cmd+Shift+G**, enter
   `/Library/PrivilegedHelperTools/macrdp-loginwindow`, choose **Open**.
3. Switch it on.

Without the grant the server logs how to fix it, keeps the port closed, and
checks again every 30 seconds.

The installer signs the binary with your `macrdp-dev` code-signing certificate
when your keychain has one (see [packaging/README.md](../packaging/README.md);
`CODESIGN_IDENTITY` overrides it), and the grant then survives reinstalls. An ad
hoc signed build needs the grant again after every reinstall.

This mode does not need Device Control and Data Access, because it never posts
events.

### 4. Allow the window picker bypass

At the first connect, macOS asks: "macrdp-loginwindow is requesting to bypass
the system private window picker". Click **Allow**. You can click it through
the RDP session.

### 5. Log out (or reboot), connect, sign in

1. Log out, or reboot. A reboot reaches the login window only with FileVault
   off; with FileVault on, the Mac stops at the FileVault unlock screen, which
   runs before macOS and before any LaunchAgent.
2. Connect an RDP client to the Mac on the port above, with the RDP login from
   step 2.
3. Sign in at the Mac login window with your Mac account.
4. The session resets and the client reconnects to your own macrdp on the same
   port. If your macrdp uses a different username or password, the client asks
   for them.

## Files

| Path | What |
|---|---|
| `/Library/PrivilegedHelperTools/macrdp-loginwindow` | the macrdp binary, signed again at install |
| `/Library/PrivilegedHelperTools/macrdp-vhid` | the virtual HID helper |
| `/Library/LaunchAgents/com.clintcan.macrdp.loginwindow.plist` | the login-window agent |
| `/Library/LaunchDaemons/com.clintcan.macrdp.vhid-daemon.plist` | keeps the Karabiner daemon running |
| `/Library/Application Support/macrdp/loginwindow.env` | settings, same keys as `config.env`; kept if it already exists |
| `/Library/Application Support/macrdp/loginwindow.cred` | the RDP login (root, 600) |
| `/Library/Application Support/macrdp/cert.pem`, `key.pem` | the copied certificate pair; without them macrdp makes its own here |
| `/Library/Logs/macrdp/loginwindow.log` | the log |
| `/Library/Logs/macrdp/loginwindow.err.log` | what macrdp prints before its log is set up, and the helper's log lines |

`BUNDLE_PREFIX` changes the `com.clintcan` part of both labels; pass the same
value to the uninstaller.

## Settings

`loginwindow.env` takes the same keys as `config.env`, but only display, cursor
and input settings take effect. The installer writes:

- `BIND=0.0.0.0:<port>` (or `BIND=[::]:<port>` when your own BIND is IPv6):
  the address is always the wildcard in this mode.
- `BLANK_RECOVERY=0`: blank recovery depends on the link RTT, which this mode
  doesn't measure.
- `#ENABLE_H264=1`: set `ENABLE_H264=0` for bitmaps only (no GPU encode).

The helper always runs from `/Library/PrivilegedHelperTools/macrdp-vhid`,
where the installer puts it; the path is not a setting (a `VHID_HELPER` line
left in `loginwindow.env` is ignored, and the installer says so). If that file
is missing or not executable, input is dropped and the log says so.

The server reads the file when it starts, which is at the next login window.

## Things to know

- While the mode runs the Mac doesn't idle-sleep at the login window (macrdp
  runs `caffeinate -ims`), but the display may sleep. A click or key press
  from the client wakes it; a mouse move alone may not, because the pointer
  is moved by warping the cursor rather than through the virtual mouse.
  `EXTRA_FLAGS=--allow-sleep` turns that off.
- Accepted risk: the login-window server listens on every interface (the
  wildcard address, so the hand-off with your own macrdp works), even when
  your own macrdp listens on loopback only. Connections from loopback (for
  example through an SSH tunnel) are exempt from the connection guard's rate
  limit, as they are in a user session. The installer warns when your
  `config.env` has no BIND or a loopback-only one, since remote clients then
  reach the login window but not your own macrdp after login.
- At boot the Karabiner daemon may come up after macrdp; input is dropped until
  the virtual devices are ready, and the log says so.
- Typing and clicks need the Karabiner daemon job
  (`com.clintcan.macrdp.vhid-daemon`, or `<BUNDLE_PREFIX>.macrdp.vhid-daemon`
  if you installed with another `BUNDLE_PREFIX`); the pointer still moves
  without it. The installer checks at the end that the job is running and
  warns if not. When the helper can't reach the daemon for a few seconds, the
  log has an error naming the installed job and saying how to check it and
  bring it back: `sudo launchctl kickstart -k system/<label>` when it is
  loaded, or `sudo launchctl bootstrap system /Library/LaunchDaemons/<label>.plist`
  when it isn't. (The installer passes the label to the server through the
  LaunchAgent's `MACRDP_VHID_DAEMON_LABEL`.)
- When the helper binary can't be run, the log has a warning the first time
  and then at most every 10 minutes while it keeps failing.
- Reinstalling restarts the daemon job, or reloads it (bootout, then
  bootstrap) when its plist changed.
- Keys and buttons still held are released when a connection ends and when the
  server exits at login. Input still queued for the helper is dropped at both
  points, so nothing typed before a disconnect or a login plays afterwards.
- A user seen on the console counts only once it holds for a few reads over
  about 2 seconds, so a stale owner right after a log out doesn't make the
  server exit.
- The log (`/Library/Logs/macrdp/loginwindow.log`) says that the RDP login
  loaded, never its username.
- The installer refuses to write through a symlink at any of its targets, and
  resets an existing `loginwindow.env` to root:wheel, 644, no ACL.
- If a user session already holds the port (fast user switching), the
  login-window server exits without serving.
- The first time you sign in after using the virtual keyboard, macOS may show
  Keyboard Setup Assistant for it. Close it, or pick your keyboard type.
- Fast user switching, two users logged in at once, and staying connected
  through login are out of scope.

## Uninstall

```bash
sudo packaging/uninstall-loginwindow.sh           # keeps settings, RDP login, cert pair
sudo packaging/uninstall-loginwindow.sh --purge   # deletes them too
```

It removes the agent, both binaries and the Karabiner daemon job, and keeps the
logs. The Karabiner driver package stays installed; remove it with its own
uninstaller if you no longer need it. Remove the Screen Recording entry in
System Settings with the **-** button.
