# macrdp user manual

macrdp lets you use your Mac from another computer with Microsoft's Remote Desktop: the
**Windows App** (Windows, macOS, iPhone, iPad, Android), Windows' **Remote Desktop Connection**
(`mstsc`), or **FreeRDP** on Linux. You see the Mac's desktop, type and click on it, hear its
sound, copy and paste between the two, and can bring your own drives, microphone, webcam and
smart card into the session.

This manual covers installing it, connecting, and every setting in the controller. For the
technical detail behind each feature, see the [other guides](../README.md#documentation).

- [What you need](#what-you-need)
- [Install](#install)
- [First start](#first-start)
  - [Keyboard and mouse control](#keyboard-and-mouse-control)
- [Connect](#connect)
- [The controller](#the-controller)
- [Common setups](#common-setups)
- [Bringing your devices along](#bringing-your-devices-along)
- [Keyboard and shortcuts](#keyboard-and-shortcuts)
- [Troubleshooting](#troubleshooting)
- [Updating and removing macrdp](#updating-and-removing-macrdp)

## What you need

- A Mac with **Apple silicon** (M1 or later), on **macOS 14 Sonoma** or later.
- Your **Mac account's password**: clients log in with your Mac user name and password.
- A client on the other computer: the Windows App, Remote Desktop Connection (built into
  Windows), or FreeRDP.
- To connect from outside your home or office network, a **VPN** (ZeroTier, Tailscale, WireGuard
  or similar). Don't expose the RDP port directly to the internet.

## Install

**With Homebrew:**

```bash
brew tap clintcan/tap
brew trust clintcan/tap
brew install --cask macrdp
```

**Or from the release page:** download `macrdp-<version>-usb.dmg` from the
[latest release](https://github.com/clintcan/macrdp/releases/latest), open it, and drag
**macrdp** and **macrdpController** into **Applications**.

Either way you get two apps:

| App | What it is |
|---|---|
| **macrdp** | The server. It runs in the background; you never open it yourself. |
| **macrdpController** | A menu-bar app to start and stop the server and change its settings. |

## First start

Open **macrdpController** from Applications. The guide opens on first use and when
permissions go missing. With access ready, reopening the app opens Connection settings.
Select **Don’t show the setup guide automatically** to hide reminders without disabling
checks. **Setup Guide…** remains available from the menu bar.

![Setup guide for macOS 27.3 showing the server app and the Set Up button for keyboard and mouse control](images/manual/setup-override-en.png)

1. Click **Start Server**. The controller saves your Mac password in your login Keychain and
   sets the server to start whenever you log in.
2. Open **Screen Recording** (also called **Screen & System Audio Recording**) to share
   the desktop. Turn on **macrdp** in the screen recording list.
   If it's missing, click **+** and select **macrdp.app**. Before macOS 27.3 you can
   also drag it from the guide. The controller itself needs neither permission.
3. Set up [keyboard and mouse control](#keyboard-and-mouse-control) for the same server app.
4. Return to the guide or click **Recheck**. This checks both permissions without requesting
   access or interrupting a connection.
5. **Allowed, restart required** means macOS has recorded the grant but the running server
   may still lack access. Keep the controller running. When both permissions are granted,
   it asks the server to restart if needed after connections and pending display work end.
   **Manual restarts disconnect active clients.**
6. To accept connections from other computers, click **Connection Settings…**, turn on
   **Allow connections from the network**, and click **Apply**. With this option off, only
   this Mac can connect.

**Unchecked** means the controller has no report from the running server. **Unconfirmed**
can mean a check failed, the next connection needs to verify capture or an older server
cannot verify global input on macOS 27.3. Follow the hint in the guide. A passive check
never starts a capture.

During a one-time Screen Recording recovery attempt, audio capture stays off until
the server receives a fresh video frame. If you see the desktop but hear no sound,
reconnect once after the picture appears.

In mirror mode the server can listen without Screen Recording. If authentication succeeds
but the client reports insufficient privileges, check Screen Recording for **macrdp.app**.
The message in mstsc may look like an account login restriction.

> **After a reboot, someone has to log in before you can connect.** macrdp runs inside your user
> session, which only exists once you've logged in. To get in remotely after a reboot, log in
> once with macOS Screen Sharing, then connect with Remote Desktop.

### Keyboard and mouse control

Start in **Setup Guide…** or **Advanced › Permissions**. You can also open
**System Settings › Privacy & Security** yourself. The pane depends on your Mac.

| macOS | Pane for remote input |
|---|---|
| Through 26 | **Accessibility** |
| 27.0–27.2 | **Device Control and Data Access** |
| 27.3 and later | **System & App Protection Override** |

**Before macOS 27.3**, click **Open Settings** and turn on **macrdp**. If it's missing,
drag **macrdp.app** from the guide into the list or click **+**. **Show in Finder**
reveals the server app. **Ask Again** also asks the server to request access, even
if macOS no longer shows a prompt.

![On earlier systems you can drag the macrdp icon directly to the permission list](images/manual/setup-permissions.png)

**On macOS 27.3 and later**, keep any existing grant that works. For a new grant,
follow the steps in the floating guide.

![The steps that appear beside System Settings on macOS 27.3](images/manual/steps-override-en.png)

1. Click **Set Up…** to have the server request access and open the pane. If you see
   **Open Settings**, use that to review access. You can close the floating instructions
   at any time.
2. Click **+** below the list and select **macrdp** under **Recently Requested**.
   If it's missing, select **Choose App…** from the **+** menu and drag the macrdp.app
   icon from the floating guide into the file picker. Confirm the selected app.
   If dragging doesn't work, click **Copy Path**, press **⇧⌘G** in the file picker,
   paste the path and press Return.
3. Decide how much control to allow. **Choose Apps** limits access to selected apps.
   Remote typing and clicks may fail even in those apps. **Override System Protections**
   lets macrdp control the entire Mac and potentially access all your data. Choose it
   only if you trust this copy of macrdp and need control across the desktop. You
   don't need **Full Disk Access** for remote input.
4. If you chose full control, scroll through the warnings and review each one.
   Click **OK** beside each action you agree to, then **Allow System & App Protection Override**
   and authenticate when asked. The floating guide closes when the server confirms
   access. You can also return to the main guide and click **Recheck**.

**Limited** means macOS recognizes some access but hasn't confirmed that macrdp
can send keyboard and mouse events across the desktop. You can keep limited access.
If you've already allowed full control, recheck before changing the grant. If you
want to adjust access, click **ⓘ** beside **macrdp**. If the scope you need isn't
available there, remove **macrdp** with **−** and add it again with **+**.
See [Apple's guide to access and risks](https://support.apple.com/en-us/149699).

## Connect

You need the Mac's address (in **System Settings › Network**, or your VPN's address for the Mac)
and the port, **3390**. Connect to **`<address>:3390`**, for example `192.168.0.20:3390`.

- **Windows App** (any platform): add a PC with the address `192.168.0.20:3390`, then connect.
  Log in with your **Mac user name** (the short one, as in your home folder) and password.
- **Remote Desktop Connection (mstsc)** on Windows: type `192.168.0.20:3390` as the computer and
  click **Connect**; it asks for the user name and password.
- **FreeRDP** on Linux or macOS:
  `sdl-freerdp /v:192.168.0.20:3390 /u:<mac-user> /gfx:AVC420 /sound`
  Without `/sound` FreeRDP plays no sound. Add `/drive:<name>,<folder>` to bring a folder and
  `/microphone` for the microphone (on macOS: `/microphone:sys:mac,channel:2`, see
  [Bringing your devices along](#bringing-your-devices-along)).

**The certificate prompt.** The first time, the client warns that it can't verify the remote
computer's identity: macrdp uses its own certificate, named after your Mac. Accept it (most
clients let you remember the choice). To be sure you're talking to your own Mac, compare the
fingerprint the client shows with the one in
`~/Library/Application Support/macrdp/cert.pem` (`openssl x509 -in cert.pem -noout -fingerprint -sha256`).

**One person at a time.** macOS has one desktop on screen at a time, so macrdp serves one
session. If you connect from a second computer, it takes over the session and the first one is
disconnected.

**Retina clients.** A Mac, iPad or other high-resolution client looks sharpest with its
"Optimize for Retina displays" (or similar) option on, and macrdp's **HiDPI** setting on
([Display](#display)). Over a slow VPN, leaving that option off is lighter on the link.

## The controller

Click the menu-bar icon for the controller's menu:

| Item | What it does |
|---|---|
| *macrdp — running (pid …)* | The server's state; a warning appears below it if the server can't start. |
| **Show macrdp…** | Opens Connection settings or the guide if access is missing and reminders are enabled. |
| **Language** | Changes the controller language immediately, even during a remote session. |
| **Setup Guide…** | Reopens the [guide](#first-start) to manage permissions. |
| **Start** / **Stop** / **Restart** | Starts or stops the server. The first Start sets everything up. |
| **Re-enter Password…** | Shown if the stored password no longer works (for example after you changed it). With a password file (`PASSWORD_FILE`) the menu says so instead: fix the file and the server reads it again. |
| **Quit Controller** | Closes the controller; the server keeps running. |

Choose **Language** from the menu bar or use the globe in the settings sidebar.
**System Default** follows your Mac’s preferred languages and falls back to English.
You can also select **English**, **简体中文**, **繁體中文** or **日本語**.
The controller remembers your choice and updates open windows, including the
setup guide, without losing unsaved edits or changing your remote keyboard layout.
macOS controls the language of system dialogs.

Click **Apply** to save your changes. If the server is running, it restarts in the background
and disconnects any connected client. The message at the bottom of Settings tells you when
the file is saved and when the new server is listening. If the server was stopped, the changes
take effect the next time you start it.

You can keep editing during a restart. Click **Apply** again when it becomes available to save
those later changes, or **Revert** to discard them. If the restart fails or the controller
can't confirm the listener, check **Status** and the server log before reconnecting.

### Status

![The Status section](images/manual/settings-status.png)

Whether the server is running, with **Start**, or **Restart** and **Stop**. While a client is
connected it shows who, and, with *Live statistics* on (in [Advanced](#advanced)), the video
bitrate, frame rate and network delay.

### Connection

![The Connection section](images/manual/settings-connection.png)

- **Allow connections from the network**: on to accept other computers; off for this Mac only.
- **Report connection quality to the client**: lets Windows clients show the real connection
  quality instead of warning "Your network might be slow". Leave it on.
- **Change Account Password…**: update the stored password after you change your Mac password.
  With `PASSWORD_FILE` in `config.env` the server reads the password from that file instead,
  and this section shows the file rather than the button.
- **Set Up Remote Desktop Preset**: one click for the typical unattended setup (a virtual display,
  the Mac's own screen switched off while connected, H.264 video, the app switcher). Review the
  result, then Apply.

### Display

![The Display section](images/manual/settings-display.png)

- **Headless virtual display**: the session gets its own display, sized to the client's window,
  instead of showing the Mac's physical screen. Recommended: the client gets a desktop that fits
  it, and someone at the Mac isn't disturbed. **Resolution** is its size before a client connects.
- **Move windows to the remote session while connected**: when you connect, your open windows move
  to the remote display; when you leave, they come back to the Mac's screen.
- **Make the remote display the main one while connected**: the Dock and menu bar move to the
  remote display while you're connected, and come back when you leave.
- **Use all of the client's monitors (experimental)**: with "Use all my monitors" in mstsc, or
  multiple displays in the Windows App, each of your monitors gets its own remote display.
- **Physical panel**: what happens to the Mac's own screen while you're connected:
  - *Keep local screen on*: it stays as it is (the default);
  - *Detach*: it switches off and your apps move to the remote display;
  - *Blank (lockable)*: it's covered with black, and the Mac can still be locked;
  - *Blank (can't lock)*: an older blanking method; while connected, the Mac **can't be locked**.

  To hide the Mac's screen, choose *Blank (lockable)*: it covers the screen as soon as you connect.
  *Detach* asks macOS to switch the screen off, which takes about 10 seconds when you connect and
  again when you leave. Your session shows up as quickly either way, but anything that waits for the
  connection (moving your windows over, unlocking the Mac) comes about 10 seconds later.

  These modes cover the screen only while someone is connected. When the last client leaves, the
  screen comes back, and it can show windows from the session: on a MacBook with no external
  monitor the remote display *is* the Mac's desktop, and elsewhere the windows come back if *Move
  windows to the remote session* is on. If nobody at the Mac should see them, turn on **Lock while
  away** below.
- **Lock while away (experimental)**: lock the Mac when the last client leaves, and optionally
  unlock it automatically when you reconnect. Needs one of the Detach or Blank modes, and
  "Require password" set to *Immediately* in macOS's Lock Screen settings.

**HiDPI.** In config.env, `VD_HIDPI=auto` gives a Retina client a sharp 2× desktop and other
clients a normal one (see [Configuration](configuration.md)).

### Media

![The Media section](images/manual/settings-media.png)

- **H.264 video**: much smoother and lighter on the network than the alternative. Leave it on.
- **Bitrate**: the most video data per second. With **Adaptive bitrate** on, macrdp lowers it
  when the network gets congested and raises it again when it clears; leave that on, especially
  over a VPN.
- **Sharp text**: when the screen is still, macrdp sends text and interface details again
  without compression, so they look crisp instead of slightly blurred. Leave it on; it works with
  H.264 and in one-monitor sessions. (Config key `LOSSLESS_TEXT`.)
- **HiDPI capture**: for the Mac's *physical* screen only (without the virtual display): sends its
  full Retina resolution.
- **AAC audio**: compresses the sound (about 11× less data) at the cost of ~40–50 ms more delay.
- **Drive**, **Smart card**, **Camera**, **Microphone**: see
  [Bringing your devices along](#bringing-your-devices-along). The client has to share each one
  too.

### Advanced

![The Advanced section](images/manual/settings-advanced.png)

- **Keyboard layout**: picked automatically from the client's keyboard; choose one only if it
  guesses wrong. The Mac's own keyboard setting is never changed.
- **Remap Ctrl → Cmd**: Windows habits (Ctrl+C, Ctrl+V, Ctrl+Z…) work as their Mac equivalents.
  Terminals are left alone, so Ctrl+C still stops a program there; add apps with an embedded
  terminal (such as VS Code) to the exception list.
- **Reverse scroll direction**: if scrolling comes out backwards.
- **Cursor pointer scale**: enlarges the forwarded cursor (with an exact hotspot) when a client
  upscales a fixed desktop resolution while drawing the pointer at 1:1 device pixels.
- **App switching**: Option+Tab to switch apps (for clients that don't pass the Windows key), Option+Q
  to quit, an on-screen app switcher, and un-minimizing with Cmd+Tab.
- **UDP multitransport**: lets mstsc on the same network use a UDP connection for sound, which
  copes better with a busy link. *Move video onto UDP* is experimental. Slow links (VPNs) stay on
  TCP automatically, and other clients ignore it. Turning on *Move video onto UDP* enables
  H.264. Turning off H.264 also turns off video migration and leaves the UDP tunnel enabled
  if it was already on.
- **Live statistics endpoint**: shows live video figures in [Status](#status).
- **Accept connections from a local relay**: for a tunnel or reverse proxy running on this Mac. It
  forwards connections through a private socket and tells macrdp each client's real address, so
  sign-in limits and the audit log see the actual client rather than the Mac itself. Leave it off
  unless your relay's instructions ask for it. Setting one up, with an HAProxy example:
  [The local relay socket](relay-socket.md).
- **Extra flags**, **Edit config.env Directly…**, **Open Logs**: for settings not in the window,
  and for troubleshooting (see [Configuration](configuration.md) for every option).
- **Permissions** shows whether the server can capture the screen and send remote input.
  **Refresh Status** checks again without prompting. **Setup Guide…** reopens the
  [step-by-step instructions](#first-start).

## Common setups

**A Mac you also use in person.** Display: *Headless virtual display* on, *Keep local screen on*,
*Move windows to the remote session* and *Make the remote display the main one* on. You get your
windows, Dock and menu bar remotely; when you leave, everything comes back to the Mac's screen.

**An unattended Mac (a Mac mini in a cupboard, say).** Use **Set Up Remote Desktop Preset** in
Connection, or: *Headless virtual display* on and *Blank (lockable)*. Turn on *Lock while away* if
the Mac could be reached by someone in person. Keep it on power, with the lid open if it's a
laptop: a sleeping Mac doesn't answer connections, and macOS won't stay awake on battery or with
the lid closed (see [Troubleshooting](#troubleshooting)).

**Connecting over a VPN.** Keep *Adaptive bitrate* on. If video is choppy, lower the bitrate
ceiling in Media, or turn off the client's Retina option.

**Several monitors.** Turn on *Use all of the client's monitors*, and in the client choose
"Use all my monitors" (mstsc) or multiple displays (Windows App). Still experimental: a
resolution change takes a few seconds to appear. In mstsc, turn **Smart sizing** off (the window's
system menu): with it on, the session can come up squeezed into one monitor's width.

## Bringing your devices along

Each device needs its switch on in [Media](#media) **and** sharing turned on in the client, set
before you connect. In mstsc that's **Show Options › Local Resources**; in the Windows App, the
PC's **Edit › Devices & Audio** (names vary a little by platform).

| Device | In macrdp | In the client | On the Mac |
|---|---|---|---|
| **Clipboard** | always on | Clipboard | text, images, rich text and files, both ways |
| **Sound** | always on | Play on this computer | the Mac's sound plays on the client |
| **Drives** | Drive redirection | Drives (pick which) | a volume in Finder, read-write |
| **Microphone** | Microphone redirection + **Install macrdp Microphone…** once | Record from this computer | "macrdp Microphone" in FaceTime, Zoom… |
| **Webcam** | Camera redirection + **Enable macrdp Camera…** once | Video capture devices | "macrdp Camera" in FaceTime, Photo Booth, Zoom… |
| **Smart card** | Smart-card redirection + **Install Smart-Card Handler…** once | Smart cards | usable by Mac apps that support smart cards |
| **USB devices** | in config.env (experimental) | USB devices (mstsc needs a Group Policy setting) | the device appears on the Mac |

Notes:
- **Microphone**: installing the driver needs an administrator password and restarts the Mac's
  sound system briefly. While a session is using it, other user accounts on the same Mac could
  listen in. **FreeRDP on macOS** needs `/microphone:sys:mac,channel:2`: its Mac microphone only
  records in stereo, and with plain `/microphone` it gives up without an error (a FreeRDP bug,
  [FreeRDP#14489](https://github.com/FreeRDP/FreeRDP/issues/14489), fixed in FreeRDP releases after
  3.34.1; with such a release plain `/microphone` works). macOS also asks once whether
  the app that started FreeRDP (e.g. Terminal) may use the microphone.
  To keep "macrdp Microphone" out of the device lists when nobody is connected, turn on **Show
  "macrdp Microphone" only during a session** (Settings › Media › Microphone). It takes effect at
  once: the device then appears while a client shares its microphone, stays while an app is still
  recording from it, and goes away a few seconds after both end. An app that reads its device list
  only when it starts may need the device picked again during a call.
- **Webcam**: after **Enable macrdp Camera…**, macOS asks you to allow it: **System Settings ›
  Privacy & Security**, "System software from … was blocked", **Allow**.
- **Smart card**: macOS only loads the handler when a particular USB device is plugged in, so an
  unattended Mac needs one left attached. See [Smart-card redirection](smart-card-redirection.md).
- **USB**: experimental; mass storage and game controllers work. For a webcam, use the camera
  option above instead: with mstsc, a webcam forwarded as a USB device (under *Other supported
  RemoteFX USB devices*) shows only a grey picture, because mstsc refuses the camera's USB
  requests. Untick it there and tick it under *Video capture devices*; it then appears as "macrdp
  Camera". Details in [Features](features.md).

## Keyboard and shortcuts

On a Windows keyboard, the Mac's **Cmd** key is the **Windows key**.

| Keys | What they do |
|---|---|
| **Win+Tab** (Cmd+Tab) | Switch apps; also **Option+Tab** with the App switching option on |
| **Win+\`** | Switch windows of the current app |
| **Win+Space** | Spotlight |
| **Win+Shift+3 / 4 / 5** | Screenshots |
| **Ctrl+Alt+G** | Bring windows that ended up off the remote display onto it |
| **Ctrl+Alt+Shift+R** | Refresh the picture and resync the sound, without reconnecting |

> **mstsc:** if Win+Tab does nothing, set **Local Resources › Keyboard › Apply Windows key
> combinations** to **On the remote computer** (or use full screen). Otherwise Windows keeps
> Win+Tab for itself.

## Troubleshooting

**The client can't connect.**
- Is the server running? The menu-bar icon is dimmed when it isn't; choose **Start**.
- Is **Allow connections from the network** on (Connection)?
- Is the Mac asleep? A sleeping Mac doesn't answer. macrdp keeps it awake while it runs, but on
  battery, or a laptop with its lid closed, macOS sleeps anyway. Keep it on power with the lid
  open, or attach an external display.
- After a reboot, has someone logged in? (See [First start](#first-start).)
- mstsc says *"the user account is not authorized for remote login"*: check Screen Recording
  permission first (Advanced › Permissions).

**The screen stays black after connecting.** macrdp detects this with mstsc and recovers by
itself within a few seconds. If it doesn't, press **Ctrl+Alt+Shift+R**, or close and reopen the
client.

**Video is choppy or slow.** Over a VPN, lower the bitrate (Media) or turn off the client's
Retina option. Heavy work on the Mac itself (a big compile, for instance) also slows the session.

**Sessions get choppier over days on a Mac whose monitor is switched off.** A monitor that is off but
still plugged in can leave macOS's color service busy around the clock. Unplug the monitor (or keep
it on), then see [this note](macos-gotchas.md) for the one-time cleanup.

**The sound stopped, or lags behind the picture.** Press **Ctrl+Alt+Shift+R**.

**With several monitors, the whole desktop is squeezed into the middle.** mstsc's **Smart
sizing** is on and scaled the session into a one-monitor window. Turn Smart sizing off (the
window's system menu, then save the connection), or for now restore the window and maximize it.

**mstsc shows scrollbars, or the desktop doesn't resize when you maximize the window or move it
to another monitor.** mstsc saved a fixed size the last time it was closed while windowed. In
mstsc's **Display** tab, move the size slider back to **Full Screen**, then connect.

**Some windows are missing.** Press **Ctrl+Alt+G** to bring them onto the remote display.

**I can see the desktop but can't type or click.** Check [keyboard and mouse control](#keyboard-and-mouse-control)
in **Advanced › Permissions**. On macOS 27.3 and later, access to selected apps
can leave remote input unavailable.

**Keys type the wrong characters.** Pick your keyboard layout in Advanced, or check the client's
keyboard setting.

**Mac apps record silence from "macrdp Microphone".** Check that the client sends its microphone
(in mstsc: Local Resources, Remote audio, Settings, **Record from this computer**). The driver's
messages aren't in macrdp's log; to see them, run
`log stream --predicate 'subsystem == "com.clintcan.macrdp.mic"'` in Terminal while an app records.
`feed mapped` means the audio reached the driver; `ignoring a feed` means it refused it, and that
line is the one to include in a report.

**Something else.** **Open Logs** (Advanced) shows what the server did; please include the
relevant lines when you [report an issue](https://github.com/clintcan/macrdp/issues).

## Updating and removing macrdp

**Update** with `brew upgrade --cask macrdp` or install the new DMG over the old apps.
Choose **Restart** from the controller. Your settings are kept. An ad-hoc rebuild or change
of signing identity may require new grants. Check access at the Mac before relying on a
remote connection.

**Remove:**
1. Choose **Stop** in the controller, then **Quit Controller**.
2. Remove the background item:
   `launchctl bootout gui/$UID/com.clintcan.macrdp; rm ~/Library/LaunchAgents/com.clintcan.macrdp.plist`
3. Delete both apps from Applications (or `brew uninstall --cask macrdp`).
4. Optionally delete your settings and certificate, `~/Library/Application Support/macrdp`, and
   the stored password (Keychain Access, item "macrdp").
5. If you installed them, before deleting the apps: remove the microphone driver with **Remove…**
   in Media, and the smart-card handler with
   `/Applications/macrdp.app/Contents/Resources/install-ifd-handler.sh --uninstall`. macOS removes
   the camera extension when you move the controller app to the Trash in Finder.

---

*To regenerate the screenshots, run `macrdptray --render-screenshots docs/images/manual`
for the settings window. For the guide, run the packaged controller's
`macrdptray --render-setup docs/images/manual` with the server app alongside the controller.*
